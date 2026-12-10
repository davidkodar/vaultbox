//! Synced folders: a local folder kept in two-way sync with a folder inside one
//! configured storage. Separate from backup plans: sync mirrors changes, backup
//! keeps history.
use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    fs,
    path::{Component, Path, PathBuf},
};
use vaultbox::Config;

/// Temporary files written during atomic saves and editor swap/lock files.
pub const DEFAULT_EXCLUDES: &[&str] = &["*.tmp", "*.swp", "*~", ".#*", ".~lock.*#"];
/// Hidden folder, next to synced folders on the storage, holding overwritten
/// and deleted files. It must stay outside every synced folder.
pub const SAFETY_FOLDER: &str = ".vaultbox-sync-safety";
/// Safety copies older than this are removed automatically.
pub const SAFETY_DAYS: u64 = 30;
const MAX_EXCLUDES: usize = 200;

pub fn poll_default() -> u32 {
    5
}

/// Recorded after a reviewed first sync. A changed filter set needs a new
/// reviewed first sync, because bisync compares against listings it filtered.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct Established {
    pub filters_sha256: String,
    pub at: u64,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Pair {
    pub id: String,
    pub name: String,
    pub provider_id: String,
    /// Storage configuration when the pair was saved; a changed storage holds sync.
    pub config: Config,
    pub local: PathBuf,
    /// Folder inside the storage, relative and without leading slash.
    pub remote_path: String,
    pub enabled: bool,
    #[serde(default = "poll_default")]
    pub poll_minutes: u32,
    #[serde(default)]
    pub excludes: Vec<String>,
    #[serde(default)]
    pub established: Option<Established>,
}

impl Pair {
    pub fn validate(&self) -> Result<()> {
        ensure!(
            !self.name.trim().is_empty(),
            "Give this synced folder a name"
        );
        ensure!(self.name.len() <= 200, "Use a shorter name");
        ensure!(
            !self.id.is_empty()
                && self.id.len() <= 64
                && self
                    .id
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'-'),
            "Invalid synced-folder identifier"
        );
        ensure!(
            self.local.is_absolute() && self.local != Path::new("/"),
            "Choose an absolute local folder other than /"
        );
        ensure!(
            self.local
                .components()
                .all(|c| matches!(c, Component::RootDir | Component::Normal(_))),
            "The local folder path must not contain . or .. parts"
        );
        crate::operations::validate_path(&self.remote_path)?;
        ensure!(
            !self.remote_path.trim_matches('/').is_empty(),
            "Choose a folder inside the storage, not the storage itself"
        );
        ensure!(
            !self.remote_path.ends_with('/') && !self.remote_path.contains("//"),
            "Remove extra slashes from the storage folder"
        );
        ensure!(
            self.remote_path.split('/').next() != Some(SAFETY_FOLDER),
            "That folder is reserved for sync safety copies"
        );
        ensure!(
            (1..=60).contains(&self.poll_minutes),
            "Check for cloud changes every 1 to 60 minutes"
        );
        ensure!(
            self.excludes.len() <= MAX_EXCLUDES,
            "Use at most {MAX_EXCLUDES} exclude patterns"
        );
        for pattern in &self.excludes {
            validate_exclude(pattern)?;
        }
        Ok(())
    }

    /// rclone filter file: built-in excludes first, then the pair's own.
    pub fn filters(&self) -> String {
        let mut text = String::from("# Vaultbox synced folder filters\n");
        for pattern in DEFAULT_EXCLUDES
            .iter()
            .copied()
            .chain(self.excludes.iter().map(|p| p.trim()))
        {
            text.push_str("- ");
            text.push_str(pattern);
            text.push('\n');
        }
        text
    }

    pub fn filters_sha256(&self) -> String {
        format!("{:x}", Sha256::digest(self.filters().as_bytes()))
    }

    /// True until a reviewed first sync ran with the current filters.
    pub fn needs_first_sync(&self) -> bool {
        self.established
            .as_ref()
            .is_none_or(|e| e.filters_sha256 != self.filters_sha256())
    }
}

/// Whether a file name matches [`DEFAULT_EXCLUDES`] (`*` matches any run of
/// characters, including none).
pub fn default_excluded(name: &str) -> bool {
    fn glob(pattern: &[u8], name: &[u8]) -> bool {
        match pattern.split_first() {
            None => name.is_empty(),
            Some((b'*', rest)) => (0..=name.len()).any(|skip| glob(rest, &name[skip..])),
            Some((c, rest)) => name.first() == Some(c) && glob(rest, &name[1..]),
        }
    }
    DEFAULT_EXCLUDES
        .iter()
        .any(|pattern| glob(pattern.as_bytes(), name.as_bytes()))
}

fn validate_exclude(pattern: &str) -> Result<()> {
    let trimmed = pattern.trim();
    ensure!(!trimmed.is_empty(), "Remove empty exclude patterns");
    ensure!(
        trimmed.len() <= 512,
        "Exclude patterns are limited to 512 characters"
    );
    ensure!(
        !trimmed.contains(['\n', '\r', '\0']),
        "Exclude patterns must be on one line"
    );
    // Patterns are written as rclone "- pattern" rules. Leading rule markers
    // would let a pattern include files or reset filtering instead.
    ensure!(
        !trimmed.starts_with(['+', '-', '!', '#', ';']),
        "Exclude patterns must not start with + - ! # or ;"
    );
    Ok(())
}

/// Whether one path equals or contains the other.
pub fn paths_overlap(a: &Path, b: &Path) -> bool {
    a.starts_with(b) || b.starts_with(a)
}

fn remote_overlap(a: &str, b: &str) -> bool {
    let a: Vec<_> = a.split('/').filter(|p| !p.is_empty()).collect();
    let b: Vec<_> = b.split('/').filter(|p| !p.is_empty()).collect();
    let n = a.len().min(b.len());
    a[..n] == b[..n]
}

/// Whether two full rclone locations ("remote:path/inside") overlap.
fn remote_overlap_full(a: &str, b: &str) -> bool {
    match (a.split_once(':'), b.split_once(':')) {
        (Some((ra, pa)), Some((rb, pb))) => ra == rb && remote_overlap(pa, pb),
        _ => false,
    }
}

/// Where a storage keeps synced folders, as rclone sees it ("" if invalid).
/// Two storages with the same root are the same place.
pub fn storage_root(config: &Config) -> String {
    remote_in(config, "")
}

/// `path` inside the storage `config` describes, as rclone sees it.
pub fn remote_in(config: &Config, path: &str) -> String {
    rclone_for(config, None).remote(path).unwrap_or_default()
}

/// rclone access to a storage for syncing: synced folders never use a
/// restic password. `rclone_config` is only set by tests.
pub fn rclone_for<'a>(
    config: &'a Config,
    rclone_config: Option<&'a Path>,
) -> crate::operations::Runtime<'a> {
    crate::operations::Runtime {
        config,
        password: "",
        rclone_config,
    }
}

/// Pairs must not share files with each other, locally or in the same place
/// on a storage (also when two storages point at the same place).
pub fn check_overlaps(items: &[Pair]) -> Result<()> {
    for (i, a) in items.iter().enumerate() {
        for b in &items[i + 1..] {
            if paths_overlap(&a.local, &b.local) {
                bail!(
                    "\"{}\" and \"{}\" use overlapping local folders",
                    a.name,
                    b.name
                );
            }
            // Compare full locations: storages whose roots nest inside each
            // other on the same remote reach the same files.
            let same_place = a.provider_id == b.provider_id
                && remote_overlap(&a.remote_path, &b.remote_path)
                || remote_overlap_full(
                    &remote_in(&a.config, &a.remote_path),
                    &remote_in(&b.config, &b.remote_path),
                );
            if same_place {
                bail!(
                    "\"{}\" and \"{}\" use overlapping folders on the same storage",
                    a.name,
                    b.name
                );
            }
        }
    }
    Ok(())
}

/// Folders a pair must never touch, besides other pairs.
pub struct Forbidden {
    pub home: PathBuf,
    pub paths: Vec<PathBuf>,
}

/// Checks the live local folder: it exists, is not reached through a symlink,
/// is not the home folder or an ancestor of it, and neither is nor contains a
/// mount point. Syncing through an rclone FUSE mount would sync the cloud with
/// itself; a mount inside the folder would sync another filesystem.
pub fn check_local(pair: &Pair, forbidden: &Forbidden, mountinfo: &str) -> Result<()> {
    let local = &pair.local;
    let meta = fs::symlink_metadata(local)
        .with_context(|| format!("Local folder not found: {}", local.display()))?;
    ensure!(
        meta.is_dir() && !meta.file_type().is_symlink(),
        "The local folder must be a real folder, not a file or link"
    );
    let canonical = fs::canonicalize(local)?;
    ensure!(
        &canonical == local,
        "Choose the folder's real location; its path goes through a link"
    );
    ensure!(
        !forbidden.home.starts_with(local),
        "Choose a specific folder, not your home folder or a folder that contains it"
    );
    for path in &forbidden.paths {
        // Compare real locations too: a protected folder reached through a
        // link (for example a linked ~/.config) is still protected.
        let real = fs::canonicalize(path).unwrap_or_else(|_| path.clone());
        ensure!(
            !paths_overlap(local, path) && !paths_overlap(local, &real),
            "The local folder overlaps a folder Vaultbox manages: {}",
            path.display()
        );
    }
    for (mount, fstype) in mounts(mountinfo) {
        if mount == Path::new("/") {
            continue;
        }
        if local.starts_with(&mount) && fstype.starts_with("fuse") {
            bail!(
                "This folder is inside a mounted cloud drive ({}). Choose a normal local folder; Vaultbox talks to the storage directly.",
                mount.display()
            );
        }
        if mount.starts_with(local) && &mount != local {
            bail!(
                "Another drive is mounted inside this folder ({}). Choose a folder without mounted drives inside.",
                mount.display()
            );
        }
    }
    Ok(())
}

fn unescape_mount(field: &str) -> PathBuf {
    // mountinfo escapes space, tab, newline and backslash as \ooo octal.
    let bytes = field.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'\\'
            && i + 3 < bytes.len()
            && bytes[i + 1..i + 4]
                .iter()
                .all(|b| (b'0'..=b'7').contains(b))
        {
            let value =
                (bytes[i + 1] - b'0') * 64 + (bytes[i + 2] - b'0') * 8 + (bytes[i + 3] - b'0');
            out.push(value);
            i += 4;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    PathBuf::from(<std::ffi::OsString as std::os::unix::ffi::OsStringExt>::from_vec(out))
}

/// (mount point, filesystem type) pairs from /proc/self/mountinfo text.
pub fn mounts(mountinfo: &str) -> Vec<(PathBuf, String)> {
    mountinfo
        .lines()
        .filter_map(|line| {
            let (left, right) = line.split_once(" - ")?;
            let mount = left.split(' ').nth(4)?;
            let fstype = right.split(' ').next()?;
            Some((unescape_mount(mount), fstype.to_string()))
        })
        .collect()
}

/// Whether a file name is a sync conflict copy, e.g. note.conflict1.md.
pub fn is_conflict_copy(name: &str) -> bool {
    let mut rest = name;
    while let Some(index) = rest.find(".conflict") {
        let after = &rest[index + ".conflict".len()..];
        let digits = after.bytes().take_while(u8::is_ascii_digit).count();
        if digits > 0 && (after.len() == digits || after.as_bytes()[digits] == b'.') {
            return true;
        }
        rest = after;
    }
    false
}

/// Folder names treated as a "recently deleted" area: trash, Trash, .trash,
/// .Trash and .Trash-<uid>.
pub fn is_trash_folder(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    matches!(lower.as_str(), "trash" | ".trash") || lower.starts_with(".trash-")
}

/// Counts conflict copies still present in the local folder, outside trash
/// folders. Symlinks are not
/// followed; the walk is bounded so a huge folder cannot stall a status update.
pub fn conflict_copies(local: &Path) -> usize {
    let mut count = 0;
    let mut stack = vec![local.to_path_buf()];
    let mut visited = 0usize;
    while let Some(dir) = stack.pop() {
        let Ok(entries) = fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            visited += 1;
            if visited > 200_000 {
                return count;
            }
            let Ok(kind) = entry.file_type() else {
                continue;
            };
            if kind.is_dir() {
                // Recently-deleted folders hold copies the user already dealt with.
                if !is_trash_folder(&entry.file_name().to_string_lossy()) {
                    stack.push(entry.path());
                }
            } else if kind.is_file() && is_conflict_copy(&entry.file_name().to_string_lossy()) {
                count += 1;
            }
        }
    }
    count
}

/// UTC stamp used for safety-folder names, e.g. 20261209T171245Z.
pub fn utc_stamp(secs: u64) -> String {
    let days = (secs / 86400) as i64;
    let rem = secs % 86400;
    // Civil-from-days (Howard Hinnant), valid for the Unix era.
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    format!(
        "{year:04}{month:02}{day:02}T{:02}{:02}{:02}Z",
        rem / 3600,
        rem % 3600 / 60,
        rem % 60
    )
}

/// Seconds since the epoch for a stamp made by [`utc_stamp`].
pub fn parse_stamp(stamp: &str) -> Option<u64> {
    let b = stamp.as_bytes();
    if b.len() != 16 || b[8] != b'T' || b[15] != b'Z' {
        return None;
    }
    let num = |r: std::ops::Range<usize>| stamp.get(r)?.parse::<i64>().ok();
    let (y, m, d) = (num(0..4)?, num(4..6)?, num(6..8)?);
    let (hh, mm, ss) = (num(9..11)?, num(11..13)?, num(13..15)?);
    if !(1..=12).contains(&m) || !(1..=31).contains(&d) || hh > 23 || mm > 59 || ss > 59 {
        return None;
    }
    let y = y - i64::from(m <= 2);
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let mp = (m + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + doe - 719_468;
    u64::try_from(days * 86400 + hh * 3600 + mm * 60 + ss).ok()
}

/// Where Vaultbox keeps per-pair sync records and local safety copies.
#[derive(Clone, Debug)]
pub struct Locations {
    pub home: PathBuf,
    /// $XDG_CONFIG_HOME/vaultbox: settings and password files.
    pub config: PathBuf,
    /// rclone's own configuration, which holds storage credentials.
    pub rclone_config: PathBuf,
    /// $XDG_STATE_HOME/vaultbox/sync: bisync listings, filter files, locks.
    pub state: PathBuf,
    /// $XDG_DATA_HOME/vaultbox/sync-safety: local overwritten/deleted files.
    pub safety: PathBuf,
    /// The status file other apps read. Always in the host's state folder,
    /// also from a Flatpak, whose own XDG folders other apps cannot see.
    pub status: PathBuf,
    /// In a Flatpak: the native install's private folders on the host.
    pub host_private: Vec<PathBuf>,
}
impl Locations {
    pub fn from_env(home: &Path) -> Self {
        Self::from_vars(
            home,
            |name| std::env::var_os(name),
            vaultbox::sandbox::flatpak(),
        )
    }
    pub fn from_vars(
        home: &Path,
        var: impl Fn(&str) -> Option<std::ffi::OsString>,
        flatpak: bool,
    ) -> Self {
        let dir = |variable: &str, fallback: &str| {
            var(variable)
                .map(PathBuf::from)
                .unwrap_or_else(|| home.join(fallback))
        };
        let rclone_config = var("RCLONE_CONFIG")
            .map(PathBuf::from)
            .unwrap_or_else(|| dir("XDG_CONFIG_HOME", ".config").join("rclone/rclone.conf"));
        let state = dir("XDG_STATE_HOME", ".local/state").join("vaultbox/sync");
        // Flatpak redirects XDG_* into the sandbox and passes the host's
        // folders as HOST_XDG_*.
        let (status, host_private) = if flatpak {
            let host_config = dir("HOST_XDG_CONFIG_HOME", ".config");
            let host_state = dir("HOST_XDG_STATE_HOME", ".local/state").join("vaultbox");
            (
                host_state.join("sync-status.json"),
                vec![
                    host_config.join("vaultbox"),
                    host_config.join("rclone/rclone.conf"),
                    host_state,
                    dir("HOST_XDG_DATA_HOME", ".local/share").join("vaultbox"),
                ],
            )
        } else {
            (state.with_file_name("sync-status.json"), vec![])
        };
        Self {
            home: home.to_path_buf(),
            config: dir("XDG_CONFIG_HOME", ".config").join("vaultbox"),
            rclone_config,
            state,
            safety: dir("XDG_DATA_HOME", ".local/share").join("vaultbox/sync-safety"),
            status,
            host_private,
        }
    }
    /// Vaultbox's own private folders (settings, credential stores, journals,
    /// sync records and safety copies) and rclone's credentials file. Nothing
    /// that contains one of them may be synced.
    pub fn private_folders(&self) -> Vec<PathBuf> {
        // Recovery secrets are always written here, whatever XDG says.
        let secrets = self.home.join(".config/vaultbox");
        [
            Some(self.config.as_path()),
            Some(secrets.as_path()),
            Some(self.rclone_config.as_path()),
            self.state.parent(),
            self.safety.parent(),
        ]
        .into_iter()
        .flatten()
        .map(Path::to_path_buf)
        .chain(self.host_private.iter().cloned())
        .collect()
    }
    pub fn pairs_file(&self) -> PathBuf {
        self.state.with_file_name("sync-pairs.json")
    }
    pub fn status_file(&self) -> PathBuf {
        self.status.clone()
    }
    pub fn workdir(&self, id: &str) -> PathBuf {
        self.state.join(id)
    }
    pub fn safety_dir(&self, id: &str) -> PathBuf {
        self.safety.join(id)
    }
}

#[derive(Clone, Default, Serialize, Deserialize)]
pub struct Pairs {
    pub version: u32,
    pub items: Vec<Pair>,
    #[serde(skip)]
    pub(crate) revision: Option<String>,
}
impl Pairs {
    pub fn load(path: &Path) -> Result<Self> {
        let Some(text) = crate::revisioned_file::read(path, 4 * 1024 * 1024, "Synced folder")?
        else {
            return Ok(Self {
                version: 1,
                items: vec![],
                revision: None,
            });
        };
        let mut result: Self = serde_json::from_str(&text)
            .context("Synced folders are damaged; the file has not been replaced")?;
        ensure!(result.version == 1, "Unsupported synced-folder version");
        result.check()?;
        result.revision = Some(text);
        Ok(result)
    }
    fn check(&self) -> Result<()> {
        let mut ids = std::collections::HashSet::new();
        for pair in &self.items {
            pair.validate()?;
            ensure!(ids.insert(&pair.id), "Duplicate synced-folder ID");
        }
        check_overlaps(&self.items)
    }
    pub fn save(&mut self, path: &Path) -> Result<()> {
        self.check()?;
        self.version = 1;
        let mut encoded = serde_json::to_string_pretty(&*self)?;
        encoded.push('\n');
        crate::revisioned_file::save(path, &self.revision, &encoded, "Synced folders")?;
        self.revision = Some(encoded);
        Ok(())
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    #[test]
    fn default_excludes_match_temp_swap_and_lock_names() {
        for name in [
            "note.md.tmp",
            "a.png.tmp",
            ".note.swp",
            "note.md~",
            ".#note.md",
            ".~lock.report.odt#",
        ] {
            assert!(default_excluded(name), "{name}");
        }
        for name in ["note.md", "tmp", "notes.tmpl", "lock.odt", "a~b"] {
            assert!(!default_excluded(name), "{name}");
        }
    }

    #[test]
    fn in_a_flatpak_the_status_file_and_native_folders_stay_on_the_host() {
        let home = Path::new("/home/u");
        let sandbox = |name: &str| -> Option<std::ffi::OsString> {
            let app = "/home/u/.var/app/io.github.davidkodar.Vaultbox";
            match name {
                "XDG_CONFIG_HOME" => Some(format!("{app}/config").into()),
                "XDG_STATE_HOME" => Some(format!("{app}/.local/state").into()),
                "XDG_DATA_HOME" => Some(format!("{app}/data").into()),
                "HOST_XDG_STATE_HOME" => Some("/home/u/.state".into()),
                _ => None,
            }
        };
        let flatpak = Locations::from_vars(home, sandbox, true);
        // Other apps (Minni) read the host's state folder, not the sandbox's.
        assert_eq!(
            flatpak.status_file(),
            Path::new("/home/u/.state/vaultbox/sync-status.json")
        );
        assert!(flatpak.pairs_file().starts_with("/home/u/.var/app"));
        let private = flatpak.private_folders();
        for host in [
            "/home/u/.config/vaultbox",
            "/home/u/.config/rclone/rclone.conf",
            "/home/u/.state/vaultbox",
            "/home/u/.local/share/vaultbox",
            "/home/u/.var/app/io.github.davidkodar.Vaultbox/config/vaultbox",
        ] {
            assert!(
                private.iter().any(|p| p == Path::new(host)),
                "{host}: {private:?}"
            );
        }
        // The native app keeps the agreed location.
        let native = Locations::from_vars(home, |_| None, false);
        assert_eq!(
            native.status_file(),
            Path::new("/home/u/.local/state/vaultbox/sync-status.json")
        );
    }

    #[test]
    fn vaultbox_private_folders_are_never_synced() {
        let dir = tempfile::tempdir().unwrap();
        let home = fs::canonicalize(dir.path()).unwrap();
        let places = Locations {
            home: home.clone(),
            config: home.join(".config/vaultbox"),
            rclone_config: home.join(".config/rclone/rclone.conf"),
            state: home.join(".local/state/vaultbox/sync"),
            safety: home.join(".local/share/vaultbox/sync-safety"),
            status: home.join(".local/state/vaultbox/sync-status.json"),
            host_private: vec![],
        };
        let forbidden = Forbidden {
            home: home.clone(),
            paths: places.private_folders(),
        };
        for private in [
            ".config/vaultbox",
            ".local/state/vaultbox",
            ".local/share/vaultbox",
            ".config/rclone",
            ".config",
        ] {
            let folder = home.join(private);
            fs::create_dir_all(&folder).unwrap();
            let p = pair(&home, "a", &folder, "Notes");
            assert!(
                check_local(&p, &forbidden, "").is_err(),
                "{private} must be refused"
            );
        }
        let notes = home.join("Notes");
        fs::create_dir(&notes).unwrap();
        check_local(&pair(&home, "a", &notes, "Notes"), &forbidden, "").unwrap();
        // A protected folder reached through a link is still protected.
        fs::create_dir_all(home.join("real-config/vaultbox")).unwrap();
        std::os::unix::fs::symlink(home.join("real-config"), home.join("linked-config")).unwrap();
        let linked = Forbidden {
            home: home.clone(),
            paths: vec![home.join("linked-config/vaultbox")],
        };
        let real = pair(&home, "a", &home.join("real-config"), "Notes");
        assert!(check_local(&real, &linked, "").is_err());
    }

    pub fn pair(root: &Path, id: &str, local: &Path, remote_path: &str) -> Pair {
        Pair {
            id: id.into(),
            name: format!("Pair {id}"),
            provider_id: "fixture".into(),
            config: Config::defaults(root),
            local: local.into(),
            remote_path: remote_path.into(),
            enabled: true,
            poll_minutes: 5,
            excludes: vec![],
            established: None,
        }
    }

    #[test]
    fn validation_rejects_unsafe_paths_and_patterns() {
        let d = tempfile::tempdir().unwrap();
        let ok = pair(d.path(), "a", d.path(), "Minni");
        ok.validate().unwrap();
        for (local, remote) in [
            ("relative", "Minni"),
            ("/", "Minni"),
            ("/home/x/../y", "Minni"),
        ] {
            assert!(
                pair(d.path(), "a", Path::new(local), remote)
                    .validate()
                    .is_err()
            );
        }
        for remote in [
            "",
            "/abs",
            "a/../b",
            "a/",
            "a//b",
            ".vaultbox-sync-safety/x",
        ] {
            assert!(
                pair(d.path(), "a", d.path(), remote).validate().is_err(),
                "{remote}"
            );
        }
        for bad in ["", "+ *.md", "- x", "!", "a\nb", "#x"] {
            let mut p = ok.clone();
            p.excludes = vec![bad.into()];
            assert!(p.validate().is_err(), "{bad:?}");
        }
        let mut p = ok.clone();
        p.poll_minutes = 0;
        assert!(p.validate().is_err());
        p.poll_minutes = 61;
        assert!(p.validate().is_err());
        let mut p = ok;
        p.id = "a/b".into();
        assert!(p.validate().is_err());
    }

    #[test]
    fn filters_always_skip_atomic_save_temp_files_and_track_changes() {
        let d = tempfile::tempdir().unwrap();
        let mut p = pair(d.path(), "a", d.path(), "Minni");
        let text = p.filters();
        assert!(text.contains("- *.tmp\n") && text.contains("- *.swp\n"));
        assert!(p.needs_first_sync());
        p.established = Some(Established {
            filters_sha256: p.filters_sha256(),
            at: 1,
        });
        assert!(!p.needs_first_sync());
        p.excludes.push("cache/**".into());
        assert!(p.filters().ends_with("- cache/**\n"));
        assert!(
            p.needs_first_sync(),
            "changed filters need a reviewed resync"
        );
    }

    #[test]
    fn overlapping_pairs_are_rejected() {
        let d = tempfile::tempdir().unwrap();
        let a = pair(d.path(), "a", Path::new("/home/u/Notes"), "Notes");
        let nested_local = pair(d.path(), "b", Path::new("/home/u/Notes/sub"), "Other");
        assert!(check_overlaps(&[a.clone(), nested_local]).is_err());
        let nested_remote = pair(d.path(), "b", Path::new("/home/u/Work"), "Notes/sub");
        assert!(check_overlaps(&[a.clone(), nested_remote.clone()]).is_err());
        // A second storage pointing at the same place is the same place.
        let mut same_place = nested_remote.clone();
        same_place.provider_id = "other".into();
        assert!(check_overlaps(&[a.clone(), same_place]).is_err());
        // Storage B's root is a folder inside storage A's root: B's "sub"
        // is A's "Notes/sub".
        let mut on_box = a.clone();
        on_box.config.vault_enabled = true;
        on_box.config.vault_remote = "box:base".into();
        let mut nested_root = pair(d.path(), "b", Path::new("/home/u/Work"), "sub");
        nested_root.provider_id = "other".into();
        nested_root.config.vault_enabled = true;
        nested_root.config.vault_remote = "box:base/Notes".into();
        assert!(check_overlaps(&[on_box.clone(), nested_root.clone()]).is_err());
        nested_root.config.vault_remote = "box:base/NotesOld".into();
        check_overlaps(&[on_box, nested_root]).unwrap();
        let mut other_storage = nested_remote;
        other_storage.provider_id = "other".into();
        other_storage.config.vault_remote = "elsewhere:".into();
        check_overlaps(&[a.clone(), other_storage]).unwrap();
        let sibling = pair(d.path(), "b", Path::new("/home/u/NotesOld"), "NotesOld");
        check_overlaps(&[a, sibling]).unwrap();
    }

    #[test]
    fn local_checks_refuse_mounts_links_and_home() {
        let d = tempfile::tempdir().unwrap();
        let home = fs::canonicalize(d.path()).unwrap();
        let notes = home.join("Notes");
        fs::create_dir(&notes).unwrap();
        let forbidden = Forbidden {
            home: home.clone(),
            paths: vec![home.join("state")],
        };
        let p = pair(&home, "a", &notes, "Notes");
        check_local(&p, &forbidden, "").unwrap();
        let fuse = format!(
            "36 35 0:40 / {} rw - fuse.rclone gdrive: rw\n",
            home.display()
        );
        assert!(check_local(&p, &forbidden, &fuse).is_err());
        let inner = format!(
            "36 35 8:1 / {} rw - ext4 /dev/sdb1 rw\n",
            notes.join("usb").display()
        );
        assert!(check_local(&p, &forbidden, &inner).is_err());
        assert!(check_local(&pair(&home, "a", &home, "Notes"), &forbidden, "").is_err());
        let link = home.join("Link");
        std::os::unix::fs::symlink(&notes, &link).unwrap();
        assert!(check_local(&pair(&home, "a", &link, "Notes"), &forbidden, "").is_err());
        let managed = pair(&home, "a", &home.join("state"), "Notes");
        fs::create_dir(home.join("state")).unwrap();
        assert!(check_local(&managed, &forbidden, "").is_err());
        assert!(
            check_local(
                &pair(&home, "a", &home.join("missing"), "x"),
                &forbidden,
                ""
            )
            .is_err()
        );
    }

    #[test]
    fn mountinfo_escapes_are_decoded() {
        let parsed = mounts("36 35 0:40 / /home/u/My\\040Drive rw - fuse.rclone gdrive: rw\n");
        assert_eq!(
            parsed,
            vec![(PathBuf::from("/home/u/My Drive"), "fuse.rclone".into())]
        );
    }

    #[test]
    fn conflict_copies_are_recognised_and_counted() {
        for name in [
            "note.conflict1.md",
            "note.conflict12",
            "a.b.conflict3.tar.gz",
        ] {
            assert!(is_conflict_copy(name), "{name}");
        }
        for name in [
            "note.md",
            "conflict1.md",
            "note.conflict.md",
            "note.conflictX.md",
            "my.conflicts1.md",
        ] {
            assert!(!is_conflict_copy(name), "{name}");
        }
        let d = tempfile::tempdir().unwrap();
        fs::create_dir(d.path().join("notes")).unwrap();
        fs::write(d.path().join("notes/a.conflict1.md"), "x").unwrap();
        fs::write(d.path().join("notes/a.md"), "x").unwrap();
        fs::write(d.path().join("b.conflict2.png"), "x").unwrap();
        fs::create_dir(d.path().join("trash")).unwrap();
        fs::write(d.path().join("trash/old.conflict1.md"), "x").unwrap();
        assert_eq!(
            conflict_copies(d.path()),
            2,
            "trash folders are not counted"
        );
        assert!(is_trash_folder(".Trash-1000") && !is_trash_folder("trashcan"));
    }

    #[test]
    fn stamps_roundtrip() {
        assert_eq!(utc_stamp(0), "19700101T000000Z");
        assert_eq!(utc_stamp(1_765_200_000), "20251208T132000Z");
        for secs in [0, 951_782_400, 1_765_200_000, 4_102_444_799] {
            assert_eq!(parse_stamp(&utc_stamp(secs)), Some(secs));
        }
        assert_eq!(parse_stamp("2025-12-08"), None);
        assert_eq!(parse_stamp("20251308T000000Z"), None);
    }

    #[test]
    fn pairs_save_privately_and_refuse_external_edits() {
        let d = tempfile::tempdir().unwrap();
        let path = d.path().join("sync-pairs.json");
        let mut pairs = Pairs::load(&path).unwrap();
        pairs.items.push(pair(d.path(), "a", d.path(), "Minni"));
        pairs.save(&path).unwrap();
        assert_eq!(
            fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            0o600
        );
        let loaded = Pairs::load(&path).unwrap();
        assert_eq!(loaded.items[0].remote_path, "Minni");
        let mut stale = Pairs::load(&path).unwrap();
        fs::write(&path, "{\"version\":1,\"items\":[]}\n").unwrap();
        assert!(stale.save(&path).is_err());
        fs::write(&path, "damaged").unwrap();
        assert!(Pairs::load(&path).is_err());
        assert_eq!(fs::read_to_string(&path).unwrap(), "damaged");
        let mut dup = Pairs::load(&d.path().join("new.json")).unwrap();
        dup.items
            .push(pair(d.path(), "a", &d.path().join("x"), "A"));
        dup.items
            .push(pair(d.path(), "a", &d.path().join("y"), "B"));
        assert!(dup.save(&d.path().join("new.json")).is_err());
    }
}
