//! Provision fresh encrypted workflows; existing remote directories are never reused.
use anyhow::{Context, Result, ensure};
use std::{
    fs,
    io::{Read, Write},
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    process::Command,
    sync::{Arc, atomic::AtomicBool},
    time::Duration,
};
use vaultbox::catalog::Profile;
use zeroize::{Zeroize, Zeroizing};
#[derive(Clone, Copy, PartialEq)]
pub enum Kind {
    Live,
    Backups,
}
#[derive(Clone)]
pub struct Spec {
    pub kind: Kind,
    pub source: Profile,
    pub id: String,
    pub name: String,
    pub folder: String,
    pub salt: Zeroizing<String>,
    pub remember: bool,
    pub recovery_confirmed: bool,
}
pub struct Wizard {
    pub kind: Kind,
    pub source: Profile,
    pub id: String,
    pub name: String,
    pub folder: String,
    pub password: String,
    pub confirm: String,
    pub salt: String,
    pub recovery: bool,
    pub remember: bool,
    pub step: usize,
    pub created: Option<Profile>,
}
impl Wizard {
    pub fn new(source: Profile) -> Result<Self> {
        ensure!(
            source.config.destination_drive.is_none(),
            "This drive already holds encrypted backups. Use Local or USB drive to add another local repository"
        );
        let id = format!("vaultbox-{}", crate::jobs::id());
        let mut bytes = [0u8; 32];
        fs::File::open("/dev/urandom")?.read_exact(&mut bytes)?;
        let salt = bytes.iter().map(|v| format!("{v:02x}")).collect();
        bytes.zeroize();
        Ok(Self {
            kind: Kind::Live,
            name: format!("{} secure storage", source.config.name),
            folder: format!("vaultbox/{id}"),
            source,
            id,
            password: String::new(),
            confirm: String::new(),
            salt,
            recovery: false,
            remember: false,
            step: 0,
            created: None,
        })
    }
    pub fn spec(&self) -> Result<Spec> {
        ensure!(self.password == self.confirm, "Passwords do not match");
        validate_password(&self.password)?;
        ensure!(
            self.recovery,
            "Confirm that your recovery secrets are saved separately"
        );
        Ok(Spec {
            kind: self.kind,
            source: self.source.clone(),
            id: self.id.clone(),
            name: self.name.clone(),
            folder: self.folder.clone(),
            salt: Zeroizing::new(self.salt.clone()),
            remember: self.remember,
            recovery_confirmed: self.recovery,
        })
    }
}
impl Drop for Wizard {
    fn drop(&mut self) {
        self.password.zeroize();
        self.confirm.zeroize();
        self.salt.zeroize();
    }
}
pub fn validate_password(password: &str) -> Result<()> {
    ensure!(
        password.chars().count() >= 16,
        "Use a password or passphrase of at least 16 characters"
    );
    ensure!(
        !password.chars().any(char::is_control),
        "Passwords cannot contain line breaks or control characters"
    );
    ensure!(
        password.trim() == password,
        "Remove leading and trailing whitespace from the password"
    );
    Ok(())
}
fn save_password(path: &Path, password: &str) -> Result<()> {
    validate_password(password)?;
    let parent = path
        .parent()
        .context("Password file has no parent folder")?;
    fs::create_dir_all(parent)?;
    let mut temporary = tempfile::NamedTempFile::new_in(parent)?;
    temporary
        .as_file()
        .set_permissions(fs::Permissions::from_mode(0o600))?;
    temporary.write_all(password.as_bytes())?;
    temporary.write_all(b"\n")?;
    temporary.as_file().sync_all()?;
    temporary
        .persist_noclobber(path)
        .context("Password file already exists or could not be saved")?;
    fs::File::open(parent)?.sync_all()?;
    Ok(())
}
const DEFAULT_EXCLUDES: &str =
    "node_modules\ntarget\nbuild\ndist\n.cache\n.venv\nvenv\n__pycache__\n.claude\n.codex\nTrash\n";
pub(crate) fn prepare_excludes(path: &Path) -> Result<()> {
    match fs::symlink_metadata(path) {
        Ok(metadata) => {
            ensure!(
                metadata.is_file(),
                "Generated exclusions path is not a regular file; it was preserved"
            );
            ensure!(
                fs::read(path)? == DEFAULT_EXCLUDES.as_bytes(),
                "Generated exclusions file already exists with different contents; it was preserved"
            );
            return Ok(());
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => return Err(error.into()),
    }
    let parent = path
        .parent()
        .context("Exclusions file has no parent folder")?;
    fs::create_dir_all(parent)?;
    let mut temporary = tempfile::NamedTempFile::new_in(parent)?;
    temporary
        .as_file()
        .set_permissions(fs::Permissions::from_mode(0o600))?;
    temporary.write_all(DEFAULT_EXCLUDES.as_bytes())?;
    temporary.as_file().sync_all()?;
    temporary
        .persist_noclobber(path)
        .context("Exclusions path appeared during setup; it was preserved")?;
    fs::File::open(parent)?.sync_all()?;
    Ok(())
}
fn remote(spec: &Spec) -> Result<String> {
    crate::operations::validate_path(&spec.folder)?;
    ensure!(
        !spec.folder.chars().any(char::is_control),
        "New storage folder cannot contain control characters"
    );
    ensure!(
        !spec.folder.is_empty(),
        "Choose a new subfolder, not the provider root"
    );
    let root = &spec.source.config.quota_remote;
    ensure!(
        root.contains(':') && !root.starts_with('-') && !root.contains('\n'),
        "Invalid provider remote"
    );
    Ok(format!(
        "{}{}{}",
        root,
        if root.ends_with(':') || root.ends_with('/') {
            ""
        } else {
            "/"
        },
        spec.folder
    ))
}
fn rclone(config: &Path, verb: &str) -> Command {
    let mut c = Command::new("rclone");
    c.arg("--config")
        .arg(config)
        .args(["--contimeout", "15s", "--timeout", "2m", verb]);
    c
}
pub fn config_path(cancel: &AtomicBool) -> Result<PathBuf> {
    let text = crate::process::capture(
        Command::new("rclone").args(["config", "file"]),
        Duration::from_secs(10),
        cancel,
    )?;
    let path = PathBuf::from(
        text.lines()
            .last()
            .context("Rclone did not report its config path")?,
    );
    ensure!(path.is_absolute(), "Rclone config path is not absolute");
    Ok(path)
}
pub fn create(
    spec: &Spec,
    password: &str,
    home: &Path,
    config: &Path,
    cancel: Arc<AtomicBool>,
) -> Result<Profile> {
    ensure!(spec.recovery_confirmed, "Recovery confirmation is required");
    validate_password(password)?;
    ensure!(
        crate::onboarding::valid_name(&spec.id),
        "Invalid generated workflow ID"
    );
    ensure!(!spec.name.trim().is_empty(), "Give the workflow a name");
    let destination = remote(spec)?;
    let result = crate::process::capture(
        rclone(config, "lsjson").args(["--stat", "--", &destination]),
        Duration::from_secs(90),
        &cancel,
    );
    match result {
        Ok(text) => ensure!(
            serde_json::from_str::<serde_json::Value>(&text)?.is_null(),
            "Destination already exists. Choose a new folder; existing storage was not changed"
        ),
        Err(e)
            if e.downcast_ref::<crate::process::Failure>()
                .is_some_and(|e| matches!(e.code, Some(3 | 4))) => {}
        Err(e) => return Err(e.context("Cannot prove the destination is unused")),
    }
    let mut profile = spec.source.clone();
    profile.id = spec.id.clone();
    profile.config.name = spec.name.clone();
    profile.config.vault_enabled = spec.kind == Kind::Live;
    profile.config.backup_enabled = spec.kind == Kind::Backups;
    profile.config.vault_mount = home.join("mnt").join(&spec.id).join("files");
    profile.config.backup_mount = home.join("mnt").join(&spec.id).join("snapshots");
    profile.config.vault_service = format!("{}.service", spec.id);
    profile.config.password_file = None;
    if spec.kind == Kind::Live {
        ensure!(spec.salt.len() >= 32, "A recovery salt is required");
        profile.config.vault_remote = format!("{}:", spec.id);
        profile.config.validate()?;
        crate::onboarding::create_crypt(
            &spec.id,
            &destination,
            password,
            &spec.salt,
            config,
            cancel.clone(),
        )?;
        profile.config.vault_remote = format!("{}:", spec.id);
        crate::process::run(rclone(config,"mkdir").arg("--").arg(&profile.config.vault_remote),Duration::from_secs(90),&cancel,|_|{})
            .with_context(||format!("Encrypted remote {} was configured, but its folder could not be created. Preserve your recovery secrets; retry access or import that existing remote",profile.config.vault_remote))?;
    } else {
        profile.config.repository = format!("rclone:{destination}");
        if !profile.config.excludes.is_file() {
            profile.config.excludes = home
                .join(".config/vaultbox/excludes")
                .join(format!("{}.txt", spec.id));
            prepare_excludes(&profile.config.excludes)?;
        }
        profile.config.validate()?;
        let mut cmd = profile.config.restic();
        cmd.env("RESTIC_PASSWORD", password)
            .env("RCLONE_CONFIG", config)
            .args(["--no-cache", "init"]);
        crate::process::run(&mut cmd, Duration::from_secs(300), &cancel, |_| {})
            .with_context(|| format!("Repository initialization did not complete successfully at {}. It may contain partially created data or a completed repository whose final response was lost. Keep your recovery password and inspect this location before retrying. If it is a valid repository, import it instead of initializing again", profile.config.repository))?;
        if spec.remember {
            let path = home
                .join(".config/vaultbox/secrets")
                .join(format!("{}.password", spec.id));
            let save = save_password(&path, password);
            save.with_context(||format!("Repository {} was created, but the password file could not be saved. Preserve your recovery password and import this existing repository",profile.config.repository))?;
            profile.config.password_file = Some(path);
        }
    }
    profile.config.validate()?;
    Ok(profile)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn generated_exclusions_support_retry_without_overwriting_edits() {
        let d = tempfile::tempdir().unwrap();
        let path = d.path().join("excludes/fixture.txt");
        prepare_excludes(&path).unwrap();
        assert_eq!(fs::read_to_string(&path).unwrap(), DEFAULT_EXCLUDES);
        assert_eq!(
            fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            0o600
        );
        prepare_excludes(&path).unwrap();
        fs::write(&path, "custom-pattern\n").unwrap();
        assert!(
            prepare_excludes(&path)
                .unwrap_err()
                .to_string()
                .contains("preserved")
        );
        assert_eq!(fs::read_to_string(&path).unwrap(), "custom-pattern\n");
        let link = d.path().join("link.txt");
        std::os::unix::fs::symlink(&path, &link).unwrap();
        assert!(prepare_excludes(&link).is_err());
        assert_eq!(fs::read_to_string(&path).unwrap(), "custom-pattern\n");
        let directory = d.path().join("directory");
        fs::create_dir(&directory).unwrap();
        assert!(prepare_excludes(&directory).is_err());
    }
    #[test]
    fn recovery_password_validation_and_atomic_file_preserve_secrets() {
        assert!(validate_password(&"é".repeat(8)).is_err());
        assert!(validate_password(&"é".repeat(16)).is_ok());
        for password in [
            "long enough password\nsecond line",
            "long enough password\0",
            " long enough password",
            "long enough password ",
        ] {
            let error = validate_password(password).unwrap_err().to_string();
            assert!(
                !error.contains(password),
                "Errors must not include the password"
            );
        }
        let d = tempfile::tempdir().unwrap();
        let path = d.path().join("secret.password");
        let password = "a unique passphrase with é";
        save_password(&path, password).unwrap();
        assert_eq!(fs::read_to_string(&path).unwrap(), format!("{password}\n"));
        assert_eq!(
            fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            0o600
        );
        assert!(save_password(&path, "another valid passphrase").is_err());
        assert_eq!(fs::read_to_string(&path).unwrap(), format!("{password}\n"));
        assert_eq!(
            fs::read_dir(d.path()).unwrap().count(),
            1,
            "Temporary secret file must be removed after failure"
        );
        let link = d.path().join("linked.password");
        std::os::unix::fs::symlink(&path, &link).unwrap();
        assert!(save_password(&link, "another valid passphrase").is_err());
        assert_eq!(fs::read_to_string(&path).unwrap(), format!("{password}\n"));
        let invalid = d.path().join("invalid.password");
        assert!(save_password(&invalid, "password with a\nnewline").is_err());
        assert!(!invalid.exists());
    }
    #[test]
    #[ignore = "Requires rclone private Unix socket access outside restricted sandbox"]
    fn provision_roundtrip_and_existing_destination_guard() {
        let d = tempfile::tempdir().unwrap();
        let remote = d.path().join("remote");
        fs::create_dir(&remote).unwrap();
        let config = d.path().join("rclone.conf");
        fs::write(&config, "[fixture]\ntype = local\n").unwrap();
        let mut c = vaultbox::Config::defaults(d.path());
        c.quota_remote = format!("fixture:{}", remote.display());
        let source = Profile {
            id: "fixture".into(),
            config: c,
        };
        let cancel = Arc::new(AtomicBool::new(false));
        let password = "a long test recovery password åäö";
        let spec = Spec {
            kind: Kind::Live,
            source: source.clone(),
            id: "fixture-encrypted".into(),
            name: "Encrypted fixture".into(),
            folder: "vault".into(),
            salt: Zeroizing::new("a separate sufficiently long recovery salt".into()),
            remember: false,
            recovery_confirmed: true,
        };
        let p = create(&spec, password, d.path(), &config, cancel.clone()).unwrap();
        assert!(remote.join("vault").is_dir());
        let local = d.path().join("hello.txt");
        fs::write(&local, "private contents").unwrap();
        crate::process::run(
            rclone(&config, "copyto")
                .arg(&local)
                .arg(format!("{}hello.txt", p.config.vault_remote)),
            Duration::from_secs(30),
            &cancel,
            |_| {},
        )
        .unwrap();
        let encrypted = fs::read_dir(remote.join("vault"))
            .unwrap()
            .next()
            .unwrap()
            .unwrap();
        assert_ne!(encrypted.file_name(), "hello.txt");
        assert_ne!(fs::read(encrypted.path()).unwrap(), b"private contents");
        let result = crate::process::capture(
            rclone(&config, "cat").arg(format!("{}hello.txt", p.config.vault_remote)),
            Duration::from_secs(30),
            &cancel,
        )
        .unwrap();
        assert_eq!(result, "private contents");
        assert!(
            create(&spec, password, d.path(), &config, cancel.clone())
                .unwrap_err()
                .to_string()
                .contains("already exists")
        );
        let text = fs::read_to_string(&config).unwrap();
        assert!(text.contains("[fixture]"));
        assert!(!text.contains(password));
        assert!(!text.contains(spec.salt.as_str()));
        let spec = Spec {
            kind: Kind::Backups,
            source,
            id: "fixture-backups".into(),
            name: "Backup fixture".into(),
            folder: "backups".into(),
            salt: Zeroizing::new(String::new()),
            remember: true,
            recovery_confirmed: true,
        };
        let p = create(&spec, password, d.path(), &config, cancel.clone()).unwrap();
        assert!(remote.join("backups/config").is_file());
        let password_file = p.config.password_file.as_ref().unwrap();
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(
            fs::metadata(password_file).unwrap().permissions().mode() & 0o777,
            0o600
        );
        let mut cmd = p.config.restic();
        cmd.env("RCLONE_CONFIG", &config)
            .args(["--no-cache", "snapshots", "--json"]);
        let output = crate::process::capture(&mut cmd, Duration::from_secs(30), &cancel).unwrap();
        assert_eq!(
            serde_json::from_str::<Vec<serde_json::Value>>(&output)
                .unwrap()
                .len(),
            0
        );
        assert!(create(&spec, password, d.path(), &config, cancel.clone()).is_err());
        // A local save failure after successful init must preserve the repository,
        // the occupied password file, and enough location detail for recovery.
        let mut collision = spec.clone();
        collision.id = "fixture-password-collision".into();
        collision.folder = "backup-password-collision".into();
        let occupied = d
            .path()
            .join(".config/vaultbox/secrets/fixture-password-collision.password");
        fs::write(&occupied, "existing private material\n").unwrap();
        let error = create(&collision, password, d.path(), &config, cancel.clone()).unwrap_err();
        let message = format!("{error:#}");
        assert!(message.contains("was created, but the password file could not be saved"));
        assert!(message.contains("backup-password-collision"));
        assert!(!message.contains(password));
        assert!(remote.join("backup-password-collision/config").is_file());
        assert_eq!(
            fs::read_to_string(occupied).unwrap(),
            "existing private material\n"
        );
    }
}
