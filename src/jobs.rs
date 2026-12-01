use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use std::{
    fs,
    io::Write,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
};
use vaultbox::Config;

const JOURNAL_LIMIT: usize = 16 * 1024 * 1024;
const DETAIL_LIMIT: usize = 32 * 1024;
const DETAIL_OMISSION: &str =
    "\n[Diagnostic shortened for saved history; beginning and end retained.]\n";
const JOURNAL_CAPACITY_ERROR: &str = "Job journal cannot fit within its size limit without removing protected jobs or recovery records. Existing history was preserved. Finish or cancel queued work and review pending recovery records before retrying; do not delete the journal to bypass recovery checks.";

/// Bound diagnostic text, not executable intent or recovery metadata. UTF-8
/// boundaries and both the initial context and final tool error are preserved.
pub(crate) fn bounded_detail(text: &str) -> String {
    if text.len() <= DETAIL_LIMIT {
        return text.to_owned();
    }
    let budget = DETAIL_LIMIT - DETAIL_OMISSION.len();
    let mut head = budget / 2;
    while !text.is_char_boundary(head) {
        head -= 1;
    }
    let mut tail = text.len() - (budget - head);
    while !text.is_char_boundary(tail) {
        tail += 1;
    }
    format!("{}{}{}", &text[..head], DETAIL_OMISSION, &text[tail..])
}

// Count exactly what the compact serializer writes, including JSON escaping,
// without allocating an additional copy of potentially large recovery metadata.
fn serialized_size(value: &impl Serialize) -> Result<usize> {
    #[derive(Default)]
    struct Counter(usize);
    impl Write for Counter {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            self.0 = self
                .0
                .checked_add(bytes.len())
                .ok_or_else(|| std::io::Error::other("Serialized journal size overflow"))?;
            Ok(bytes.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    let mut counter = Counter::default();
    serde_json::to_writer(&mut counter, value)?;
    Ok(counter.0)
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Task {
    RehearseRestore {
        snapshot: String,
        paths: Vec<String>,
        destination: PathBuf,
    },
    DeleteRecoveryCopies {
        transaction: PathBuf,
        receipt_hash: String,
    },
    OpenPackageInstaller {
        manager: String,
        package: String,
    },
    OpenRecoveredFirefox {
        profile: PathBuf,
    },
    RecoveryHistory {
        summary: crate::recovery_apply::Summary,
    },
    ApplyRecovered {
        plan: crate::recovery_apply::Plan,
    },
    UndoRecovery {
        transaction: PathBuf,
    },
    RewritePrune {
        exclusions: String,
    },
    RepositoryStats,
    AutomaticRetention {
        plan_id: String,
        plans_path: PathBuf,
        authorization: crate::plans::AutomaticRetention,
        snapshot: String,
    },
    RetentionApply {
        tag: String,
        policy: crate::plans::Retention,
        preview: crate::retention::Preview,
    },
    Backup {
        #[serde(default)]
        hooks: crate::backup_hooks::Hooks,
        #[serde(default)]
        computer: Option<Box<crate::computer_recovery::Recipe>>,
        /// Explicit extra exclusions reviewed for this one-off backup.
        #[serde(default)]
        extra_excludes: Vec<String>,
        #[serde(default)]
        expected_excludes: Option<String>,
        #[serde(default)]
        source_mounts: Option<Vec<crate::source_mounts::Guard>>,
        #[serde(default = "crate::plans::wait_for_network_default")]
        wait_for_network: bool,
        #[serde(default)]
        conditions: crate::backup_conditions::Policy,
        folders: Vec<PathBuf>,
        tag: Option<String>,
    },
    Check {
        read_data: bool,
    },
    RetentionPreview {
        tag: String,
        policy: crate::plans::Retention,
    },
    Analyze {
        directory: String,
        #[serde(default)]
        detailed: bool,
    },
    List {
        directory: String,
    },
    Upload {
        source: PathBuf,
        directory: String,
    },
    Download {
        path: String,
        destination: PathBuf,
        is_dir: bool,
    },
    Mkdir {
        path: String,
    },
    Rename {
        source: String,
        destination: String,
        is_dir: bool,
    },
    Trash {
        source: String,
        destination: String,
        is_dir: bool,
    },
    CompareSnapshots {
        before: String,
        after: String,
    },
    Snapshots,
    FindBackup {
        query: String,
    },
    SnapshotFiles {
        snapshot: String,
        directory: String,
    },
    Restore {
        snapshot: String,
        paths: Vec<String>,
        destination: PathBuf,
    },
}
impl Task {
    pub fn recovery_summary(&self) -> Option<crate::recovery_apply::Summary> {
        match self {
            Self::ApplyRecovered { plan } => Some(plan.summary()),
            Self::RecoveryHistory { summary } => Some(summary.clone()),
            _ => None,
        }
    }
    fn into_history(self) -> Self {
        match self {
            Self::ApplyRecovered { plan } => Self::RecoveryHistory {
                summary: plan.summary(),
            },
            other => other,
        }
    }
    pub fn label(&self) -> &'static str {
        match self {
            Self::RehearseRestore { .. } => "Recovery rehearsal",
            Self::DeleteRecoveryCopies { .. } => "Delete recovery undo copies",
            Self::OpenPackageInstaller { .. } => "Open package installer",
            Self::OpenRecoveredFirefox { .. } => "Open recovered Firefox profile",
            Self::ApplyRecovered { .. } | Self::RecoveryHistory { .. } => "Apply recovered files",
            Self::UndoRecovery { .. } => "Undo recovered files",
            Self::RewritePrune { .. } => "Rewrite and prune history",
            Self::RepositoryStats => "Analyze backup repository",
            Self::AutomaticRetention { .. } => "Automatic retention",
            Self::RetentionApply { .. } => "Apply retention and reclaim space",
            Self::Backup { .. } => "Back up folders",
            Self::Check { .. } => "Check repository integrity",
            Self::RetentionPreview { .. } => "Preview retention",
            Self::Analyze { detailed: true, .. } => "Analyze folders and largest files",
            Self::Analyze { .. } => "Analyze storage",
            Self::List { .. } => "Browse files",
            Self::Upload { .. } => "Upload",
            Self::Download { .. } => "Download",
            Self::Mkdir { .. } => "Create folder",
            Self::Rename { .. } => "Move or rename",
            Self::Trash { .. } => "Move to Vaultbox trash",
            Self::CompareSnapshots { .. } => "Compare snapshots",
            Self::Snapshots => "Load snapshots",
            Self::FindBackup { .. } => "Find backed-up files",
            Self::SnapshotFiles { .. } => "Browse snapshot",
            Self::Restore { .. } => "Restore and verify",
        }
    }
    pub fn restored_selection(&self) -> Option<(&str, &[String], &std::path::Path)> {
        match self {
            Self::Restore {
                snapshot,
                paths,
                destination,
            }
            | Self::RehearseRestore {
                snapshot,
                paths,
                destination,
            } => Some((snapshot, paths, destination)),
            _ => None,
        }
    }
    pub fn needs_password(&self) -> bool {
        matches!(
            self,
            Self::RewritePrune { .. }
                | Self::RepositoryStats
                | Self::RetentionApply { .. }
                | Self::AutomaticRetention { .. }
                | Self::Backup { .. }
                | Self::Check { .. }
                | Self::RetentionPreview { .. }
                | Self::CompareSnapshots { .. }
                | Self::Snapshots
                | Self::FindBackup { .. }
                | Self::SnapshotFiles { .. }
                | Self::Restore { .. }
                | Self::RehearseRestore { .. }
        )
    }
    pub fn read_only(&self) -> bool {
        matches!(
            self,
            Self::RepositoryStats
                | Self::RetentionPreview { .. }
                | Self::Check { .. }
                | Self::Analyze { .. }
                | Self::List { .. }
                | Self::CompareSnapshots { .. }
                | Self::Snapshots
                | Self::FindBackup { .. }
                | Self::SnapshotFiles { .. }
        )
    }
    pub fn retryable(&self) -> bool {
        matches!(
            self,
            Self::RepositoryStats
                | Self::RetentionPreview { .. }
                | Self::Check { .. }
                | Self::Analyze { .. }
                | Self::List { .. }
                | Self::CompareSnapshots { .. }
                | Self::Snapshots
                | Self::FindBackup { .. }
                | Self::SnapshotFiles { .. }
        )
    }
    pub fn recovery_guidance(&self) -> &'static str {
        match self {
            Self::DeleteRecoveryCopies { .. } => {
                "Undo-copy cleanup may be incomplete. Refresh Recovery copies and review any remaining cleanup. Current settings and remote backups are not changed by cleanup."
            }
            Self::ApplyRecovered { .. }
            | Self::RecoveryHistory { .. }
            | Self::UndoRecovery { .. } => {
                "Some local changes may have completed. Close the affected apps, inspect the recovery destination and review Undo recovery in Activity. Never replay apply automatically; preserved receipts and original copies support undo after interruption. Undo refuses to overwrite later edits."
            }
            Self::OpenPackageInstaller { .. } | Self::OpenRecoveredFirefox { .. } => {
                "The external application may have opened before Vaultbox stopped. Check the terminal or Firefox first; launch completion does not verify installation or profile recovery. Do not repeat automatically."
            }
            Self::Upload { .. } => {
                "Inspect the remote destination before starting another upload. Some files may already exist; existing files are skipped, so repeating the upload does not verify or repair partial results."
            }
            Self::Download { .. } => {
                "Inspect the local destination in Operation details. Completed files and partial output may remain; the transfer tool may remove an unfinished file. Use a new destination for another download and compare the result before removing partial data."
            }
            Self::Restore { .. } | Self::RehearseRestore { .. } => {
                "The destination may contain partial, unverified restored files. Keep it for inspection and restore again into a new folder. Only a successful verified restore confirms completion."
            }
            Self::Rename { .. } | Self::Trash { .. } => {
                "Inspect both source and destination in Operation details. A move may have completed only partly. Do not repeat or undo it until you have checked both locations."
            }
            Self::Mkdir { .. } => {
                "Refresh the parent folder to check whether the directory was created before trying again."
            }
            Self::Backup { hooks, .. } if hooks.enabled() => {
                "Refresh saved backups first: a snapshot may already have been saved. Trusted scripts may have run partially; inspect their outputs and side effects before retrying. The after-success script is not guaranteed to have run. Nothing is replayed automatically. Do not remove repository locks while another client may be active."
            }
            Self::Backup { .. } => {
                "Refresh saved backups first: the last run may have saved a snapshot before Vaultbox stopped. If needed, review a new backup using the same folders. Restic can reuse indexed data already uploaded, but may rescan files and re-upload recent data. A saved, completed snapshot is the recovery point. Do not remove repository locks while another client may be active."
            }
            Self::RewritePrune { .. }
            | Self::RetentionApply { .. }
            | Self::AutomaticRetention { .. } => {
                "Some snapshots may already have been removed; deletion cannot be undone. Refresh snapshots and check repository integrity. Generate a new retention preview before any further cleanup."
            }
            _ => "This read-only operation can be reviewed and run again to obtain a fresh result.",
        }
    }
    /// Recovery may inspect results, but must never repeat a mutation.
    pub fn recovery_inspection(&self) -> Option<Task> {
        match self {
            Self::Upload { directory, .. } => Some(Self::List {
                directory: directory.clone(),
            }),
            Self::Mkdir { path }
            | Self::Rename {
                destination: path, ..
            }
            | Self::Trash {
                destination: path, ..
            } => Some(Self::List {
                directory: path
                    .rsplit_once('/')
                    .map(|(parent, _)| parent)
                    .unwrap_or("")
                    .to_owned(),
            }),
            Self::RewritePrune { .. }
            | Self::Backup { .. }
            | Self::RetentionApply { .. }
            | Self::AutomaticRetention { .. } => Some(Self::Snapshots),
            _ => None,
        }
    }
}
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub enum State {
    Queued,
    Running,
    Succeeded,
    Failed,
    Cancelled,
    Interrupted,
}
impl State {
    pub fn label(self) -> &'static str {
        match self {
            Self::Queued => "Queued",
            Self::Running => "Running",
            Self::Succeeded => "Succeeded",
            Self::Failed => "Failed",
            Self::Cancelled => "Cancelled",
            Self::Interrupted => "Interrupted",
        }
    }
    pub fn unfinished(self) -> bool {
        matches!(self, Self::Queued | Self::Running)
    }
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Job {
    pub id: String,
    pub provider_id: String,
    pub provider_name: String,
    pub config: Config,
    pub task: Task,
    pub state: State,
    pub created: u64,
    pub started: Option<u64>,
    pub finished: Option<u64>,
    pub detail: String,
    #[serde(skip)]
    pub progress: Option<Progress>,
    #[serde(default)]
    pub automatic: bool,
    #[serde(default)]
    pub recovery_reviewed: bool,
    /// User opened the output of this successful restore and confirmed its contents.
    #[serde(default)]
    pub restore_confirmed: Option<u64>,
    #[serde(default)]
    pub retention: Option<crate::retention::Preview>,
}
impl Job {
    pub fn elapsed_seconds(&self, now: u64) -> Option<u64> {
        let end = self
            .finished
            .or_else(|| (self.state == State::Running).then_some(now))?;
        Some(end.saturating_sub(self.started?))
    }
    pub fn needs_recovery(&self) -> bool {
        self.state == State::Interrupted && !self.recovery_reviewed && !self.task.read_only()
    }
}
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Progress {
    pub phase: Option<String>,
    pub bytes: u64,
    pub total: Option<u64>,
    pub speed: Option<f64>,
    pub eta: Option<f64>,
    pub files: Option<u64>,
    pub total_files: Option<u64>,
    pub current_files: Vec<String>,
    pub errors: u64,
}
#[derive(Clone, Default, Serialize, Deserialize)]
pub struct Journal {
    pub version: u32,
    pub jobs: Vec<Job>,
}
impl Journal {
    pub fn load(path: &Path) -> Result<Self> {
        let mut journal = match fs::read_to_string(path) {
            Ok(text) => {
                ensure!(
                    text.len() < JOURNAL_LIMIT,
                    "Job journal exceeds its size limit"
                );
                let j: Self = serde_json::from_str(&text)
                    .context("Job journal is damaged; it has not been overwritten")?;
                ensure!(j.version == 1, "Unsupported job journal version");
                j
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Self {
                version: 1,
                jobs: Vec::new(),
            },
            Err(e) => return Err(e.into()),
        };
        for job in &mut journal.jobs {
            vaultbox::repository_location::validate(&job.config.repository)?;
            if job.state.unfinished() {
                job.state = State::Interrupted;
                job.recovery_reviewed = false;
                job.detail = if job.started.is_some() {
                    "Vaultbox stopped before completion was recorded (for example, a crash, shutdown or power loss). The final result is unknown. Nothing was automatically replayed. Inspect the result before restarting work."
                } else {
                    "This job was queued when Vaultbox stopped. It was not automatically started after restart. Review it before starting a new operation."
                }.into();
            }
            // Restarted jobs are never executable approvals. Legacy compact
            // apply records are normalized here as well as full old manifests.
            job.task = job.task.clone().into_history();
            job.detail = bounded_detail(&job.detail);
        }
        Ok(journal)
    }
    pub fn save(&mut self, path: &Path) -> Result<()> {
        for job in &self.jobs {
            vaultbox::repository_location::validate(&job.config.repository)?;
        }
        let mut protected: Vec<bool> = self
            .jobs
            .iter()
            .map(|job| job.state.unfinished() || job.needs_recovery())
            .collect();
        // Keep the latest operation's outcome, even under byte pressure.
        if let Some(last) = protected.last_mut() {
            *last = true;
        }
        if let Some((index, _)) = self
            .jobs
            .iter()
            .enumerate()
            .filter(|(_, job)| !job.state.unfinished())
            .max_by_key(|(index, job)| (job.finished.unwrap_or(job.created), *index))
        {
            protected[index] = true;
        }
        let mut seen = std::collections::BTreeSet::new();
        for (index, job) in self.jobs.iter().enumerate().rev() {
            if matches!(job.task, Task::RehearseRestore { .. }) {
                let setup = format!(
                    "{}:{}",
                    job.provider_id,
                    serde_json::to_string(&job.config)?
                );
                if seen.insert((setup.clone(), false)) {
                    protected[index] = true;
                }
                if job.state == State::Succeeded && seen.insert((setup, true)) {
                    protected[index] = true;
                }
            }
        }
        #[derive(Serialize)]
        struct SavedJournal {
            version: u32,
            jobs: Vec<Job>,
        }
        let mut remove = self.jobs.len().saturating_sub(250);
        let mut keep: Vec<bool> = protected
            .iter()
            .map(|protected| {
                if remove > 0 && !protected {
                    remove -= 1;
                    false
                } else {
                    true
                }
            })
            .collect();
        let normalized: Vec<Job> = self
            .jobs
            .iter()
            .map(|job| {
                let mut job = job.clone();
                job.detail = bounded_detail(&job.detail);
                if !job.state.unfinished() {
                    job.task = job.task.into_history();
                }
                job
            })
            .collect();
        let sizes: Vec<usize> = normalized
            .iter()
            .zip(&keep)
            .map(|(job, keep)| if *keep { serialized_size(job) } else { Ok(0) })
            .collect::<Result<_>>()?;
        let mut count = keep.iter().filter(|keep| **keep).count();
        // An empty envelope includes [] already; jobs add their exact sizes and
        // separating commas. The persisted trailing newline counts too.
        let mut bytes = serialized_size(&SavedJournal {
            version: self.version,
            jobs: vec![],
        })? + 1
            + sizes.iter().sum::<usize>()
            + count.saturating_sub(1);
        for index in 0..keep.len() {
            if bytes < JOURNAL_LIMIT {
                break;
            }
            if keep[index] && !protected[index] {
                keep[index] = false;
                bytes -= sizes[index] + usize::from(count > 1);
                count -= 1;
            }
        }
        ensure!(bytes < JOURNAL_LIMIT, JOURNAL_CAPACITY_ERROR);
        let saved = SavedJournal {
            version: self.version,
            jobs: normalized
                .into_iter()
                .zip(&keep)
                .filter_map(|(job, keep)| keep.then_some(job))
                .collect(),
        };
        let parent = path
            .parent()
            .context("Job journal has no parent directory")?;
        fs::create_dir_all(parent)?;
        if let Ok(m) = fs::symlink_metadata(path) {
            ensure!(
                !m.file_type().is_symlink(),
                "Refusing to replace job-journal symlink"
            );
        }
        let mut temp = tempfile::NamedTempFile::new_in(parent)?;
        temp.as_file()
            .set_permissions(fs::Permissions::from_mode(0o600))?;
        serde_json::to_writer(&mut temp, &saved)?;
        temp.write_all(b"\n")?;
        ensure!(
            temp.as_file().metadata()?.len() < JOURNAL_LIMIT as u64,
            JOURNAL_CAPACITY_ERROR
        );
        temp.as_file().sync_all()?;
        temp.persist(path)?;
        fs::File::open(parent)?.sync_all()?;
        // Commit in-memory retention only after the replacement is durable.
        // In particular, a failed enqueue must not discard unrelated history.
        self.jobs = saved.jobs;
        Ok(())
    }
}
pub fn id() -> String {
    use std::time::{SystemTime, UNIX_EPOCH};
    format!(
        "{}-{}",
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos(),
        std::process::id()
    )
}
#[cfg(test)]
mod tests {
    use super::*;
    fn diagnostic_job(root: &Path, id: usize) -> Job {
        Job {
            id: id.to_string(),
            provider_id: "fixture".into(),
            provider_name: "Fixture".into(),
            config: Config::defaults(root),
            task: Task::Snapshots,
            state: State::Failed,
            created: id as u64,
            started: Some(id as u64),
            finished: Some(id as u64),
            detail: String::new(),
            progress: None,
            automatic: false,
            recovery_reviewed: false,
            restore_confirmed: None,
            retention: None,
        }
    }
    #[test]
    fn long_diagnostics_keep_utf8_context_and_tail_and_no_longer_fill_history() {
        let text = format!("initial context:{}:final tool error", "å🦀".repeat(20000));
        let short = bounded_detail(&text);
        assert!(short.len() <= DETAIL_LIMIT);
        assert!(short.starts_with("initial context:"));
        assert!(short.ends_with(":final tool error"));
        assert!(short.contains(DETAIL_OMISSION));
        assert_eq!(bounded_detail(&short), short);
        let d = tempfile::tempdir().unwrap();
        let path = d.path().join("jobs.json");
        let mut journal = Journal {
            version: 1,
            jobs: (0..180)
                .map(|id| {
                    let mut job = diagnostic_job(d.path(), id);
                    job.detail = "x".repeat(100_000);
                    job
                })
                .collect(),
        };
        journal.save(&path).unwrap();
        assert_eq!(
            journal.jobs.len(),
            180,
            "The audit reproduction must fit without losing jobs"
        );
        assert!(
            journal
                .jobs
                .iter()
                .all(|job| job.detail.len() <= DETAIL_LIMIT)
        );
        let loaded = Journal::load(&path).unwrap();
        assert_eq!(loaded.jobs.len(), 180);
        assert_eq!(
            fs::metadata(path).unwrap().len() as usize,
            serialized_size(&journal).unwrap() + 1
        );
    }
    #[test]
    fn byte_retention_accounts_for_json_escaping_and_preserves_protected_records() {
        let d = tempfile::tempdir().unwrap();
        let path = d.path().join("jobs.json");
        let mut journal = Journal {
            version: 1,
            jobs: (0..120)
                .map(|id| {
                    let mut job = diagnostic_job(d.path(), id);
                    job.detail = "\0".repeat(100_000);
                    job
                })
                .collect(),
        };
        journal.jobs[0].state = State::Queued;
        journal.jobs[1].state = State::Interrupted;
        journal.jobs[1].task = Task::Mkdir {
            path: "unfinished mutation".into(),
        };
        for id in [2, 3] {
            journal.jobs[id].task = Task::RehearseRestore {
                snapshot: "a".repeat(64),
                paths: vec!["/sample".into()],
                destination: d.path().join("rehearsal"),
            };
        }
        journal.jobs[2].state = State::Succeeded;
        journal.jobs[2].restore_confirmed = Some(2);
        journal.save(&path).unwrap();
        assert!(
            journal.jobs.len() < 120,
            "Byte retention must apply before the 250-job threshold"
        );
        for id in [0, 1, 2, 3, 119] {
            assert!(
                journal.jobs.iter().any(|job| job.id == id.to_string()),
                "Lost protected record {id}"
            );
        }
        assert!(journal.jobs[1].needs_recovery());
        let bytes = fs::metadata(&path).unwrap().len() as usize;
        assert!(bytes < JOURNAL_LIMIT);
        assert_eq!(bytes, serialized_size(&journal).unwrap() + 1);
        // A filesystem failure cannot commit retention to memory.
        let before = serde_json::to_string(&journal).unwrap();
        let blocked = d.path().join("directory");
        fs::create_dir(&blocked).unwrap();
        assert!(journal.save(&blocked).is_err());
        assert_eq!(serde_json::to_string(&journal).unwrap(), before);
    }
    #[test]
    fn oversized_protected_intent_is_not_truncated_or_discarded() {
        let d = tempfile::tempdir().unwrap();
        let path = d.path().join("jobs.json");
        let mut journal = Journal {
            version: 1,
            jobs: vec![diagnostic_job(d.path(), 0)],
        };
        journal.save(&path).unwrap();
        let saved = fs::read(&path).unwrap();
        let mut queued = diagnostic_job(d.path(), 1);
        queued.state = State::Queued;
        queued.task = Task::Mkdir {
            path: "x".repeat(JOURNAL_LIMIT),
        };
        queued.detail = "d".repeat(DETAIL_LIMIT * 2);
        journal.jobs.push(queued);
        let error = journal.save(&path).unwrap_err();
        assert!(
            error
                .to_string()
                .contains("protected jobs or recovery records")
        );
        assert_eq!(fs::read(path).unwrap(), saved);
        assert_eq!(journal.jobs.len(), 2);
        assert_eq!(journal.jobs[1].detail.len(), DETAIL_LIMIT * 2);
        assert!(
            matches!(&journal.jobs[1].task, Task::Mkdir { path } if path.len() == JOURNAL_LIMIT)
        );
    }
    #[test]
    fn rehearsal_results_survive_history_trimming_without_losing_snapshot_scope() {
        let d = tempfile::tempdir().unwrap();
        let path = d.path().join("jobs.json");
        let profile = vaultbox::catalog::Profile {
            id: "fixture".into(),
            config: Config::defaults(d.path()),
        };
        let mut runtime = crate::job_runtime::Runtime::new(path.clone());
        // Settle the asynchronous enqueue before replacing its journal fixture.
        // Otherwise its queued-state write can overwrite the completed history below.
        assert!(runtime.enqueue_fixture(
            &profile,
            Task::RehearseRestore {
                snapshot: "a".repeat(64),
                paths: vec!["/sample".into()],
                destination: d.path().join("test")
            },
            false
        ));
        let mut journal = Journal {
            version: 1,
            jobs: vec![],
        };
        let mut template = runtime.jobs()[0].clone();
        template.state = State::Succeeded;
        template.finished = Some(1);
        template.restore_confirmed = Some(2);
        journal.jobs.push(template.clone());
        let mut failed = template.clone();
        failed.id = "failed-test".into();
        failed.state = State::Failed;
        failed.restore_confirmed = None;
        failed.finished = Some(3);
        journal.jobs.push(failed);
        for i in 0..260 {
            let mut job = template.clone();
            job.id = format!("browse-{i}");
            job.task = Task::Snapshots;
            job.restore_confirmed = None;
            journal.jobs.push(job);
        }
        journal.save(&path).unwrap();
        let loaded = Journal::load(&path).unwrap();
        let report = crate::backup_health::latest_rehearsal(&loaded.jobs, &profile).unwrap();
        assert_eq!(report.state, State::Failed);
        let passed =
            crate::backup_health::latest_confirmed_restore(&loaded.jobs, &profile).unwrap();
        assert_eq!(passed.task.restored_selection().unwrap().0, "a".repeat(64));
    }
    #[test]
    fn failed_journal_save_does_not_prune_memory_and_success_keeps_unfinished_jobs() {
        let d = tempfile::tempdir().unwrap();
        let path = d.path().join("jobs.json");
        let mut journal = Journal {
            version: 1,
            jobs: (0..260)
                .map(|index| Job {
                    id: index.to_string(),
                    provider_id: "fixture".into(),
                    provider_name: "Fixture".into(),
                    config: Config::defaults(d.path()),
                    task: Task::Snapshots,
                    state: if index == 0 {
                        State::Queued
                    } else {
                        State::Succeeded
                    },
                    created: 0,
                    started: None,
                    finished: None,
                    detail: String::new(),
                    progress: None,
                    automatic: false,
                    recovery_reviewed: false,
                    restore_confirmed: None,
                    retention: None,
                })
                .collect(),
        };
        std::fs::create_dir(&path).unwrap();
        assert!(journal.save(&path).is_err());
        assert_eq!(journal.jobs.len(), 260);
        assert_eq!(journal.jobs[1].id, "1");
        std::fs::remove_dir(&path).unwrap();
        journal.save(&path).unwrap();
        assert_eq!(journal.jobs.len(), 250);
        assert_eq!(journal.jobs[0].id, "0");
        assert_eq!(journal.jobs[0].state, State::Queued);
        assert_eq!(journal.jobs[1].id, "11");
        let saved: Journal = serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
        assert_eq!(
            saved.jobs.iter().map(|job| &job.id).collect::<Vec<_>>(),
            journal.jobs.iter().map(|job| &job.id).collect::<Vec<_>>()
        );
    }
    #[test]
    fn unresolved_mutation_survives_retention_and_old_journals_require_review() {
        let d = tempfile::tempdir().unwrap();
        let path = d.path().join("jobs.json");
        let job = Job {
            id: "interrupted".into(),
            provider_id: "fixture".into(),
            provider_name: "Fixture".into(),
            config: Config::defaults(d.path()),
            task: Task::Backup {
                hooks: Default::default(),
                computer: None,
                extra_excludes: Vec::new(),
                expected_excludes: None,
                wait_for_network: true,
                conditions: Default::default(),
                source_mounts: None,
                folders: vec![d.path().into()],
                tag: None,
            },
            state: State::Interrupted,
            created: 0,
            started: Some(0),
            finished: None,
            detail: String::new(),
            progress: None,
            automatic: false,
            recovery_reviewed: false,
            restore_confirmed: None,
            retention: None,
        };
        let mut old = serde_json::to_value(&job).unwrap();
        old.as_object_mut().unwrap().remove("recovery_reviewed");
        assert!(serde_json::from_value::<Job>(old).unwrap().needs_recovery());
        let mut journal = Journal {
            version: 1,
            jobs: vec![job.clone()],
        };
        for index in 0..260 {
            let mut done = job.clone();
            done.id = index.to_string();
            done.state = State::Succeeded;
            journal.jobs.push(done);
        }
        journal.save(&path).unwrap();
        let loaded = Journal::load(&path).unwrap();
        assert_eq!(loaded.jobs.len(), 250);
        assert_eq!(loaded.jobs[0].id, "interrupted");
        assert!(loaded.jobs[0].needs_recovery());
        assert!(
            loaded.jobs[1..]
                .iter()
                .all(|job| job.state == State::Succeeded)
        );
    }
    #[test]
    fn recovery_inspects_without_replaying_mutations() {
        let mutations = [
            Task::Upload {
                source: "local".into(),
                directory: "photos".into(),
            },
            Task::Mkdir {
                path: "photos/new".into(),
            },
            Task::Rename {
                source: "old".into(),
                destination: "photos/new".into(),
                is_dir: true,
            },
            Task::Trash {
                source: "old".into(),
                destination: ".vaultbox-trash/job/old".into(),
                is_dir: false,
            },
            Task::Backup {
                hooks: Default::default(),
                computer: None,
                extra_excludes: Vec::new(),
                expected_excludes: None,
                wait_for_network: true,
                conditions: Default::default(),
                source_mounts: None,
                folders: vec!["/tmp/source".into()],
                tag: None,
            },
            Task::Download {
                path: "remote".into(),
                destination: "/tmp/partial".into(),
                is_dir: false,
            },
            Task::Restore {
                snapshot: "abc".into(),
                paths: vec![],
                destination: "/tmp/partial".into(),
            },
        ];
        for task in &mutations {
            assert!(!task.retryable());
            assert!(!task.recovery_guidance().is_empty());
            if let Some(inspection) = task.recovery_inspection() {
                assert!(inspection.read_only());
            }
        }
        assert_eq!(
            mutations[0].recovery_inspection(),
            Some(Task::List {
                directory: "photos".into()
            })
        );
        assert_eq!(
            mutations[2].recovery_inspection(),
            Some(Task::List {
                directory: "photos".into()
            })
        );
        assert_eq!(mutations[4].recovery_inspection(), Some(Task::Snapshots));
        assert!(mutations[5].recovery_inspection().is_none());
        assert!(mutations[6].recovery_inspection().is_none());
    }
    #[test]
    fn older_analysis_jobs_default_to_totals_only() {
        let task: Task =
            serde_json::from_str(r#"{"type":"analyze","directory":"photos"}"#).unwrap();
        assert!(matches!(
            task,
            Task::Analyze {
                detailed: false,
                ..
            }
        ));
    }
    #[test]
    fn unfinished_jobs_are_never_replayed() {
        let d = tempfile::tempdir().unwrap();
        let path = d.path().join("jobs.json");
        let mut j = Journal {
            version: 1,
            jobs: vec![Job {
                id: "a".into(),
                provider_id: "p".into(),
                provider_name: "Test".into(),
                config: Config::defaults(d.path()),
                task: Task::List {
                    directory: String::new(),
                },
                state: State::Running,
                created: 0,
                started: Some(0),
                finished: None,
                detail: String::new(),
                progress: None,
                automatic: false,
                recovery_reviewed: false,
                restore_confirmed: None,
                retention: None,
            }],
        };
        assert_eq!(j.jobs[0].elapsed_seconds(60), Some(60));
        j.save(&path).unwrap();
        let mut recovered = Journal::load(&path).unwrap();
        assert_eq!(recovered.jobs[0].elapsed_seconds(120), None);
        recovered.jobs[0].state = State::Succeeded;
        recovered.jobs[0].finished = Some(45);
        assert_eq!(recovered.jobs[0].elapsed_seconds(120), Some(45));
        assert_eq!(
            Journal::load(&path).unwrap().jobs[0].state,
            State::Interrupted
        );
        assert_eq!(
            fs::metadata(path).unwrap().permissions().mode() & 0o777,
            0o600
        );
    }
}
