//! Bounded same-user Unix socket transport. No credentials cross this interface.
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use std::{
    fs,
    io::{Read, Write},
    os::{
        fd::AsRawFd,
        unix::{
            fs::{FileTypeExt, MetadataExt, PermissionsExt},
            net::{UnixListener, UnixStream},
        },
    },
    path::{Path, PathBuf},
    time::Duration,
};

pub const VERSION: u32 = 2;
const LIMIT: usize = 2 * 1024 * 1024;
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Request {
    pub version: u32,
    pub config: PathBuf,
    pub command: Command,
    pub instance: Option<String>,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub enum Command {
    Status,
    OpenDesktop,
    Pause(bool),
    Stop { cancel_running: bool },
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct PlanStatus {
    pub name: String,
    pub provider: String,
    pub state: String,
    pub detail: String,
    pub next_due: u64,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct JobStatus {
    pub id: String,
    pub provider: String,
    pub state: crate::jobs::State,
    pub detail: String,
    pub progress: Option<crate::jobs::Progress>,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Snapshot {
    pub version: u32,
    pub instance: String,
    pub config: PathBuf,
    pub paused: bool,
    pub stopping: bool,
    pub plans: Vec<PlanStatus>,
    pub jobs: Vec<JobStatus>,
    pub error: Option<String>,
}
#[derive(Serialize, Deserialize)]
pub struct Reply {
    pub snapshot: Snapshot,
    pub error: Option<String>,
}

pub fn socket_path() -> Result<PathBuf> {
    let base = std::env::var_os("XDG_RUNTIME_DIR")
        .map(PathBuf::from)
        .context("XDG_RUNTIME_DIR is required for the background worker")?;
    ensure!(base.is_absolute(), "XDG_RUNTIME_DIR must be absolute");
    let meta = fs::symlink_metadata(&base)?;
    ensure!(
        meta.is_dir() && meta.uid() == unsafe { libc::geteuid() } && meta.mode() & 0o077 == 0,
        "Worker runtime directory must be private, owned by you, and not a symlink"
    );
    Ok(base.join("vaultbox-worker.sock"))
}
fn authenticate(stream: &UnixStream) -> Result<()> {
    let mut cred: libc::ucred = unsafe { std::mem::zeroed() };
    let mut len = std::mem::size_of::<libc::ucred>() as libc::socklen_t;
    ensure!(
        unsafe {
            libc::getsockopt(
                stream.as_raw_fd(),
                libc::SOL_SOCKET,
                libc::SO_PEERCRED,
                (&mut cred as *mut libc::ucred).cast(),
                &mut len,
            )
        } == 0
            && len as usize == std::mem::size_of::<libc::ucred>()
            && cred.uid == unsafe { libc::geteuid() },
        "Worker peer is not authenticated as this user"
    );
    Ok(())
}
fn read<T: DeserializeOwned>(stream: &mut UnixStream, limit: usize) -> Result<T> {
    let mut header = [0; 4];
    stream.read_exact(&mut header)?;
    let size = u32::from_be_bytes(header) as usize;
    ensure!(
        size > 0 && size <= limit,
        "Worker message exceeds its size limit"
    );
    let mut data = vec![0; size];
    stream.read_exact(&mut data)?;
    Ok(serde_json::from_slice(&data)?)
}
fn write<T: Serialize>(stream: &mut UnixStream, value: &T) -> Result<()> {
    let bytes = serde_json::to_vec(value)?;
    ensure!(
        bytes.len() <= LIMIT,
        "Worker message exceeds its size limit"
    );
    stream.write_all(&(bytes.len() as u32).to_be_bytes())?;
    stream.write_all(&bytes)?;
    Ok(())
}
pub fn request(config: &Path, command: Command, instance: Option<&str>) -> Result<Snapshot> {
    let mut stream =
        UnixStream::connect(socket_path()?).context("Background worker is not available")?;
    authenticate(&stream)?;
    stream.set_read_timeout(Some(Duration::from_secs(2)))?;
    stream.set_write_timeout(Some(Duration::from_secs(2)))?;
    write(
        &mut stream,
        &Request {
            version: VERSION,
            config: config.into(),
            command,
            instance: instance.map(str::to_owned),
        },
    )?;
    let reply: Reply = read(&mut stream, LIMIT)?;
    ensure!(
        reply.snapshot.version == VERSION && reply.snapshot.config == config,
        "Worker configuration or protocol differs; no operation was retried"
    );
    if let Some(error) = reply.error {
        anyhow::bail!("{error}");
    }
    Ok(reply.snapshot)
}
pub struct Server {
    listener: UnixListener,
    path: PathBuf,
    inode: u64,
}
impl Server {
    // Caller must already own the application and job-queue locks.
    pub fn bind() -> Result<Self> {
        let path = socket_path()?;
        if let Ok(meta) = fs::symlink_metadata(&path) {
            ensure!(
                meta.file_type().is_socket() && meta.uid() == unsafe { libc::geteuid() },
                "Refusing to replace an unexpected worker socket path"
            );
            ensure!(
                UnixStream::connect(&path).is_err(),
                "A worker is already listening"
            );
            fs::remove_file(&path)?;
        }
        let listener = UnixListener::bind(&path)?;
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600))?;
        listener.set_nonblocking(true)?;
        let inode = fs::symlink_metadata(&path)?.ino();
        Ok(Self {
            listener,
            path,
            inode,
        })
    }
    pub fn accept(&self) -> Result<Option<(UnixStream, Request)>> {
        let (mut stream, _) = match self.listener.accept() {
            Ok(pair) => pair,
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => return Ok(None),
            Err(e) => return Err(e.into()),
        };
        authenticate(&stream)?;
        stream.set_read_timeout(Some(Duration::from_millis(100)))?;
        stream.set_write_timeout(Some(Duration::from_millis(100)))?;
        let request = read(&mut stream, 64 * 1024)?;
        Ok(Some((stream, request)))
    }
    pub fn reply(
        &self,
        mut stream: UnixStream,
        snapshot: Snapshot,
        error: Option<String>,
    ) -> Result<()> {
        write(&mut stream, &Reply { snapshot, error })
    }
}
impl Drop for Server {
    fn drop(&mut self) {
        if fs::symlink_metadata(&self.path)
            .is_ok_and(|meta| meta.file_type().is_socket() && meta.ino() == self.inode)
        {
            let _ = fs::remove_file(&self.path);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn framing_rejects_oversized_and_malformed_messages_and_checks_peer() {
        let (mut a, mut b) = UnixStream::pair().unwrap();
        authenticate(&a).unwrap();
        a.write_all(&u32::MAX.to_be_bytes()).unwrap();
        assert!(read::<Request>(&mut b, 64 * 1024).is_err());
        a.write_all(&3u32.to_be_bytes()).unwrap();
        a.write_all(b"bad").unwrap();
        assert!(read::<Request>(&mut b, 64 * 1024).is_err());
        let command = Request {
            version: VERSION,
            config: "/tmp/fixture".into(),
            command: Command::Pause(true),
            instance: None,
        };
        write(&mut a, &command).unwrap();
        assert!(matches!(
            read::<Request>(&mut b, 64 * 1024).unwrap().command,
            Command::Pause(true)
        ));
    }
}
