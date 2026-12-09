//! Runs rclone bisync for one synced folder and turns its output into states
//! Vaultbox can act on. Every run keeps overwritten and deleted files in a dated
//! safety folder; conflicts keep the newer copy under the original name and the
//! older one as name.conflictN.ext.
use crate::{
    operations::Runtime,
    process,
    sync_pairs::{Locations, Pair, SAFETY_DAYS, SAFETY_FOLDER, parse_stamp, utc_stamp},
};
use anyhow::{Context, Result, bail, ensure};
use std::{
    collections::BTreeMap,
    fs,
    io::Write,
    os::unix::fs::PermissionsExt,
    path::PathBuf,
    process::Command,
    sync::{Arc, Mutex, atomic::AtomicBool},
    time::Duration,
};

const LIST_TIMEOUT: Duration = Duration::from_secs(600);
const SYNC_TIMEOUT: Duration = Duration::from_secs(6 * 3600);

/// What the first sync would do. Files in `differ` exist on both sides with
/// different size or time: the newer copy keeps the name and the older one is
/// kept as a visible conflict copy.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Preview {
    pub to_cloud: Vec<String>,
    pub to_local: Vec<String>,
    pub differ: Vec<String>,
    pub same: usize,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Outcome {
    /// Finished. `changes` counts detected changes on both sides.
    Synced {
        changes: u32,
        conflicts: u32,
    },
    /// A safety stop: too many deletes, or every file changed. Needs the user.
    NeedsReview(String),
    /// Sync records are missing or unusable; a reviewed first sync is needed.
    NeedsFirstSync(String),
    /// Temporary: the storage is unreachable or another run holds the lock.
    Waiting(String),
    Failed(String),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Side {
    Local,
    Cloud,
}

/// One change a reviewed forced run would apply, for the review screen.
#[derive(Clone, Debug, PartialEq)]
pub struct Pending {
    /// Where the change was detected.
    pub side: Side,
    pub kind: &'static str,
    pub path: String,
}

#[derive(Clone, Copy, Debug)]
struct Entry {
    size: i64,
    modified: f64,
}

pub struct Engine<'a> {
    pub runtime: Runtime<'a>,
    pub pair: &'a Pair,
    pub places: &'a Locations,
}

impl Engine<'_> {
    fn local(&self) -> String {
        self.pair.local.to_string_lossy().into_owned()
    }
    fn remote(&self) -> Result<String> {
        self.runtime.remote(&self.pair.remote_path)
    }
    fn remote_safety_root(&self) -> Result<String> {
        self.runtime
            .remote(&format!("{SAFETY_FOLDER}/{}", self.pair.id))
    }
    fn workdir(&self) -> PathBuf {
        self.places.workdir(&self.pair.id)
    }
    fn filters_file(&self) -> PathBuf {
        self.workdir().join("filters.txt")
    }

    /// Creates the private work folder and writes the current filter file.
    fn prepare(&self) -> Result<PathBuf> {
        let workdir = self.workdir();
        fs::create_dir_all(&workdir)?;
        fs::set_permissions(&workdir, fs::Permissions::from_mode(0o700))?;
        let path = self.filters_file();
        let text = self.pair.filters();
        if fs::read_to_string(&path).ok().as_deref() != Some(text.as_str()) {
            let mut temp = tempfile::NamedTempFile::new_in(&workdir)?;
            temp.write_all(text.as_bytes())?;
            temp.as_file().sync_all()?;
            temp.persist(&path)?;
        }
        Ok(path)
    }

    fn list(
        &self,
        target: &str,
        filters: &PathBuf,
        cancel: &AtomicBool,
    ) -> Result<Option<BTreeMap<String, Entry>>> {
        let mut cmd = self.runtime.rclone("lsjson");
        cmd.args(["-R", "--files-only", "--no-mimetype", "--filter-from"])
            .arg(filters)
            .args(["--", target]);
        let text = match process::capture(&mut cmd, LIST_TIMEOUT, cancel) {
            Ok(text) => text,
            Err(e)
                if e.downcast_ref::<process::Failure>()
                    .is_some_and(|f| matches!(f.code, Some(3 | 4))) =>
            {
                return Ok(None);
            }
            Err(e) => return Err(e),
        };
        let items: Vec<serde_json::Value> =
            serde_json::from_str(&text).context("Unexpected listing from rclone")?;
        let mut out = BTreeMap::new();
        for item in items {
            let path = item["Path"]
                .as_str()
                .context("Listing entry without a path")?;
            let size = item["Size"].as_i64().unwrap_or(-1);
            let modified = item["ModTime"]
                .as_str()
                .and_then(rfc3339)
                .context("Listing entry without a valid time")?;
            out.insert(path.to_string(), Entry { size, modified });
        }
        Ok(Some(out))
    }

    fn listings(
        &self,
        cancel: &AtomicBool,
    ) -> Result<(BTreeMap<String, Entry>, BTreeMap<String, Entry>)> {
        let filters = self.prepare()?;
        let local = self
            .list(&self.local(), &filters, cancel)?
            .context("The local folder is missing")?;
        let cloud = self
            .list(&self.remote()?, &filters, cancel)?
            .unwrap_or_default();
        Ok((local, cloud))
    }

    /// Read-only comparison for the first-sync review. Size and time are
    /// compared like bisync does; times within one second count as equal
    /// because some storages keep only whole seconds.
    pub fn preview(&self, cancel: &AtomicBool) -> Result<Preview> {
        let (local, cloud) = self.listings(cancel)?;
        Ok(compare(&local, &cloud))
    }

    /// The reviewed first sync. Refuses if anything changed since `reviewed`.
    /// For each file that differs, the older copy is kept as a visible
    /// conflict copy before bisync resyncs with the newer copy winning.
    pub fn first_sync(&self, reviewed: &Preview, now: u64, cancel: &AtomicBool) -> Result<Outcome> {
        let (local, cloud) = self.listings(cancel)?;
        ensure!(
            compare(&local, &cloud) == *reviewed,
            "Files changed since the preview. Review the first sync again."
        );
        let remote = self.remote()?;
        for path in &reviewed.differ {
            let (l, c) = (local[path], cloud[path]);
            let (base, taken) = if l.modified < c.modified {
                (self.local(), &local)
            } else {
                (remote.clone(), &cloud)
            };
            let name = free_conflict_name(path, |candidate| {
                taken.contains_key(candidate)
                    || local.contains_key(candidate)
                    || cloud.contains_key(candidate)
            });
            let mut cmd = self.runtime.rclone("copyto");
            cmd.args(["--", &join(&base, path), &join(&base, &name)]);
            process::run(&mut cmd, LIST_TIMEOUT, cancel, |_| {})
                .with_context(|| format!("Cannot keep the older copy of {path}"))?;
        }
        // bisync refuses a missing folder; the reviewed first sync creates it.
        let mut cmd = self.runtime.rclone("mkdir");
        cmd.args(["--", &remote]);
        process::run(&mut cmd, LIST_TIMEOUT, cancel, |_| {})
            .context("Cannot create the folder on the storage")?;
        Ok(self.bisync(&["--resync", "--resync-mode", "newer"], now, cancel))
    }

    /// A normal run. `reviewed_force` bypasses bisync's safety stops and must
    /// only be set after the user reviewed [`Engine::pending`].
    pub fn sync(&self, reviewed_force: bool, now: u64, cancel: &AtomicBool) -> Outcome {
        if self.pair.needs_first_sync() {
            return Outcome::NeedsFirstSync("Review the first sync before syncing".into());
        }
        let extra: &[&str] = if reviewed_force { &["--force"] } else { &[] };
        self.bisync(extra, now, cancel)
    }

    /// What a forced run would change, without changing anything.
    pub fn pending(&self, now: u64, cancel: &AtomicBool) -> Result<Vec<Pending>> {
        let lines = Arc::new(Mutex::new(Vec::new()));
        let mut cmd = self.command(&["--dry-run", "--force"], now)?;
        let sink = lines.clone();
        let result = process::run(&mut cmd, SYNC_TIMEOUT, cancel, move |line| {
            sink.lock().unwrap().push(line);
        });
        let lines = lines.lock().unwrap().clone();
        if let Err(e) = result {
            bail!(
                "Cannot list the pending changes: {}",
                last_error(&lines).unwrap_or(e.to_string())
            );
        }
        Ok(lines.iter().filter_map(|l| parse_pending(l)).collect())
    }

    fn command(&self, extra: &[&str], now: u64) -> Result<Command> {
        let filters = self.prepare()?;
        let stamp = utc_stamp(now);
        let mut cmd = self.runtime.rclone("bisync");
        cmd.arg("--workdir")
            .arg(self.workdir())
            .arg("--filters-file")
            .arg(filters)
            .args([
                "--resilient",
                "--recover",
                "--create-empty-src-dirs",
                "--max-lock",
                "15m",
                "--conflict-resolve",
                "newer",
                "--conflict-loser",
                "num",
                "--conflict-suffix",
                "conflict",
                "--suffix-keep-extension",
                "--color",
                "NEVER",
                // Not -v: cloud_store pins RCLONE_LOG_LEVEL=NOTICE for every
                // rclone call, and rclone refuses -v together with a log
                // level. A flag overrides the variable; classify() and the
                // review list need bisync's INFO lines.
                "--log-level",
                "INFO",
            ])
            .arg("--backup-dir1")
            .arg(self.places.safety_dir(&self.pair.id).join(&stamp))
            .arg("--backup-dir2")
            .arg(format!("{}/{stamp}", self.remote_safety_root()?))
            .args(extra)
            .args(["--", &self.local(), &self.remote()?]);
        Ok(cmd)
    }

    fn bisync(&self, extra: &[&str], now: u64, cancel: &AtomicBool) -> Outcome {
        let mut cmd = match self.command(extra, now) {
            Ok(cmd) => cmd,
            Err(e) => return Outcome::Failed(e.to_string()),
        };
        let lines = Arc::new(Mutex::new(Vec::new()));
        let sink = lines.clone();
        let result = process::run(&mut cmd, SYNC_TIMEOUT, cancel, move |line| {
            sink.lock().unwrap().push(line);
        });
        let lines = lines.lock().unwrap().clone();
        classify(&lines, result.err().map(|e| e.to_string()))
    }

    /// Removes this pair's safety copies older than [`SAFETY_DAYS`], locally
    /// and on the storage. Only folders named by [`utc_stamp`] are touched.
    pub fn clean_safety(&self, now: u64, cancel: &AtomicBool) -> Result<usize> {
        let cutoff = now.saturating_sub(SAFETY_DAYS * 86400);
        let mut removed = 0;
        if let Ok(entries) = fs::read_dir(self.places.safety_dir(&self.pair.id)) {
            for entry in entries.flatten() {
                let name = entry.file_name().to_string_lossy().into_owned();
                if parse_stamp(&name).is_some_and(|t| t < cutoff)
                    && entry.file_type().is_ok_and(|t| t.is_dir())
                {
                    fs::remove_dir_all(entry.path())?;
                    removed += 1;
                }
            }
        }
        let root = self.remote_safety_root()?;
        let mut cmd = self.runtime.rclone("lsf");
        cmd.args(["--dirs-only", "--", &root]);
        let listing = match process::capture(&mut cmd, LIST_TIMEOUT, cancel) {
            Ok(text) => text,
            Err(e)
                if e.downcast_ref::<process::Failure>()
                    .is_some_and(|f| matches!(f.code, Some(3 | 4))) =>
            {
                return Ok(removed);
            }
            Err(e) => return Err(e),
        };
        for name in listing.lines().map(|l| l.trim_end_matches('/')) {
            if parse_stamp(name).is_some_and(|t| t < cutoff) {
                let mut cmd = self.runtime.rclone("purge");
                cmd.args(["--", &format!("{root}/{name}")]);
                process::run(&mut cmd, LIST_TIMEOUT, cancel, |_| {})?;
                removed += 1;
            }
        }
        Ok(removed)
    }
}

fn join(base: &str, path: &str) -> String {
    if base.ends_with(':') || base.ends_with('/') {
        format!("{base}{path}")
    } else {
        format!("{base}/{path}")
    }
}

fn compare(local: &BTreeMap<String, Entry>, cloud: &BTreeMap<String, Entry>) -> Preview {
    let mut preview = Preview::default();
    for (path, l) in local {
        match cloud.get(path) {
            None => preview.to_cloud.push(path.clone()),
            Some(c) if c.size == l.size && (c.modified - l.modified).abs() < 1.0 => {
                preview.same += 1
            }
            Some(_) => preview.differ.push(path.clone()),
        }
    }
    preview.to_local = cloud
        .keys()
        .filter(|p| !local.contains_key(*p))
        .cloned()
        .collect();
    preview
}

/// note.md -> note.conflict1.md (next free number); README -> README.conflict1.
fn free_conflict_name(path: &str, taken: impl Fn(&str) -> bool) -> String {
    let (dir, file) = match path.rfind('/') {
        Some(i) => (&path[..=i], &path[i + 1..]),
        None => ("", path),
    };
    let (stem, ext) = match file.rfind('.') {
        Some(i) if i > 0 => (&file[..i], &file[i..]),
        _ => (file, ""),
    };
    (1..)
        .map(|n| format!("{dir}{stem}.conflict{n}{ext}"))
        .find(|candidate| !taken(candidate))
        .expect("an unused conflict name exists")
}

/// RFC 3339 time as fractional Unix seconds.
fn rfc3339(text: &str) -> Option<f64> {
    let (date, time) = text.split_once('T')?;
    let mut date_parts = date.split('-');
    let (y, m, d) = (date_parts.next()?, date_parts.next()?, date_parts.next()?);
    let (clock, offset) = if let Some(clock) = time.strip_suffix('Z') {
        (clock, 0i64)
    } else {
        let i = time.rfind(['+', '-'])?;
        let (clock, zone) = time.split_at(i);
        let sign = if zone.starts_with('-') { -1 } else { 1 };
        let (hh, mm) = zone[1..].split_once(':')?;
        (
            clock,
            sign * (hh.parse::<i64>().ok()? * 3600 + mm.parse::<i64>().ok()? * 60),
        )
    };
    let (whole, fraction) = clock.split_once('.').unwrap_or((clock, "0"));
    let hms: String = whole.split(':').collect();
    let secs = parse_stamp(&format!("{y:0>4}{m:0>2}{d:0>2}T{hms}Z"))? as f64;
    let fraction: f64 = format!("0.{fraction}").parse().ok()?;
    Some(secs + fraction - offset as f64)
}

fn strip_time(line: &str) -> &str {
    // "2026/12/09 17:12:45 NOTICE: ..." -> "NOTICE: ..."
    let bytes = line.as_bytes();
    if bytes.len() > 20 && bytes[4] == b'/' && bytes[10] == b' ' && bytes[13] == b':' {
        &line[20..]
    } else {
        line
    }
}

fn last_error(lines: &[String]) -> Option<String> {
    lines
        .iter()
        .rev()
        .map(|l| strip_time(l))
        .find(|l| l.starts_with("ERROR") || l.contains("Failed to bisync"))
        .map(|l| {
            l.split_once(": ")
                .map_or(l, |(_, rest)| rest)
                .trim()
                .to_string()
        })
}

fn parse_pending(line: &str) -> Option<Pending> {
    let line = strip_time(line);
    let body = line.split_once(": - ")?.1;
    let side = if body.starts_with("Path1") {
        Side::Local
    } else if body.starts_with("Path2") {
        Side::Cloud
    } else {
        return None;
    };
    let kind = if body.contains("File was deleted") {
        "deleted"
    } else if body.contains("File is new") {
        "new"
    } else if body.contains("File changed") {
        "changed"
    } else {
        return None;
    };
    let path = body.rsplit_once(" - ")?.1.trim().to_string();
    Some(Pending { side, kind, path })
}

const UNREACHABLE: &[&str] = &[
    "connection refused",
    "no such host",
    "i/o timeout",
    "network is unreachable",
    "dial tcp",
    "couldn't connect",
    "context deadline exceeded",
    "tls handshake timeout",
    "connection reset",
    "temporary failure in name resolution",
    "no route to host",
    "ssh: handshake failed",
    "operation timed out",
];

/// Turns bisync output into an [`Outcome`]. Safety stops are checked before
/// anything else so they are never mistaken for temporary failures.
fn classify(lines: &[String], error: Option<String>) -> Outcome {
    let text = lines.join("\n");
    let lower = text.to_lowercase();
    let detail = || {
        last_error(lines)
            .or_else(|| error.clone())
            .unwrap_or_default()
    };
    if lower.contains("safety abort: too many deletes") {
        return Outcome::NeedsReview(
            "Stopped: this sync would delete more than half of the files. Review the changes before continuing.".into(),
        );
    }
    if lower.contains("safety abort: all files were changed") {
        return Outcome::NeedsReview(
            "Stopped: every file changed since the last sync. Review the changes before continuing.".into(),
        );
    }
    if error.is_none() && lower.contains("bisync successful") {
        let changes = lines
            .iter()
            .filter_map(|l| {
                let l = strip_time(l);
                let rest = l.split_once("Path1:").or_else(|| l.split_once("Path2:"))?.1;
                rest.split_whitespace()
                    .next()?
                    .parse::<u32>()
                    .ok()
                    .filter(|_| rest.contains("changes"))
            })
            .sum();
        let conflicts = lines
            .iter()
            .filter(|l| l.contains("New or changed in both paths"))
            .count() as u32;
        return Outcome::Synced { changes, conflicts };
    }
    if let Some(error) = &error
        && (error.contains("cancelled by you") || error.contains("operation timed out"))
    {
        return Outcome::Waiting(
            "The sync was stopped before it finished; it will run again.".into(),
        );
    }
    if lower.contains("must run --resync")
        || lower.contains("cannot find prior path1 or path2 listings")
        || lower.contains("bisync critical error")
    {
        return Outcome::NeedsFirstSync(
            "Vaultbox's sync records for this folder are missing or damaged. Review a new first sync; nothing was changed.".into(),
        );
    }
    if lower.contains("prior lock file found") {
        return Outcome::Waiting("Another sync of this folder is still finishing.".into());
    }
    if UNREACHABLE.iter().any(|p| lower.contains(p))
        || error
            .as_deref()
            .is_some_and(|e| UNREACHABLE.iter().any(|p| e.to_lowercase().contains(p)))
    {
        return Outcome::Waiting("The storage cannot be reached right now.".into());
    }
    Outcome::Failed(detail())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sync_pairs::{Established, tests::pair};
    use std::path::Path;
    use vaultbox::Config;

    struct Fixture {
        _dir: tempfile::TempDir,
        root: PathBuf,
        local: PathBuf,
        cloud: PathBuf,
        rclone_config: PathBuf,
        config: Config,
        places: Locations,
        pair: Pair,
    }
    impl Fixture {
        fn new() -> Self {
            let dir = tempfile::tempdir().unwrap();
            let root = fs::canonicalize(dir.path()).unwrap();
            let local = root.join("Minni");
            let storage = root.join("storage");
            fs::create_dir_all(&local).unwrap();
            fs::create_dir_all(&storage).unwrap();
            let rclone_config = root.join("rclone.conf");
            fs::write(&rclone_config, "[fixture]\ntype = local\n").unwrap();
            let mut config = Config::defaults(&root);
            config.vault_remote = format!("fixture:{}", storage.display());
            let places = Locations {
                state: root.join("state/vaultbox/sync"),
                safety: root.join("data/vaultbox/sync-safety"),
            };
            let mut pair = pair(&root, "minni", &local, "Minni");
            pair.config = config.clone();
            Self {
                cloud: storage.join("Minni"),
                _dir: dir,
                root,
                local,
                rclone_config,
                config,
                places,
                pair,
            }
        }
        fn engine(&self) -> Engine<'_> {
            Engine {
                runtime: Runtime {
                    config: &self.config,
                    password: "",
                    rclone_config: Some(&self.rclone_config),
                },
                pair: &self.pair,
                places: &self.places,
            }
        }
        fn establish(&mut self, now: u64) {
            let preview = self.engine().preview(&AtomicBool::new(false)).unwrap();
            let outcome = self
                .engine()
                .first_sync(&preview, now, &AtomicBool::new(false))
                .unwrap();
            assert!(matches!(outcome, Outcome::Synced { .. }), "{outcome:?}");
            self.pair.established = Some(Established {
                filters_sha256: self.pair.filters_sha256(),
                at: now,
            });
        }
        fn sync(&self, now: u64) -> Outcome {
            self.engine().sync(false, now, &AtomicBool::new(false))
        }
    }

    fn write(path: &Path, text: &str) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    }
    fn read(path: &Path) -> String {
        fs::read_to_string(path).unwrap()
    }
    /// Makes `path` look `secs` seconds older, so newer/older is deterministic.
    fn age(path: &Path, secs: u64) {
        let file = fs::File::options().write(true).open(path).unwrap();
        let time = std::time::SystemTime::now() - Duration::from_secs(secs);
        file.set_modified(time).unwrap();
    }
    fn files(root: &Path) -> Vec<String> {
        let mut out = vec![];
        let mut stack = vec![root.to_path_buf()];
        while let Some(dir) = stack.pop() {
            for e in fs::read_dir(dir).into_iter().flatten().flatten() {
                if e.file_type().unwrap().is_dir() {
                    stack.push(e.path());
                } else {
                    out.push(e.path().strip_prefix(root).unwrap().display().to_string());
                }
            }
        }
        out.sort();
        out
    }

    #[test]
    fn bisync_runs_with_the_log_level_the_credential_store_sets() {
        // In use, cloud_store pins RCLONE_LOG_LEVEL=NOTICE on every rclone
        // call. Fixtures have no credential store, so set it here: bisync
        // must still start and still print the INFO lines it is judged by.
        let f = Fixture::new();
        write(&f.local.join("a.md"), "a");
        fs::create_dir_all(&f.cloud).unwrap();
        let mut cmd = f.engine().command(&["--resync", "--dry-run"], 1).unwrap();
        cmd.env("RCLONE_LOG_LEVEL", "NOTICE");
        let output = cmd.output().unwrap();
        let log = String::from_utf8_lossy(&output.stderr);
        assert!(output.status.success(), "{log}");
        assert!(!log.contains("Can't set"), "{log}");
        assert!(log.contains("INFO"), "INFO lines are needed: {log}");
    }

    #[test]
    fn helpers_parse_times_names_and_output() {
        assert_eq!(rfc3339("1970-01-01T00:00:01Z"), Some(1.0));
        assert_eq!(rfc3339("1970-01-01T01:00:01.5+01:00"), Some(1.5));
        assert_eq!(rfc3339("1970-01-01T00:00:00-00:30"), Some(1800.0));
        assert_eq!(
            free_conflict_name("notes/a.md", |_| false),
            "notes/a.conflict1.md"
        );
        assert_eq!(
            free_conflict_name("notes/a.md", |c| c == "notes/a.conflict1.md"),
            "notes/a.conflict2.md"
        );
        assert_eq!(free_conflict_name("README", |_| false), "README.conflict1");
        assert_eq!(
            free_conflict_name(".hidden", |_| false),
            ".hidden.conflict1"
        );
        let p = parse_pending("2026/12/09 17:12:45 NOTICE: - Path1             File was deleted          - notes/a.md").unwrap();
        assert_eq!(
            (p.side, p.kind, p.path.as_str()),
            (Side::Local, "deleted", "notes/a.md")
        );
        let lines = |s: &str| s.lines().map(String::from).collect::<Vec<_>>();
        assert!(matches!(
            classify(
                &lines(
                    "ERROR : Failed to bisync: dial tcp 1.2.3.4:23: connect: connection refused"
                ),
                Some("x".into())
            ),
            Outcome::Waiting(_)
        ));
        assert!(matches!(
            classify(
                &lines("ERROR : Safety abort: too many deletes (>50%, 12 of 14)\ndial tcp"),
                Some("x".into())
            ),
            Outcome::NeedsReview(_)
        ));
        assert!(
            matches!(classify(&lines("ERROR : something odd"), Some("x".into())), Outcome::Failed(d) if d == "something odd")
        );
    }

    #[test]
    fn first_sync_previews_and_keeps_both_versions_of_differing_files() {
        let mut f = Fixture::new();
        write(&f.local.join("notes/local-only.md"), "L");
        write(&f.cloud.join("notes/cloud-only.md"), "C");
        write(&f.local.join("notes/same.md"), "S");
        write(&f.cloud.join("notes/same.md"), "S");
        let mtime = fs::metadata(f.local.join("notes/same.md"))
            .unwrap()
            .modified()
            .unwrap();
        fs::File::options()
            .write(true)
            .open(f.cloud.join("notes/same.md"))
            .unwrap()
            .set_modified(mtime)
            .unwrap();
        write(&f.local.join("notes/both.md"), "LOCAL OLDER");
        age(&f.local.join("notes/both.md"), 3600);
        write(&f.cloud.join("notes/both.md"), "CLOUD NEWER");
        write(&f.local.join("notes/draft.md.tmp"), "half-saved");
        let preview = f.engine().preview(&AtomicBool::new(false)).unwrap();
        assert_eq!(preview.to_cloud, vec!["notes/local-only.md"]);
        assert_eq!(preview.to_local, vec!["notes/cloud-only.md"]);
        assert_eq!(preview.differ, vec!["notes/both.md"]);
        assert_eq!(preview.same, 1);
        assert!(
            files(&f.cloud).iter().all(|p| p != "notes/local-only.md"),
            "preview is read-only"
        );

        // Anything changing after the review makes the first sync refuse.
        write(&f.local.join("notes/late.md"), "new");
        assert!(
            f.engine()
                .first_sync(&preview, 1_765_200_000, &AtomicBool::new(false))
                .is_err()
        );
        fs::remove_file(f.local.join("notes/late.md")).unwrap();

        f.establish(1_765_200_000);
        for side in [&f.local, &f.cloud] {
            assert_eq!(read(&side.join("notes/both.md")), "CLOUD NEWER");
            assert_eq!(read(&side.join("notes/both.conflict1.md")), "LOCAL OLDER");
            assert_eq!(read(&side.join("notes/local-only.md")), "L");
            assert_eq!(read(&side.join("notes/cloud-only.md")), "C");
        }
        assert!(
            !f.cloud.join("notes/draft.md.tmp").exists(),
            "temp files never sync"
        );
    }

    #[test]
    fn two_way_changes_and_conflicts_keep_the_original_name() {
        let mut f = Fixture::new();
        for name in ["a", "b", "c", "d"] {
            write(&f.local.join(format!("notes/{name}.md")), name);
        }
        f.establish(1_765_200_000);
        write(&f.local.join("notes/new-here.md"), "here");
        write(&f.cloud.join("notes/new-there.md"), "there");
        write(&f.local.join("notes/a.md"), "LOCAL EDIT (older)");
        age(&f.local.join("notes/a.md"), 120);
        write(&f.cloud.join("notes/a.md"), "CLOUD EDIT (newer)");
        write(&f.local.join("images/pic.png.tmp"), "partial");
        let outcome = f.sync(1_765_200_300);
        assert!(
            matches!(outcome, Outcome::Synced { conflicts: 1, changes } if changes >= 3),
            "{outcome:?}"
        );
        for side in [&f.local, &f.cloud] {
            assert_eq!(
                read(&side.join("notes/a.md")),
                "CLOUD EDIT (newer)",
                "original name survives"
            );
            assert_eq!(
                read(&side.join("notes/a.conflict1.md")),
                "LOCAL EDIT (older)"
            );
            assert_eq!(read(&side.join("notes/new-here.md")), "here");
            assert_eq!(read(&side.join("notes/new-there.md")), "there");
        }
        assert!(!f.cloud.join("images/pic.png.tmp").exists());
        // A second conflict never replaces the first conflict copy.
        write(&f.cloud.join("notes/a.md"), "CLOUD AGAIN (older)");
        age(&f.cloud.join("notes/a.md"), 120);
        write(&f.local.join("notes/a.md"), "LOCAL AGAIN (newer)");
        assert!(matches!(
            f.sync(1_765_200_600),
            Outcome::Synced { conflicts: 1, .. }
        ));
        assert_eq!(read(&f.local.join("notes/a.md")), "LOCAL AGAIN (newer)");
        assert_eq!(
            read(&f.local.join("notes/a.conflict1.md")),
            "LOCAL EDIT (older)"
        );
        assert_eq!(
            read(&f.cloud.join("notes/a.conflict2.md")),
            "CLOUD AGAIN (older)"
        );
        assert_eq!(crate::sync_pairs::conflict_copies(&f.local), 2);
        // Nothing changed: a quiet run.
        assert_eq!(
            f.sync(1_765_200_900),
            Outcome::Synced {
                changes: 0,
                conflicts: 0
            }
        );
    }

    #[test]
    fn deletions_and_overwrites_are_kept_in_the_safety_folder_and_cleaned_after_30_days() {
        let mut f = Fixture::new();
        for name in ["a", "b", "c", "d", "e"] {
            write(&f.local.join(format!("notes/{name}.md")), name);
        }
        let t0 = 1_765_200_000;
        f.establish(t0);
        fs::remove_file(f.local.join("notes/a.md")).unwrap();
        write(&f.cloud.join("notes/b.md"), "edited in the cloud");
        assert!(matches!(f.sync(t0 + 60), Outcome::Synced { .. }));
        assert!(!f.cloud.join("notes/a.md").exists());
        assert_eq!(read(&f.local.join("notes/b.md")), "edited in the cloud");
        let remote_safety = f
            .root
            .join("storage")
            .join(SAFETY_FOLDER)
            .join("minni")
            .join(utc_stamp(t0 + 60));
        let local_safety = f.places.safety_dir("minni").join(utc_stamp(t0 + 60));
        assert_eq!(
            read(&remote_safety.join("notes/a.md")),
            "a",
            "deleted file kept in the cloud safety folder"
        );
        assert_eq!(
            read(&local_safety.join("notes/b.md")),
            "b",
            "overwritten file kept locally"
        );
        assert_eq!(
            f.engine()
                .clean_safety(t0 + 29 * 86400, &AtomicBool::new(false))
                .unwrap(),
            0
        );
        assert_eq!(
            f.engine()
                .clean_safety(t0 + 31 * 86400, &AtomicBool::new(false))
                .unwrap(),
            2
        );
        assert!(!remote_safety.exists() && !local_safety.exists());
        assert!(
            f.cloud.join("notes/c.md").exists(),
            "cleanup never touches synced files"
        );
    }

    #[test]
    fn delete_guard_stops_until_reviewed() {
        let mut f = Fixture::new();
        for i in 0..10 {
            write(&f.local.join(format!("notes/{i}.md")), "x");
        }
        f.establish(1_765_200_000);
        for i in 0..8 {
            fs::remove_file(f.local.join(format!("notes/{i}.md"))).unwrap();
        }
        let outcome = f.sync(1_765_200_060);
        assert!(matches!(outcome, Outcome::NeedsReview(_)), "{outcome:?}");
        assert_eq!(files(&f.cloud).len(), 10, "nothing deleted in the cloud");
        assert!(
            matches!(f.sync(1_765_200_120), Outcome::NeedsReview(_)),
            "stays stopped"
        );
        let pending = f
            .engine()
            .pending(1_765_200_180, &AtomicBool::new(false))
            .unwrap();
        assert_eq!(
            pending
                .iter()
                .filter(|p| p.kind == "deleted" && p.side == Side::Local)
                .count(),
            8
        );
        assert_eq!(
            files(&f.cloud).len(),
            10,
            "listing pending changes is a dry run"
        );
        let outcome = f
            .engine()
            .sync(true, 1_765_200_240, &AtomicBool::new(false));
        assert!(matches!(outcome, Outcome::Synced { .. }), "{outcome:?}");
        assert_eq!(files(&f.cloud).len(), 2);
        let safety = f
            .root
            .join("storage")
            .join(SAFETY_FOLDER)
            .join("minni")
            .join(utc_stamp(1_765_200_240));
        assert_eq!(
            files(&safety).len(),
            8,
            "reviewed deletions remain restorable"
        );
    }

    #[test]
    fn unreachable_storage_waits_and_missing_records_need_a_first_sync() {
        let mut f = Fixture::new();
        write(&f.local.join("notes/a.md"), "a");
        write(&f.local.join("notes/b.md"), "b");
        assert!(matches!(f.sync(1), Outcome::NeedsFirstSync(_)));
        f.establish(1_765_200_000);
        fs::remove_dir_all(f.places.workdir("minni")).unwrap();
        let outcome = f.sync(1_765_200_060);
        assert!(matches!(outcome, Outcome::NeedsFirstSync(_)), "{outcome:?}");
        // An HTTPS storage on a closed loopback port behaves like an offline server.
        let port = std::net::TcpListener::bind("127.0.0.1:0")
            .unwrap()
            .local_addr()
            .unwrap()
            .port();
        fs::write(
            &f.rclone_config,
            format!("[fixture]\ntype = local\n[offline]\ntype = webdav\nurl = https://127.0.0.1:{port}/dav\nvendor = other\n"),
        )
        .unwrap();
        f.config.vault_remote = "offline:".into();
        f.pair.config = f.config.clone();
        let outcome = f.sync(1_765_200_120);
        assert!(matches!(outcome, Outcome::Waiting(_)), "{outcome:?}");
        let outcome = f.engine().preview(&AtomicBool::new(false));
        assert!(outcome.is_err(), "preview reports the unreachable storage");
    }
}
