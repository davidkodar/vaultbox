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

static WALLET_MUTATIONS: Mutex<()> = Mutex::new(());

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
                Ok(repos) => {
                    let repos: BTreeSet<String> = repos;
                    if repos
                        .iter()
                        .all(|repo| vaultbox::repository_location::validate(repo).is_ok())
                    {
                        state.remembered = repos;
                    } else {
                        state.error = Some("Saved credential references contain an unsafe repository address. Existing files were preserved; see docs/SECURITY_MIGRATION.md.".into());
                    }
                }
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
        let generation = {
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
            *s.generation.get(repo).unwrap_or(&0)
        };
        self.finish_lookup(
            repo,
            generation,
            keyring("lookup", repo, None, cancel),
            cancel,
        )
    }
    fn finish_lookup(
        &self,
        repo: &str,
        generation: u64,
        result: Result<Zeroizing<String>>,
        cancel: &AtomicBool,
    ) -> Result<Zeroizing<String>> {
        let mut state = self.state.lock().unwrap();
        ensure!(
            *state.generation.get(repo).unwrap_or(&0) == generation && !state.locked.contains(repo),
            "Repository unlock state changed; the earlier wallet response was discarded. Unlock backups again."
        );
        let result = result.and_then(|secret| {
            ensure!(!secret.is_empty(), "No password was returned by the desktop keyring. Unlock backups and enter it again.");
            Ok(secret)
        });
        // Do not repeatedly open wallet prompts from unattended schedules after a
        // failed lookup. Keep the saved keyring preference; an explicit unlock
        // with a validated password restores access. Cancellation is not rejection.
        if result.is_err() && !cancel.load(Ordering::Relaxed) {
            state.cache.remove(repo);
            state.rejected.insert(repo.into());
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
        let _mutation = if retention == Retention::Keyring {
            Some(WALLET_MUTATIONS.lock().unwrap())
        } else {
            None
        };
        {
            let s = self.state.lock().unwrap();
            if *s.generation.get(repo).unwrap_or(&0) != generation || s.locked.contains(repo) {
                return Ok(());
            }
        }
        if retention == Retention::Keyring {
            keyring("store", repo, Some(secret), cancel)?;
            let mut s = self.state.lock().unwrap();
            // Forget first revokes the generation, then waits for this mutation.
            // Never republish its preference while it waits to clear the wallet.
            if *s.generation.get(repo).unwrap_or(&0) != generation || s.locked.contains(repo) {
                return Ok(());
            }
            let mut remembered = s.remembered.clone();
            remembered.insert(repo.into());
            self.persist(&remembered)?;
            s.remembered = remembered;
        }
        let mut s = self.state.lock().unwrap();
        // Explicit Lock must win even if an earlier job finishes afterwards.
        if *s.generation.get(repo).unwrap_or(&0) == generation && !s.locked.contains(repo) {
            s.rejected.remove(repo);
            *s.generation.entry(repo.into()).or_default() += 1;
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
        let _mutation = WALLET_MUTATIONS.lock().unwrap();
        keyring("clear", repo, None, cancel)?;
        let mut s = self.state.lock().unwrap();
        let mut remembered = s.remembered.clone();
        remembered.remove(repo);
        self.persist(&remembered)?;
        s.remembered = remembered;
        Ok(())
    }
    fn persist(&self, repos: &BTreeSet<String>) -> Result<()> {
        // Do not replace legacy references with an empty set after a rejected load.
        match crate::credential_file::read(&self.path, 8 * 1024 * 1024, false) {
            Ok(text) => {
                let previous: BTreeSet<String> = serde_json::from_str(&text).map_err(|_| {
                    anyhow::anyhow!(
                        "Saved credential references need review; existing file was preserved"
                    )
                })?;
                for repo in previous {
                    vaultbox::repository_location::validate(&repo)?;
                }
            }
            Err(error)
                if error
                    .downcast_ref::<std::io::Error>()
                    .is_some_and(|e| e.kind() == std::io::ErrorKind::NotFound) => {}
            Err(error) => return Err(error),
        }
        for repo in repos {
            vaultbox::repository_location::validate(repo)?;
        }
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
    vaultbox::repository_location::validate(repo)?;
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
    fn unsafe_legacy_wallet_references_cannot_be_overwritten_or_exposed() {
        let d = tempfile::tempdir().unwrap();
        let path = d.path().join("credentials.json");
        let original = r#"["rest:https://user:PRIVATE_MARKER@example.invalid/repo"]"#;
        std::fs::write(&path, original).unwrap();
        let credentials = super::Credentials::new(path.clone());
        assert!(!credentials.error().unwrap().contains("PRIVATE_MARKER"));
        assert!(credentials.persist(&Default::default()).is_err());
        assert_eq!(std::fs::read_to_string(path).unwrap(), original);
    }

    #[test]
    fn failed_wallet_lookup_holds_unattended_access_until_explicit_validation() {
        let d = tempfile::tempdir().unwrap();
        let c = super::Credentials::new(d.path().join("credentials.json"));
        c.state.lock().unwrap().remembered.insert("repo".into());
        assert!(c.available("repo"));
        let cancel = std::sync::atomic::AtomicBool::new(false);
        assert!(
            c.finish_lookup(
                "repo",
                c.generation("repo"),
                Err(anyhow::anyhow!("Wallet unavailable")),
                &cancel
            )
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
            c.finish_lookup(
                "repo",
                c.generation("repo"),
                Err(anyhow::anyhow!("Cancelled")),
                &cancel
            )
            .is_err()
        );
        assert!(c.available("repo"));
        cancel.store(false, std::sync::atomic::Ordering::Relaxed);
        assert!(
            c.finish_lookup(
                "repo",
                c.generation("repo"),
                Ok(zeroize::Zeroizing::new(String::new())),
                &cancel
            )
            .is_err()
        );
        assert!(!c.available("repo"));
    }

    use super::*;
    #[test]
    fn forget_serializes_with_earlier_store_and_stale_lookups_are_rejected() {
        const MARKER: &str = "VAULTBOX_REPOSITORY_WALLET_RACE";
        if std::env::var_os(MARKER).is_none() {
            use std::os::unix::fs::PermissionsExt;
            let root = tempfile::tempdir().unwrap();
            let helper = root.path().join("secret-tool");
            std::fs::write(
                &helper,
                r#"#!/bin/sh
case "$1" in
store)
 /usr/bin/touch "$HOME/entered"
 n=0
 while [ ! -f "$HOME/release" ]; do n=$((n+1)); [ "$n" -lt 1000 ] || exit 1; /bin/sleep 0.01; done
 /usr/bin/cat > "$HOME/wallet" ;;
clear) /bin/rm -f "$HOME/wallet" ;;
esac
"#,
            )
            .unwrap();
            std::fs::set_permissions(&helper, std::fs::Permissions::from_mode(0o700)).unwrap();
            let result=Command::new(std::env::current_exe().unwrap()).args(["--exact","credentials::tests::forget_serializes_with_earlier_store_and_stale_lookups_are_rejected"])
                .env_clear().env("HOME",root.path()).env("PATH",root.path()).env(MARKER,"1").output().unwrap();
            assert!(
                result.status.success(),
                "{} {}",
                String::from_utf8_lossy(&result.stdout),
                String::from_utf8_lossy(&result.stderr)
            );
            return;
        }
        let root = PathBuf::from(std::env::var_os("HOME").unwrap());
        let c = Credentials::new(root.join("preferences.json"));
        let store = c.clone();
        let writer = thread::spawn(move || {
            store.validated(
                "repo",
                "fixture",
                Retention::Keyring,
                0,
                &AtomicBool::new(false),
            )
        });
        let deadline = Instant::now() + Duration::from_secs(5);
        while !root.join("entered").exists() {
            assert!(Instant::now() < deadline);
            thread::sleep(Duration::from_millis(5));
        }
        let forget = c.clone();
        let remover = thread::spawn(move || forget.forget("repo", &AtomicBool::new(false)));
        while c.generation("repo") == 0 {
            assert!(Instant::now() < deadline);
            thread::sleep(Duration::from_millis(5));
        }
        std::fs::write(root.join("release"), "").unwrap();
        writer.join().unwrap().unwrap();
        remover.join().unwrap().unwrap();
        assert!(!c.remembered("repo"));
        assert!(!root.join("wallet").exists());
        std::fs::remove_file(root.join("entered")).unwrap();
        c.validated(
            "repo",
            "fixture",
            Retention::Keyring,
            0,
            &AtomicBool::new(false),
        )
        .unwrap();
        assert!(!root.join("entered").exists());
        assert!(
            c.finish_lookup(
                "repo",
                0,
                Ok(Zeroizing::new("old".into())),
                &AtomicBool::new(false)
            )
            .is_err()
        );
        c.allow_unlock("repo");
        let previous = c.generation("repo");
        c.validated(
            "repo",
            "new",
            Retention::Session,
            previous,
            &AtomicBool::new(false),
        )
        .unwrap();
        assert!(
            c.finish_lookup(
                "repo",
                previous,
                Err(anyhow::anyhow!("late failure")),
                &AtomicBool::new(false)
            )
            .is_err()
        );
        assert!(c.available("repo"));
    }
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
        c.validated(
            "repo-a",
            "new",
            Retention::Session,
            c.generation("repo-a"),
            &cancel,
        )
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
        c.validated(
            "repo",
            "secret",
            Retention::Session,
            c.generation("repo"),
            &cancel,
        )
        .unwrap();
        c.reject("repo");
        assert!(!c.available("repo"));
    }
}
