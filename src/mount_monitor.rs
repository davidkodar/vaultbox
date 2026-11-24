//! Private local rclone VFS monitoring; never falls back to a TCP endpoint.
use anyhow::{Context, Result, ensure};
use serde::Deserialize;
use std::{
    fs,
    os::unix::fs::{FileTypeExt, MetadataExt, PermissionsExt},
    path::{Path, PathBuf},
    process::Command,
    sync::atomic::AtomicBool,
    time::Duration,
};
#[derive(Clone, Debug, Deserialize, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Cache {
    pub bytes_used: u64,
    pub errored_files: u64,
    pub out_of_space: bool,
    pub uploads_in_progress: u64,
    pub uploads_queued: u64,
}
#[derive(Clone, Debug, Deserialize, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Stats {
    pub disk_cache: Cache,
}
impl Stats {
    pub fn ensure_idle(&self) -> Result<()> {
        ensure!(
            self.disk_cache.uploads_in_progress == 0
                && self.disk_cache.uploads_queued == 0
                && self.disk_cache.errored_files == 0
                && !self.disk_cache.out_of_space,
            "Drive has pending uploads or cache errors. Let uploads finish before stopping or restarting"
        );
        Ok(())
    }
}
pub fn socket_name(service: &str) -> String {
    // Stable short name keeps Unix socket paths below the platform limit.
    let hash = service.bytes().fold(0xcbf29ce484222325u64, |h, b| {
        (h ^ u64::from(b)).wrapping_mul(0x100000001b3)
    });
    format!("vaultbox-mount-{hash:016x}.sock")
}
pub fn endpoint(service: &str) -> Result<PathBuf> {
    let root =
        PathBuf::from(std::env::var_os("XDG_RUNTIME_DIR").context("XDG_RUNTIME_DIR is unset")?);
    let meta = fs::symlink_metadata(&root)?;
    ensure!(
        root.is_absolute()
            && meta.is_dir()
            && meta.uid() == unsafe { libc::geteuid() }
            && meta.permissions().mode() & 0o077 == 0,
        "Mount monitoring requires a private runtime directory owned by this user"
    );
    Ok(root.join(socket_name(service)))
}
pub fn read_at(path: &Path, cancel: &AtomicBool) -> Result<Stats> {
    let meta = fs::symlink_metadata(path).context(
        "This mount has no monitoring socket. Existing services are not modified automatically",
    )?;
    ensure!(
        meta.file_type().is_socket() && meta.uid() == unsafe { libc::geteuid() },
        "Mount monitor is not a Unix socket owned by this user"
    );
    let text = crate::process::capture(
        Command::new("rclone")
            .args(["rc", "--unix-socket"])
            .arg(path)
            .arg("vfs/stats"),
        Duration::from_secs(5),
        cancel,
    )?;
    serde_json::from_str(&text)
        .context("Mount returned incomplete VFS cache statistics; pending uploads are unknown")
}
pub fn read(service: &str, cancel: &AtomicBool) -> Result<Stats> {
    read_at(&endpoint(service)?, cancel)
}
/// Shared guard for desktop and terminal mount controls.
pub fn ensure_safe_action(service: &str, action: &str, cancel: &AtomicBool) -> Result<()> {
    if matches!(action, "stop" | "restart") {
        let socket = endpoint(service)?;
        if socket.try_exists()? {
            read_at(&socket, cancel)?.ensure_idle()?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    #[ignore = "Requires local Unix and TCP sockets"]
    fn reads_real_vfs_over_private_socket() {
        use std::process::Stdio;
        struct Guard(std::process::Child);
        impl Drop for Guard {
            fn drop(&mut self) {
                let _ = self.0.kill();
                let _ = self.0.wait();
            }
        }
        let d = tempfile::tempdir().unwrap();
        let source = d.path().join("source");
        fs::create_dir(&source).unwrap();
        let socket = d.path().join("rc.sock");
        let mut child = Guard(
            Command::new("rclone")
                .args(["serve", "webdav"])
                .arg(&source)
                .args([
                    "--addr",
                    "127.0.0.1:0",
                    "--config",
                    "/dev/null",
                    "--cache-dir",
                ])
                .arg(d.path().join("cache"))
                .args([
                    "--vfs-cache-mode",
                    "writes",
                    "--rc",
                    "--rc-no-auth",
                    "--rc-addr",
                ])
                .arg(format!("unix://{}", socket.display()))
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
                .unwrap(),
        );
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while !socket.exists() {
            assert!(child.0.try_wait().unwrap().is_none());
            assert!(std::time::Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(20));
        }
        let cancel = AtomicBool::new(false);
        let stats = loop {
            match read_at(&socket, &cancel) {
                Ok(s) => break s,
                Err(e) => {
                    assert!(std::time::Instant::now() < deadline, "{e:#}");
                    std::thread::sleep(Duration::from_millis(20));
                }
            }
        };
        assert_eq!(stats.disk_cache.uploads_queued, 0);
        stats.ensure_idle().unwrap();
        drop(child);
        assert!(read_at(&socket, &cancel).is_err());
    }
    #[test]
    fn incomplete_stats_are_not_treated_as_idle() {
        assert!(serde_json::from_str::<Stats>(r#"{"inUse":0}"#).is_err());
        let mut stats:Stats=serde_json::from_str(r#"{"inUse":0,"diskCache":{"bytesUsed":123,"erroredFiles":0,"outOfSpace":false,"uploadsInProgress":0,"uploadsQueued":0}}"#).unwrap();
        assert!(stats.ensure_idle().is_ok());
        stats.disk_cache.uploads_queued = 1;
        assert!(stats.ensure_idle().is_err());
        stats.disk_cache.uploads_queued = 0;
        stats.disk_cache.errored_files = 1;
        assert!(stats.ensure_idle().is_err());
        assert_eq!(socket_name("drive.service"), socket_name("drive.service"));
        assert_ne!(socket_name("a.service"), socket_name("b.service"));
    }
}
