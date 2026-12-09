mod automatic_retention;
use crate::{
    jobs::{Progress, Task},
    process,
};
use anyhow::{Context, Result, ensure};
use serde::Deserialize;
use std::{
    fs,
    io::Write,
    os::unix::fs::DirBuilderExt,
    path::{Path, PathBuf},
    process::Command,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};
use vaultbox::Config;
#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct FileItem {
    pub path: String,
    pub name: String,
    pub size: i64,
    pub is_dir: bool,
    #[serde(default)]
    pub mod_time: String,
}
#[derive(Clone, Debug, Deserialize)]
pub struct Snapshot {
    #[serde(default)]
    pub tags: Vec<String>,
    pub id: String,
    #[serde(default)]
    pub short_id: String,
    pub time: String,
    #[serde(default)]
    pub hostname: String,
    #[serde(default)]
    pub paths: Vec<String>,
}
impl Snapshot {
    pub fn computer_setup(&self) -> bool {
        self.tags
            .iter()
            .any(|tag| tag == crate::computer_recovery::SNAPSHOT_TAG)
    }
}
#[derive(Clone, Debug, Deserialize)]
pub struct SnapshotItem {
    pub path: String,
    #[serde(rename = "type")]
    pub kind: String,
    #[serde(default)]
    pub size: u64,
}
#[derive(Clone, Debug)]
pub struct BackupMatch {
    pub snapshot: String,
    pub item: SnapshotItem,
}

fn backup_matches(text: &str) -> Result<(Vec<BackupMatch>, usize)> {
    #[derive(Deserialize)]
    struct Group {
        snapshot: String,
        #[serde(default)]
        matches: Vec<SnapshotItem>,
    }
    let groups: Vec<Group> =
        serde_json::from_str(text).context("Invalid backup filename search response")?;
    let mut found = Vec::new();
    let mut total = 0usize;
    for group in groups {
        validate_snapshot(&group.snapshot)?;
        for item in group.matches {
            validate_snapshot_path(&item.path)?;
            total = total.saturating_add(1);
            if found.len() < 1000 {
                found.push(BackupMatch {
                    snapshot: group.snapshot.clone(),
                    item,
                });
            }
        }
    }
    Ok((found, total))
}

#[derive(Debug, Deserialize)]
struct StorageSize {
    count: u64,
    bytes: u64,
    // Older rclone releases may omit this; never assume all sizes are known.
    sizeless: Option<u64>,
}
fn repository_stats_report(text: &str, raw: bool) -> Result<String> {
    #[derive(Deserialize)]
    struct Stats {
        total_size: u64,
        snapshots_count: u64,
        total_uncompressed_size: Option<u64>,
    }
    let stats: Stats =
        serde_json::from_str(text).context("Invalid repository statistics response")?;
    let label = if raw {
        "Referenced blob data (restic raw-data)"
    } else {
        "Restore size across selected snapshots (files repeated across snapshots count again)"
    };
    let mut report = format!(
        "{label}: {} / {} ({} bytes), across {} snapshots.",
        vaultbox::capacity::format_bytes(Some(stats.total_size), false),
        vaultbox::capacity::format_bytes(Some(stats.total_size), true),
        stats.total_size,
        stats.snapshots_count
    );
    if raw && let Some(bytes) = stats.total_uncompressed_size {
        report.push_str(&format!(
            " Uncompressed blob data: {} ({bytes} bytes).",
            vaultbox::capacity::format_bytes(Some(bytes), false)
        ));
    }
    Ok(report)
}

fn detailed_report(text: &str) -> Result<String> {
    let items: Vec<FileItem> =
        serde_json::from_str(text).context("Invalid detailed storage listing")?;
    let mut groups = std::collections::BTreeMap::<Option<&str>, (u64, u64, u64)>::new();
    let mut bytes = 0u64;
    let mut unknown = 0u64;
    let mut largest = Vec::new();
    for item in &items {
        validate_path(&item.path)?;
        ensure!(
            !item.is_dir && !item.path.is_empty(),
            "Expected file entries in detailed analysis"
        );
        let group = item.path.split_once('/').map(|(folder, _)| folder);
        let totals = groups.entry(group).or_default();
        totals.1 += 1;
        if item.size < 0 {
            unknown += 1;
            totals.2 += 1;
        } else {
            let size = item.size as u64;
            bytes = bytes
                .checked_add(size)
                .context("Storage size exceeds supported range")?;
            totals.0 = totals
                .0
                .checked_add(size)
                .context("Folder size exceeds supported range")?;
            largest.push(item);
        }
    }
    let mut groups: Vec<_> = groups.into_iter().collect();
    groups.sort_by(|a, b| b.1.0.cmp(&a.1.0).then_with(|| a.0.cmp(&b.0)));
    largest.sort_by(|a, b| b.size.cmp(&a.size).then_with(|| a.path.cmp(&b.path)));
    let mut report = format!(
        "Detailed scan: {} files; {} ({bytes} known bytes); {unknown} files with unknown size.\nLogical file sizes, not quota or physical disk usage. Unknown sizes are excluded from totals and largest-file ranking. Includes Vaultbox trash. Files can change during the scan.\n\nTop-level groups (largest 20 by known bytes):\n",
        items.len(),
        vaultbox::capacity::format_bytes(Some(bytes), false)
    );
    for (folder, (size, count, missing)) in groups.into_iter().take(20) {
        let name = folder
            .map(|s| format!("Folder {s:?}"))
            .unwrap_or_else(|| "Files directly in this folder".into());
        report.push_str(&format!(
            "{name}: {} ({size} bytes) · {count} files · {missing} unknown sizes\n",
            vaultbox::capacity::format_bytes(Some(size), false)
        ));
    }
    report.push_str("\nLargest files (up to 20 with known size):\n");
    for item in largest.into_iter().take(20) {
        report.push_str(&format!(
            "{} ({} bytes) · {:?}\n",
            vaultbox::capacity::format_bytes(Some(item.size as u64), false),
            item.size,
            item.path
        ));
    }
    Ok(report)
}

fn size_report(text: &str) -> Result<String> {
    let size: StorageSize = serde_json::from_str(text).context("Invalid storage-size response")?;
    ensure!(
        size.sizeless.is_none_or(|n| n <= size.count),
        "Invalid unknown-size file count"
    );
    let unknown = match size.sizeless {
        Some(0) => "All listed files reported a size.".into(),
        Some(n) => format!("{n} files have unknown sizes; the total is incomplete."),
        None => {
            "This rclone version did not report unknown-size files; completeness is unverified."
                .into()
        }
    };
    Ok(format!(
        "{} files · {} / {} ({} bytes). {} Logical size of listed files, not provider quota or physical disk usage. Includes Vaultbox trash within this folder. Files can change during a scan.",
        size.count,
        vaultbox::capacity::format_bytes(Some(size.bytes), false),
        vaultbox::capacity::format_bytes(Some(size.bytes), true),
        size.bytes,
        unknown
    ))
}
#[derive(Clone, Debug)]
pub enum Output {
    BackupCompleted {
        detail: String,
        snapshot: Option<String>,
    },
    BackupMatches {
        query: String,
        matches: Vec<BackupMatch>,
        total: usize,
        snapshots: Vec<Snapshot>,
    },
    Retention(crate::retention::Preview),
    Files {
        directory: String,
        items: Vec<FileItem>,
    },
    Comparison(crate::snapshot_compare::Comparison),
    Snapshots(Vec<Snapshot>),
    SnapshotFiles {
        snapshot: String,
        directory: String,
        items: Vec<SnapshotItem>,
    },
    Completed(String),
}
#[derive(Clone, Debug)]
pub enum Update {
    Log(String),
    Progress(Progress),
}
pub struct Runtime<'a> {
    pub config: &'a Config,
    pub password: &'a str,
    pub rclone_config: Option<&'a Path>,
}
impl Runtime<'_> {
    pub(crate) fn rclone(&self, verb: &str) -> Command {
        let mut c = Command::new("rclone");
        c.arg(verb);
        if let Some(path) = self.rclone_config {
            c.arg("--config").arg(path);
        }
        c.args(["--contimeout", "15s", "--timeout", "2m", "--retries", "1"]);
        c
    }
    pub(crate) fn restic(&self) -> Command {
        #[allow(unused_mut)]
        let mut c = crate::repository_access::command(self.config, self.password);
        #[cfg(test)]
        c.arg("--no-cache");
        c
    }

    fn root(&self) -> &str {
        if self.config.vault_enabled {
            &self.config.vault_remote
        } else {
            &self.config.quota_remote
        }
    }
    pub(crate) fn remote(&self, path: &str) -> Result<String> {
        validate_path(path)?;
        let root = self.root();
        ensure!(
            root.contains(':') && !root.starts_with('-'),
            "Invalid provider remote"
        );
        Ok(if root.ends_with(':') || root.ends_with('/') {
            format!("{root}{path}")
        } else if path.is_empty() {
            root.into()
        } else {
            format!("{root}/{path}")
        })
    }
    fn absent(&self, path: &str, cancel: &AtomicBool) -> Result<()> {
        let remote = self.remote(path)?;
        let result = process::capture(
            self.rclone("lsjson").args(["--stat", "--", &remote]),
            Duration::from_secs(90),
            cancel,
        );
        match result {
            Ok(text) => {
                let value: serde_json::Value = serde_json::from_str(&text)?;
                ensure!(
                    value.is_null(),
                    "Destination already exists: {path}. Choose another name; overwrites are disabled."
                );
                Ok(())
            }
            Err(e)
                if e.downcast_ref::<process::Failure>()
                    .is_some_and(|f| matches!(f.code, Some(3 | 4))) =>
            {
                Ok(())
            }
            Err(e) => Err(e.context("Cannot verify that the destination is unused")),
        }
    }
}
pub fn validate_path(path: &str) -> Result<()> {
    ensure!(
        !path.starts_with('/') && !path.contains('\0'),
        "Remote paths must be relative and contain no NUL characters"
    );
    ensure!(
        !path.split('/').any(|p| matches!(p, ".." | ".")),
        "Parent traversal is not allowed"
    );
    Ok(())
}
pub fn child(directory: &str, name: &str) -> Result<String> {
    validate_path(directory)?;
    ensure!(
        !name.is_empty()
            && !name.contains('/')
            && !name.contains('\0')
            && !matches!(name, "." | ".."),
        "Enter a single file or folder name"
    );
    Ok(if directory.is_empty() {
        name.into()
    } else {
        format!("{directory}/{name}")
    })
}
pub fn parent(path: &str) -> String {
    path.rsplit_once('/')
        .map(|(p, _)| p.into())
        .unwrap_or_default()
}
fn validate_snapshot(id: &str) -> Result<()> {
    ensure!(
        (8..=64).contains(&id.len()) && id.bytes().all(|b| b.is_ascii_hexdigit()),
        "Select a specific snapshot ID; 'latest' is not stable enough for a reviewed restore"
    );
    Ok(())
}
pub(crate) fn validate_snapshot_path(path: &str) -> Result<()> {
    ensure!(
        path.starts_with('/')
            && !path.contains('\0')
            && !path.split('/').any(|s| matches!(s, "." | "..")),
        "Snapshot paths must be absolute without parent traversal"
    );
    Ok(())
}
fn literal_glob(path: &str) -> String {
    let mut result = String::new();
    for c in path.chars() {
        if matches!(c, '\\' | '*' | '?' | '[' | ']') {
            result.push('\\');
        }
        result.push(c);
    }
    result
}
/// Enforce the same capabilities for queued, imported and CLI jobs.
fn validate_installation(task: &Task, flatpak: bool) -> Result<()> {
    if flatpak
        && matches!(
            task,
            Task::Backup {
                computer: Some(_),
                ..
            } | Task::ApplyRecovered { .. }
                | Task::UndoRecovery { .. }
                | Task::DeleteRecoveryCopies { .. }
                | Task::OpenPackageInstaller { .. }
                | Task::OpenRecoveredFirefox { .. }
        )
    {
        anyhow::bail!(vaultbox::sandbox::COMPUTER);
    }
    Ok(())
}

/// Read-only preflight for GUI review. Execution still enforces its own
/// no-overwrite guards because local paths may change after review.
pub fn validate_local_task(task: &Task) -> Result<()> {
    validate_installation(task, vaultbox::sandbox::flatpak())?;
    match task {
        Task::Upload { source, .. } => {
            ensure!(
                source.is_absolute()
                    && !source.is_symlink()
                    && (source.is_file() || source.is_dir()),
                "Select an existing local file or folder (not a symbolic link) to upload"
            );
        }
        Task::Download { destination, .. }
        | Task::Restore { destination, .. }
        | Task::RehearseRestore { destination, .. } => {
            ensure!(
                destination.is_absolute(),
                "Choose an absolute destination path"
            );
            ensure!(
                destination.parent().is_some_and(Path::is_dir),
                "Destination parent folder does not exist"
            );
            match fs::symlink_metadata(destination) {
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Err(error) => return Err(error).context("Cannot inspect the destination"),
                Ok(_) => anyhow::bail!(
                    "Destination already exists. Choose a new path; existing files and folders are preserved"
                ),
            }
        }
        _ => {}
    }
    Ok(())
}
fn fresh_directory(path: &Path) -> Result<()> {
    ensure!(path.is_absolute(), "Destination must be absolute");
    ensure!(
        path.parent().is_some_and(Path::is_dir),
        "Destination parent folder does not exist"
    );
    fs::DirBuilder::new()
        .mode(0o700)
        .create(path)
        .with_context(|| {
            format!(
                "Cannot create fresh destination {}. Existing folders are never overwritten.",
                path.display()
            )
        })?;
    Ok(())
}
fn progress(line: &str) -> Option<Progress> {
    let v: serde_json::Value = serde_json::from_str(line).ok()?;
    let stats = v.get("stats").unwrap_or(&v);
    let bytes = stats
        .get("bytes")
        .or_else(|| stats.get("bytes_done"))
        .or_else(|| stats.get("bytes_restored"))
        .and_then(|v| v.as_u64());
    let bytes = match bytes {
        Some(bytes) => bytes,
        None if stats.get("message_type").and_then(|v| v.as_str()) == Some("status") => 0,
        None => return None,
    };
    Some(Progress {
        phase: None,
        files: stats
            .get("files_done")
            .or_else(|| stats.get("files_restored"))
            .and_then(|v| v.as_u64()),
        total_files: stats.get("total_files").and_then(|v| v.as_u64()),
        current_files: stats
            .get("current_files")
            .and_then(|v| v.as_array())
            .map(|paths| {
                paths
                    .iter()
                    .filter_map(|v| v.as_str())
                    .take(8)
                    .map(str::to_owned)
                    .collect()
            })
            .unwrap_or_default(),
        errors: stats
            .get("error_count")
            .and_then(|v| v.as_u64())
            .unwrap_or(0),
        bytes,
        total: stats
            .get("totalBytes")
            .or_else(|| stats.get("total_bytes"))
            .or_else(|| stats.get("bytes_total"))
            .and_then(|v| v.as_u64()),
        speed: stats.get("speed").and_then(|v| v.as_f64()),
        eta: stats
            .get("eta")
            .or_else(|| stats.get("seconds_remaining"))
            .and_then(|v| v.as_f64()),
    })
}
fn backup_summary(line: &str) -> Option<String> {
    let v: serde_json::Value = serde_json::from_str(line).ok()?;
    if v.get("message_type")?.as_str()? != "summary" {
        return None;
    }
    let number = |key: &str| {
        v.get(key)
            .and_then(|v| v.as_u64())
            .map(|n| n.to_string())
            .unwrap_or_else(|| "not reported".into())
    };
    let size =
        |key: &str| vaultbox::capacity::format_bytes(v.get(key).and_then(|v| v.as_u64()), false);
    let snapshot = v
        .get("snapshot_id")
        .and_then(|v| v.as_str())
        .unwrap_or("not reported");
    Some(format!(
        "Backup completed. Snapshot: {snapshot}\nFiles: {} processed · {} new · {} changed · {} unchanged\nData processed: {} · New data reported by restic: {}",
        number("total_files_processed"),
        number("files_new"),
        number("files_changed"),
        number("files_unmodified"),
        size("total_bytes_processed"),
        size("data_added")
    ))
}
fn retention_preview(
    runtime: &Runtime<'_>,
    cancel: &AtomicBool,
    tag: &str,
    policy: &crate::plans::Retention,
) -> Result<crate::retention::Preview> {
    policy.validate()?;
    ensure!(
        tag.starts_with("vaultbox-plan-")
            && tag.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-'),
        "Invalid plan tag"
    );
    let mut cmd = runtime.restic();
    cmd.args([
        "--json",
        "--retry-lock",
        "15s",
        "forget",
        "--dry-run",
        "--tag",
        tag,
    ])
    .args(policy.args());
    let text = process::capture(&mut cmd, Duration::from_secs(180), cancel)?;
    crate::retention::Preview::parse(&text)
}
pub fn execute(
    task: &Task,
    runtime: &Runtime<'_>,
    cancel: &AtomicBool,
    notify: impl Fn(Update) + Send + Sync + 'static,
) -> Result<Output> {
    validate_installation(task, vaultbox::sandbox::flatpak())?;
    vaultbox::repository_location::validate(&runtime.config.repository)?;
    ensure!(
        !cancel.load(Ordering::Relaxed),
        "Job cancelled before starting"
    );
    if runtime.config.destination_drive.is_some() {
        ensure!(
            !matches!(
                task,
                Task::List { .. }
                    | Task::Upload { .. }
                    | Task::Download { .. }
                    | Task::Mkdir { .. }
                    | Task::Rename { .. }
                    | Task::Trash { .. }
                    | Task::Analyze { .. }
            ),
            "Use Backups to browse or restore this encrypted local repository"
        );
    }
    let notify = Arc::new(notify);
    let run = |cmd: &mut Command| -> Result<()> {
        let notify = notify.clone();
        process::run(cmd, Duration::from_secs(86400), cancel, move |line| {
            if let Some(p) = progress(&line) {
                notify(Update::Progress(p));
            } else {
                notify(Update::Log(line));
            }
        })?;
        Ok(())
    };
    let transfer = |verb: &str| {
        let mut c = runtime.rclone(verb);
        c.args([
            "--immutable",
            "--ignore-existing",
            "--checksum",
            "--stats",
            "1s",
            "--stats-log-level",
            "NOTICE",
            "--use-json-log",
        ]);
        c
    };
    match task {
        Task::DeleteRecoveryCopies {
            transaction,
            receipt_hash,
        } => {
            let home = std::env::var_os("HOME")
                .map(PathBuf::from)
                .context("HOME is unavailable")?;
            crate::recovery_apply::management::cleanup(&home, transaction, receipt_hash, cancel)?;
            Ok(Output::Completed("Deleted the reviewed local undo copies. Current files and remote backups were not changed. This recovery can no longer be undone using those copies.".into()))
        }
        Task::OpenPackageInstaller { manager, package } => {
            let args = crate::recovery_apply::catalog::install_command(manager, package)?;
            let mut child = Command::new("xdg-terminal-exec").args(&args)
                .stdin(std::process::Stdio::null()).stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null())
                .spawn().context("Cannot open the package manager terminal. Install/configure xdg-terminal-exec or use your system app manager")?;
            std::thread::spawn(move || {
                let _ = child.wait();
            });
            Ok(Output::Completed(format!(
                "Requested the system package installer for {package}. Review and confirm changes in its terminal. Installation completion is not verified by Vaultbox and package changes are not covered by file undo."
            )))
        }
        Task::OpenRecoveredFirefox { profile } => {
            let home = std::env::var_os("HOME")
                .map(PathBuf::from)
                .context("HOME is unavailable")?;
            crate::recovery_apply::validate_firefox_profile(profile, &home)?;
            let mut child = Command::new("firefox").args(["--no-remote", "--offline", "--profile"]).arg(profile)
                .stdin(std::process::Stdio::null()).stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null()).spawn()
                .context("Cannot launch native Firefox. Install a compatible Firefox version; do not force a profile downgrade")?;
            std::thread::spawn(move || {
                let _ = child.wait();
            });
            Ok(Output::Completed("Requested Firefox with the recovered profile in offline mode. Your default profile was not changed. Verify bookmarks and settings before enabling Sync. Opening the profile may change files; undo protects those later edits.".into()))
        }
        Task::RecoveryHistory { .. } => anyhow::bail!(
            "Recovery history cannot be applied. Compare the recovered files again to review a new plan."
        ),
        Task::ApplyRecovered { plan } => {
            let home = std::env::var_os("HOME")
                .map(PathBuf::from)
                .context("HOME is unavailable")?;
            Ok(Output::Completed(crate::recovery_apply::apply(
                plan,
                &home,
                cancel,
                |status| {
                    notify(Update::Progress(Progress {
                        phase: Some(status.phase.into()),
                        files: Some(status.done as u64),
                        total_files: Some(status.total as u64),
                        current_files: vec![status.path],
                        ..Default::default()
                    }))
                },
            )?))
        }
        Task::UndoRecovery { transaction } => {
            let home = std::env::var_os("HOME")
                .map(PathBuf::from)
                .context("HOME is unavailable")?;
            Ok(Output::Completed(crate::recovery_apply::undo(
                transaction,
                &home,
                cancel,
                |status| {
                    notify(Update::Progress(Progress {
                        phase: Some(status.phase.into()),
                        files: Some(status.done as u64),
                        total_files: Some(status.total as u64),
                        current_files: vec![status.path],
                        ..Default::default()
                    }))
                },
            )?))
        }
        Task::RewritePrune { exclusions } => {
            ensure!(runtime.config.backup_enabled, "Backups are not configured");
            ensure!(runtime.config.excludes.is_file(), "Exclude file is missing");
            ensure!(
                std::fs::read_to_string(&runtime.config.excludes)? == *exclusions,
                "Exclusions changed after confirmation. Review cleanup again; no snapshots were rewritten."
            );
            if vaultbox::mounted(&runtime.config.backup_mount)? {
                run(Command::new("fusermount")
                    .arg("-u")
                    .arg(&runtime.config.backup_mount))?;
            }
            ensure!(
                !vaultbox::mounted(&runtime.config.backup_mount)?,
                "Snapshot mount is still active; cleanup stopped"
            );
            run(runtime
                .restic()
                .arg("rewrite")
                .arg("--exclude-file")
                .arg(&runtime.config.excludes)
                .arg("--forget"))
            .context("Rewrite did not complete; prune was not started")?;
            run(runtime.restic().arg("prune"))
                .context("Rewrite completed, but prune failed. Review the repository before further maintenance")?;
            Ok(Output::Completed(
                "Snapshots rewritten and unreferenced data pruned.".into(),
            ))
        }
        Task::RepositoryStats => {
            ensure!(runtime.config.backup_enabled, "Backups are not configured");
            let mut reports = Vec::new();
            for (mode, raw) in [("restore-size", false), ("raw-data", true)] {
                let text = process::capture(
                    runtime.restic().args(["stats", "--json", "--mode", mode]),
                    Duration::from_secs(86400),
                    cancel,
                )?;
                reports.push(repository_stats_report(&text, raw)?);
            }
            Ok(Output::Completed(format!(
                "{}\n\n{}\n\nUses restic's current snapshot selection (including any environment filters). These are two sequential scans; snapshots may change between them. Blob statistics exclude other repository files and unreferenced data. Neither figure is provider quota or total billed storage. This scan does not verify data integrity.",
                reports[0], reports[1]
            )))
        }

        Task::Backup {
            folders,
            hooks,
            computer,
            tag,
            source_mounts,
            extra_excludes,
            expected_excludes,
            conditions,
            ..
        } => {
            if let Some(guards) = source_mounts {
                crate::source_mounts::coverage(guards, folders)?;
                crate::source_mounts::verify(guards, cancel)?;
            }
            runtime.config.backup(folders)?;
            if let Some(recipe) = computer {
                recipe.review(folders, &runtime.config.excludes)?;
            }
            if let Some(expected) = expected_excludes {
                ensure!(
                    fs::read_to_string(&runtime.config.excludes)? == *expected,
                    "Backup exclusions changed after review. Review them before running hooks or backing up"
                );
            }
            let mut watched = source_mounts.clone().unwrap_or_default();
            if let Some(guard) = computer
                .as_ref()
                .and_then(|recipe| recipe.kit_guard.as_ref())
            {
                watched.push(guard.clone());
            }
            watched.extend(runtime.config.destination_drive.clone());

            let prepared_hooks = if hooks.enabled() {
                Some(crate::backup_hooks::Prepared::new(
                    &crate::backup_hooks::Request {
                        tag: tag.clone().context("Hooks require a saved plan")?,
                        config: runtime.config.clone(),
                        hooks: hooks.clone(),
                    },
                )?)
            } else {
                None
            };
            if let Some(hooks) = &prepared_hooks {
                notify(Update::Progress(Progress {
                    phase: Some("Running before-backup hook".into()),
                    ..Default::default()
                }));
                crate::source_mounts::during_backup(&watched, cancel, || hooks.run(true, cancel))
                    .context("Before-backup hook failed; no backup was started")?;
            }
            let mut actual_folders = folders.clone();
            let mut actual_excludes = extra_excludes.clone();
            let mut fresh_kit = None;
            if let Some(recipe) = computer {
                notify(Update::Progress(Progress {
                    phase: Some("Preparing fresh computer recovery inventory".into()),
                    ..Default::default()
                }));
                let kit = recipe.refresh(
                    folders,
                    &runtime.config.excludes,
                    source_mounts.as_deref(),
                    cancel,
                )?;
                actual_folders.push(kit.clone());
                actual_excludes.extend(recipe.extra_excludes.clone());
                fresh_kit = Some(kit);
            }
            runtime.config.backup(&actual_folders)?;
            if let Some(expected) = expected_excludes {
                ensure!(
                    fs::read_to_string(&runtime.config.excludes)? == *expected,
                    "Backup exclusions changed after review. No backup was started; review the selected folders and exclusion patterns again."
                );
            }
            // Pin reviewed rules for the entire run: an editor changing the
            // provider file after preflight must not change this snapshot's selection.
            let reviewed = computer
                .as_ref()
                .map(|recipe| &recipe.expected_excludes)
                .or(expected_excludes.as_ref());
            let mut pinned_excludes = reviewed
                .map(|text| -> Result<tempfile::NamedTempFile> {
                    let mut file = tempfile::NamedTempFile::new()?;
                    file.write_all(text.as_bytes())?;
                    file.flush()?;
                    Ok(file)
                })
                .transpose()?;
            let excludes_path = pinned_excludes
                .as_mut()
                .map(|file| file.path())
                .unwrap_or(&runtime.config.excludes);
            let mut cmd = runtime.restic();
            conditions.apply_limits(&mut cmd);
            cmd.args(["--json", "backup", "--exclude-file"])
                .arg(excludes_path);
            if let Some(tag) = tag {
                cmd.arg("--tag").arg(tag);
            }
            if computer.is_some() {
                cmd.arg("--tag").arg(crate::computer_recovery::SNAPSHOT_TAG);
            }
            for pattern in &actual_excludes {
                ensure!(
                    !pattern.is_empty() && !pattern.chars().any(char::is_control),
                    "Invalid backup exclusion pattern"
                );
                cmd.arg("--exclude").arg(pattern);
            }
            cmd.arg("--").args(&actual_folders);
            cmd.env("RESTIC_PROGRESS_FPS", "1");
            let summary = Arc::new(std::sync::Mutex::new(None));
            let captured = summary.clone();
            let backup_notify = notify.clone();
            if watched
                .iter()
                .any(|guard| matches!(guard.fstype.as_str(), "cifs" | "smb3"))
            {
                vaultbox::smb_compatibility(&mut cmd);
            }
            crate::source_mounts::during_backup(&watched, cancel, || {
                process::run(&mut cmd, Duration::from_secs(86400), cancel, move |line| {
                    if let Some(report) = backup_summary(&line) {
                        let snapshot = serde_json::from_str::<serde_json::Value>(&line)
                            .ok()
                            .and_then(|value| {
                                value
                                    .get("snapshot_id")
                                    .and_then(|id| id.as_str())
                                    .map(str::to_owned)
                            })
                            .filter(|id| {
                                (8..=64).contains(&id.len())
                                    && id.bytes().all(|b| b.is_ascii_hexdigit())
                            });
                        *captured.lock().unwrap() = Some((report, snapshot));
                    } else if let Some(p) = progress(&line) {
                        backup_notify(Update::Progress(p));
                    } else {
                        backup_notify(Update::Log(line));
                    }
                })
            })?;
            let (report, snapshot) = summary.lock().unwrap().take().unwrap_or_else(|| ("Backup completed. Open Saved backups to inspect the snapshot; this restic version did not provide a detailed summary.".into(), None));
            let report = if let Some(kit) = fresh_kit {
                format!(
                    "{report}\nFresh computer recovery kit: {}. Kept locally for inspection. Active applications may require a separate consistency check.",
                    kit.display()
                )
            } else {
                report
            };
            if let Some(hooks) = &prepared_hooks {
                notify(Update::Progress(Progress {
                    phase: Some("Running after-backup hook".into()),
                    ..Default::default()
                }));
                crate::source_mounts::during_backup(&watched, cancel, || hooks.run(false, cancel)).with_context(|| format!("Backup was saved, but the after-backup hook failed. Automatic retention was not started. {report}"))?;
            }
            Ok(Output::BackupCompleted {
                detail: report,
                snapshot,
            })
        }
        Task::Check { read_data } => {
            ensure!(runtime.config.backup_enabled, "Backups are not configured");
            let mut cmd = runtime.restic();
            cmd.arg("check");
            if *read_data {
                cmd.arg("--read-data");
            }
            run(&mut cmd)?;
            Ok(Output::Completed(
                if *read_data {
                    "Repository structure and all stored data passed integrity checks."
                } else {
                    "Repository structure passed integrity checks. Stored data was not fully read."
                }
                .into(),
            ))
        }
        Task::AutomaticRetention {
            plan_id,
            plans_path,
            authorization,
            snapshot,
        } => automatic_retention::execute(
            runtime,
            cancel,
            plan_id,
            plans_path,
            authorization,
            snapshot,
            notify.clone(),
        ),
        Task::RetentionPreview { tag, policy } => Ok(Output::Retention(retention_preview(
            runtime, cancel, tag, policy,
        )?)),
        Task::RetentionApply {
            tag,
            policy,
            preview,
        } => {
            preview.validate_apply()?;
            ensure!(runtime.config.backup_enabled, "Backups are not configured");
            if vaultbox::mounted(&runtime.config.backup_mount)? {
                run(Command::new("fusermount")
                    .arg("-u")
                    .arg(&runtime.config.backup_mount))?;
            }
            ensure!(
                !vaultbox::mounted(&runtime.config.backup_mount)?,
                "Snapshot browse mount is still active; retention stopped"
            );
            let current = retention_preview(runtime, cancel, tag, policy)?;
            ensure!(
                current == *preview,
                "Snapshots or retention decisions changed since the preview. Nothing was deleted. Generate and review a new preview."
            );
            let mut forget = runtime.restic();
            forget
                .args(["--retry-lock", "15s", "forget"])
                .args(&preview.remove);
            run(&mut forget).context("Snapshot removal did not complete; prune was not started")?;
            run(runtime.restic().args(["--retry-lock","15s","prune"]))
                .context("Reviewed snapshots were removed, but reclaiming space failed. Do not repeat deletion; inspect the repository before running prune again")?;
            Ok(Output::Completed(format!(
                "Removed {} reviewed snapshots and reclaimed unreferenced repository data. Kept snapshots were not removed.",
                preview.remove.len()
            )))
        }

        Task::Analyze {
            directory,
            detailed,
        } => {
            let remote = runtime.remote(directory)?;
            if *detailed {
                let text = process::capture(
                    runtime
                        .rclone("lsjson")
                        .args(["--recursive", "--files-only", "--", &remote]),
                    Duration::from_secs(86400),
                    cancel,
                )?;
                return Ok(Output::Completed(detailed_report(&text)?));
            }
            let text = process::capture(
                runtime.rclone("size").args(["--json", "--", &remote]),
                Duration::from_secs(86400),
                cancel,
            )?;
            Ok(Output::Completed(size_report(&text)?))
        }
        Task::List { directory } => {
            let remote = runtime.remote(directory)?;
            let text = process::capture(
                runtime
                    .rclone("lsjson")
                    .args(["--max-depth", "1", "--", &remote]),
                Duration::from_secs(120),
                cancel,
            )?;
            let mut items: Vec<FileItem> =
                serde_json::from_str(&text).context("Invalid file-list response")?;
            for item in &items {
                validate_path(&item.path)?;
                ensure!(
                    !item.path.contains('/'),
                    "Unexpected recursive item in folder listing"
                );
            }
            items.sort_by(|a, b| {
                b.is_dir
                    .cmp(&a.is_dir)
                    .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
            });
            Ok(Output::Files {
                directory: directory.clone(),
                items,
            })
        }
        Task::Upload { source, directory } => {
            ensure!(
                source.is_absolute()
                    && !source.is_symlink()
                    && (source.is_file() || source.is_dir()),
                "Select an existing local file or folder (not a symbolic link) to upload"
            );
            let name = source
                .file_name()
                .and_then(|p| p.to_str())
                .context("File name is not valid UTF-8")?;
            let path = child(directory, name)?;
            runtime.absent(&path, cancel)?;
            let remote = runtime.remote(&path)?;
            let is_dir = source.is_dir();
            let mut command = transfer(if is_dir { "copy" } else { "copyto" });
            command.args(["--copy-links=false", "--links=false"]);
            if is_dir {
                command.arg("--create-empty-src-dirs");
            }
            run(command.arg("--").arg(source).arg(remote))?;
            Ok(Output::Completed(format!(
                "Uploaded {}. Existing different files were not overwritten.",
                source.display()
            )))
        }
        Task::Download {
            path,
            destination,
            is_dir,
        } => {
            ensure!(!path.is_empty(), "Select an item to download");
            let remote = runtime.remote(path)?;
            ensure!(
                destination.is_absolute(),
                "Choose an absolute download destination"
            );
            ensure!(
                fs::symlink_metadata(destination)
                    .is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound),
                "Download destination already exists or cannot be inspected"
            );
            if *is_dir {
                fresh_directory(destination)?;
                run(transfer("copy")
                    .arg("--create-empty-src-dirs")
                    .arg("--")
                    .arg(remote)
                    .arg(destination))?;
            } else {
                ensure!(
                    destination.parent().is_some_and(Path::is_dir),
                    "Download parent folder does not exist"
                );
                run(transfer("copyto").arg("--").arg(remote).arg(destination))?;
            }
            Ok(Output::Completed(format!(
                "Downloaded to {}",
                destination.display()
            )))
        }
        Task::Mkdir { path } => {
            ensure!(!path.is_empty(), "Cannot create the remote root");
            runtime.absent(path, cancel)?;
            run(runtime.rclone("mkdir").arg("--").arg(runtime.remote(path)?))?;
            Ok(Output::Completed(format!("Created {path}")))
        }
        Task::Rename {
            source,
            destination,
            is_dir,
        }
        | Task::Trash {
            source,
            destination,
            is_dir,
        } => {
            ensure!(
                !source.is_empty() && !destination.is_empty() && source != destination,
                "Source and destination must be different non-root paths"
            );
            ensure!(
                !destination.starts_with(&format!("{source}/")),
                "Cannot move a folder into itself"
            );
            runtime.absent(destination, cancel)?;
            let from = runtime.remote(source)?;
            let to = runtime.remote(destination)?;
            let mut cmd = transfer(if *is_dir { "move" } else { "moveto" });
            if *is_dir {
                cmd.args(["--create-empty-src-dirs", "--delete-empty-src-dirs"]);
            }
            run(cmd.arg("--").arg(from).arg(to))?;
            Ok(Output::Completed(format!(
                "Moved {source} to {destination}. Review the job if interrupted; folder moves can complete partially."
            )))
        }
        Task::FindBackup { query } => {
            ensure!(runtime.config.backup_enabled, "Backups are not configured");
            let query = query.trim();
            ensure!(
                (2..=200).contains(&query.chars().count())
                    && !query.chars().any(|c| c.is_control() || c == '/'),
                "Enter 2–200 characters from a filename, without folder separators"
            );
            let pattern = format!("*{}*", literal_glob(query));
            let text = process::capture(
                runtime
                    .restic()
                    .args(["find", "--json", "--ignore-case", "--", &pattern]),
                Duration::from_secs(86400),
                cancel,
            )?;
            let (matches, total) = backup_matches(&text)?;
            let snapshots: Vec<Snapshot> = serde_json::from_str(&process::capture(
                runtime.restic().args(["snapshots", "--json"]),
                Duration::from_secs(180),
                cancel,
            )?)?;
            Ok(Output::BackupMatches {
                query: query.into(),
                matches,
                total,
                snapshots,
            })
        }
        Task::CompareSnapshots { before, after } => {
            ensure!(runtime.config.backup_enabled, "Backups are not configured");
            validate_snapshot(before)?;
            validate_snapshot(after)?;
            ensure!(
                before.len() == 64 && after.len() == 64 && before != after,
                "Choose two different full snapshot IDs for comparison"
            );
            let text = process::capture(
                runtime
                    .restic()
                    .args(["diff", "--json", "--metadata", before, after]),
                Duration::from_secs(86400),
                cancel,
            )?;
            Ok(Output::Comparison(
                crate::snapshot_compare::Comparison::parse(&text, before, after)?,
            ))
        }
        Task::Snapshots => {
            ensure!(runtime.config.backup_enabled, "Backups are not configured");
            let text = process::capture(
                runtime.restic().args(["--json", "snapshots"]),
                Duration::from_secs(180),
                cancel,
            )?;
            let mut snapshots: Vec<Snapshot> = serde_json::from_str(&text)?;
            snapshots.sort_by(|a, b| b.time.cmp(&a.time));
            Ok(Output::Snapshots(snapshots))
        }
        Task::SnapshotFiles {
            snapshot,
            directory,
        } => {
            validate_snapshot(snapshot)?;
            validate_snapshot_path(directory)?;
            let text = process::capture(
                runtime.restic().args(["--json", "ls", snapshot, directory]),
                Duration::from_secs(180),
                cancel,
            )?;
            let mut items = Vec::new();
            for line in text.lines() {
                let v: serde_json::Value = serde_json::from_str(line)?;
                if v.get("struct_type").and_then(|v| v.as_str()) == Some("node") {
                    let item: SnapshotItem = serde_json::from_value(v)?;
                    validate_snapshot_path(&item.path)?;
                    if item.path != *directory {
                        items.push(item);
                    }
                }
            }
            Ok(Output::SnapshotFiles {
                snapshot: snapshot.clone(),
                directory: directory.clone(),
                items,
            })
        }
        Task::Restore {
            snapshot,
            paths,
            destination,
        }
        | Task::RehearseRestore {
            snapshot,
            paths,
            destination,
        } => {
            ensure!(runtime.config.backup_enabled, "Backups are not configured");
            validate_snapshot(snapshot)?;
            for p in paths {
                validate_snapshot_path(p)?;
            }
            let rehearsal = matches!(task, Task::RehearseRestore { .. });
            if rehearsal {
                notify(Update::Progress(Progress {
                    phase: Some("Checking recovery readiness".into()),
                    ..Default::default()
                }));
                crate::rehearsal::check(runtime, snapshot, paths, destination, cancel)?;
                notify(Update::Log("Readiness passed: restic accessed the snapshot with the supplied credential; the selected regular file and destination space were checked. Restoring and verifying next.".into()));
            }
            fresh_directory(destination)?;
            // Keep an outer private directory which restic never changes metadata on.
            let target = if rehearsal {
                let target = destination.join("files");
                fresh_directory(&target)?;
                target
            } else {
                destination.clone()
            };
            let mut c = runtime.restic();
            c.args([
                "--json",
                "restore",
                snapshot,
                "--verify",
                "--overwrite",
                "never",
                "--target",
            ])
            .arg(&target);
            for p in paths {
                c.arg("--include").arg(literal_glob(p));
            }
            run(&mut c)?;
            if rehearsal {
                crate::rehearsal::verify_output(&target, paths)?;
                return Ok(Output::Completed(format!(
                    "Recovery rehearsal passed for snapshot {snapshot}.\nPassed: repository access and credential; selected regular file (at most 100 MiB); destination space at start; restored file contents verified by restic.\nPrivate test folder (recovered paths are under files/): {}\nNot tested: every backup, application compatibility, OS recovery, saved login usability, or access without this computer's saved credentials. Open the recovered file and confirm its contents. Test files are kept until you remove them.",
                    destination.display()
                )));
            }
            Ok(Output::Completed(format!(
                "Restored and verified file contents in {}. Existing source files were not changed.",
                destination.display()
            )))
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn backup_rejects_selected_directory_link_before_contacting_repository() {
        let temp = tempfile::tempdir().unwrap();
        let source = temp.path().join("real folder");
        fs::create_dir(&source).unwrap();
        fs::write(source.join("important.txt"), "must not be silently omitted").unwrap();
        let selected = temp.path().join("selected link");
        std::os::unix::fs::symlink(&source, &selected).unwrap();
        let mut config = vaultbox::Config::defaults(temp.path());
        config.excludes = temp.path().join("excludes");
        fs::write(&config.excludes, "").unwrap();
        config.repository = temp.path().join("absent repository").display().to_string();
        let task = Task::Backup {
            hooks: Default::default(),
            folders: vec![selected],
            computer: None,
            tag: None,
            source_mounts: None,
            extra_excludes: vec![],
            expected_excludes: None,
            wait_for_network: false,
            conditions: Default::default(),
        };
        let Err(error) = execute(
            &task,
            &Runtime {
                config: &config,
                password: "unused",
                rclone_config: None,
            },
            &AtomicBool::new(false),
            |_| {},
        ) else {
            panic!("a selected directory link must not start a backup");
        };
        assert!(error.to_string().contains("Select the real target folder"));
        assert!(!std::path::Path::new(&config.repository).exists());
    }
    #[test]
    fn sandbox_rejects_host_recovery_jobs_but_keeps_backup_browsing() {
        let install = Task::OpenPackageInstaller {
            manager: "pacman".into(),
            package: "firefox".into(),
        };
        assert!(validate_installation(&install, true).is_err());
        assert!(validate_installation(&install, false).is_ok());
        assert!(
            validate_installation(
                &Task::UndoRecovery {
                    transaction: "/tmp/undo".into()
                },
                true
            )
            .is_err()
        );
        assert!(validate_installation(&Task::Snapshots, true).is_ok());
        assert!(
            validate_installation(
                &Task::Restore {
                    snapshot: "fixture".into(),
                    paths: vec![],
                    destination: "/tmp/recovery".into()
                },
                true
            )
            .is_ok()
        );
    }
    #[test]
    fn backup_progress_handles_scanning_and_current_files() {
        let scanning = progress(r#"{"message_type":"status","total_files":12}"#).unwrap();
        assert_eq!(scanning.bytes, 0);
        assert!(scanning.total.is_none());
        let p = progress(r#"{"message_type":"status","total_bytes":100,"bytes_done":40,"files_done":3,"total_files":8,"seconds_remaining":12,"current_files":["/example/photo.jpg"],"error_count":1}"#).unwrap();
        assert_eq!(p.bytes, 40);
        assert_eq!(p.total, Some(100));
        assert_eq!(p.files, Some(3));
        assert_eq!(p.total_files, Some(8));
        assert_eq!(p.current_files, vec!["/example/photo.jpg"]);
        assert_eq!(p.eta, Some(12.));
        assert_eq!(p.errors, 1);
        let report = backup_summary(r#"{"message_type":"summary","snapshot_id":"abc123","total_files_processed":8,"files_new":1,"files_changed":2,"files_unmodified":5,"total_bytes_processed":100,"data_added":30}"#).unwrap();
        assert!(
            report.contains("abc123")
                && report.contains("8 processed")
                && report.contains("5 unchanged")
        );
        assert!(progress(r#"{"message_type":"error","error":{"message":"bad"}}"#).is_none());
    }
    #[test]
    fn repository_statistics_keep_modes_and_missing_values_distinct() {
        let data = r#"{"total_size":1024,"snapshots_count":2,"total_uncompressed_size":4096}"#;
        let restore = repository_stats_report(data, false).unwrap();
        assert!(restore.contains("Restore size"));
        assert!(restore.contains("1024 bytes"));
        assert!(!restore.contains("Uncompressed"));
        let raw = repository_stats_report(data, true).unwrap();
        assert!(raw.contains("Referenced blob data"));
        assert!(raw.contains("4096 bytes"));
        assert!(raw.contains("2 snapshots"));
        assert!(repository_stats_report(r#"{"snapshots_count":0}"#, true).is_err());
        assert!(repository_stats_report(r#"{"total_size":-1,"snapshots_count":0}"#, true).is_err());
        assert!(Task::RepositoryStats.needs_password());
        assert!(Task::RepositoryStats.read_only());
        assert!(Task::RepositoryStats.retryable());
    }

    #[test]
    fn detailed_analysis_groups_known_bytes_and_excludes_unknown_ranking() {
        let listing = serde_json::json!([
            {"Path":"root.txt","Name":"root.txt","Size":2,"IsDir":false},
            {"Path":"photos/big.jpg","Name":"big.jpg","Size":100,"IsDir":false},
            {"Path":"photos/small.jpg","Name":"small.jpg","Size":3,"IsDir":false},
            {"Path":"cloud/unknown","Name":"unknown","Size":-1,"IsDir":false}
        ])
        .to_string();
        let report = detailed_report(&listing).unwrap();
        assert!(report.contains("105 known bytes"));
        assert!(report.contains("1 files with unknown size"));
        assert!(report.contains("103 bytes) · 2 files"));
        let ranking = report.split("Largest files").nth(1).unwrap();
        assert!(!ranking.contains("cloud/unknown"));
        assert!(ranking.find("photos/big.jpg").unwrap() < ranking.find("root.txt").unwrap());
        assert!(detailed_report(&listing.replace("root.txt", "../escape")).is_err());
        assert!(detailed_report("not json").is_err());
        assert!(detailed_report("[]").unwrap().contains("0 known bytes"));
    }

    #[test]
    fn rejects_remote_root_escape_and_bad_snapshot() {
        assert!(validate_path("../outside").is_err());
        assert!(validate_path("/absolute").is_err());
        assert!(child("folder", "../x").is_err());
        assert_eq!(
            child("folder", "photos 2026").unwrap(),
            "folder/photos 2026"
        );
        assert!(validate_snapshot("latest").is_err());
        assert_eq!(literal_glob("/a[1]*?"), "/a\\[1\\]\\*\\?");
    }
    #[test]
    fn backup_filename_results_reject_untrusted_paths_and_bound_results() {
        let snapshot = "a".repeat(64);
        let invalid = serde_json::json!([{ "snapshot": snapshot, "matches": [{ "path": "/../outside", "type":"file" }] }]);
        assert!(backup_matches(&invalid.to_string()).is_err());
        let text = serde_json::json!([{ "snapshot": snapshot, "matches": (0..1005).map(|i| serde_json::json!({"path": format!("/data/{i}.txt"),"type":"file","size":1})).collect::<Vec<_>>() }]);
        let (items, total) = backup_matches(&text.to_string()).unwrap();
        assert_eq!(total, 1005);
        assert_eq!(items.len(), 1000);
    }

    #[test]
    fn size_reports_preserve_unknown_sizes_and_exact_bytes() {
        assert!(
            size_report(r#"{"count":3,"bytes":199000000000,"sizeless":1}"#)
                .unwrap()
                .contains("1 files have unknown sizes")
        );
        assert!(
            size_report(r#"{"count":0,"bytes":0}"#)
                .unwrap()
                .contains("completeness is unverified")
        );
        assert!(size_report(r#"{"count":1,"bytes":-1}"#).is_err());
        assert!(size_report(r#"{"count":1,"bytes":0,"sizeless":2}"#).is_err());
        assert!(
            size_report(r#"{"count":1,"bytes":199000000000,"sizeless":0}"#)
                .unwrap()
                .contains("199000000000 bytes")
        );
    }
    #[test]
    fn computer_backup_refuses_changed_exclusions_before_contacting_repository() {
        let temp = tempfile::tempdir().unwrap();
        let mut config = Config::defaults(temp.path());
        config.excludes = temp.path().join("excludes");
        fs::write(&config.excludes, "changed-rule\n").unwrap();
        let runtime = Runtime {
            config: &config,
            password: "",
            rclone_config: None,
        };
        let error = execute(
            &Task::Backup {
                hooks: Default::default(),
                computer: None,
                folders: vec![temp.path().into()],
                extra_excludes: vec![],
                expected_excludes: Some("reviewed-rule\n".into()),
                source_mounts: None,
                wait_for_network: true,
                conditions: Default::default(),
                tag: None,
            },
            &runtime,
            &AtomicBool::new(false),
            |_| {},
        )
        .unwrap_err();
        assert!(
            error
                .to_string()
                .contains("Backup exclusions changed after review")
        );
    }

    #[test]
    fn fresh_restore_never_reuses_existing_directory() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("restore");
        fresh_directory(&p).unwrap();
        fs::write(p.join("important"), "keep").unwrap();
        assert!(fresh_directory(&p).is_err());
        assert_eq!(fs::read_to_string(p.join("important")).unwrap(), "keep");
    }
    #[test]
    fn folder_upload_preserves_structure_skips_links_and_rejects_conflicts() {
        let d = tempfile::tempdir().unwrap();
        let remote = d.path().join("remote");
        fs::create_dir(&remote).unwrap();
        let rc = d.path().join("rclone.conf");
        fs::write(&rc, "[fixture]\ntype = local\n").unwrap();
        let mut config = Config::defaults(d.path());
        config.vault_remote = format!("fixture:{}", remote.display());
        let runtime = Runtime {
            config: &config,
            password: "",
            rclone_config: Some(&rc),
        };
        let source = d.path().join("Photos café");
        fs::create_dir_all(source.join("empty")).unwrap();
        fs::create_dir_all(source.join("nested")).unwrap();
        fs::write(source.join("nested/photo.txt"), "original").unwrap();
        let secret = d.path().join("outside.txt");
        fs::write(&secret, "must stay local").unwrap();
        std::os::unix::fs::symlink(&secret, source.join("link")).unwrap();
        let task = Task::Upload {
            source: source.clone(),
            directory: String::new(),
        };
        let run = || execute(&task, &runtime, &AtomicBool::new(false), |_| {});
        run().unwrap();
        assert_eq!(
            fs::read_to_string(remote.join("Photos café/nested/photo.txt")).unwrap(),
            "original"
        );
        assert!(remote.join("Photos café/empty").is_dir());
        assert!(!remote.join("Photos café/link").exists());
        fs::write(source.join("nested/photo.txt"), "changed").unwrap();
        assert!(run().is_err(), "Existing folders must not silently merge");
        assert_eq!(
            fs::read_to_string(remote.join("Photos café/nested/photo.txt")).unwrap(),
            "original"
        );
        let link = d.path().join("source-link");
        std::os::unix::fs::symlink(&source, &link).unwrap();
        assert!(
            validate_local_task(&Task::Upload {
                source: link,
                directory: String::new()
            })
            .is_err()
        );
    }

    #[test]
    fn local_rclone_file_lifecycle_preserves_conflicts() {
        let d = tempfile::tempdir().unwrap();
        let remote = d.path().join("remote");
        fs::create_dir(&remote).unwrap();
        let rc = d.path().join("rclone.conf");
        fs::write(&rc, "[fixture]\ntype = local\n").unwrap();
        let mut config = Config::defaults(d.path());
        config.vault_remote = format!("fixture:{}", remote.display());
        let runtime = Runtime {
            config: &config,
            password: "",
            rclone_config: Some(&rc),
        };
        let cancel = AtomicBool::new(false);
        let run = |task| execute(&task, &runtime, &cancel, |_| {});
        let source = d.path().join("file [1].txt");
        fs::write(&source, "original").unwrap();
        run(Task::Upload {
            source: source.clone(),
            directory: String::new(),
        })
        .unwrap();
        match run(Task::List {
            directory: String::new(),
        })
        .unwrap()
        {
            Output::Files { items, .. } => assert_eq!(items[0].name, "file [1].txt"),
            _ => panic!(),
        }
        match run(Task::Analyze {
            detailed: false,
            directory: String::new(),
        })
        .unwrap()
        {
            Output::Completed(report) => {
                assert!(report.contains("1 files"));
                assert!(report.contains("8 bytes"));
            }
            _ => panic!("Expected storage analysis"),
        }
        match run(Task::Analyze {
            detailed: true,
            directory: String::new(),
        })
        .unwrap()
        {
            Output::Completed(report) => {
                assert!(report.contains("8 known bytes"));
                assert!(report.contains("file [1].txt"));
                assert!(report.contains("Files directly in this folder"));
            }
            _ => panic!("Expected detailed analysis"),
        }
        fs::write(&source, "different").unwrap();
        assert!(
            run(Task::Upload {
                source,
                directory: String::new()
            })
            .is_err()
        );
        assert_eq!(
            fs::read_to_string(remote.join("file [1].txt")).unwrap(),
            "original"
        );
        run(Task::Mkdir {
            path: "folder".into(),
        })
        .unwrap();
        assert!(
            run(Task::Mkdir {
                path: "folder".into()
            })
            .is_err()
        );
        run(Task::Trash {
            source: "file [1].txt".into(),
            destination: ".vaultbox-trash/test/file [1].txt".into(),
            is_dir: false,
        })
        .unwrap();
        assert!(!remote.join("file [1].txt").exists());
        run(Task::Rename {
            source: ".vaultbox-trash/test/file [1].txt".into(),
            destination: "file [1].txt".into(),
            is_dir: false,
        })
        .unwrap();
        let destination = d.path().join("download");
        run(Task::Download {
            path: "file [1].txt".into(),
            destination: destination.clone(),
            is_dir: false,
        })
        .unwrap();
        assert_eq!(fs::read_to_string(&destination).unwrap(), "original");
        assert!(
            run(Task::Download {
                path: "file [1].txt".into(),
                destination,
                is_dir: false
            })
            .is_err()
        );
        fs::write(remote.join("folder/content"), "folder file").unwrap();
        run(Task::Rename {
            source: "folder".into(),
            destination: "renamed".into(),
            is_dir: true,
        })
        .unwrap();
        assert_eq!(
            fs::read_to_string(remote.join("renamed/content")).unwrap(),
            "folder file"
        );
    }
    #[test]
    fn recovery_from_fresh_profile_needs_only_repository_and_password() {
        let d = tempfile::tempdir().unwrap();
        let original = d.path().join("lost-computer");
        let replacement = d.path().join("replacement-computer");
        let repo = d.path().join("independent-storage");
        fs::create_dir_all(&original).unwrap();
        fs::create_dir_all(&replacement).unwrap();
        let mut config = Config::defaults(&original);
        config.repository = repo.display().to_string();
        config.password_file = None;
        config.excludes = original.join("excludes");
        fs::write(&config.excludes, "").unwrap();
        let password = "disposable-recovery-test-passphrase";
        let runtime = Runtime {
            config: &config,
            password,
            rclone_config: None,
        };
        let cancel = AtomicBool::new(false);
        process::capture(
            runtime.restic().arg("init"),
            Duration::from_secs(30),
            &cancel,
        )
        .unwrap();
        let source = original.join("Documents");
        fs::create_dir(&source).unwrap();
        fs::create_dir(source.join(".cache")).unwrap();
        fs::write(
            source.join(".cache/disposable"),
            "cache should not be restored",
        )
        .unwrap();
        fs::write(source.join("key4.db"), "fixture key database").unwrap();
        fs::write(source.join("logins.json"), "fixture encrypted logins").unwrap();
        let file = source.join("Årsrapport [final].txt");
        for content in ["first version", "second version, longer"] {
            fs::write(&file, content).unwrap();
            execute(
                &Task::Backup {
                    hooks: Default::default(),
                    computer: None,
                    extra_excludes: vec![source.join(".cache").display().to_string()],
                    expected_excludes: None,
                    folders: vec![source.clone()],
                    tag: None,
                    source_mounts: None,
                    wait_for_network: true,
                    conditions: Default::default(),
                },
                &runtime,
                &cancel,
                |_| {},
            )
            .unwrap();
        }
        // Lose the original sources and all of that installation's local configuration.
        fs::remove_dir_all(&original).unwrap();
        let mut fresh = Config::defaults(&replacement);
        fresh.repository = repo.display().to_string();
        fresh.password_file = None;
        let wrong = Runtime {
            config: &fresh,
            password: "wrong-recovery-passphrase",
            rclone_config: None,
        };
        assert!(execute(&Task::Snapshots, &wrong, &cancel, |_| {}).is_err());
        let recovered = Runtime {
            config: &fresh,
            password,
            rclone_config: None,
        };
        let Output::Snapshots(mut snapshots) =
            execute(&Task::Snapshots, &recovered, &cancel, |_| {}).unwrap()
        else {
            panic!("Expected snapshots")
        };
        assert_eq!(snapshots.len(), 2);
        let Output::BackupMatches { matches, total, .. } = execute(
            &Task::FindBackup {
                query: "[final]".into(),
            },
            &recovered,
            &cancel,
            |_| {},
        )
        .unwrap() else {
            panic!("Expected filename matches")
        };
        assert_eq!(total, 2);
        assert_eq!(matches.len(), 2);
        assert!(
            matches
                .iter()
                .all(|m| m.item.path == file.display().to_string())
        );
        assert_ne!(matches[0].snapshot, matches[1].snapshot);
        snapshots.sort_by(|a, b| a.time.cmp(&b.time));
        for (index, expected) in ["first version", "second version, longer"]
            .into_iter()
            .enumerate()
        {
            let destination = replacement.join(format!("restored-{index}"));
            let task = Task::Restore {
                snapshot: snapshots[index].id.clone(),
                paths: vec![file.display().to_string()],
                destination: destination.clone(),
            };
            execute(&task, &recovered, &cancel, |_| {}).unwrap();
            assert_eq!(
                fs::read_to_string(destination.join(file.strip_prefix("/").unwrap())).unwrap(),
                expected
            );
            assert!(
                execute(&task, &recovered, &cancel, |_| {}).is_err(),
                "Existing destinations must not be overwritten"
            );
        }
        let full = replacement.join("full-profile");
        execute(
            &Task::Restore {
                snapshot: snapshots[1].id.clone(),
                paths: vec![],
                destination: full.clone(),
            },
            &recovered,
            &cancel,
            |_| {},
        )
        .unwrap();
        let recovered_source = full.join(source.strip_prefix("/").unwrap());
        assert!(!recovered_source.join(".cache/disposable").exists());
        assert_eq!(
            fs::read_to_string(recovered_source.join("key4.db")).unwrap(),
            "fixture key database"
        );
        assert_eq!(
            fs::read_to_string(recovered_source.join("logins.json")).unwrap(),
            "fixture encrypted logins"
        );
        execute(
            &Task::Check { read_data: true },
            &recovered,
            &cancel,
            |_| {},
        )
        .unwrap();
        // A missing pack must never be reported as a successful integrity check.
        let pack = fs::read_dir(repo.join("data"))
            .unwrap()
            .flat_map(|entry| fs::read_dir(entry.unwrap().path()).unwrap())
            .next()
            .unwrap()
            .unwrap()
            .path();
        fs::remove_file(pack).unwrap();
        assert!(
            execute(
                &Task::Check { read_data: true },
                &recovered,
                &cancel,
                |_| {}
            )
            .is_err()
        );
    }

    #[test]
    fn local_restic_restore_selects_literal_names_and_verifies() {
        let d = tempfile::tempdir().unwrap();
        let mut config = Config::defaults(d.path());
        config.repository = d.path().join("repository").display().to_string();
        config.password_file = None;
        fs::create_dir_all(config.excludes.parent().unwrap()).unwrap();
        fs::write(&config.excludes, "").unwrap();
        let password = "temporary-fixture-password";
        let runtime = Runtime {
            config: &config,
            password,
            rclone_config: None,
        };
        let cancel = AtomicBool::new(false);
        process::capture(
            runtime.restic().arg("init"),
            Duration::from_secs(30),
            &cancel,
        )
        .unwrap();
        let source = d.path().join("source");
        fs::create_dir(&source).unwrap();
        let wanted = source.join("report[1]*?.txt");
        fs::write(&wanted, "restore me").unwrap();
        fs::write(source.join("unselected.txt"), "do not restore").unwrap();
        process::capture(
            runtime.restic().arg("backup").arg(&source),
            Duration::from_secs(30),
            &cancel,
        )
        .unwrap();
        let result = execute(
            &Task::Backup {
                hooks: Default::default(),
                computer: None,
                extra_excludes: Vec::new(),
                expected_excludes: None,
                wait_for_network: true,
                conditions: Default::default(),
                source_mounts: None,
                folders: vec![source.clone()],
                tag: Some("vaultbox-plan-fixture".into()),
            },
            &runtime,
            &cancel,
            |_| {},
        )
        .unwrap();
        let Output::BackupCompleted { detail: report, .. } = result else {
            panic!("Expected backup summary");
        };
        assert!(
            report.contains("Snapshot:") && report.contains("2 processed"),
            "{report}"
        );
        assert!(!report.contains("did not provide"));
        let Output::Retention(preview) = execute(
            &Task::RetentionPreview {
                tag: "vaultbox-plan-fixture".into(),
                policy: crate::plans::Retention::default(),
            },
            &runtime,
            &cancel,
            |_| {},
        )
        .unwrap() else {
            panic!()
        };
        assert_eq!(preview.keep.len(), 1);

        execute(&Task::Check { read_data: true }, &runtime, &cancel, |_| {}).unwrap();
        let stats = execute(&Task::RepositoryStats, &runtime, &cancel, |_| {}).unwrap();
        let Output::Completed(report) = stats else {
            panic!("Expected statistics report")
        };
        assert!(report.contains("Restore size"));
        assert!(report.contains("Referenced blob data"));
        assert!(report.contains("2 snapshots"));

        let snapshots = execute(&Task::Snapshots, &runtime, &cancel, |_| {}).unwrap();
        let Output::Snapshots(snapshots) = snapshots else {
            panic!()
        };
        assert_eq!(
            snapshots.len(),
            2,
            "Retention preview must leave every snapshot intact"
        );
        let snapshot = snapshots[0].id.clone();
        let listed = execute(
            &Task::SnapshotFiles {
                snapshot: snapshot.clone(),
                directory: source.display().to_string(),
            },
            &runtime,
            &cancel,
            |_| {},
        )
        .unwrap();
        let Output::SnapshotFiles { items, .. } = listed else {
            panic!()
        };
        assert_eq!(items.len(), 2);
        let rehearsal_destination = d.path().join("rehearsal");
        let rehearsal = Task::RehearseRestore {
            snapshot: snapshot.clone(),
            paths: vec![wanted.display().to_string()],
            destination: rehearsal_destination.clone(),
        };
        let Output::Completed(report) = execute(&rehearsal, &runtime, &cancel, |_| {}).unwrap()
        else {
            panic!("Missing rehearsal report");
        };
        assert!(report.contains("Recovery rehearsal passed") && report.contains("Not tested:"));
        assert_eq!(
            std::os::unix::fs::PermissionsExt::mode(
                &fs::metadata(&rehearsal_destination).unwrap().permissions()
            ) & 0o777,
            0o700
        );
        assert_eq!(
            fs::read_to_string(
                rehearsal_destination
                    .join("files")
                    .join(wanted.strip_prefix("/").unwrap())
            )
            .unwrap(),
            "restore me"
        );
        assert!(
            !rehearsal_destination
                .join("files")
                .join(source.strip_prefix("/").unwrap())
                .join("unselected.txt")
                .exists()
        );
        let bad = Task::RehearseRestore {
            snapshot: snapshot.clone(),
            paths: vec![source.display().to_string()],
            destination: d.path().join("rehearsal-dir"),
        };
        assert!(execute(&bad, &runtime, &cancel, |_| {}).is_err());
        assert!(!d.path().join("rehearsal-dir").exists());
        let destination = d.path().join("restore");
        execute(
            &Task::Restore {
                snapshot: snapshot.clone(),
                paths: vec![wanted.display().to_string()],
                destination: destination.clone(),
            },
            &runtime,
            &cancel,
            |_| {},
        )
        .unwrap();
        assert_eq!(
            fs::read_to_string(destination.join(wanted.strip_prefix("/").unwrap())).unwrap(),
            "restore me"
        );
        assert!(
            !destination
                .join(source.strip_prefix("/").unwrap())
                .join("unselected.txt")
                .exists()
        );
        assert!(
            execute(
                &Task::Restore {
                    snapshot,
                    paths: vec![],
                    destination
                },
                &runtime,
                &cancel,
                |_| {}
            )
            .is_err()
        );

        fs::create_dir_all(&config.backup_mount).unwrap();
        let backup = Task::Backup {
            hooks: Default::default(),
            computer: None,
            extra_excludes: Vec::new(),
            expected_excludes: None,
            wait_for_network: true,
            conditions: Default::default(),
            source_mounts: None,
            folders: vec![source],
            tag: Some("vaultbox-plan-fixture".into()),
        };
        execute(&backup, &runtime, &cancel, |_| {}).unwrap();
        let policy = crate::plans::Retention {
            last: 1,
            daily: 0,
            weekly: 0,
            monthly: 0,
        };
        let task = Task::RetentionPreview {
            tag: "vaultbox-plan-fixture".into(),
            policy: policy.clone(),
        };
        let Output::Retention(stale) = execute(&task, &runtime, &cancel, |_| {}).unwrap() else {
            panic!()
        };
        assert_eq!(stale.remove.len(), 1);
        execute(&backup, &runtime, &cancel, |_| {}).unwrap();
        let error = execute(
            &Task::RetentionApply {
                tag: "vaultbox-plan-fixture".into(),
                policy: policy.clone(),
                preview: stale,
            },
            &runtime,
            &cancel,
            |_| {},
        )
        .unwrap_err();
        assert!(error.to_string().contains("changed since the preview"));
        let Output::Snapshots(before) =
            execute(&Task::Snapshots, &runtime, &cancel, |_| {}).unwrap()
        else {
            panic!()
        };
        assert_eq!(before.len(), 4);
        let Output::Retention(preview) = execute(&task, &runtime, &cancel, |_| {}).unwrap() else {
            panic!()
        };
        assert_eq!(preview.remove.len(), 2);
        let removed = preview.remove.clone();
        let kept = preview.keep.clone();
        execute(
            &Task::RetentionApply {
                tag: "vaultbox-plan-fixture".into(),
                policy,
                preview,
            },
            &runtime,
            &cancel,
            |_| {},
        )
        .unwrap();
        let Output::Snapshots(after) =
            execute(&Task::Snapshots, &runtime, &cancel, |_| {}).unwrap()
        else {
            panic!()
        };
        assert_eq!(
            after.len(),
            2,
            "Unrelated backup and retained plan backup must survive"
        );
        assert!(after.iter().all(|s| !removed.contains(&s.id)));
        assert!(kept.iter().all(|id| after.iter().any(|s| s.id == *id)));
    }
}
