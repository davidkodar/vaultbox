//! Repository credentials. Secret values never enter configuration or job journals.
use anyhow::{Context, Result, bail, ensure};
use std::{
    collections::{BTreeSet, HashMap, HashSet},
    io::{Read, Write},
    path::PathBuf,
    process::{Command, Stdio},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::{Duration, Instant},
};
use zeroize::Zeroizing;

const IDLE: Duration = Duration::from_secs(15 * 60);
#[derive(Clone, Copy, Default, PartialEq)]
pub enum Retention {
    Once,
    #[default]
    Session,
    Keyring,
}
struct Entry {
    secret: Zeroizing<String>,
    used: Instant,
}
#[derive(Default)]
struct State {
    cache: HashMap<String, Entry>,
    remembered: BTreeSet<String>,
    locked: HashSet<String>,
    rejected: HashSet<String>,
    generation: HashMap<String, u64>,
    error: Option<String>,
}
#[derive(Clone)]
pub struct Credentials {
    state: Arc<Mutex<State>>,
    path: PathBuf,
}
impl Credentials {
    /// Headless execution must never load remembered desktop-wallet references.
    pub fn ephemeral() -> Self {
        Self {
            state: Arc::new(Mutex::new(State::default())),
            path: PathBuf::new(),
        }
    }

    pub fn new(path: PathBuf) -> Self {
        let mut state = State::default();
        match std::fs::read_to_string(&path) {
            Ok(text) => match serde_json::from_str(&text) {
                Ok(repos) => state.remembered = repos,
                Err(_) => state.error = Some(
                    "Saved credential preferences are unreadable; no credentials were replaced."
                        .into(),
                ),
            },
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(_) => state.error = Some("Cannot read credential preferences.".into()),
        }
        Self {
            state: Arc::new(Mutex::new(state)),
            path,
        }
    }
    pub fn expire(&self) {
        self.state
            .lock()
            .unwrap()
            .cache
            .retain(|_, e| e.used.elapsed() < IDLE);
    }
    pub fn error(&self) -> Option<String> {
        self.state.lock().unwrap().error.clone()
    }
    pub fn remembered(&self, repo: &str) -> bool {
        self.state.lock().unwrap().remembered.contains(repo)
    }
    pub fn unlocked(&self, repo: &str) -> bool {
        self.expire();
        self.state.lock().unwrap().cache.contains_key(repo)
    }
    pub fn available(&self, repo: &str) -> bool {
        self.expire();
        let s = self.state.lock().unwrap();
        !s.locked.contains(repo)
            && !s.rejected.contains(repo)
            && (s.cache.contains_key(repo) || s.remembered.contains(repo))
    }
    pub fn lock(&self, repo: &str) {
        let mut s = self.state.lock().unwrap();
        s.cache.remove(repo);
        s.locked.insert(repo.into());
        *s.generation.entry(repo.into()).or_default() += 1;
    }
    pub fn allow_unlock(&self, repo: &str) {
        self.state.lock().unwrap().locked.remove(repo);
    }
    pub fn generation(&self, repo: &str) -> u64 {
        *self
            .state
            .lock()
            .unwrap()
            .generation
            .get(repo)
            .unwrap_or(&0)
    }
    pub fn reject(&self, repo: &str) {
        let mut s = self.state.lock().unwrap();
        s.cache.remove(repo);
        s.rejected.insert(repo.into());
    }
    /// Must be called off the UI thread: the desktop may ask to unlock its wallet.
    pub fn resolve(&self, repo: &str, cancel: &AtomicBool) -> Result<Zeroizing<String>> {
        self.expire();
        {
            let mut s = self.state.lock().unwrap();
            ensure!(
                !s.locked.contains(repo),
                "Repository session is locked. Choose Unlock backups."
            );
            ensure!(
                !s.rejected.contains(repo),
                "Unlock this repository again after the failed operation."
            );
            if let Some(e) = s.cache.get_mut(repo) {
                e.used = Instant::now();
                return Ok(Zeroizing::new(e.secret.to_string()));
            }
            ensure!(
                s.remembered.contains(repo),
                "No saved credential. Enter the backup password."
            );
        }
        self.finish_lookup(repo, keyring("lookup", repo, None, cancel), cancel)
    }
    fn finish_lookup(
        &self,
        repo: &str,
        result: Result<Zeroizing<String>>,
        cancel: &AtomicBool,
    ) -> Result<Zeroizing<String>> {
        let result = result.and_then(|secret| {
            ensure!(!secret.is_empty(), "No password was returned by the desktop keyring. Unlock backups and enter it again.");
            Ok(secret)
        });
        // Do not repeatedly open wallet prompts from unattended schedules after a
        // failed lookup. Keep the saved keyring preference; an explicit unlock
        // with a validated password restores access. Cancellation is not rejection.
        if result.is_err() && !cancel.load(Ordering::Relaxed) {
            self.reject(repo);
        }
        result
    }
    /// Retain only after restic has successfully authenticated the repository.
    pub fn validated(
        &self,
        repo: &str,
        secret: &str,
        retention: Retention,
        generation: u64,
        cancel: &AtomicBool,
    ) -> Result<()> {
        if secret.is_empty() {
            return Ok(());
        }
        if retention == Retention::Keyring {
            keyring("store", repo, Some(secret), cancel)?;
            let mut s = self.state.lock().unwrap();
            let mut remembered = s.remembered.clone();
            remembered.insert(repo.into());
            self.persist(&remembered)?;
            s.remembered = remembered;
        }
        let mut s = self.state.lock().unwrap();
        // Explicit Lock must win even if an earlier job finishes afterwards.
        if *s.generation.get(repo).unwrap_or(&0) == generation && !s.locked.contains(repo) {
            s.rejected.remove(repo);
            if retention == Retention::Once {
                s.cache.remove(repo);
            }
            if retention != Retention::Once {
                s.cache.insert(
                    repo.into(),
                    Entry {
                        secret: Zeroizing::new(secret.into()),
                        used: Instant::now(),
                    },
                );
            }
        }
        Ok(())
    }
    pub fn forget(&self, repo: &str, cancel: &AtomicBool) -> Result<()> {
        self.lock(repo);
        keyring("clear", repo, None, cancel)?;
        let mut s = self.state.lock().unwrap();
        let mut remembered = s.remembered.clone();
        remembered.remove(repo);
        self.persist(&remembered)?;
        s.remembered = remembered;
        Ok(())
    }
    fn persist(&self, repos: &BTreeSet<String>) -> Result<()> {
        let parent = self
            .path
            .parent()
            .context("Missing credential-state directory")?;
        std::fs::create_dir_all(parent)?;
        let mut temp = tempfile::NamedTempFile::new_in(parent)?;
        serde_json::to_writer(&mut temp, repos)?;
        temp.as_file().sync_all()?;
        temp.persist(&self.path).map_err(|_| {
            anyhow::anyhow!(
                "Cannot save credential preferences; the keyring entry may already exist."
            )
        })?;
        Ok(())
    }
}

/// Deliberately separate from diagnostic process capture: never surface stdout/stderr.
fn keyring(
    verb: &str,
    repo: &str,
    secret: Option<&str>,
    cancel: &AtomicBool,
) -> Result<Zeroizing<String>> {
    keyring_command(
        std::ffi::OsStr::new("secret-tool"),
        verb,
        repo,
        secret,
        cancel,
    )
}
pub fn cloud_keyring(
    verb: &str,
    store: &str,
    secret: Option<&str>,
    cancel: &AtomicBool,
) -> Result<Zeroizing<String>> {
    keyring_command(
        std::ffi::OsStr::new("secret-tool"),
        verb,
        &format!("cloud-store:{store}"),
        secret,
        cancel,
    )
}
fn keyring_command(
    program: &std::ffi::OsStr,
    verb: &str,
    repo: &str,
    secret: Option<&str>,
    cancel: &AtomicBool,
) -> Result<Zeroizing<String>> {
    if let Some(secret) = secret {
        ensure!(
            !secret.contains('\0') && secret.len() <= 4096,
            "This password cannot be stored using secret-tool. Use session unlock or a private password file."
        );
    }
    // Encode exact UTF-8 bytes before handing them to secret-tool's text input.
    // The encoding is stored INSIDE the desktop keyring, never in a plain file.
    let encoded = secret.map(|value| {
        use std::fmt::Write;
        let mut encoded = Zeroizing::new(String::from("vaultbox-v1:"));
        for byte in value.as_bytes() {
            write!(&mut *encoded, "{byte:02x}").unwrap();
        }
        encoded
    });
    let mut cmd = Command::new(program);
    cmd.arg(verb);
    if verb == "store" {
        cmd.arg(if repo.starts_with("cloud-store:") {
            "--label=Vaultbox cloud credential encryption key"
        } else {
            "--label=Vaultbox backup repository"
        });
    }
    cmd.args(["application", "vaultbox", "repository", repo])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    use std::os::{fd::AsRawFd, unix::process::CommandExt};
    cmd.process_group(0);
    let mut child = cmd.spawn().context("Desktop keyring is unavailable. Install secret-tool (libsecret) and enable a Secret Service wallet.")?;
    let result = (|| -> Result<(std::process::ExitStatus, Zeroizing<Vec<u8>>)> {
        let mut output = child.stdout.take().unwrap();
        let mut input = child.stdin.take();
        for fd in [output.as_raw_fd(), input.as_ref().unwrap().as_raw_fd()] {
            let flags = unsafe { libc::fcntl(fd, libc::F_GETFL) };
            ensure!(
                flags >= 0
                    && unsafe { libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK) } >= 0,
                "Cannot configure cancellable keyring transport"
            );
        }
        let start = Instant::now();
        let payload = encoded.as_ref().map(|s| s.as_bytes()).unwrap_or_default();
        let mut written = 0;
        let mut bytes = Zeroizing::new(Vec::new());
        loop {
            ensure!(
                !cancel.load(Ordering::Relaxed) && start.elapsed() < Duration::from_secs(60),
                "Keyring access was cancelled or timed out. Unlock the desktop wallet and retry."
            );
            if written == payload.len() {
                input.take();
            }
            if let Some(input) = &mut input {
                match input.write(&payload[written..]) {
                    Ok(0) => bail!("Could not send the password to the desktop keyring"),
                    Ok(count) => written += count,
                    Err(e)
                        if matches!(
                            e.kind(),
                            std::io::ErrorKind::WouldBlock | std::io::ErrorKind::Interrupted
                        ) => {}
                    Err(_) => bail!("Could not send the password to the desktop keyring"),
                }
            }
            let mut buffer = Zeroizing::new([0u8; 4096]);
            loop {
                match output.read(&mut *buffer) {
                    Ok(0) => break,
                    Ok(count) => {
                        bytes.extend_from_slice(&buffer[..count]);
                        ensure!(
                            bytes.len() <= 32768,
                            "Keyring response exceeds the supported size"
                        );
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => break,
                    Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                    Err(_) => bail!("Keyring response failed"),
                }
            }
            if let Some(status) = child
                .try_wait()
                .context("Cannot monitor desktop keyring access")?
            {
                // Drain bytes already written by the child, without waiting for
                // inherited pipes held by a wallet helper.
                loop {
                    match output.read(&mut *buffer) {
                        Ok(0) => break,
                        Ok(count) => {
                            bytes.extend_from_slice(&buffer[..count]);
                            ensure!(
                                bytes.len() <= 32768,
                                "Keyring response exceeds the supported size"
                            );
                        }
                        Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => break,
                        Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                        Err(_) => bail!("Keyring response failed"),
                    }
                }
                ensure!(
                    written == payload.len(),
                    "Desktop keyring did not accept the complete password"
                );
                return Ok((status, bytes));
            }
            thread::sleep(Duration::from_millis(25));
        }
    })();
    // Close the dedicated helper group on success, cancellation and every error.
    unsafe {
        libc::kill(-(child.id() as i32), libc::SIGKILL);
    }
    let _ = child.wait();
    let (status, bytes) = result?;
    ensure!(
        status.success(),
        "Desktop keyring access failed. Unlock your wallet, or enter the backup password again."
    );
    let mut value = Zeroizing::new(
        std::str::from_utf8(&bytes)
            .map_err(|_| anyhow::anyhow!("Invalid keyring response"))?
            .to_owned(),
    );
    if verb == "lookup" && value.ends_with('\n') {
        value.pop();
    }
    if verb == "lookup" {
        let hex = value.strip_prefix("vaultbox-v1:").context(
            "Saved keyring credential has an unsupported format. Enter the password again.",
        )?;
        ensure!(
            hex.len() % 2 == 0 && hex.len() <= 8192 && hex.bytes().all(|b| b.is_ascii_hexdigit()),
            "Saved keyring credential is invalid. Enter the password again."
        );
        let mut decoded = Zeroizing::new(Vec::with_capacity(hex.len() / 2));
        for pair in hex.as_bytes().as_chunks::<2>().0 {
            let digit = |b: u8| {
                if b.is_ascii_digit() {
                    b - b'0'
                } else {
                    b.to_ascii_lowercase() - b'a' + 10
                }
            };
            decoded.push(digit(pair[0]) * 16 + digit(pair[1]));
        }
        return Ok(Zeroizing::new(
            std::str::from_utf8(&decoded)
                .context("Invalid keyring credential encoding")?
                .to_owned(),
        ));
    }
    Ok(value)
}

#[cfg(test)]
mod tests {
    #[test]
    fn failed_wallet_lookup_holds_unattended_access_until_explicit_validation() {
        let d = tempfile::tempdir().unwrap();
        let c = super::Credentials::new(d.path().join("credentials.json"));
        c.state.lock().unwrap().remembered.insert("repo".into());
        assert!(c.available("repo"));
        let cancel = std::sync::atomic::AtomicBool::new(false);
        assert!(
            c.finish_lookup("repo", Err(anyhow::anyhow!("Wallet unavailable")), &cancel)
                .is_err()
        );
        assert!(!c.available("repo"));
        assert!(c.remembered("repo"));
        c.validated(
            "repo",
            "fixture",
            super::Retention::Session,
            c.generation("repo"),
            &cancel,
        )
        .unwrap();
        assert!(c.available("repo"));
        cancel.store(true, std::sync::atomic::Ordering::Relaxed);
        assert!(
            c.finish_lookup("repo", Err(anyhow::anyhow!("Cancelled")), &cancel)
                .is_err()
        );
        assert!(c.available("repo"));
        cancel.store(false, std::sync::atomic::Ordering::Relaxed);
        assert!(
            c.finish_lookup("repo", Ok(zeroize::Zeroizing::new(String::new())), &cancel)
                .is_err()
        );
        assert!(!c.available("repo"));
    }

    use super::*;
    #[test]
    fn wallet_backpressure_remains_cancellable() {
        use std::os::unix::fs::PermissionsExt;
        let d = tempfile::tempdir().unwrap();
        let program = d.path().join("wallet");
        std::fs::write(&program, "#!/bin/sh\nsleep 30\n").unwrap();
        std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o700)).unwrap();
        let cancel = Arc::new(AtomicBool::new(false));
        let stop = cancel.clone();
        let signal = thread::spawn(move || {
            thread::sleep(Duration::from_millis(150));
            stop.store(true, Ordering::Relaxed);
        });
        let start = Instant::now();
        let error = keyring_command(
            program.as_os_str(),
            "store",
            "fixture",
            Some(&"x".repeat(4096)),
            &cancel,
        )
        .unwrap_err();
        signal.join().unwrap();
        assert!(start.elapsed() < Duration::from_secs(3));
        assert!(error.to_string().contains("cancelled"));
    }
    #[test]
    fn keyring_transport_preserves_password_and_redacts_failures() {
        use std::os::unix::fs::PermissionsExt;
        let d = tempfile::tempdir().unwrap();
        let program = d.path().join("fake-keyring");
        std::fs::write(
            &program,
            r#"#!/bin/sh
cd "$(dirname "$0")"
printf '%s\n' "$@" > args
case "$1" in
store) cat > secret ;;
lookup) cat secret; printf '\n' ;;
clear) rm -f secret ;;
*) printf 'sensitive-test-secret' >&2; exit 1 ;;
esac
"#,
        )
        .unwrap();
        std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o700)).unwrap();
        let cancel = AtomicBool::new(false);
        let secret = "  fixture å with spaces  ";
        keyring_command(program.as_os_str(), "store", "repo", Some(secret), &cancel).unwrap();
        assert!(
            !std::fs::read_to_string(d.path().join("args"))
                .unwrap()
                .contains(secret)
        );
        assert_eq!(
            &**keyring_command(program.as_os_str(), "lookup", "repo", None, &cancel).unwrap(),
            secret
        );
        let error = keyring_command(program.as_os_str(), "fail", "repo", None, &cancel)
            .unwrap_err()
            .to_string();
        assert!(!error.contains("sensitive-test-secret"));
        keyring_command(program.as_os_str(), "clear", "repo", None, &cancel).unwrap();
        assert!(!d.path().join("secret").exists());
        assert!(
            keyring_command(
                program.as_os_str(),
                "store",
                "repo",
                Some("null\0byte"),
                &cancel
            )
            .is_err()
        );
    }
    #[test]
    fn session_scope_expiry_and_lock_win_over_late_completion() {
        let d = tempfile::tempdir().unwrap();
        let c = Credentials::new(d.path().join("credentials.json"));
        let cancel = AtomicBool::new(false);
        c.validated("repo-a", " secret ", Retention::Session, 0, &cancel)
            .unwrap();
        assert_eq!(&**c.resolve("repo-a", &cancel).unwrap(), " secret ");
        assert!(!c.available("repo-b"));
        assert!(!c.path.exists(), "session passwords must never persist");
        c.lock("repo-a");
        c.validated("repo-a", " secret ", Retention::Session, 0, &cancel)
            .unwrap();
        assert!(!c.available("repo-a"));
        c.allow_unlock("repo-a");
        c.validated("repo-a", "new", Retention::Session, 1, &cancel)
            .unwrap();
        c.state
            .lock()
            .unwrap()
            .cache
            .get_mut("repo-a")
            .unwrap()
            .used = Instant::now() - IDLE;
        c.expire();
        assert!(!c.available("repo-a"));
    }
    #[test]
    fn one_operation_and_failed_credentials_are_not_reused() {
        let d = tempfile::tempdir().unwrap();
        let c = Credentials::new(d.path().join("credentials.json"));
        let cancel = AtomicBool::new(false);
        c.validated("repo", "secret", Retention::Once, 0, &cancel)
            .unwrap();
        assert!(!c.available("repo"));
        c.validated("repo", "secret", Retention::Session, 0, &cancel)
            .unwrap();
        c.reject("repo");
        assert!(!c.available("repo"));
    }
}
