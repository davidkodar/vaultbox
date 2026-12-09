pub mod backup_sources;
pub mod capacity;
pub mod catalog;
pub mod file_manager;
pub mod password_file;
pub mod repository_location;
pub mod sandbox;
use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Serialize};
use std::{
    fs,
    io::Write,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    process::Command,
};

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq, PartialOrd, Ord)]
pub struct DriveIdentity {
    pub folder: PathBuf,
    pub target: PathBuf,
    #[serde(default)]
    pub uuid: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub network_source: Option<String>,
    pub fstype: String,
    pub fsroot: String,
}

impl DriveIdentity {
    pub fn network_filesystem(kind: &str) -> bool {
        matches!(kind, "nfs" | "nfs4" | "cifs" | "smb3")
    }
    pub fn is_network(&self) -> bool {
        self.network_source.is_some()
    }
    pub fn label(&self) -> &str {
        self.network_source.as_deref().unwrap_or(&self.uuid)
    }
    pub fn valid(&self) -> bool {
        let identity = match &self.network_source {
            Some(source) => {
                let address = if matches!(self.fstype.as_str(), "cifs" | "smb3") {
                    source.strip_prefix("//").and_then(|s| s.split_once('/'))
                } else if matches!(self.fstype.as_str(), "nfs" | "nfs4") {
                    source.split_once(":/")
                } else {
                    None
                };
                self.uuid.is_empty()
                    && !source.chars().any(char::is_control)
                    && !source.contains(['@', '?', '#'])
                    && address.is_some_and(|(host, share)| {
                        !host.is_empty()
                            && (!share.is_empty() || matches!(self.fstype.as_str(), "nfs" | "nfs4"))
                    })
            }
            None => !self.uuid.is_empty() && !Self::network_filesystem(&self.fstype),
        };
        identity
            && self.folder.is_absolute()
            && self.target.is_absolute()
            && self.folder.starts_with(&self.target)
            && !self.fstype.is_empty()
            && self.fsroot.starts_with('/')
            && [&self.folder, &self.target, Path::new(&self.fsroot)]
                .iter()
                .all(|p| !p.components().any(|c| c == std::path::Component::ParentDir))
    }
}

/// Restic documents this compatibility setting for Linux CIFS mounts. Apply
/// only to the child command, preserving unrelated Go runtime settings.
pub fn smb_compatibility(cmd: &mut Command) {
    let current = match cmd.get_envs().find(|(key, _)| *key == "GODEBUG") {
        Some((_, value)) => value
            .map(|v| v.to_string_lossy().into_owned())
            .unwrap_or_default(),
        None => std::env::var("GODEBUG").unwrap_or_default(),
    };
    let mut values: Vec<_> = current
        .split(',')
        .filter(|s| !s.is_empty() && !s.starts_with("asyncpreemptoff="))
        .collect();
    values.push("asyncpreemptoff=1");
    cmd.env("GODEBUG", values.join(","));
}

#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    pub name: String,
    #[serde(default = "enabled")]
    pub vault_enabled: bool,
    #[serde(default = "enabled")]
    pub backup_enabled: bool,
    #[serde(default)]
    pub capacity_source: CapacitySource,
    #[serde(default = "default_vault_remote")]
    pub vault_remote: String,
    #[serde(default = "default_quota_remote")]
    pub quota_remote: String,
    pub ssh_alias: String,
    pub repository: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub destination_drive: Option<DriveIdentity>,
    pub vault_mount: PathBuf,
    pub backup_mount: PathBuf,
    pub vault_service: String,
    pub excludes: PathBuf,
    pub password_file: Option<PathBuf>,
    pub folders: Vec<PathBuf>,
    pub file_manager: String,
}
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum CapacitySource {
    #[default]
    Ssh,
    Rclone,
    Local,
}
fn enabled() -> bool {
    true
}
fn default_vault_remote() -> String {
    "hetzner-vault:".into()
}
fn default_quota_remote() -> String {
    "hetzner-sftp:".into()
}
impl Config {
    pub fn defaults(home: &Path) -> Self {
        Self {
            name: "Hetzner Storage Box".into(),
            vault_enabled: true,
            backup_enabled: true,
            capacity_source: CapacitySource::Ssh,
            vault_remote: default_vault_remote(),
            quota_remote: default_quota_remote(),
            ssh_alias: "hetzner-box".into(),
            repository: "sftp:hetzner-box:backups/restic-repo".into(),
            destination_drive: None,
            vault_mount: home.join("mnt/hetzner-vault"),
            backup_mount: home.join("mnt/hetzner-backup"),
            vault_service: "hetzner-vault.service".into(),
            excludes: home.join(".config/restic/excludes.txt"),
            password_file: Some(home.join(".config/restic/password")),
            folders: ["Documents", "Pictures", "Music"]
                .iter()
                .map(|p| home.join(p))
                .collect(),
            file_manager: "yazi".into(),
        }
    }
    pub fn load(path: &Path, home: &Path) -> Result<Self> {
        let config = match fs::read_to_string(path) {
            Ok(s) => toml::from_str(&s).context("Invalid Vaultbox config")?,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Self::defaults(home),
            Err(e) => return Err(e.into()),
        };
        config.validate()?;
        Ok(config)
    }
    pub fn validate(&self) -> Result<()> {
        repository_location::validate(&self.repository)?;
        ensure!(!self.name.trim().is_empty(), "Provider name is required");
        let valid_remote = |remote: &str| {
            remote.contains(':')
                && !remote.starts_with('-')
                && !remote.chars().any(char::is_whitespace)
        };
        if self.capacity_source == CapacitySource::Rclone {
            ensure!(
                valid_remote(&self.quota_remote),
                "Use a quota remote such as my-drive:"
            );
        }
        if self.capacity_source == CapacitySource::Ssh {
            ensure!(
                !self.ssh_alias.is_empty()
                    && !self.ssh_alias.starts_with('-')
                    && !self.ssh_alias.chars().any(char::is_whitespace),
                "Invalid SSH alias"
            );
        }
        if let Some(drive) = &self.destination_drive {
            ensure!(
                self.capacity_source == CapacitySource::Local
                    && !self.vault_enabled
                    && self.backup_enabled,
                "Protected mounted storage supports the backup workflow only"
            );
            ensure!(
                drive.valid() && drive.folder == Path::new(&self.repository),
                "Destination identity does not match the repository; reconnect it through Local or USB drive or NAS setup"
            );
        }
        if self.capacity_source == CapacitySource::Local {
            ensure!(
                self.destination_drive.is_some(),
                "Local capacity requires a protected destination"
            );
        }
        if self.vault_enabled {
            ensure!(
                valid_remote(&self.vault_remote),
                "Use an existing encrypted rclone remote such as my-vault:"
            );
            ensure!(
                self.vault_mount.is_absolute(),
                "Vault mount path must be absolute"
            );
            ensure!(
                !self.vault_service.starts_with('-') && self.vault_service.ends_with(".service"),
                "An existing user mount service is required"
            );
        }
        if self.backup_enabled {
            ensure!(
                !self.repository.is_empty(),
                "Repository is required when backups are enabled"
            );
            ensure!(
                self.backup_mount.is_absolute() && self.excludes.is_absolute(),
                "Backup mount and exclusion paths must be absolute"
            );
            ensure!(
                self.folders.iter().all(|p| p.is_absolute()),
                "Backup folders must be absolute"
            );
            ensure!(
                self.password_file.as_ref().is_none_or(|p| p.is_absolute()),
                "Password-file path must be absolute"
            );
        }
        if self.vault_enabled && self.backup_enabled {
            ensure!(
                !self.vault_mount.starts_with(&self.backup_mount)
                    && !self.backup_mount.starts_with(&self.vault_mount),
                "Mount paths must not overlap"
            );
        }
        ensure!(
            crate::file_manager::valid_choice(&self.file_manager),
            "Unsupported file manager"
        );
        Ok(())
    }
    pub fn restic(&self) -> Command {
        let mut cmd = Command::new("restic");
        if let Some(drive) = &self.destination_drive {
            if drive.is_network() && matches!(drive.fstype.as_str(), "cifs" | "smb3") {
                smb_compatibility(&mut cmd);
            }
            // A command launched without the checked process adapter must fail closed.
            cmd.env("RESTIC_REPOSITORY", "/proc/self/fd/-1").env(
                "VAULTBOX_DESTINATION_GUARD",
                serde_json::to_string(drive).unwrap_or_default(),
            );
        } else {
            cmd.args(["-r", &self.repository]);
        }
        if let Some(path) = &self.password_file
            && path.is_file()
        {
            // Direct execution without the storage adapter fails closed. The adapter
            // validates and reads this file once, then supplies the secret in memory.
            cmd.env("VAULTBOX_PASSWORD_FILE", path)
                .env("RESTIC_PASSWORD_COMMAND", "/bin/false");
        }
        cmd
    }
    pub fn backup(&self, folders: &[PathBuf]) -> Result<Command> {
        ensure!(
            self.backup_enabled,
            "Backups are not configured for this provider"
        );
        backup_sources::validate(folders, &self.excludes)?;
        if let Some(drive) = &self.destination_drive {
            for folder in folders {
                ensure!(
                    !drive.folder.starts_with(fs::canonicalize(folder)?),
                    "The local repository is inside a selected source folder. Choose narrower source folders or a destination outside them to avoid backing up the backup itself"
                );
            }
        }
        let mut cmd = self.restic();
        cmd.arg("backup")
            .arg("--exclude-file")
            .arg(&self.excludes)
            .arg("--")
            .args(folders);
        Ok(cmd)
    }
}

pub fn run(cmd: &mut Command) -> Result<()> {
    let name = cmd.get_program().to_string_lossy().into_owned();
    let status = cmd
        .status()
        .with_context(|| format!("Cannot start {name}"))?;
    ensure!(
        status.success(),
        "{name} failed ({status}); restic exit 3 means an incomplete backup"
    );
    Ok(())
}
pub fn mounted(path: &Path) -> Result<bool> {
    // A folder that does not exist yet (a fresh computer) is not mounted.
    // Only "not found" counts: a stale network mount also fails to stat,
    // and must still be reported instead of hidden.
    if let Err(e) = std::fs::symlink_metadata(path)
        && e.kind() == std::io::ErrorKind::NotFound
    {
        return Ok(false);
    }
    let status = Command::new("mountpoint")
        .arg("-q")
        .arg("--")
        .arg(path)
        .status()?;
    match status.code() {
        Some(0) => Ok(true),
        Some(32) => Ok(false),
        _ => bail!("Cannot inspect mount {}: {status}", path.display()),
    }
}

#[derive(Debug, Serialize, PartialEq)]
pub struct Capacity {
    pub filesystem: String,
    pub total: String,
    pub used: String,
    pub free: String,
    pub percent: String,
}
pub fn parse_df(text: &str) -> Result<Vec<Capacity>> {
    let rows: Vec<_> = text
        .lines()
        .filter_map(|line| {
            let fields: Vec<_> = line.split_whitespace().collect();
            (fields.len() >= 6
                && fields[4]
                    .strip_suffix('%')
                    .is_some_and(|n| n.parse::<u8>().is_ok()))
            .then(|| Capacity {
                filesystem: fields[0].into(),
                total: fields[1].into(),
                used: fields[2].into(),
                free: fields[3].into(),
                percent: fields[4].into(),
            })
        })
        .collect();
    ensure!(!rows.is_empty(), "Unrecognized df output: {text}");
    Ok(rows)
}

/// The exclusion patterns for editing. A file that does not exist yet (for
/// example settings copied to a new computer) is an empty list; backups
/// still refuse to run without the file.
pub fn read_excludes(path: &Path) -> Result<String> {
    match fs::read_to_string(path) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(String::new()),
        result => Ok(result?),
    }
}

pub fn save_excludes(path: &Path, original: &str, updated: &str) -> Result<()> {
    ensure!(!updated.contains('\0'), "Patterns cannot contain NUL");
    let current = read_excludes(path)?;
    ensure!(
        current == original,
        "Excludes changed externally; reopen the editor"
    );
    let parent = path.parent().context("Missing parent directory")?;
    let permissions = match fs::symlink_metadata(path) {
        Ok(metadata) => {
            ensure!(
                !metadata.file_type().is_symlink(),
                "Refusing to replace a symlink; edit its target directly"
            );
            metadata.permissions()
        }
        // First save on this computer: create the file, private to you.
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            fs::create_dir_all(parent)?;
            fs::Permissions::from_mode(0o600)
        }
        Err(e) => return Err(e.into()),
    };
    let mut tmp = tempfile::NamedTempFile::new_in(parent)?;
    tmp.as_file().set_permissions(permissions)?;
    tmp.write_all(updated.as_bytes())?;
    tmp.as_file().sync_all()?;
    tmp.persist(path)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn a_missing_exclusions_file_is_an_empty_list_and_saving_creates_it() {
        // Settings copied to a new computer point at an exclusions file
        // that is not there yet.
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("restic/excludes.txt");
        assert_eq!(read_excludes(&path).unwrap(), "");
        save_excludes(&path, "", "**/target\n").unwrap();
        assert_eq!(fs::read_to_string(&path).unwrap(), "**/target\n");
        assert_eq!(read_excludes(&path).unwrap(), "**/target\n");
        // Another program creating the file meanwhile is still detected.
        let other = dir.path().join("other.txt");
        assert_eq!(read_excludes(&other).unwrap(), "");
        fs::write(&other, "x\n").unwrap();
        assert!(save_excludes(&other, "", "y\n").is_err());
    }

    #[test]
    fn a_missing_mount_folder_is_simply_not_mounted() {
        // A fresh computer has no mount folders yet; saving settings or
        // switching storages must not fail because of that.
        let dir = tempfile::tempdir().unwrap();
        assert!(!mounted(&dir.path().join("hetzner-backup")).unwrap());
        assert!(!mounted(dir.path()).unwrap());
    }

    #[test]
    fn mounted_storage_identities_preserve_disks_and_reject_unsafe_network_paths() {
        let mut disk: DriveIdentity = serde_json::from_value(serde_json::json!({
            "folder":"/mnt/backup/repo", "target":"/mnt/backup", "uuid":"disk-id", "fstype":"ext4", "fsroot":"/"
        })).unwrap();
        assert!(disk.valid());
        assert!(
            !serde_json::to_string(&disk)
                .unwrap()
                .contains("network_source")
        );
        disk.fstype = "nfs4".into();
        disk.network_source = Some("nas:/".into());
        assert!(
            !disk.valid(),
            "Network identity must not masquerade as a UUID disk"
        );
        disk.uuid.clear();
        assert!(disk.valid());
        disk.folder = "/mnt/backup/../../etc".into();
        assert!(!disk.valid());
        disk.folder = "/mnt/backup/repo".into();
        disk.fstype = "cifs".into();
        for source in ["//nas/share", "//192.168.1.2/backups"] {
            disk.network_source = Some(source.into());
            assert!(disk.valid());
        }
        for source in [
            "//nas/",
            "//user:password@nas/share",
            "//nas/share?secret=x",
            "//nas/share\n",
        ] {
            disk.network_source = Some(source.into());
            assert!(!disk.valid());
        }
    }
    #[test]
    fn smb_compatibility_preserves_other_runtime_options_and_is_idempotent() {
        let mut cmd = Command::new("restic");
        cmd.env("GODEBUG", "foo=1,asyncpreemptoff=0,bar=2");
        smb_compatibility(&mut cmd);
        smb_compatibility(&mut cmd);
        assert_eq!(
            cmd.get_envs()
                .find(|(k, _)| *k == "GODEBUG")
                .unwrap()
                .1
                .unwrap(),
            "foo=1,bar=2,asyncpreemptoff=1"
        );
    }
    #[test]
    fn restic_password_file_arguments_match_regular_file_prompt_policy() {
        let d = tempfile::tempdir().unwrap();
        let mut config = Config::defaults(d.path());
        config.password_file = Some(d.path().to_owned());
        assert!(
            !config
                .restic()
                .get_args()
                .any(|arg| arg == "--password-file")
        );
        let path = d.path().join("password");
        fs::write(&path, "fixture-only").unwrap();
        config.password_file = Some(path.clone());
        let command = config.restic();
        assert!(
            command
                .get_envs()
                .any(|(k, v)| k == "VAULTBOX_PASSWORD_FILE" && v == Some(path.as_os_str()))
        );
        assert!(!command.get_args().any(|a| a == "--password-file"));
    }
    #[test]
    fn parses_capacity() {
        let rows = parse_df(
            "Filesystem Size Used Avail Use% Mounted on\nexample-user 5.0T 1.0T 4.0T 20% /home\n",
        )
        .unwrap();
        assert_eq!(rows[0].free, "4.0T");
        assert!(parse_df("connection failed").is_err());
    }
    #[test]
    fn defaults_keep_relative_remote_path() {
        let c = Config::defaults(Path::new("/home/test"));
        c.validate().unwrap();
        assert_eq!(c.repository, "sftp:hetzner-box:backups/restic-repo");
    }
    #[test]
    fn editor_detects_concurrent_changes() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("excludes");
        fs::write(&p, "target\n").unwrap();
        assert!(save_excludes(&p, "stale", "new").is_err());
        save_excludes(&p, "target\n", "target\nnode_modules\n").unwrap();
        assert_eq!(fs::read_to_string(p).unwrap(), "target\nnode_modules\n");
    }
    #[test]
    fn backup_keeps_paths_as_single_arguments() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("folder with spaces");
        fs::create_dir(&p).unwrap();
        let mut c = Config::defaults(dir.path());
        c.excludes = dir.path().join("excludes");
        fs::write(&c.excludes, "target\n").unwrap();
        let cmd = c.backup(std::slice::from_ref(&p)).unwrap();
        assert_eq!(cmd.get_args().last().unwrap(), p.as_os_str());
        assert!(c.backup(&[]).is_err());
    }
}
