//! Opt-in, UUID-based source-drive protection. All probes run off the GUI thread.
use anyhow::{Context, Result, ensure};
use serde::Deserialize;
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    process::Command,
    sync::{
        atomic::AtomicBool,
        mpsc::{self, Receiver},
    },
    time::{Duration, Instant},
};

pub use vaultbox::DriveIdentity as Guard;
#[derive(Deserialize)]
struct Mount {
    target: PathBuf,
    uuid: Option<String>,
    #[serde(default)]
    source: Option<String>,
    fstype: String,
    fsroot: String,
}
#[derive(Deserialize)]
struct Report {
    filesystems: Vec<Mount>,
}
fn parse(folder: &Path, text: &str) -> Result<Guard> {
    let mut report: Report = serde_json::from_str(text).context("Invalid findmnt response")?;
    ensure!(
        report.filesystems.len() == 1,
        "Cannot identify a single mounted filesystem for {}",
        folder.display()
    );
    let mut m = report.filesystems.remove(0);
    if vaultbox::sandbox::flatpak() && m.uuid.as_ref().is_none_or(String::is_empty) {
        m.uuid = Some(udev_uuid(
            Path::new("/run/udev/data"),
            m.source.as_deref().context("Mount source is unavailable")?,
            &m.fstype,
        )?);
    }
    let uuid = m.uuid.filter(|s| !s.is_empty()).context("No filesystem UUID is available. Drive protection currently requires a UUID-backed local filesystem")?;
    ensure!(
        m.target.is_absolute() && !m.fstype.is_empty() && m.fsroot.starts_with('/'),
        "Incomplete filesystem identity"
    );
    Ok(Guard {
        folder: folder.into(),
        target: m.target,
        uuid,
        fstype: m.fstype,
        fsroot: m.fsroot,
    })
}
// findmnt requires an existing path. For a missing selected folder, inspect
// its nearest existing ancestor: the expected mount identity still has to match.
// This distinguishes a removed folder on the right disk from a disconnected disk.
fn existing_ancestor(folder: &Path) -> Result<PathBuf> {
    let mut probe = folder.to_path_buf();
    loop {
        match std::fs::metadata(&probe) {
            Ok(_) => return Ok(probe),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                ensure!(probe.pop(), "Cannot locate source filesystem");
            }
            Err(error) => return Err(error).context("Cannot inspect source filesystem"),
        }
    }
}
fn inspect(folder: &Path, cancel: &AtomicBool) -> Result<Guard> {
    ensure!(folder.is_absolute(), "Source folder must be absolute");
    let probe = existing_ancestor(folder)?;
    let text = crate::process::capture(
        Command::new("findmnt")
            .args(["--json", "--target"])
            .arg(&probe)
            .args(["--output", "TARGET,FSTYPE,UUID,FSROOT,SOURCE"]),
        Duration::from_secs(10),
        cancel,
    )?;
    parse(folder, &text)
}

// Flatpak does not expose host block devices. Match the kernel mount source
// against read-only udev records instead; never infer an identity from a path.
fn udev_uuid(root: &Path, source: &str, fstype: &str) -> Result<String> {
    let device = source.split('[').next().unwrap_or(source);
    let relative = device
        .strip_prefix("/dev/")
        .context("Mount is not a local block device")?;
    ensure!(
        !relative.is_empty() && !relative.split('/').any(|p| p == ".."),
        "Invalid mount device"
    );
    let mut found = None;
    for (count, entry) in std::fs::read_dir(root)
        .context("Drive identity metadata is unavailable")?
        .enumerate()
    {
        ensure!(count < 4096, "Too many device records to inspect safely");
        let entry = entry?;
        if !entry.file_name().to_string_lossy().starts_with('b') {
            continue;
        }
        let metadata = entry.file_type()?;
        ensure!(
            metadata.is_file() && !metadata.is_symlink(),
            "Invalid device identity record"
        );
        let text = crate::inspection::read_text(&entry.path(), 65536)?;
        let matched = text.lines().any(|line| {
            line.strip_prefix("N:") == Some(relative)
                || line.strip_prefix("S:") == Some(relative)
                || line.strip_prefix("E:DEVNAME=") == Some(device)
        });
        if !matched {
            continue;
        }
        ensure!(
            text.lines()
                .any(|line| line.strip_prefix("E:ID_FS_TYPE=") == Some(fstype)),
            "Drive filesystem type changed"
        );
        let uuid = text
            .lines()
            .find_map(|line| line.strip_prefix("E:ID_FS_UUID="))
            .filter(|value| !value.is_empty())
            .context("Drive has no filesystem UUID")?;
        ensure!(found.is_none(), "Ambiguous drive identity");
        found = Some(uuid.to_owned());
    }
    found.context("The expected drive is disconnected or its identity is unavailable")
}
pub fn capture(folders: &[PathBuf]) -> Result<Vec<Guard>> {
    capture_cancellable(folders, &AtomicBool::new(false))
}
pub fn capture_cancellable(folders: &[PathBuf], cancel: &AtomicBool) -> Result<Vec<Guard>> {
    ensure!(!folders.is_empty(), "Choose source folders first");
    folders
        .iter()
        .map(|folder| inspect(folder, cancel))
        .collect()
}
pub fn coverage(guards: &[Guard], folders: &[PathBuf]) -> Result<()> {
    ensure!(
        !guards.is_empty()
            && guards.len() == folders.len()
            && guards.iter().zip(folders).all(|(g, p)| &g.folder == p
                && g.target.is_absolute()
                && !g.uuid.is_empty()
                && !g.fstype.is_empty()
                && g.fsroot.starts_with('/')),
        "Source folders changed or drive protection is incomplete. Reconnect all intended drives and remember them again, or explicitly remove protection"
    );
    Ok(())
}
fn matches(expected: &Guard, actual: &Guard) -> Result<()> {
    ensure!(
        expected == actual,
        "Source drive unavailable or changed for {}. Reconnect the expected filesystem at {} (UUID {}). The backup has not started",
        expected.folder.display(),
        expected.target.display(),
        expected.uuid
    );
    Ok(())
}
pub fn verify(guards: &[Guard], cancel: &AtomicBool) -> Result<()> {
    for guard in guards {
        matches(
            guard,
            &inspect(&guard.folder, cancel).with_context(|| {
                format!("Cannot verify source drive for {}", guard.folder.display())
            })?,
        )?;
    }
    Ok(())
}

type Results = BTreeMap<Guard, Result<(), String>>;
#[derive(Default)]
pub struct Monitor {
    watched: Vec<Guard>,
    results: Results,
    checked: Option<Instant>,
    rx: Option<Receiver<(Vec<Guard>, Results)>>,
}
impl Monitor {
    pub fn watch(&mut self, mut guards: Vec<Guard>) {
        guards.sort();
        guards.dedup();
        if self.watched != guards {
            self.watched = guards;
            self.results.clear();
            self.checked = None;
        }
        self.poll();
    }
    pub fn poll(&mut self) {
        if let Some(rx) = &self.rx {
            match rx.try_recv() {
                Ok((guards, results)) => {
                    self.rx = None;
                    if guards == self.watched {
                        self.results = results;
                        self.checked = Some(Instant::now());
                    }
                }
                Err(mpsc::TryRecvError::Disconnected) => {
                    self.rx = None;
                    self.results.clear();
                    self.checked = Some(Instant::now());
                }
                Err(mpsc::TryRecvError::Empty) => {}
            }
        }
        if self.rx.is_none()
            && !self.watched.is_empty()
            && self
                .checked
                .is_none_or(|t| t.elapsed() >= Duration::from_secs(5))
        {
            let guards = self.watched.clone();
            let (tx, rx) = mpsc::channel();
            self.rx = Some(rx);
            std::thread::spawn(move || {
                let results = guards
                    .iter()
                    .map(|g| {
                        (
                            g.clone(),
                            verify(std::slice::from_ref(g), &AtomicBool::new(false))
                                .map_err(|e| format!("{e:#}")),
                        )
                    })
                    .collect();
                let _ = tx.send((guards, results));
            });
        }
    }
    pub fn problem(&self, guards: &[Guard]) -> Option<String> {
        if self
            .checked
            .is_none_or(|t| t.elapsed() > Duration::from_secs(20))
        {
            return Some("Checking source drives…".into());
        }
        guards.iter().find_map(|g| match self.results.get(g) {
            Some(Ok(())) => None,
            Some(Err(e)) => Some(e.clone()),
            None => Some("Checking source drives…".into()),
        })
    }
    pub fn invalidate(&mut self) {
        self.results.clear();
        self.checked = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn sandbox_udev_identity_requires_unique_matching_device_and_filesystem() {
        let dir = tempfile::tempdir().unwrap();
        let record = "N:dm-0\nS:mapper/backup\nE:ID_FS_TYPE=btrfs\nE:ID_FS_UUID=expected-uuid\n";
        std::fs::write(dir.path().join("b253:0"), record).unwrap();
        assert_eq!(
            udev_uuid(dir.path(), "/dev/mapper/backup[/@home]", "btrfs").unwrap(),
            "expected-uuid"
        );
        assert!(udev_uuid(dir.path(), "/dev/mapper/other", "btrfs").is_err());
        assert!(udev_uuid(dir.path(), "/dev/mapper/backup", "ext4").is_err());
        std::fs::write(dir.path().join("b253:1"), record).unwrap();
        assert!(udev_uuid(dir.path(), "/dev/mapper/backup", "btrfs").is_err());
        std::fs::remove_file(dir.path().join("b253:0")).unwrap();
        std::fs::remove_file(dir.path().join("b253:1")).unwrap();
        assert!(udev_uuid(dir.path(), "/dev/mapper/backup", "btrfs").is_err());
    }
    #[test]
    fn missing_folder_uses_existing_ancestor_without_changing_expected_identity() {
        let temp = tempfile::tempdir().unwrap();
        let missing = temp.path().join("removed/child");
        assert_eq!(existing_ancestor(&missing).unwrap(), temp.path());
        let report = serde_json::json!({"filesystems":[{"target":"/", "uuid":"expected", "fstype":"ext4", "fsroot":"/"}]}).to_string();
        assert_eq!(parse(&missing, &report).unwrap().folder, missing);
    }
    fn identity(target: &str, uuid: &str, root: &str) -> Guard {
        parse(Path::new("/media/photos/Album"), &serde_json::json!({"filesystems":[{"target":target,"uuid":uuid,"fstype":"ext4","fsroot":root}]}).to_string()).unwrap()
    }
    #[test]
    fn empty_mount_directory_on_parent_and_wrong_disk_are_rejected() {
        let expected = identity("/media/photos", "photos-uuid", "/");
        assert!(matches(&expected, &expected).is_ok());
        assert!(matches(&expected, &identity("/", "system-uuid", "/")).is_err());
        assert!(matches(&expected, &identity("/media/photos", "wrong-uuid", "/")).is_err());
        assert!(
            matches(
                &expected,
                &identity("/media/photos", "photos-uuid", "/other-subvolume")
            )
            .is_err()
        );
    }
    #[test]
    fn unavailable_identity_and_incomplete_coverage_fail_closed() {
        assert!(parse(Path::new("/tmp"), r#"{"filesystems":[]}"#).is_err());
        assert!(
            parse(
                Path::new("/tmp"),
                r#"{"filesystems":[{"target":"/tmp","uuid":null,"fstype":"tmpfs","fsroot":"/"}]}"#
            )
            .is_err()
        );
        let guard = identity("/media/photos", "photos-uuid", "/");
        assert!(
            coverage(
                std::slice::from_ref(&guard),
                std::slice::from_ref(&guard.folder)
            )
            .is_ok()
        );
        assert!(coverage(&[guard], &[PathBuf::from("/changed")]).is_err());
        assert!(coverage(&[], &[]).is_err());
    }
    #[test]
    fn unknown_and_stale_monitor_results_never_allow_dispatch() {
        let guard = identity("/media/photos", "photos-uuid", "/");
        let mut monitor = Monitor::default();
        assert!(monitor.problem(std::slice::from_ref(&guard)).is_some());
        monitor.results.insert(guard.clone(), Ok(()));
        monitor.checked = Some(Instant::now());
        assert!(monitor.problem(std::slice::from_ref(&guard)).is_none());
        monitor.invalidate();
        assert!(monitor.problem(&[guard]).is_some());
    }
}

/// A source change is a failed/incomplete run, not a user cancellation. A
/// snapshot may already exist and must remain available for inspection.
#[derive(Debug)]
pub struct ChangedDuringBackup(String);
impl std::fmt::Display for ChangedDuringBackup {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "Source drive changed or could not be verified during backup. The backup was stopped and must not be treated as complete. Inspect any saved snapshot before retrying. {}",
            self.0
        )
    }
}
impl std::error::Error for ChangedDuringBackup {}

pub fn during_backup<T>(
    guards: &[Guard],
    cancel: &AtomicBool,
    run: impl FnOnce() -> Result<T>,
) -> Result<T> {
    if guards.is_empty() {
        return run();
    }
    let stopped = AtomicBool::new(false);
    let failure = std::sync::Mutex::new(None);
    std::thread::scope(|scope| {
        let monitor = scope.spawn(|| {
            while !stopped.load(std::sync::atomic::Ordering::Relaxed) {
                if let Err(error) = verify(guards, &stopped) {
                    if !stopped.load(std::sync::atomic::Ordering::Relaxed) {
                        *failure.lock().unwrap() =
                            Some(format!("{error:#}").replace(". The backup has not started", ""));
                        cancel.store(true, std::sync::atomic::Ordering::Relaxed);
                    }
                    break;
                }
                std::thread::park_timeout(Duration::from_secs(1));
            }
        });
        struct StopMonitor<'a>(&'a AtomicBool, std::thread::Thread);
        impl Drop for StopMonitor<'_> {
            fn drop(&mut self) {
                self.0.store(true, std::sync::atomic::Ordering::Relaxed);
                self.1.unpark();
            }
        }
        let stop_monitor = StopMonitor(&stopped, monitor.thread().clone());
        let result = run();
        drop(stop_monitor);
        if monitor.join().is_err() {
            return Err(
                ChangedDuringBackup("Source monitoring stopped unexpectedly".into()).into(),
            );
        }
        if let Some(reason) = failure.lock().unwrap().take() {
            return Err(ChangedDuringBackup(reason).into());
        }
        if result.is_ok() && !cancel.load(std::sync::atomic::Ordering::Relaxed) {
            verify(guards, cancel).map_err(|error| {
                ChangedDuringBackup(
                    format!("{error:#}").replace(". The backup has not started", ""),
                )
            })?;
        }
        result
    })
}
