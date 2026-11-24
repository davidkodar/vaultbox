//! Encrypted, rclone-compatible credential storage. No secrets in metadata or argv.
use anyhow::{Context, Result, bail, ensure};
use base64::{Engine, engine::general_purpose::STANDARD};
use crypto_secretbox::{
    XSalsa20Poly1305,
    aead::{Aead, KeyInit},
};
use sha2::{Digest, Sha256};
use std::{
    fs,
    io::{Read, Write},
    os::{
        fd::{AsRawFd, FromRawFd},
        unix::fs::PermissionsExt,
    },
    path::{Path, PathBuf},
    process::Command,
    sync::{Mutex, OnceLock, atomic::AtomicBool},
};
use zeroize::Zeroizing;
const HEADER: &str = "RCLONE_ENCRYPT_V0:";
pub const WAITING: &str = "Waiting for cloud credential unlock";
#[derive(serde::Serialize, serde::Deserialize)]
struct Metadata {
    version: u32,
    salt: String,
    remember: bool,
    source: Option<PathBuf>,
    source_hash: Option<String>,
}
#[derive(Default)]
struct State {
    root: Option<PathBuf>,
    key: Option<Zeroizing<String>>,
    locked: bool,
}
static STATE: OnceLock<Mutex<State>> = OnceLock::new();
fn state() -> &'static Mutex<State> {
    STATE.get_or_init(Mutex::default)
}
pub fn configure(root: PathBuf) {
    state().lock().unwrap().root = Some(root);
}
fn root() -> Result<PathBuf> {
    state()
        .lock()
        .unwrap()
        .root
        .clone()
        .context("Cloud credential storage is not configured")
}
pub fn path() -> Option<PathBuf> {
    state()
        .lock()
        .unwrap()
        .root
        .as_ref()
        .map(|r| r.join("rclone.conf"))
}
pub fn enabled() -> bool {
    state()
        .lock()
        .unwrap()
        .root
        .as_ref()
        .is_some_and(|p| p.exists() || p.with_extension("enabled").exists())
}
pub fn unlocked() -> bool {
    state().lock().unwrap().key.is_some()
}
pub fn waiting() -> bool {
    enabled() && state().lock().unwrap().locked
}
pub fn lock() {
    let mut s = state().lock().unwrap();
    s.key = None;
    s.locked = true;
}
fn random<const N: usize>() -> Result<[u8; N]> {
    let mut bytes = [0; N];
    fs::File::open("/dev/urandom")?.read_exact(&mut bytes)?;
    Ok(bytes)
}
fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}
fn derive(password: &str, salt: &[u8]) -> Result<Zeroizing<String>> {
    // Argon2id v1.3: 64 MiB, three iterations, one lane. The derived ASCII key
    // feeds rclone's native format, never a user's low-entropy password directly.
    let params = argon2::Params::new(65536, 3, 1, Some(32))
        .map_err(|_| anyhow::anyhow!("Invalid KDF settings"))?;
    let kdf = argon2::Argon2::new(argon2::Algorithm::Argon2id, argon2::Version::V0x13, params);
    let mut key = Zeroizing::new([0u8; 32]);
    kdf.hash_password_into(password.as_bytes(), salt, &mut *key)
        .map_err(|_| anyhow::anyhow!("Cannot derive credential encryption key"))?;
    Ok(Zeroizing::new(hex(&*key)))
}
fn cipher(key: &str) -> XSalsa20Poly1305 {
    let material = Zeroizing::new(format!("[{key}][rclone-config]"));
    let hash = Zeroizing::new(<[u8; 32]>::from(Sha256::digest(material.as_bytes())));
    XSalsa20Poly1305::new((&*hash).into())
}
pub fn encrypt(text: &str, key: &str) -> Result<String> {
    let nonce = random::<24>()?;
    let sealed = cipher(key)
        .encrypt((&nonce).into(), text.as_bytes())
        .map_err(|_| anyhow::anyhow!("Cannot encrypt cloud credentials"))?;
    let mut bytes = nonce.to_vec();
    bytes.extend(sealed);
    Ok(format!(
        "# Encrypted rclone configuration File\n\n{HEADER}\n{}\n",
        STANDARD.encode(bytes)
    ))
}
pub fn encrypted(text: &str) -> bool {
    text.lines().any(|l| l.trim() == HEADER)
}
pub fn decrypt(text: &str, key: &str) -> Result<Zeroizing<String>> {
    let body = text
        .split_once(HEADER)
        .context("Not an encrypted credential file")?
        .1;
    let bytes = STANDARD
        .decode(body.split_whitespace().collect::<String>())
        .context("Invalid encrypted credential file")?;
    ensure!(bytes.len() >= 40, "Invalid encrypted credential file");
    let plain = Zeroizing::new(
        cipher(key)
            .decrypt(bytes[..24].into(), &bytes[24..])
            .map_err(|_| {
                anyhow::anyhow!("Incorrect unlock passphrase or damaged credential file")
            })?,
    );
    Ok(Zeroizing::new(
        std::str::from_utf8(&plain)
            .context("Invalid credential document")?
            .to_owned(),
    ))
}
fn metadata() -> Result<Metadata> {
    let root_meta = fs::symlink_metadata(root()?)?;
    use std::os::unix::fs::MetadataExt;
    ensure!(
        root_meta.is_dir()
            && root_meta.uid() == unsafe { libc::geteuid() }
            && root_meta.permissions().mode() & 0o077 == 0,
        "Credential directory must be private and owned by this user"
    );
    let meta: Metadata = serde_json::from_str(&fs::read_to_string(root()?.join("store.json"))?)?;
    ensure!(meta.version == 1, "Unsupported credential store version");
    Ok(meta)
}
fn keyring(verb: &str, key: Option<&str>, cancel: &AtomicBool) -> Result<Zeroizing<String>> {
    crate::credentials::cloud_keyring(verb, &root()?.to_string_lossy(), key, cancel)
}
pub fn key(cancel: &AtomicBool) -> Result<Zeroizing<String>> {
    {
        let s = state().lock().unwrap();
        if let Some(key) = &s.key {
            return Ok(Zeroizing::new(key.to_string()));
        }
        ensure!(!s.locked, "{WAITING}. Open Settings → Credentials.");
    }
    let result = (|| {
        ensure!(
            metadata()?.remember,
            "{WAITING}. Enter the recovery passphrase in Settings → Credentials."
        );
        let key = keyring("lookup", None, cancel)?;
        decrypt(&fs::read_to_string(path().unwrap())?, &key)?;
        Ok(key)
    })();
    match result {
        Ok(key) => {
            let mut s = state().lock().unwrap();
            ensure!(!s.locked, "{WAITING}");
            s.key = Some(Zeroizing::new(key.to_string()));
            Ok(key)
        }
        Err(_) => {
            lock();
            bail!(
                "{WAITING}. Unlock the desktop keyring or enter the recovery passphrase in Settings → Credentials."
            )
        }
    }
}
pub fn decode(text: Zeroizing<String>) -> Result<Zeroizing<String>> {
    if encrypted(&text) {
        decrypt(&text, &key(&AtomicBool::new(false))?)
    } else {
        Ok(text)
    }
}
pub fn encode(text: &str) -> Result<String> {
    encrypt(text, &key(&AtomicBool::new(false))?)
}
fn private_write(path: &Path, bytes: &[u8]) -> Result<()> {
    let mut f = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path)?;
    f.set_permissions(fs::Permissions::from_mode(0o600))?;
    f.write_all(bytes)?;
    f.sync_all()?;
    Ok(())
}
pub fn setup(
    password: &str,
    remember: bool,
    source: Option<&Path>,
    cancel: &AtomicBool,
) -> Result<()> {
    ensure!(
        password.chars().count() >= 16,
        "Use a recovery passphrase of at least 16 characters"
    );
    let root = root()?;
    let parent = root.parent().context("Missing credential directory")?;
    fs::create_dir_all(parent)?;
    use std::os::unix::fs::OpenOptionsExt;
    let admission = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW)
        .open(root.with_extension("lock"))?;
    ensure!(
        unsafe { libc::flock(admission.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } == 0,
        "Another process is setting up this credential store"
    );
    ensure!(
        !root.with_extension("enabled").exists(),
        "This credential store was previously enabled but its files are missing. Restore the credential folder; refusing fallback or replacement."
    );
    ensure!(
        !root.exists(),
        "A credential store already exists; unlock it instead"
    );
    let original = source
        .map(crate::rclone_document::read)
        .transpose()?
        .flatten();
    let text = original.as_deref().map(|s| s.as_str()).unwrap_or("");
    crate::rclone_document::Document::parse(text)?;
    let salt = random::<16>()?;
    let key = derive(password, &salt)?;
    let sealed = encrypt(text, &key)?;
    ensure!(
        decrypt(&sealed, &key)?.as_str() == text,
        "Credential verification failed"
    );
    let parent = root.parent().context("Missing credential directory")?;
    fs::create_dir_all(parent)?;
    let staged = tempfile::tempdir_in(parent)?;
    fs::set_permissions(staged.path(), fs::Permissions::from_mode(0o700))?;
    let meta = Metadata {
        version: 1,
        salt: STANDARD.encode(salt),
        remember,
        source: source.map(Path::to_owned),
        source_hash: original
            .as_ref()
            .map(|s| hex(&Sha256::digest(s.as_bytes()))),
    };
    private_write(&staged.path().join("rclone.conf"), sealed.as_bytes())?;
    private_write(
        &staged.path().join("store.json"),
        &serde_json::to_vec(&meta)?,
    )?;
    fs::File::open(staged.path())?.sync_all()?;
    if remember {
        keyring("store", Some(&key), cancel)?;
        ensure!(
            keyring("lookup", None, cancel)?.as_str() == key.as_str(),
            "Desktop keyring did not return the saved unlock key"
        );
    }
    ensure!(
        !cancel.load(std::sync::atomic::Ordering::Relaxed),
        "Credential setup cancelled"
    );
    ensure!(
        !root.exists(),
        "Credential store appeared during setup; retry"
    );
    fs::rename(staged.path(), &root)?;
    private_write(
        &root.with_extension("enabled"),
        b"vaultbox-encrypted-cloud-v1\n",
    )?;
    fs::File::open(parent)?.sync_all()?;
    let mut s = state().lock().unwrap();
    s.key = Some(key);
    s.locked = false;
    Ok(())
}
pub fn unlock(password: &str, remember: bool, cancel: &AtomicBool) -> Result<()> {
    let meta = metadata()?;
    let key = if password.is_empty() {
        keyring("lookup", None, cancel)?
    } else {
        derive(password, &STANDARD.decode(&meta.salt)?)?
    };
    decrypt(&fs::read_to_string(path().unwrap())?, &key)?;
    if remember {
        keyring("store", Some(&key), cancel)?;
    }
    // Persist only the preference, never the key. Session-only unlock does not erase an existing keyring entry.
    if remember && !meta.remember {
        let updated = Metadata {
            remember: true,
            ..meta
        };
        let mut f = tempfile::NamedTempFile::new_in(root()?)?;
        f.as_file()
            .set_permissions(fs::Permissions::from_mode(0o600))?;
        serde_json::to_writer(&mut f, &updated)?;
        f.as_file().sync_all()?;
        f.persist(root()?.join("store.json"))?;
    }
    let mut s = state().lock().unwrap();
    s.key = Some(key);
    s.locked = false;
    Ok(())
}
pub fn forget(cancel: &AtomicBool) -> Result<()> {
    lock();
    keyring("clear", None, cancel)?;
    Ok(())
}
pub fn original_path() -> Option<PathBuf> {
    metadata()
        .ok()
        .and_then(|m| m.source)
        .filter(|p| p.exists())
}
pub fn remove_original() -> Result<()> {
    let meta = metadata()?;
    let source = meta.source.context("No original configuration")?;
    let current = crate::rclone_document::read(&source)?
        .context("Original configuration is already absent")?;
    ensure!(
        Some(hex(&Sha256::digest(current.as_bytes()))) == meta.source_hash,
        "Original configuration changed; nothing was removed"
    );
    let stored = crate::rclone_document::read(&path().unwrap())?
        .context("Encrypted configuration is missing")?;
    let old = crate::rclone_document::Document::parse(&current)?;
    let new = crate::rclone_document::Document::parse(&stored)?;
    ensure!(
        old.sections
            .iter()
            .all(|(name, values)| new.sections.get(name) == Some(values)),
        "Encrypted copy has changed; review credentials manually before removing the original"
    );
    fs::remove_file(&source)?;
    fs::File::open(source.parent().unwrap())?.sync_all()?;
    Ok(())
}
/// Anonymous RAM-backed key channel. The argument contains only an FD path.
/// Other processes as the same user/root can still inspect an unlocked process.
pub struct KeyPipe(fs::File);
impl KeyPipe {
    pub fn new(key: &str) -> Result<Self> {
        let fd = unsafe {
            libc::memfd_create(
                c"vaultbox-unlock".as_ptr(),
                libc::MFD_CLOEXEC | libc::MFD_ALLOW_SEALING,
            )
        };
        ensure!(fd >= 0, "Cannot create private credential channel");
        let mut file = unsafe { fs::File::from_raw_fd(fd) };
        file.write_all(key.as_bytes())?;
        file.write_all(b"\n")?;
        ensure!(
            unsafe {
                libc::fcntl(
                    fd,
                    libc::F_ADD_SEALS,
                    libc::F_SEAL_SEAL
                        | libc::F_SEAL_SHRINK
                        | libc::F_SEAL_GROW
                        | libc::F_SEAL_WRITE,
                )
            } >= 0,
            "Cannot seal credential channel"
        );
        Ok(Self(file))
    }
    pub fn command(&self) -> String {
        format!(
            "/usr/bin/cat /proc/{}/fd/{}",
            std::process::id(),
            self.0.as_raw_fd()
        )
    }
    pub fn apply(&self, cmd: &mut Command) {
        cmd.env("RCLONE_DUMP", "")
            .env("RCLONE_LOG_FILE", "")
            .env("RCLONE_LOG_LEVEL", "NOTICE")
            .env_remove("RCLONE_CONFIG_PASS")
            .env_remove("_RCLONE_CONFIG_KEY_FILE")
            .env("RCLONE_PASSWORD_COMMAND", self.command())
            .env("RCLONE_ASK_PASSWORD", "false");
    }
}
pub fn prepare(cmd: &mut Command, cancel: &AtomicBool) -> Result<Option<KeyPipe>> {
    let program = Path::new(cmd.get_program()).file_name().unwrap_or_default();
    let args: Vec<_> = cmd
        .get_args()
        .map(|a| a.to_string_lossy().into_owned())
        .collect();
    let rclone = program == "rclone";
    let restic = program == "restic" && args.iter().any(|a| a.starts_with("rclone:"));
    if (!rclone && !restic) || !enabled() {
        return Ok(None);
    }
    if rclone && args.first().is_some_and(|s| s == "rc" || s == "version") {
        return Ok(None);
    }
    let explicit = args
        .windows(2)
        .find(|w| w[0] == "--config")
        .map(|w| PathBuf::from(&w[1]))
        .or_else(|| {
            cmd.get_envs()
                .find(|(k, _)| *k == "RCLONE_CONFIG")
                .and_then(|(_, v)| v.map(PathBuf::from))
        });
    let config = if let Some(path) = explicit {
        path
    } else if enabled() {
        let path = path().unwrap();
        cmd.env("RCLONE_CONFIG", &path);
        path
    } else {
        return Ok(None);
    };
    if args.starts_with(&["config".into(), "file".into()]) {
        return Ok(None);
    }
    let contents = crate::rclone_document::read_raw(&config)?;
    if path().as_deref() == Some(config.as_path()) {
        ensure!(
            contents.as_ref().is_some_and(|s| encrypted(s)),
            "Encrypted cloud configuration is missing or invalid; refusing unencrypted fallback"
        );
    }
    if contents.as_ref().is_none_or(|s| !encrypted(s)) {
        return Ok(None);
    }
    let pipe = KeyPipe::new(&key(cancel)?)?;
    pipe.apply(cmd);
    Ok(Some(pipe))
}

pub fn service_password_command(config: &Path) -> Result<Option<String>> {
    if path().as_deref() != Some(config) {
        return Ok(None);
    }
    ensure!(
        metadata()?.remember,
        "Independent mounts need a saved desktop-keyring unlock key. Enable it in Settings → Credentials before creating this mount."
    );
    let exe = std::env::current_exe()?;
    let quoted = serde_json::to_string(&exe.to_string_lossy())?;
    let store = serde_json::to_string(&root()?.to_string_lossy())?;
    Ok(Some(format!("{quoted} cloud-key {store}")))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn authenticated_encryption_rejects_wrong_keys_tampering_and_truncation() {
        let key = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
        let plain = "[cloud]\ntype = drive\ntoken = PRIVATE-TOKEN\n";
        let sealed = encrypt(plain, key).unwrap();
        assert!(!sealed.contains("PRIVATE-TOKEN"));
        assert_eq!(decrypt(&sealed, key).unwrap().as_str(), plain);
        assert_ne!(sealed, encrypt(plain, key).unwrap());
        assert!(decrypt(&sealed, "wrong").is_err());
        let body = sealed.split_once(HEADER).unwrap().1;
        let mut bytes = STANDARD.decode(body.trim()).unwrap();
        bytes[30] ^= 1;
        assert!(decrypt(&format!("{HEADER}\n{}", STANDARD.encode(bytes)), key).is_err());
        assert!(decrypt(&format!("{HEADER}\nAA=="), key).is_err());
    }
    #[test]
    fn password_channel_contains_no_secret_in_argv_or_environment() {
        let secret = "fixture-unlock-key";
        let pipe = KeyPipe::new(secret).unwrap();
        let mut cmd = Command::new("rclone");
        pipe.apply(&mut cmd);
        assert!(!format!("{cmd:?}").contains(secret));
        assert_eq!(
            fs::read_to_string(format!(
                "/proc/{}/fd/{}",
                std::process::id(),
                pipe.0.as_raw_fd()
            ))
            .unwrap(),
            format!("{secret}\n")
        );
        assert!(pipe.0.try_clone().unwrap().write_all(b"tamper").is_err());
    }
    #[test]
    #[ignore = "Uses real rclone and local sockets in an isolated child process"]
    fn managed_store_lifecycle() {
        const CHILD: &str = "VAULTBOX_CLOUD_STORE_TEST_CHILD";
        if std::env::var_os(CHILD).is_none() {
            let output = Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    "cloud_store::tests::managed_store_lifecycle",
                    "--ignored",
                    "--nocapture",
                ])
                .env(CHILD, "1")
                .output()
                .unwrap();
            assert!(
                output.status.success(),
                "{}",
                String::from_utf8_lossy(&output.stderr)
            );
            return;
        }
        let d = tempfile::tempdir().unwrap();
        configure(d.path().join("cloud"));
        let source = d.path().join("legacy.conf");
        let original =
            "[fixture]\ntype = local\n\n[oauth]\ntype = drive\ntoken = secret-fixture-token\n";
        fs::write(&source, original).unwrap();
        let cancel = AtomicBool::new(false);
        let password = "a separate recovery passphrase for tests";
        let fake_bin = d.path().join("bin");
        fs::create_dir(&fake_bin).unwrap();
        let helper = fake_bin.join("secret-tool");
        fs::write(&helper, "#!/bin/sh\nexit 1\n").unwrap();
        fs::set_permissions(&helper, fs::Permissions::from_mode(0o700)).unwrap();
        let saved_path = std::env::var_os("PATH").unwrap_or_default();
        // This test runs alone in a child process; never alter the parent's environment.
        unsafe {
            std::env::set_var("PATH", &fake_bin);
        }
        assert!(setup(password, true, Some(&source), &cancel).is_err());
        assert!(
            !root().unwrap().exists(),
            "Failed wallet access must not commit a weaker store"
        );
        unsafe {
            std::env::set_var("PATH", &saved_path);
        }
        setup(password, false, Some(&source), &cancel).unwrap();
        let config = path().unwrap();
        assert!(encrypted(&fs::read_to_string(&config).unwrap()));
        assert_eq!(
            fs::metadata(&config).unwrap().permissions().mode() & 0o777,
            0o600
        );
        assert_eq!(
            fs::metadata(root().unwrap()).unwrap().permissions().mode() & 0o777,
            0o700
        );
        assert!(
            !fs::read_to_string(root().unwrap().join("store.json"))
                .unwrap()
                .contains(password)
        );
        assert_eq!(fs::read_to_string(&source).unwrap(), original);
        let names = crate::process::capture(
            Command::new("rclone").arg("listremotes"),
            std::time::Duration::from_secs(10),
            &cancel,
        )
        .unwrap();
        assert!(names.contains("fixture:"));
        assert!(names.contains("oauth:"));
        // Restic's rclone subprocess must inherit the private key channel too.
        let repo = format!(
            "rclone:fixture:{}",
            d.path().join("restic-repository").display()
        );
        crate::process::capture(
            Command::new("restic")
                .args(["-r", &repo, "init"])
                .env("RESTIC_PASSWORD", "local-fixture-backup-password"),
            std::time::Duration::from_secs(30),
            &cancel,
        )
        .unwrap();
        remove_original().unwrap();
        assert!(!source.exists());
        fs::write(&source, original).unwrap();
        crate::onboarding::create_crypt(
            "secure",
            "fixture:",
            "fixture strong encryption password",
            "fixture salt",
            &config,
            std::sync::Arc::new(AtomicBool::new(false)),
        )
        .unwrap();
        assert!(encrypted(&fs::read_to_string(&config).unwrap()));
        let (baseline, section) = crate::account::stage(&config, "oauth").unwrap();
        let renewal = d.path().join("renewal.conf");
        fs::write(
            &renewal,
            encrypt(
                &section.replace("secret-fixture-token", "renewed-fixture-token"),
                &key(&cancel).unwrap(),
            )
            .unwrap(),
        )
        .unwrap();
        crate::account::save(&renewal, &config, "oauth", &baseline).unwrap();
        assert!(encrypted(&fs::read_to_string(&config).unwrap()));
        // Rclone writes refreshed configuration back in its native encrypted format.
        crate::process::capture(
            Command::new("rclone").args([
                "config",
                "update",
                "fixture",
                "nounc",
                "true",
                "--non-interactive",
            ]),
            std::time::Duration::from_secs(10),
            &cancel,
        )
        .unwrap();
        assert!(encrypted(&fs::read_to_string(&config).unwrap()));
        assert!(
            crate::rclone_document::read(&config)
                .unwrap()
                .unwrap()
                .contains("nounc = true")
        );
        let before = crate::rclone_document::read(&config).unwrap().unwrap();
        let stage = d.path().join("stage.conf");
        fs::write(
            &stage,
            encrypt("[second]\ntype = local\n", &key(&cancel).unwrap()).unwrap(),
        )
        .unwrap();
        crate::onboarding::merge_config(&stage, &config, "second").unwrap();
        assert!(crate::rclone_document::replace(&config, Some(&before), original).is_err());
        lock();
        assert!(waiting());
        assert!(
            crate::process::capture(
                Command::new("rclone").arg("listremotes"),
                std::time::Duration::from_secs(10),
                &cancel
            )
            .unwrap_err()
            .to_string()
            .contains(WAITING)
        );
        assert!(unlock("incorrect passphrase", false, &cancel).is_err());
        assert!(!unlocked());
        unlock(password, false, &cancel).unwrap();
        assert!(unlocked());
        fs::write(&helper,format!("#!/bin/sh\ncase \"$1\" in\nstore) /usr/bin/cat > '{}' ;;\nlookup) /usr/bin/cat '{}' ;;\nclear) /usr/bin/rm -f '{}' ;;\nesac\n",d.path().join("wallet").display(),d.path().join("wallet").display(),d.path().join("wallet").display())).unwrap();
        unsafe {
            std::env::set_var("PATH", &fake_bin);
        }
        unlock(password, true, &cancel).unwrap();
        let helper_command = service_password_command(&config).unwrap().unwrap();
        assert!(helper_command.contains("cloud-key"));
        assert!(!helper_command.contains(key(&cancel).unwrap().as_str()));
        lock();
        // Simulate a fresh process without an explicit session Lock.
        state().lock().unwrap().locked = false;
        assert!(
            key(&cancel).is_ok(),
            "Remembered key should unlock the same encrypted data"
        );
        forget(&cancel).unwrap();
        assert!(waiting());
        assert!(!d.path().join("wallet").exists());
        unsafe {
            std::env::set_var("PATH", &saved_path);
        }
        unlock(password, false, &cancel).unwrap();
        assert!(
            remove_original().is_err(),
            "Changed configurations need manual review"
        );
        // Do not fall back to a legacy plaintext configuration after corruption.
        fs::write(&config, original).unwrap();
        assert!(
            crate::process::capture(
                Command::new("rclone").arg("listremotes"),
                std::time::Duration::from_secs(10),
                &cancel
            )
            .unwrap_err()
            .to_string()
            .contains("fallback")
        );
        assert_eq!(fs::read_to_string(&source).unwrap(), original);
        fs::remove_dir_all(root().unwrap()).unwrap();
        assert!(
            enabled(),
            "Missing store must not reactivate legacy credentials"
        );
        assert!(
            crate::process::capture(
                Command::new("rclone").arg("listremotes"),
                std::time::Duration::from_secs(10),
                &cancel
            )
            .is_err()
        );
        assert!(setup(password, false, Some(&source), &cancel).is_err());
    }
}
