//! Durable task execution; no rendering context or widget state belongs here.
use crate::{
    execution::{Execution, Permit},
    history,
    jobs::{self, Job, Journal, State, Task},
    operations::{self, Output, Update},
};
use std::{
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc::{self, Receiver},
    },
    thread,
};
use vaultbox::catalog::Profile;
use zeroize::Zeroizing;
pub(crate) enum Message {
    StartSaved(Journal),
    StartFailed(String),
    Update(Update),
    CredentialWarning(String),
    CloudLocked,
    SourceUnavailable(String),
    NetworkOffline,
    ConditionsUnavailable(String),
    Done(Result<Output, String>),
    SourceLost(String),
}
pub enum Event {
    ScheduleSaved(crate::plans::Plans),
    PlanEdited {
        plans: crate::plans::Plans,
        entry: Box<history::Entry>,
        warning: Option<String>,
    },
    PlanEditFailed(String),
    Log(String),
    Warning(String),
    Finished {
        job: Box<Job>,
        output: Option<Output>,
        entry: Option<Box<history::Entry>>,
        persisted: bool,
    },
}
struct Commit {
    journal: Journal,
    job: Job,
    output: Option<Output>,
    entry: Option<history::Entry>,
    persisted: bool,
    warnings: Vec<String>,
}
enum DispatchCommit {
    Scheduled {
        journal: Option<Journal>,
        plans: Option<crate::plans::Plans>,
        error: Option<String>,
    },
    Edited(Result<PlanCommit, String>),
}
struct PlanCommit {
    plans: crate::plans::Plans,
    entry: history::Entry,
    warning: Option<String>,
}

enum Review {
    Recovery(String),
    Restore { id: String, time: u64 },
}
impl Review {
    fn id(&self) -> &str {
        match self {
            Self::Recovery(id) | Self::Restore { id, .. } => id,
        }
    }
    fn apply(&self, journal: &mut Journal) {
        if let Some(job) = journal.jobs.iter_mut().find(|job| job.id == self.id()) {
            match self {
                Self::Recovery(_) => job.recovery_reviewed = true,
                Self::Restore { time, .. } => job.restore_confirmed = Some(*time),
            }
        }
    }
}

type JournalStore = Arc<dyn Fn(&mut Journal, &std::path::Path) -> anyhow::Result<()> + Send + Sync>;

type PlanStore =
    Arc<dyn Fn(&mut crate::plans::Plans, &std::path::Path) -> anyhow::Result<()> + Send + Sync>;

/// A response channel and the worker that owns it move together. Normal
/// transitions retire workers without joining on the UI thread; Drop disconnects
/// every channel before joining workers and releasing the journal lock.
struct Pending<T> {
    rx: Receiver<T>,
    worker: thread::JoinHandle<()>,
    #[cfg(test)]
    keepalive: Option<mpsc::Sender<T>>,
}
impl<T> Pending<T> {
    fn new(rx: Receiver<T>, worker: thread::JoinHandle<()>) -> Self {
        Self {
            rx,
            worker,
            #[cfg(test)]
            keepalive: None,
        }
    }
    fn try_recv(&self) -> Result<T, mpsc::TryRecvError> {
        self.rx.try_recv()
    }
    fn disconnect(self) -> thread::JoinHandle<()> {
        drop(self.rx);
        #[cfg(test)]
        drop(self.keepalive);
        self.worker
    }
}
#[derive(Default)]
enum JobLifecycle {
    #[default]
    Idle,
    Starting {
        id: String,
        pending: Pending<Message>,
    },
    Running {
        id: String,
        pending: Pending<Message>,
    },
    SavingResult {
        id: String,
        pending: Pending<Commit>,
    },
}
impl JobLifecycle {
    fn id(&self) -> Option<&str> {
        match self {
            Self::Idle => None,
            Self::Starting { id, .. }
            | Self::Running { id, .. }
            | Self::SavingResult { id, .. } => Some(id),
        }
    }
    fn starting(&self) -> bool {
        matches!(self, Self::Starting { .. })
    }
    fn finishing(&self) -> bool {
        matches!(self, Self::SavingResult { .. })
    }
    fn inbox(&self) -> Option<&Receiver<Message>> {
        match self {
            Self::Starting { pending, .. } | Self::Running { pending, .. } => Some(&pending.rx),
            _ => None,
        }
    }
    fn completion(&self) -> Option<&Pending<Commit>> {
        match self {
            Self::SavingResult { pending, .. } => Some(pending),
            _ => None,
        }
    }
    fn acknowledge_start(&mut self) {
        if self.starting() {
            let Self::Starting { id, pending } = std::mem::take(self) else {
                unreachable!()
            };
            *self = Self::Running { id, pending };
        }
    }
    fn disconnect(self) -> Option<thread::JoinHandle<()>> {
        match self {
            Self::Idle => None,
            Self::Starting { pending, .. } | Self::Running { pending, .. } => {
                Some(pending.disconnect())
            }
            Self::SavingResult { pending, .. } => Some(pending.disconnect()),
        }
    }
}

/// Queue edits have a rollback snapshot before mutation and retain it across
/// batched writes. A saving state cannot exist without its worker and snapshot.
#[derive(Default)]
enum QueuePersistence {
    #[default]
    Idle,
    Editing {
        before: Journal,
    },
    Saving {
        before: Journal,
        dirty: bool,
        pending: Pending<Result<Journal, String>>,
    },
}
impl QueuePersistence {
    fn before(&self) -> Option<&Journal> {
        match self {
            Self::Idle => None,
            Self::Editing { before } | Self::Saving { before, .. } => Some(before),
        }
    }
    fn pending(&self) -> Option<&Pending<Result<Journal, String>>> {
        match self {
            Self::Saving { pending, .. } => Some(pending),
            _ => None,
        }
    }
}

pub struct Runtime {
    plan_store: PlanStore,
    journal_store: JournalStore,
    queue_persistence: QueuePersistence,
    pending_review: Option<Review>,
    deferred_cancels: Vec<String>,
    dispatching: Option<Pending<DispatchCommit>>,
    journal: Journal,
    source_monitor: crate::source_mounts::Monitor,
    plan_monitor: crate::plan_monitor::Monitor,
    conditions_monitor: crate::backup_conditions::Monitor,
    network_monitor: crate::network_status::Monitor,
    path: PathBuf,
    blocked: bool,
    error: Option<String>,
    lifecycle: JobLifecycle,
    retired: Vec<thread::JoinHandle<()>>,
    cancel: Arc<AtomicBool>,
    _lock: Option<std::fs::File>,
    execution: Execution,
    permit: Option<Permit>,
}
pub fn waits_for_network(job: &Job) -> bool {
    job.automatic
        && matches!(
            job.task,
            Task::Backup {
                wait_for_network: true,
                ..
            }
        )
        && crate::network_status::config_uses_network(&job.config)
}
pub fn uses_cloud(job: &Job) -> bool {
    !matches!(
        job.task,
        Task::ApplyRecovered { .. }
            | Task::RecoveryHistory { .. }
            | Task::DeleteRecoveryCopies { .. }
            | Task::UndoRecovery { .. }
            | Task::OpenPackageInstaller { .. }
            | Task::OpenRecoveredFirefox { .. }
    ) && (!job.task.needs_password() || job.config.repository.starts_with("rclone:"))
}
fn queued_job(p: &Profile, task: Task, automatic: bool) -> Job {
    Job {
        id: jobs::id(),
        provider_id: p.id.clone(),
        provider_name: p.config.name.clone(),
        config: p.config.clone(),
        task,
        state: State::Queued,
        created: history::now(),
        started: None,
        finished: None,
        detail: String::new(),
        progress: None,
        automatic,
        recovery_reviewed: false,
        restore_confirmed: None,
        retention: None,
    }
}

/// Complete durable stop outcome, including work owned by a desktop adapter.
#[derive(Debug, PartialEq, Eq)]
pub enum StopOutcome {
    Open,
    Waiting,
    Ready,
    Blocked,
}

impl Runtime {
    /// Refresh watched inputs and adopt completions once per lifecycle iteration.
    pub fn tick(&mut self, plans: &[crate::plans::Plan]) -> Vec<Event> {
        let observe = plans.iter().any(|p| p.enabled && p.conditions.observed())
            || self.journal.jobs.iter().any(|j| {
                j.automatic
                    && j.state.unfinished()
                    && matches!(&j.task, Task::Backup { conditions, .. } if conditions.observed())
            });
        self.conditions_monitor.poll(observe);
        self.watch_plans(plans);
        self.watch_sources(
            plans
                .iter()
                .filter(|p| p.enabled)
                .flat_map(|p| {
                    p.guarded_sources()
                        .into_iter()
                        .chain(p.config.destination_drive.clone())
                })
                .collect(),
        );
        let mut events = self.poll();
        let mut warnings = Vec::new();
        for event in &events {
            if let Event::Finished {
                job,
                output: Some(Output::BackupCompleted { snapshot: None, .. }),
                persisted: true,
                ..
            } = event
                && matches!(&job.task, Task::Backup {tag: Some(tag), ..} if plans.iter().any(|plan| plan.tag() == *tag && plan.automatic_retention.is_some()))
            {
                warnings.push(Event::Warning("Backup succeeded, but restic did not report a valid snapshot ID. Automatic retention was skipped to protect the new backup.".into()));
            }
            if let Event::Finished {
                job,
                output:
                    Some(Output::BackupCompleted {
                        snapshot: Some(snapshot),
                        ..
                    }),
                persisted: true,
                ..
            } = event
                && let Some(task) = crate::retention::automatic_followup(
                    job,
                    snapshot,
                    plans,
                    self.path.with_file_name("plans.json"),
                )
            {
                let profile = Profile {
                    id: job.provider_id.clone(),
                    config: job.config.clone(),
                };
                if !self.enqueue_source(&profile, task, true) {
                    warnings.push(Event::Warning("Backup succeeded, but automatic retention could not be queued. No cleanup was started; review Activity.".into()));
                }
            }
        }
        events.extend(warnings);
        events
    }
    pub fn request_stop(&self, cancel_running: bool) {
        self.execution.request_stop(cancel_running);
    }
    pub fn stop_outcome(&mut self, adapter_busy: bool) -> StopOutcome {
        if !self.execution.stopping() {
            return StopOutcome::Open;
        }
        if adapter_busy || self.running() || !self.execution.ready_to_close() {
            return StopOutcome::Waiting;
        }
        if self.cancel_queue() {
            StopOutcome::Ready
        } else if self.blocked() {
            StopOutcome::Blocked
        } else {
            StopOutcome::Waiting
        }
    }
    pub fn new(path: PathBuf) -> Self {
        let loaded = Journal::load(&path);
        let (journal, mut error, mut blocked) = match loaded {
            Ok(j) => (j, None, false),
            Err(e) => (
                Journal {
                    version: 1,
                    jobs: vec![],
                },
                Some(format!("Jobs disabled: {e:#}")),
                true,
            ),
        };
        let lock_result = (|| -> anyhow::Result<std::fs::File> {
            use std::os::{fd::AsRawFd, unix::fs::OpenOptionsExt};
            std::fs::create_dir_all(path.parent().unwrap())?;
            let file = std::fs::OpenOptions::new()
                .read(true)
                .write(true)
                .create(true)
                .truncate(false)
                .mode(0o600)
                .custom_flags(libc::O_NOFOLLOW)
                .open(path.with_extension("lock"))?;
            anyhow::ensure!(
                unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } == 0,
                "Another Vaultbox window owns the job queue; close it before using storage jobs here"
            );
            Ok(file)
        })();
        let lock = match lock_result {
            Ok(f) => Some(f),
            Err(e) => {
                blocked = true;
                error = Some(format!("{e:#}"));
                None
            }
        };
        Self {
            source_monitor: Default::default(),
            plan_monitor: Default::default(),
            conditions_monitor: Default::default(),
            network_monitor: Default::default(),
            journal,
            plan_store: Arc::new(crate::plans::Plans::save),
            journal_store: Arc::new(Journal::save),
            lifecycle: JobLifecycle::Idle,
            retired: Vec::new(),
            queue_persistence: QueuePersistence::Idle,
            pending_review: None,
            deferred_cancels: Vec::new(),
            dispatching: None,
            path,
            blocked,
            error,
            cancel: Arc::new(AtomicBool::new(false)),
            _lock: lock,
            execution: Execution::default(),
            permit: None,
        }
    }
    pub fn watch_plans(&mut self, plans: &[crate::plans::Plan]) {
        self.plan_monitor.watch(plans);
    }
    pub fn plan_password_file_exists(&self, plan: &crate::plans::Plan) -> Option<bool> {
        self.plan_monitor.password_file_exists(plan)
    }
    pub fn plan_status(&self, plan: &crate::plans::Plan) -> crate::plan_monitor::Status<'_> {
        self.plan_monitor.status(plan)
    }
    pub fn jobs(&self) -> &[Job] {
        &self.journal.jobs
    }
    pub fn blocked(&self) -> bool {
        self.blocked
    }
    pub fn running(&self) -> bool {
        self.lifecycle.id().is_some()
            || self.dispatch_pending()
            || self.state_pending()
            || !self.deferred_cancels.is_empty()
    }
    pub fn state_pending(&self) -> bool {
        self.queue_persistence.pending().is_some()
    }
    pub fn review_pending(&self, id: &str) -> bool {
        self.pending_review
            .as_ref()
            .is_some_and(|review| review.id() == id)
    }
    pub fn cancellation_pending(&self, id: &str) -> bool {
        self.deferred_cancels.iter().any(|saved| saved == id)
            || (self.state_pending()
                && self
                    .journal
                    .jobs
                    .iter()
                    .any(|job| job.id == id && job.state == State::Cancelled)
                && self.queue_persistence.before().is_some_and(|before| {
                    before
                        .jobs
                        .iter()
                        .find(|job| job.id == id)
                        .is_none_or(|job| job.state != State::Cancelled)
                }))
    }
    pub fn dispatch_pending(&self) -> bool {
        self.dispatching.is_some()
    }
    pub fn active(&self) -> bool {
        self.running() || self.journal.jobs.iter().any(|j| j.state.unfinished())
    }
    pub fn execution(&self) -> Execution {
        self.execution.clone()
    }
    pub fn take_error(&mut self) -> Option<String> {
        self.error.take()
    }
    pub fn request_cancel(&self) {
        self.cancel.store(true, Ordering::Relaxed);
    }
    pub fn cancel(&mut self, id: &str) {
        if self.lifecycle.id() == Some(id) {
            self.request_cancel();
            return;
        }
        if self.blocked {
            return;
        }
        let Some(index) = self
            .journal
            .jobs
            .iter()
            .position(|j| j.id == id && j.state == State::Queued)
        else {
            return;
        };
        if self.lifecycle.finishing() || self.lifecycle.starting() || self.dispatch_pending() {
            if !self.deferred_cancels.iter().any(|saved| saved == id) {
                self.deferred_cancels.push(id.into());
            }
            return;
        }
        if !self.begin_state_change(true) {
            return;
        }
        self.journal.jobs[index].state = State::Cancelled;
        self.journal.jobs[index].finished = Some(history::now());
        self.persist_state();
    }
    fn apply_deferred_cancellations(&mut self) {
        if self.lifecycle.starting() || self.lifecycle.finishing() || self.dispatch_pending() {
            return;
        }
        for id in std::mem::take(&mut self.deferred_cancels) {
            self.cancel(&id);
        }
    }
    /// True only when all queued cancellation is durable. False with running()
    /// means pending; false with blocked() means shutdown must remain open.
    pub fn cancel_queue(&mut self) -> bool {
        if self.running() || self.blocked {
            return false;
        }
        if !self
            .journal
            .jobs
            .iter()
            .any(|job| job.state == State::Queued)
        {
            return true;
        }
        if !self.begin_state_change(true) {
            return false;
        }
        for job in &mut self.journal.jobs {
            if job.state == State::Queued {
                job.state = State::Cancelled;
                job.finished = Some(history::now());
            }
        }
        self.persist_state();
        false
    }
    fn begin_state_change(&mut self, shutdown: bool) -> bool {
        if !shutdown && self.execution.stopping() {
            return false;
        }
        if self.state_pending() {
            return true;
        }
        if self.lifecycle.id().is_none() {
            let Some(permit) = self.execution.acquire(self.cancel.clone(), shutdown) else {
                self.error = Some(
                    "Wait for the current operation to finish before changing the queue.".into(),
                );
                return false;
            };
            self.permit = Some(permit);
        }
        self.queue_persistence = QueuePersistence::Editing {
            before: self.journal.clone(),
        };
        true
    }
    fn persist_state(&mut self) {
        if let QueuePersistence::Saving { dirty, .. } = &mut self.queue_persistence {
            // More clicks may arrive while fsync is in progress. Keep their
            // order in the live projection and flush it before permitting launch.
            *dirty = true;
            return;
        }
        let QueuePersistence::Editing { before } = std::mem::take(&mut self.queue_persistence)
        else {
            unreachable!("Queue writes require a rollback snapshot before mutation");
        };
        let mut journal = self.journal.clone();
        if let Some(review) = &self.pending_review {
            review.apply(&mut journal);
        }
        let path = self.path.clone();
        let store = self.journal_store.clone();
        let (tx, rx) = mpsc::channel();
        let worker = thread::spawn(move || {
            let result = store(&mut journal, &path).map(|()| journal)
                .map_err(|error| format!("Cannot save job journal: {error:#}. Job state changes were not saved; new jobs are stopped."));
            let _ = tx.send(result);
        });
        self.queue_persistence = QueuePersistence::Saving {
            before,
            dirty: false,
            pending: Pending::new(rx, worker),
        };
    }
    fn state_save_failed(&mut self, error: String) -> Vec<Event> {
        if let Some(mut before) = self.clear_queue_persistence() {
            for mut job in self
                .journal
                .jobs
                .iter()
                .filter(|job| !before.jobs.iter().any(|old| old.id == job.id))
                .cloned()
                .collect::<Vec<_>>()
            {
                job.state = State::Interrupted;
                job.detail = "This queued operation could not be saved and was not started. Review the journal error before retrying.".into();
                before.jobs.push(job);
            }
            self.journal = before;
        }
        self.pending_review = None;
        self.blocked = true;
        if self.lifecycle.id().is_none() {
            // A failed preflight save can restore a durable Running record even
            // though its command worker has already stopped before storage work.
            for job in self
                .journal
                .jobs
                .iter_mut()
                .filter(|job| job.state == State::Running)
            {
                job.state = State::Interrupted;
                job.detail = "Storage work was not started, but its waiting state could not be saved. Restart to review interrupted work.".into();
            }
        }
        if self.lifecycle.id().is_none() {
            self.permit = None;
        }
        self.error = Some(error.clone());
        vec![Event::Warning(error)]
    }
    #[cfg(test)]
    fn save(&mut self) -> bool {
        if let Err(e) = (self.journal_store)(&mut self.journal, &self.path) {
            self.error = Some(format!(
                "Cannot save job journal: {e:#}. New jobs are stopped."
            ));
            self.blocked = true;
            false
        } else {
            true
        }
    }
    /// Accept a visible queue request. Launch stays held until polling confirms
    /// every pending save; persistence failure is reported asynchronously.
    pub fn enqueue_source(&mut self, p: &Profile, task: Task, automatic: bool) -> bool {
        if matches!(task, Task::RecoveryHistory { .. }) {
            self.error = Some("Recovery history cannot be applied. Compare the recovered files again to review a new plan.".into());
            return false;
        }
        if self.lifecycle.starting() || self.lifecycle.finishing() || self.dispatch_pending() {
            self.error = Some("A job is saving its state. Retry when saving has finished.".into());
            return false;
        }
        if self.blocked {
            return false;
        }
        if !self.begin_state_change(false) {
            return false;
        }
        self.journal.jobs.push(queued_job(p, task, automatic));
        self.persist_state();
        true
    }

    /// Accept a scheduled dispatch. Success means accepted, not yet persisted.
    /// Poll emits ScheduleSaved only after queue intent and due time are durable.
    pub fn dispatch_plan(
        &mut self,
        profile: &Profile,
        task: Task,
        mut plans: crate::plans::Plans,
        plans_path: PathBuf,
    ) -> bool {
        if self.blocked || self.running() || self.lifecycle.finishing() {
            return false;
        }
        let Some(permit) = self.execution.acquire(self.cancel.clone(), false) else {
            return false;
        };
        let mut journal = self.journal.clone();
        journal.jobs.push(queued_job(profile, task, true));
        let path = self.path.clone();
        let store = self.journal_store.clone();
        let plan_store = self.plan_store.clone();
        let (tx, rx) = mpsc::channel();
        self.permit = Some(permit);
        let worker = thread::spawn(move || {
            // The ordering is a recovery contract: never advance the schedule
            // unless an interrupted job can be discovered after a crash.
            let result = match store(&mut journal, &path) {
                Err(error) => DispatchCommit::Scheduled {
                    journal: None,
                    plans: None,
                    error: Some(format!(
                        "Cannot save scheduled job: {error:#}. New jobs are stopped; the schedule was not advanced."
                    )),
                },
                Ok(()) => match plan_store(&mut plans, &plans_path) {
                    Ok(()) => DispatchCommit::Scheduled {
                        journal: Some(journal),
                        plans: Some(plans),
                        error: None,
                    },
                    Err(error) => DispatchCommit::Scheduled {
                        journal: Some(journal),
                        plans: None,
                        error: Some(format!(
                            "Backup queued, but its next due time could not be saved: {error:#}. New jobs are stopped; restart and review interrupted work before scheduling resumes."
                        )),
                    },
                },
            };
            let _ = tx.send(result);
        });
        self.dispatching = Some(Pending::new(rx, worker));
        true
    }

    /// Accepted edits stay invisible until the durable save completes.
    pub fn edit_plans(&mut self, mut plans: crate::plans::Plans, entry: history::Entry) -> bool {
        if self.blocked || self.running() || self.lifecycle.finishing() {
            return false;
        }
        let Some(permit) = self.execution.acquire(self.cancel.clone(), false) else {
            return false;
        };
        let path = self.path.with_file_name("plans.json");
        let history_path = self.path.with_file_name("history.jsonl");
        let store = self.plan_store.clone();
        let (tx, rx) = mpsc::channel();
        self.permit = Some(permit);
        let worker = thread::spawn(move || {
            let result = match (|| -> anyhow::Result<()> {
                let previous = crate::plans::Plans::load(&path)?;
                for plan in &plans.items {
                    if !previous.items.iter().any(|old| old.id == plan.id) {
                        anyhow::ensure!(
                            plan.folders.iter().all(|folder| folder.is_dir()),
                            "Some source folders do not exist on this computer. Review the paths before saving this plan"
                        );
                    }
                }
                store(&mut plans, &path)
            })() {
                Ok(()) => {
                    let warning = history::append(&history_path, &entry)
                        .err()
                        .map(|e| format!("Plan saved, but Activity could not be saved: {e:#}"));
                    DispatchCommit::Edited(Ok(PlanCommit {
                        plans,
                        entry,
                        warning,
                    }))
                }
                Err(e) => {
                    DispatchCommit::Edited(Err(format!("Plan changes were not saved: {e:#}")))
                }
            };
            let _ = tx.send(result);
        });
        self.dispatching = Some(Pending::new(rx, worker));
        true
    }

    pub fn recovery_count(&self) -> usize {
        self.journal
            .jobs
            .iter()
            .filter(|job| job.needs_recovery())
            .count()
    }
    pub fn recovery_blocks(&self, profile: &Profile) -> bool {
        self.journal.jobs.iter().any(|job| {
            job.needs_recovery()
                && (job.provider_id == profile.id
                    || job.config.repository == profile.config.repository)
        })
    }
    pub fn confirm_restore(&mut self, id: &str, profile: &Profile) -> bool {
        // A pending completion owns a journal snapshot. Do not race its commit.
        if self.active() || self.lifecycle.finishing() || self.blocked {
            return false;
        }
        let Some(index) = self.journal.jobs.iter().position(|j| {
            j.id == id
                && j.provider_id == profile.id
                && j.config == profile.config
                && j.state == State::Succeeded
                && j.finished.is_some()
                && j.task.restored_selection().is_some()
        }) else {
            return false;
        };
        if self.journal.jobs[index].restore_confirmed.is_some() {
            return true;
        }
        if !self.begin_state_change(false) {
            return false;
        }
        self.pending_review = Some(Review::Restore {
            id: id.into(),
            time: history::now(),
        });
        self.persist_state();
        true
    }

    pub fn acknowledge_recovery(&mut self, id: &str) {
        if self.lifecycle.starting()
            || self.lifecycle.finishing()
            || self.dispatch_pending()
            || self.state_pending()
            || self.blocked
        {
            return;
        }
        if self
            .journal
            .jobs
            .iter()
            .any(|job| job.id == id && job.needs_recovery())
            && self.begin_state_change(false)
        {
            self.pending_review = Some(Review::Recovery(id.into()));
            self.persist_state();
        }
    }
    fn hold_preflight(&mut self, index: usize, detail: String) {
        // Keep the existing execution permit across the Running -> waiting write.
        // Its rollback snapshot must be captured before changing the visible job.
        if !self.begin_state_change(true) {
            return;
        }
        let cancelled = self.cancel.load(Ordering::Relaxed);
        let job = &mut self.journal.jobs[index];
        job.state = if cancelled {
            State::Cancelled
        } else {
            State::Queued
        };
        job.started = None;
        job.finished = cancelled.then(history::now);
        job.detail = if cancelled {
            "Cancelled before the operation started.".into()
        } else {
            detail
        };
        self.clear_job();
        self.persist_state();
    }
    pub fn watch_sources(&mut self, mut guards: Vec<crate::source_mounts::Guard>) {
        for job in &self.journal.jobs {
            if job.state.unfinished() {
                guards.extend(job.config.destination_drive.clone());
            }
            if job.state.unfinished()
                && let Task::Backup {
                    source_mounts: Some(saved),
                    ..
                } = &job.task
            {
                guards.extend(saved.clone());
            }
        }
        self.source_monitor.watch(guards);
    }
    pub fn condition_wait(
        &self,
        policy: &crate::backup_conditions::Policy,
        config: &vaultbox::Config,
    ) -> Option<&'static str> {
        policy.waiting(
            self.conditions_monitor.state(),
            crate::network_status::config_uses_network(config),
        )
    }
    pub fn network_state(&self) -> crate::network_status::State {
        self.network_monitor.state()
    }
    #[cfg(test)]
    pub fn set_network_probe(&mut self, probe: crate::network_status::Probe) {
        self.network_monitor = crate::network_status::Monitor::new(probe);
    }
    pub fn source_problem(&self, guards: &[crate::source_mounts::Guard]) -> Option<String> {
        self.source_monitor.problem(guards)
    }

    pub fn launch(
        &mut self,
        id: &str,
        password: String,
        credentials: &crate::credentials::Credentials,
        retention: crate::credentials::Retention,
        wake: impl Fn() + Send + Sync + 'static,
    ) {
        if self.blocked || self.running() {
            return;
        }
        let Some(index) = self.journal.jobs.iter().position(|job| job.id == id) else {
            return;
        };
        let job = &self.journal.jobs[index];
        if job.state != State::Queued || (crate::cloud_store::waiting() && uses_cloud(job)) {
            return;
        }
        if let Task::Backup {
            source_mounts: Some(guards),
            ..
        } = &job.task
            && self.source_problem(guards).is_some()
        {
            return;
        }
        if let Some(drive) = job
            .config
            .destination_drive
            .as_ref()
            .filter(|_| job.task.needs_password())
            && self.source_problem(std::slice::from_ref(drive)).is_some()
        {
            return;
        }
        if waits_for_network(job) && self.network_state() == crate::network_status::State::Offline {
            return;
        }
        if job.automatic
            && let Task::Backup { conditions, .. } = &job.task
            && self.condition_wait(conditions, &job.config).is_some()
        {
            return;
        }
        let Some(permit) = self.execution.acquire(self.cancel.clone(), false) else {
            return;
        };
        let password = Zeroizing::new(password);
        self.journal.jobs[index].state = State::Running;
        self.journal.jobs[index].started = Some(history::now());
        self.journal.jobs[index].detail.clear();
        self.journal.jobs[index].progress = None;
        self.journal.jobs[index].finished = None;
        // Saving can trim older completed jobs and change vector indices.
        let job = self.journal.jobs[index].clone();
        let mut journal = self.journal.clone();
        let path = self.path.clone();
        let store = self.journal_store.clone();
        self.journal.jobs[index].detail = "Saving operation before starting…".into();
        self.permit = Some(permit);
        let running_id = job.id.clone();
        self.cancel.store(false, Ordering::Relaxed);
        let cancel = self.cancel.clone();
        let (tx, rx) = mpsc::sync_channel(128);
        let wake = Arc::new(wake);
        let credentials = credentials.clone();
        let access = job.task.needs_password().then(|| {
            crate::repository_access::Access::prepare(
                &credentials,
                &job.config.repository,
                password.to_string(),
                retention,
            )
        });
        let network_probe = self.network_monitor.probe();
        let unattended = crate::worker::active();
        let worker = thread::spawn(move || {
            // Admission remains held while this worker performs the durable
            // write. No credential lookup or storage command may precede it.
            if let Err(error) = store(&mut journal, &path) {
                let _ = tx.send(Message::StartFailed(format!(
                    "Cannot save job journal: {error:#}. Operation was not started; new jobs are stopped."
                )));
                wake();
                return;
            }
            if tx.send(Message::StartSaved(journal)).is_err() {
                return;
            }
            wake();
            if cancel.load(Ordering::Relaxed) {
                let _ = tx.send(Message::Done(Err(
                    "Cancelled before the operation started.".into(),
                )));
                wake();
                return;
            }
            if job.automatic
                && let Task::Backup { conditions, .. } = &job.task
                && conditions.observed()
                && let Some(reason) = conditions.waiting(
                    crate::backup_conditions::inspect(),
                    crate::network_status::config_uses_network(&job.config),
                )
            {
                let _ = tx.send(Message::ConditionsUnavailable(reason.into()));
                wake();
                return;
            }
            let _policy = crate::worker::job_policy(unattended);
            if let Some(drive) = job
                .config
                .destination_drive
                .as_ref()
                .filter(|_| job.task.needs_password())
                && let Err(error) = crate::local_backup::pin(drive, &cancel)
            {
                let _ = tx.send(Message::SourceUnavailable(format!("{error:#}")));
                wake();
                return;
            }
            if waits_for_network(&job) && network_probe() == crate::network_status::State::Offline {
                let _ = tx.send(Message::NetworkOffline);
                wake();
                return;
            }
            if let Task::Backup {
                source_mounts: Some(guards),
                folders,
                ..
            } = &job.task
                && let Err(error) = crate::source_mounts::coverage(guards, folders)
                    .and_then(|_| crate::source_mounts::verify(guards, &cancel))
            {
                let _ = tx.send(Message::SourceUnavailable(format!("{error:#}")));
                wake();
                return;
            }
            if uses_cloud(&job)
                && crate::cloud_store::enabled()
                && crate::cloud_store::key(&cancel).is_err()
            {
                let _ = tx.send(Message::CloudLocked);
                wake();
                return;
            }
            let updates = tx.clone();
            let repaint = wake.clone();
            let execute = |password: &str| {
                operations::execute(
                    &job.task,
                    &operations::Runtime {
                        config: &job.config,
                        password,
                        rclone_config: None,
                    },
                    &cancel,
                    move |u| {
                        let _ = updates.send(Message::Update(u));
                        repaint();
                    },
                )
            };
            let result = if let Some(access) = access {
                access.run(&cancel, execute).map(|completed| {
                    if let Some(warning) = completed.warning {
                        let _ = tx.send(Message::CredentialWarning(warning));
                    }
                    completed.value
                })
            } else {
                execute(&password)
            };
            let source_lost = result.as_ref().err().is_some_and(|error| {
                error
                    .downcast_ref::<crate::source_mounts::ChangedDuringBackup>()
                    .is_some()
            });
            let result = result.map_err(|error| format!("{error:#}"));
            let message = if source_lost {
                Message::SourceLost(result.unwrap_err())
            } else {
                Message::Done(result)
            };
            let _ = tx.send(message);
            wake();
        });
        self.lifecycle = JobLifecycle::Starting {
            id: running_id,
            pending: Pending::new(rx, worker),
        };
    }
    fn clear_job(&mut self) {
        if let Some(worker) = std::mem::take(&mut self.lifecycle).disconnect() {
            self.retired.push(worker);
        }
    }
    fn clear_queue_persistence(&mut self) -> Option<Journal> {
        match std::mem::take(&mut self.queue_persistence) {
            QueuePersistence::Idle => None,
            QueuePersistence::Editing { before } => Some(before),
            QueuePersistence::Saving {
                before, pending, ..
            } => {
                self.retired.push(pending.disconnect());
                Some(before)
            }
        }
    }
    fn clear_dispatch(&mut self) {
        if let Some(pending) = self.dispatching.take() {
            self.retired.push(pending.disconnect());
        }
    }
    fn reap_workers(&mut self) {
        let mut index = 0;
        while index < self.retired.len() {
            if self.retired[index].is_finished() {
                let _ = self.retired.swap_remove(index).join();
            } else {
                index += 1;
            }
        }
    }
    pub fn poll(&mut self) -> Vec<Event> {
        self.reap_workers();
        self.source_monitor.poll();
        self.plan_monitor.poll();
        self.network_monitor.poll();
        self.apply_deferred_cancellations();
        if let Some(pending) = self.queue_persistence.pending() {
            let result = match pending.try_recv() {
                Err(mpsc::TryRecvError::Empty) => return vec![],
                Ok(result) => result,
                Err(mpsc::TryRecvError::Disconnected) => Err("Job state persistence stopped unexpectedly. Jobs are blocked; restart to review interrupted work.".into()),
            };
            let QueuePersistence::Saving {
                before,
                dirty,
                pending,
            } = std::mem::take(&mut self.queue_persistence)
            else {
                unreachable!()
            };
            self.retired.push(pending.disconnect());
            match result {
                Ok(journal) if dirty => {
                    // Retention from the acknowledged save cannot discard newer
                    // requests from the live projection. Roll back to this latest
                    // durable snapshot if the follow-up batch fails.
                    let retained: std::collections::HashSet<_> =
                        journal.jobs.iter().map(|job| job.id.as_str()).collect();
                    let removed: std::collections::HashSet<_> = before
                        .jobs
                        .iter()
                        .filter(|job| !retained.contains(job.id.as_str()))
                        .map(|job| job.id.as_str())
                        .collect();
                    self.journal
                        .jobs
                        .retain(|job| !removed.contains(job.id.as_str()));
                    self.queue_persistence = QueuePersistence::Editing { before: journal };
                    self.persist_state();
                    return vec![];
                }
                Ok(journal) => {
                    self.journal = journal;
                    self.pending_review = None;
                    if self.lifecycle.id().is_none() {
                        self.permit = None;
                    }
                }
                Err(error) => {
                    self.queue_persistence = QueuePersistence::Editing { before };
                    return self.state_save_failed(error);
                }
            }
        }
        if let Some(rx) = &self.dispatching {
            match rx.try_recv() {
                Ok(commit) => {
                    self.clear_dispatch();
                    self.permit = None;
                    match commit {
                        DispatchCommit::Edited(result) => {
                            self.apply_deferred_cancellations();
                            return vec![match result {
                                Ok(commit) => Event::PlanEdited {
                                    plans: commit.plans,
                                    entry: Box::new(commit.entry),
                                    warning: commit.warning,
                                },
                                Err(error) => Event::PlanEditFailed(error),
                            }];
                        }
                        DispatchCommit::Scheduled {
                            journal,
                            plans,
                            error,
                        } => {
                            if let Some(journal) = journal {
                                self.journal = journal;
                            }
                            if let Some(error) = error {
                                self.blocked = true;
                                self.error = Some(error.clone());
                                return vec![Event::Warning(error)];
                            }
                            self.apply_deferred_cancellations();
                            return plans.into_iter().map(Event::ScheduleSaved).collect();
                        }
                    }
                }
                Err(mpsc::TryRecvError::Empty) => return vec![],
                Err(mpsc::TryRecvError::Disconnected) => {
                    self.clear_dispatch();
                    self.permit = None;
                    self.blocked = true;
                    return vec![Event::Warning("Plan persistence stopped unexpectedly. Jobs are blocked; restart to review interrupted work.".into())];
                }
            }
        }
        if let Some(rx) = self.lifecycle.completion() {
            match rx.try_recv() {
                Ok(commit) => {
                    self.clear_job();
                    self.journal = commit.journal;
                    self.blocked |= !commit.persisted;
                    self.permit = None;
                    self.apply_deferred_cancellations();
                    let mut events: Vec<_> =
                        commit.warnings.into_iter().map(Event::Warning).collect();
                    events.push(Event::Finished {
                        job: Box::new(commit.job),
                        output: commit.output,
                        entry: commit.entry.map(Box::new),
                        persisted: commit.persisted,
                    });
                    return events;
                }
                Err(mpsc::TryRecvError::Empty) => return Vec::new(),
                Err(mpsc::TryRecvError::Disconnected) => {
                    self.clear_job();
                    self.blocked = true;
                    self.permit = None;
                    return vec![Event::Warning("The persistence worker stopped. Jobs are blocked; restart to review interrupted work.".into())];
                }
            }
        }
        let mut messages = Vec::new();
        if let Some(rx) = self.lifecycle.inbox() {
            for _ in 0..128 {
                match rx.try_recv() {
                    Ok(message) => messages.push(message),
                    Err(mpsc::TryRecvError::Empty) => break,
                    Err(mpsc::TryRecvError::Disconnected) => {
                        if self.lifecycle.id().is_some()
                            && !messages.iter().any(|m| {
                                matches!(
                                    m,
                                    Message::Done(_)
                                        | Message::StartFailed(_)
                                        | Message::SourceLost(_)
                                        | Message::CloudLocked
                                        | Message::SourceUnavailable(_)
                                        | Message::NetworkOffline
                                        | Message::ConditionsUnavailable(_)
                                )
                            })
                        {
                            let reason = "The job worker stopped unexpectedly. Inspect partial output before trying again.".to_string();
                            if self.lifecycle.starting()
                                && !messages
                                    .iter()
                                    .any(|message| matches!(message, Message::StartSaved(_)))
                            {
                                messages.push(Message::StartFailed(reason));
                            } else {
                                messages.push(Message::Done(Err(reason)));
                            }
                        }
                        break;
                    }
                }
            }
        }
        let mut events = Vec::new();
        for message in messages {
            let Some(index) = self
                .journal
                .jobs
                .iter()
                .position(|j| Some(j.id.as_str()) == self.lifecycle.id())
            else {
                continue;
            };
            match message {
                Message::StartSaved(journal) => {
                    // No journal mutation was admitted while this snapshot was
                    // in flight. Adopt retention changes before later updates.
                    self.journal = journal;
                    self.lifecycle.acknowledge_start();
                }
                Message::StartFailed(reason) => {
                    self.blocked = true;
                    self.journal.jobs[index].state = State::Interrupted;
                    self.journal.jobs[index].detail = reason.clone();
                    self.clear_job();
                    self.permit = None;
                    events.push(Event::Warning(reason));
                }
                Message::CredentialWarning(error) => events.push(Event::Warning(error)),
                Message::Update(Update::Log(line)) => events.push(Event::Log(line)),
                Message::Update(Update::Progress(progress)) => {
                    self.journal.jobs[index].progress = Some(progress)
                }
                Message::ConditionsUnavailable(reason) => {
                    self.conditions_monitor.invalidate();
                    self.hold_preflight(index, reason);
                }
                Message::NetworkOffline => {
                    self.network_monitor.record_offline();
                    self.hold_preflight(index, crate::network_status::WAITING.into());
                }
                Message::SourceUnavailable(reason) => {
                    self.source_monitor.invalidate();
                    self.hold_preflight(index, format!("Waiting for source drive: {reason}"));
                }
                Message::CloudLocked => {
                    self.hold_preflight(
                        index,
                        format!(
                            "{}. Open Settings → Credentials; this job resumes after unlock.",
                            crate::cloud_store::WAITING
                        ),
                    );
                    if self.journal.jobs[index].state == State::Queued {
                        events.push(Event::Warning(crate::cloud_store::WAITING.into()));
                    }
                }
                message @ (Message::Done(_) | Message::SourceLost(_)) => {
                    let (result, source_lost) = match message {
                        Message::SourceLost(error) => (Err(error), true),
                        Message::Done(result) => (result, false),
                        _ => unreachable!(),
                    };
                    let previous = self.journal.jobs[index].clone();
                    let job = &mut self.journal.jobs[index];
                    job.finished = Some(history::now());
                    let output = match result {
                        Ok(output) => {
                            job.state = State::Succeeded;
                            match &output {
                                Output::Completed(detail)
                                | Output::BackupCompleted { detail, .. } => {
                                    job.detail = jobs::bounded_detail(detail)
                                }
                                Output::Comparison(result) => {
                                    job.detail = format!(
                                        "Comparison complete: {} added, {} removed, {} changed entries. Detailed paths remain in memory; reopen What changed between backups to compare again after restart.",
                                        result.added, result.removed, result.changed
                                    );
                                }
                                Output::Retention(preview) => {
                                    job.detail = format!("Preview only. {}", preview.description());
                                    job.retention = Some(preview.clone());
                                }
                                _ => {}
                            }
                            Some(output)
                        }
                        Err(error) => {
                            job.state = if self.cancel.load(Ordering::Relaxed) && !source_lost {
                                State::Cancelled
                            } else {
                                State::Failed
                            };
                            job.detail = jobs::bounded_detail(&error);
                            if job.state != State::Cancelled
                                || !matches!(job.task, Task::List { .. })
                            {
                                events.push(Event::Warning(format!(
                                    "{} / {}: {}",
                                    job.provider_name,
                                    job.task.label(),
                                    job.detail
                                )));
                            }
                            None
                        }
                    };
                    let job = job.clone();
                    let entry = (!job.task.read_only() || matches!(job.task, Task::Check { .. }))
                        .then(|| history::Entry {
                            time: job.finished.unwrap_or_default(),
                            provider_id: job.provider_id.clone(),
                            provider_name: job.provider_name.clone(),
                            action: job.task.label().into(),
                            source: if job.automatic { "Automatic" } else { "Manual" }.into(),
                            outcome: job.state.label().into(),
                            seconds: job
                                .finished
                                .unwrap_or_default()
                                .saturating_sub(job.started.unwrap_or_default())
                                as f64,
                            detail: job.detail.chars().take(4000).collect(),
                        });
                    // Keep admission until durable completion, but never wait on
                    // fsync or the Activity lock from the rendering thread.
                    let mut journal = self.journal.clone();
                    self.journal.jobs[index] = previous;
                    self.journal.jobs[index].detail = "Saving operation result…".into();
                    let path = self.path.clone();
                    let (tx, rx) = mpsc::channel();
                    let worker = thread::spawn(move || {
                        let mut warnings = Vec::new();
                        let persisted = match journal.save(&path) {
                            Ok(()) => true,
                            Err(error) => {
                                warnings.push(format!(
                                    "Cannot save job journal: {error:#}. New jobs are stopped."
                                ));
                                false
                            }
                        };
                        if let Some(entry) = &entry
                            && let Err(error) =
                                history::append(&path.with_file_name("history.jsonl"), entry)
                        {
                            warnings.push(format!(
                                "Job finished, but Activity could not be saved: {error:#}"
                            ));
                        }
                        let _ = tx.send(Commit {
                            journal,
                            job,
                            output,
                            entry,
                            persisted,
                            warnings,
                        });
                    });
                    let id = self
                        .lifecycle
                        .id()
                        .expect("Completion belongs to a running job")
                        .to_owned();
                    self.clear_job();
                    self.lifecycle = JobLifecycle::SavingResult {
                        id,
                        pending: Pending::new(rx, worker),
                    };
                }
            }
        }
        if let Some(error) = self.take_error() {
            events.push(Event::Warning(error));
        }
        events
    }
    #[cfg(test)]
    pub fn test_receive(&mut self, rx: Receiver<Message>) {
        match &mut self.lifecycle {
            JobLifecycle::Starting { pending, .. } | JobLifecycle::Running { pending, .. } => {
                pending.rx = rx;
                pending.keepalive = None;
            }
            _ => panic!("A fixture job must be active before assigning its inbox"),
        }
    }
    #[cfg(test)]
    pub fn save_fixture(&mut self) -> bool {
        self.settle_state_fixture();
        self.save()
    }
    #[cfg(test)]
    pub fn fixture(&mut self) -> &mut Journal {
        self.settle_state_fixture();
        &mut self.journal
    }
    #[cfg(test)]
    pub fn enqueue_fixture(&mut self, profile: &Profile, task: Task, automatic: bool) -> bool {
        let accepted = self.enqueue_source(profile, task, automatic);
        self.settle_state_fixture();
        accepted && !self.blocked()
    }
    #[cfg(test)]
    pub fn settle_state_fixture(&mut self) {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(8);
        while self.state_pending() {
            self.poll();
            assert!(
                std::time::Instant::now() < deadline,
                "Queue fixture did not settle"
            );
            thread::sleep(std::time::Duration::from_millis(5));
        }
    }
    #[cfg(test)]
    pub fn test_running(&mut self, running: Option<String>) {
        self.clear_job();
        if let Some(id) = running {
            let (tx, rx) = mpsc::channel();
            let mut pending = Pending::new(rx, thread::spawn(|| {}));
            pending.keepalive = Some(tx);
            self.lifecycle = JobLifecycle::Running { id, pending };
        }
    }
    #[cfg(test)]
    pub fn test_unblock(&mut self) {
        self.blocked = false;
    }
    #[cfg(test)]
    pub fn test_receiver(&self) -> Option<&Receiver<Message>> {
        self.lifecycle.inbox()
    }
    #[cfg(test)]
    pub fn test_cancelled(&self) -> bool {
        self.cancel.load(Ordering::Relaxed)
    }
    #[cfg(test)]
    pub fn running_id(&self) -> Option<&str> {
        self.lifecycle.id()
    }
}
impl Drop for Runtime {
    fn drop(&mut self) {
        self.request_cancel();
        // Disconnect bounded channels before joining: an abandoned UI must not
        // leave its worker blocked while holding storage ownership.
        self.clear_job();
        self.clear_dispatch();
        self.clear_queue_persistence();
        for worker in self.retired.drain(..) {
            let _ = worker.join();
        }
        if let Some(lock) = &self._lock {
            use std::os::fd::AsRawFd;
            // Forked command children may briefly inherit the descriptor before exec.
            // Release ownership explicitly instead of waiting for their copies to close.
            unsafe {
                libc::flock(lock.as_raw_fd(), libc::LOCK_UN);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn disconnected_job_worker_has_distinct_start_and_running_outcomes() {
        use std::time::{Duration, Instant};
        for starting in [true, false] {
            let root = tempfile::tempdir().unwrap();
            let mut runtime = Runtime::new(root.path().join("jobs.json"));
            let profile = queue_profile(root.path());
            assert!(runtime.enqueue_fixture(&profile, Task::Snapshots, false));
            let id = runtime.jobs()[0].id.clone();
            runtime.journal.jobs[0].state = State::Running;
            runtime.permit = runtime.execution.acquire(runtime.cancel.clone(), false);
            let (tx, rx) = mpsc::channel();
            let pending = Pending::new(rx, thread::spawn(move || drop(tx)));
            runtime.lifecycle = if starting {
                JobLifecycle::Starting { id, pending }
            } else {
                JobLifecycle::Running { id, pending }
            };
            let deadline = Instant::now() + Duration::from_secs(3);
            while runtime.running() {
                runtime.poll();
                assert!(Instant::now() < deadline);
                thread::sleep(Duration::from_millis(1));
            }
            assert!(matches!(runtime.lifecycle, JobLifecycle::Idle));
            assert_eq!(runtime.blocked(), starting);
            assert_eq!(
                runtime.jobs()[0].state,
                if starting {
                    State::Interrupted
                } else {
                    State::Failed
                }
            );
            assert!(
                runtime
                    .execution
                    .acquire(Arc::new(AtomicBool::new(false)), false)
                    .is_some()
            );
        }
    }
    #[test]
    fn disconnected_queue_writer_rolls_back_without_losing_unsaved_intent() {
        use std::time::{Duration, Instant};
        let root = tempfile::tempdir().unwrap();
        let mut runtime = Runtime::new(root.path().join("jobs.json"));
        runtime.journal_store = Arc::new(|_, _| panic!("synthetic writer failure"));
        assert!(runtime.enqueue_source(&queue_profile(root.path()), Task::Snapshots, false));
        assert!(matches!(
            runtime.queue_persistence,
            QueuePersistence::Saving { .. }
        ));
        let deadline = Instant::now() + Duration::from_secs(3);
        while runtime.state_pending() {
            runtime.poll();
            assert!(Instant::now() < deadline);
            thread::sleep(Duration::from_millis(1));
        }
        assert!(matches!(runtime.queue_persistence, QueuePersistence::Idle));
        assert!(runtime.blocked());
        assert_eq!(runtime.jobs()[0].state, State::Interrupted);
        assert!(runtime.jobs()[0].detail.contains("not started"));
    }
    #[test]
    fn dropping_runtime_disconnects_bounded_job_inbox_before_joining_worker() {
        use std::time::Duration;
        let root = tempfile::tempdir().unwrap();
        let mut runtime = Runtime::new(root.path().join("jobs.json"));
        let (tx, rx) = mpsc::sync_channel(1);
        let (started_tx, started_rx) = mpsc::channel();
        let (done_tx, done_rx) = mpsc::channel();
        let worker = thread::spawn(move || {
            tx.send(Message::Update(Update::Log("first".into())))
                .unwrap();
            started_tx.send(()).unwrap();
            while tx
                .send(Message::Update(Update::Log("blocked producer".into())))
                .is_ok()
            {}
            done_tx.send(()).unwrap();
        });
        runtime.lifecycle = JobLifecycle::Running {
            id: "fixture".into(),
            pending: Pending::new(rx, worker),
        };
        started_rx.recv_timeout(Duration::from_secs(3)).unwrap();
        let (dropped_tx, dropped_rx) = mpsc::channel();
        let owner = thread::spawn(move || {
            drop(runtime);
            dropped_tx.send(()).unwrap();
        });
        dropped_rx.recv_timeout(Duration::from_secs(3)).unwrap();
        done_rx.recv_timeout(Duration::from_secs(3)).unwrap();
        owner.join().unwrap();
    }
    use crate::credentials::{Credentials, Retention};
    #[test]
    fn automatic_laptop_hold_does_not_block_an_explicit_manual_run() {
        let root = tempfile::tempdir().unwrap();
        let mut runtime = Runtime::new(root.path().join("jobs.json"));
        let profile = vaultbox::catalog::Profile {
            id: "fixture".into(),
            config: vaultbox::Config::defaults(root.path()),
        };
        let task = Task::Backup {
            hooks: Default::default(),
            folders: vec![root.path().into()],
            computer: None,
            tag: None,
            source_mounts: None,
            extra_excludes: vec![],
            expected_excludes: None,
            wait_for_network: false,
            conditions: crate::backup_conditions::Policy {
                ac_only: true,
                ..Default::default()
            },
        };
        assert!(runtime.enqueue_fixture(&profile, task, true));
        let id = runtime.jobs()[0].id.clone();
        let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let writes = calls.clone();
        runtime.journal_store = Arc::new(move |_, _| {
            writes.fetch_add(1, Ordering::Relaxed);
            anyhow::bail!("stop before any storage tool")
        });
        let credentials = Credentials::ephemeral();
        runtime.launch(&id, String::new(), &credentials, Retention::Once, || {});
        assert!(!runtime.running());
        assert_eq!(calls.load(Ordering::Relaxed), 0);
        runtime.journal.jobs[0].automatic = false;
        runtime.launch(&id, String::new(), &credentials, Retention::Once, || {});
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while runtime.running() {
            runtime.poll();
            assert!(std::time::Instant::now() < deadline);
            thread::sleep(std::time::Duration::from_millis(5));
        }
        assert_eq!(calls.load(Ordering::Relaxed), 1);
        assert!(runtime.blocked());
    }

    #[test]
    fn lifecycle_stop_waits_for_adapter_and_durable_queue_cancellation() {
        for cancel_running in [false, true] {
            let root = tempfile::tempdir().unwrap();
            let path = root.path().join("jobs.json");
            let mut runtime = Runtime::new(path.clone());
            let profile = vaultbox::catalog::Profile {
                id: "fixture".into(),
                config: vaultbox::Config::defaults(root.path()),
            };
            assert!(runtime.enqueue_fixture(&profile, Task::Snapshots, false));
            assert_eq!(runtime.stop_outcome(false), StopOutcome::Open);
            let execution = runtime.execution();
            let cancel = Arc::new(AtomicBool::new(false));
            let permit = execution.acquire(cancel.clone(), false).unwrap();
            runtime.request_stop(cancel_running);
            assert_eq!(cancel.load(Ordering::Relaxed), cancel_running);
            assert_eq!(runtime.stop_outcome(false), StopOutcome::Waiting);
            drop(permit);
            assert_eq!(runtime.stop_outcome(true), StopOutcome::Waiting);
            assert_eq!(runtime.jobs()[0].state, State::Queued);
            assert_eq!(runtime.stop_outcome(false), StopOutcome::Waiting);
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
            loop {
                runtime.tick(&[]);
                if runtime.stop_outcome(false) == StopOutcome::Ready {
                    break;
                }
                assert!(std::time::Instant::now() < deadline);
                thread::sleep(std::time::Duration::from_millis(5));
            }
            assert_eq!(
                Journal::load(&path).unwrap().jobs[0].state,
                State::Cancelled
            );
            assert!(!runtime.enqueue_source(&profile, Task::Snapshots, false));
        }
    }
    #[test]
    fn lifecycle_stop_reports_failed_cancellation_instead_of_ready() {
        let root = tempfile::tempdir().unwrap();
        let mut runtime = Runtime::new(root.path().join("jobs.json"));
        let profile = vaultbox::catalog::Profile {
            id: "fixture".into(),
            config: vaultbox::Config::defaults(root.path()),
        };
        assert!(runtime.enqueue_fixture(&profile, Task::Snapshots, false));
        runtime.journal_store = Arc::new(|_, _| anyhow::bail!("injected write failure"));
        runtime.request_stop(true);
        assert_eq!(runtime.stop_outcome(false), StopOutcome::Waiting);
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while runtime.running() {
            runtime.tick(&[]);
            assert!(std::time::Instant::now() < deadline);
            thread::sleep(std::time::Duration::from_millis(5));
        }
        assert_eq!(runtime.stop_outcome(false), StopOutcome::Blocked);
    }
    #[test]
    fn manual_plan_save_holds_admission_and_shutdown_without_blocking_poll() {
        use std::sync::Mutex;
        use std::time::{Duration, Instant};
        for fail in [false, true] {
            let root = tempfile::tempdir().unwrap();
            let mut runtime = Runtime::new(root.path().join("jobs.json"));
            let plans = crate::plans::Plans::load(&root.path().join("plans.json")).unwrap();
            let entry = history::Entry {
                time: 1,
                provider_id: "test".into(),
                provider_name: "Test".into(),
                action: "Edit plan".into(),
                source: "Manual".into(),
                outcome: "Succeeded".into(),
                seconds: 0.,
                detail: "Test".into(),
            };
            let (entered_tx, entered_rx) = mpsc::channel();
            let (release_tx, release_rx) = mpsc::channel();
            let release_rx = Mutex::new(release_rx);
            runtime.plan_store = Arc::new(move |plans, path| {
                entered_tx.send(()).unwrap();
                release_rx
                    .lock()
                    .unwrap()
                    .recv_timeout(Duration::from_secs(5))
                    .unwrap();
                if fail {
                    anyhow::bail!("injected plan save failure");
                }
                plans.save(path)
            });
            let started = Instant::now();
            assert!(runtime.edit_plans(plans.clone(), entry.clone()));
            assert!(started.elapsed() < Duration::from_secs(1));
            entered_rx.recv_timeout(Duration::from_secs(3)).unwrap();
            assert!(runtime.running());
            assert!(!runtime.edit_plans(plans, entry));
            assert!(runtime.poll().is_empty());
            assert!(!root.path().join("plans.json").exists());
            assert!(!root.path().join("history.jsonl").exists());
            let execution = runtime.execution();
            execution.stop();
            assert!(!execution.ready_to_close());
            release_tx.send(()).unwrap();
            let deadline = Instant::now() + Duration::from_secs(5);
            let events = loop {
                let events = runtime.poll();
                if !events.is_empty() {
                    break events;
                }
                assert!(Instant::now() < deadline);
                thread::sleep(Duration::from_millis(5));
            };
            assert!(execution.ready_to_close());
            assert!(!runtime.running());
            if fail {
                assert!(
                    matches!(&events[0], Event::PlanEditFailed(error) if error.contains("injected"))
                );
                assert!(!root.path().join("history.jsonl").exists());
            } else {
                assert!(matches!(
                    &events[0],
                    Event::PlanEdited { warning: None, .. }
                ));
                assert!(
                    crate::plans::Plans::load(&root.path().join("plans.json"))
                        .unwrap()
                        .revision
                        .is_some()
                );
                assert_eq!(
                    history::load(&root.path().join("history.jsonl"))
                        .unwrap()
                        .len(),
                    1
                );
            }
        }
    }

    #[test]
    fn manual_plan_history_failure_preserves_the_durable_plan() {
        let root = tempfile::tempdir().unwrap();
        let mut runtime = Runtime::new(root.path().join("jobs.json"));
        std::fs::create_dir(root.path().join("history.jsonl")).unwrap();
        let plans = crate::plans::Plans::load(&root.path().join("plans.json")).unwrap();
        let entry = history::Entry {
            time: 1,
            provider_id: "test".into(),
            provider_name: "Test".into(),
            action: "Edit plan".into(),
            source: "Manual".into(),
            outcome: "Succeeded".into(),
            seconds: 0.,
            detail: "Test".into(),
        };
        assert!(runtime.edit_plans(plans, entry));
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        loop {
            let events = runtime.poll();
            if !events.is_empty() {
                assert!(
                    matches!(&events[0], Event::PlanEdited { warning: Some(warning), .. } if warning.contains("Plan saved, but Activity"))
                );
                break;
            }
            assert!(std::time::Instant::now() < deadline);
            thread::sleep(std::time::Duration::from_millis(5));
        }
        assert!(!runtime.blocked());
        assert!(!runtime.running());
        assert!(
            crate::plans::Plans::load(&root.path().join("plans.json"))
                .unwrap()
                .revision
                .is_some()
        );
    }

    fn queue_profile(root: &std::path::Path) -> Profile {
        Profile {
            id: "queue-fixture".into(),
            config: vaultbox::Config::defaults(root),
        }
    }
    #[test]
    fn automatic_retention_only_follows_persisted_success_once() {
        use std::time::{Duration, Instant};
        for (succeeded, persist, has_snapshot) in [
            (true, true, true),
            (false, true, true),
            (true, false, true),
            (true, true, false),
        ] {
            let root = tempfile::tempdir().unwrap();
            let path = root.path().join("jobs.json");
            let profile = queue_profile(root.path());
            let policy = crate::plans::Retention::default();
            let plan: crate::plans::Plan = serde_json::from_value(serde_json::json!({
                "id":"retention-test", "name":"Test plan", "provider_id":profile.id,
                "config":profile.config, "folders":[root.path()], "interval_hours":24,
                "enabled":false, "next_due":0, "retention":policy,
                "automatic_retention":{"policy":policy,"prune":false}
            }))
            .unwrap();
            let mut runtime = Runtime::new(path.clone());
            assert!(runtime.enqueue_fixture(&profile, plan.task(), false));
            runtime.journal.jobs[0].state = State::Running;
            runtime.test_running(Some(runtime.jobs()[0].id.clone()));
            runtime.permit = runtime.execution.acquire(runtime.cancel.clone(), false);
            if !persist {
                std::fs::remove_file(&path).unwrap();
                std::fs::create_dir(&path).unwrap();
            }
            let (tx, rx) = mpsc::channel();
            runtime.test_receive(rx);
            tx.send(Message::Done(if succeeded {
                Ok(Output::BackupCompleted {
                    detail: "Test backup completed".into(),
                    snapshot: has_snapshot.then(|| "a".repeat(64)),
                })
            } else {
                Err("partial or failed backup".into())
            }))
            .unwrap();
            drop(tx);
            let deadline = Instant::now() + Duration::from_secs(5);
            let mut finished = false;
            while !finished {
                finished = runtime
                    .tick(std::slice::from_ref(&plan))
                    .iter()
                    .any(|e| matches!(e, Event::Finished { .. }));
                assert!(Instant::now() < deadline);
                thread::sleep(Duration::from_millis(5));
            }
            runtime.settle_state_fixture();
            runtime.tick(std::slice::from_ref(&plan));
            let expected = usize::from(succeeded && persist && has_snapshot);
            assert_eq!(
                runtime
                    .jobs()
                    .iter()
                    .filter(|j| matches!(j.task, Task::AutomaticRetention { .. }))
                    .count(),
                expected
            );
            if expected == 1 {
                let saved = Journal::load(&path).unwrap();
                assert!(
                    matches!(saved.jobs[1].task, Task::AutomaticRetention {ref plans_path, ..} if plans_path == &path.with_file_name("plans.json"))
                );
                assert!(saved.jobs[1].automatic);
                // An interrupted queued deletion is not replayed after restart.
                let restarted = Runtime::new(path.clone());
                assert!(!restarted.jobs()[1].state.unfinished());
            }
        }
    }

    #[test]
    fn queue_save_batches_new_requests_and_cancellation_without_blocking_poll() {
        use std::sync::{Mutex, atomic::AtomicUsize};
        use std::time::{Duration, Instant};
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("jobs.json");
        let profile = queue_profile(root.path());
        let mut runtime = Runtime::new(path.clone());
        assert!(runtime.save_fixture());
        let (entered_tx, entered_rx) = mpsc::channel();
        let (release_tx, release_rx) = mpsc::channel();
        let release_rx = Mutex::new(release_rx);
        let writes = Arc::new(AtomicUsize::new(0));
        let count = writes.clone();
        runtime.journal_store = Arc::new(move |journal, path| {
            if count.fetch_add(1, Ordering::SeqCst) == 0 {
                entered_tx.send(()).unwrap();
                release_rx
                    .lock()
                    .unwrap()
                    .recv_timeout(Duration::from_secs(5))
                    .unwrap();
            }
            journal.save(path)
        });
        let started = Instant::now();
        assert!(runtime.enqueue_source(&profile, Task::Snapshots, false));
        assert!(started.elapsed() < Duration::from_secs(1));
        entered_rx.recv_timeout(Duration::from_secs(2)).unwrap();
        let first = runtime.jobs()[0].id.clone();
        let started = Instant::now();
        assert!(runtime.poll().is_empty());
        assert!(runtime.enqueue_source(&profile, Task::Snapshots, false));
        runtime.cancel(&first);
        assert!(started.elapsed() < Duration::from_secs(1));
        assert!(
            runtime
                .execution()
                .acquire(Arc::new(AtomicBool::new(false)), false)
                .is_none()
        );
        assert!(Journal::load(&path).unwrap().jobs.is_empty());
        runtime.launch(
            &first,
            String::new(),
            &Credentials::new(root.path().join("credentials.json")),
            Retention::Once,
            || {},
        );
        assert!(runtime.running_id().is_none());
        release_tx.send(()).unwrap();
        runtime.settle_state_fixture();
        assert_eq!(writes.load(Ordering::SeqCst), 2);
        assert_eq!(runtime.jobs()[0].state, State::Cancelled);
        assert_eq!(runtime.jobs()[1].state, State::Queued);
        let saved: Journal = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        assert_eq!(saved.jobs[0].state, State::Cancelled);
        assert_eq!(saved.jobs[1].state, State::Queued);
        assert!(saved.jobs.iter().all(|job| job.started.is_none()));
    }
    #[test]
    fn failed_queue_save_preserves_intent_and_failed_cancellation_restores_durable_state() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("jobs.json");
        let profile = queue_profile(root.path());
        let mut runtime = Runtime::new(path.clone());
        assert!(runtime.save_fixture());
        runtime.journal_store = Arc::new(|_, _| anyhow::bail!("fixture disk full"));
        assert!(runtime.enqueue_source(&profile, Task::Snapshots, false));
        runtime.settle_state_fixture();
        assert!(runtime.blocked());
        assert_eq!(runtime.jobs()[0].state, State::Interrupted);
        assert!(runtime.jobs()[0].detail.contains("not started"));
        assert!(Journal::load(&path).unwrap().jobs.is_empty());
        drop(runtime);
        let mut runtime = Runtime::new(path.clone());
        assert!(runtime.enqueue_fixture(&profile, Task::Snapshots, false));
        let id = runtime.jobs()[0].id.clone();
        runtime.journal_store = Arc::new(|_, _| anyhow::bail!("fixture disk full"));
        runtime.cancel(&id);
        runtime.settle_state_fixture();
        assert!(runtime.blocked());
        assert_eq!(
            runtime.jobs()[0].state,
            State::Queued,
            "Unsaved cancellation must not look completed"
        );
        assert!(!runtime.cancel_queue());
        let saved: Journal = serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
        assert_eq!(saved.jobs[0].state, State::Queued);
    }
    #[test]
    fn failed_batched_save_does_not_resurrect_retired_history_as_interrupted_work() {
        use std::sync::atomic::AtomicUsize;
        let root = tempfile::tempdir().unwrap();
        let profile = queue_profile(root.path());
        let mut runtime = Runtime::new(root.path().join("jobs.json"));
        assert!(runtime.enqueue_fixture(&profile, Task::Snapshots, false));
        let template = runtime.jobs()[0].clone();
        runtime.journal.jobs = (0..250)
            .map(|n| {
                let mut job = template.clone();
                job.id = format!("old-{n}");
                job.state = State::Succeeded;
                job.finished = Some(1);
                job
            })
            .collect();
        assert!(runtime.save_fixture());
        let writes = AtomicUsize::new(0);
        runtime.journal_store = Arc::new(move |journal, path| {
            if writes.fetch_add(1, Ordering::SeqCst) == 0 {
                journal.save(path)
            } else {
                anyhow::bail!("fixture second write failure")
            }
        });
        assert!(runtime.enqueue_source(&profile, Task::Snapshots, false));
        assert!(runtime.enqueue_source(&profile, Task::Snapshots, false));
        runtime.settle_state_fixture();
        assert!(runtime.blocked());
        assert_eq!(
            runtime
                .jobs()
                .iter()
                .filter(|job| job.state == State::Interrupted)
                .count(),
            1
        );
        assert!(
            runtime
                .jobs()
                .iter()
                .filter(|job| job.id.starts_with("old-"))
                .all(|job| job.state == State::Succeeded)
        );
        assert_eq!(
            runtime
                .jobs()
                .iter()
                .filter(|job| job.state == State::Queued)
                .count(),
            1
        );
    }

    #[test]
    fn quit_waits_for_durable_queue_cancellation() {
        use std::sync::Mutex;
        use std::time::Duration;
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("jobs.json");
        let mut runtime = Runtime::new(path.clone());
        assert!(runtime.enqueue_fixture(&queue_profile(root.path()), Task::Snapshots, false));
        let (release_tx, release_rx) = mpsc::channel();
        let release_rx = Mutex::new(release_rx);
        runtime.journal_store = Arc::new(move |journal, path| {
            release_rx
                .lock()
                .unwrap()
                .recv_timeout(Duration::from_secs(5))
                .unwrap();
            journal.save(path)
        });
        let execution = runtime.execution();
        execution.stop();
        assert!(execution.ready_to_close());
        assert!(!runtime.cancel_queue());
        assert!(runtime.running());
        assert!(!execution.ready_to_close());
        release_tx.send(()).unwrap();
        runtime.settle_state_fixture();
        assert!(execution.ready_to_close());
        assert!(runtime.cancel_queue());
        assert_eq!(
            Journal::load(&path).unwrap().jobs[0].state,
            State::Cancelled
        );
    }
    #[test]
    fn queue_save_does_not_overwrite_running_job_completion() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("jobs.json");
        let profile = queue_profile(root.path());
        let mut runtime = Runtime::new(path.clone());
        assert!(runtime.enqueue_fixture(
            &profile,
            Task::List {
                directory: String::new()
            },
            false
        ));
        runtime.journal.jobs[0].state = State::Running;
        runtime.test_running(Some(runtime.jobs()[0].id.clone()));
        runtime.permit = runtime.execution.acquire(runtime.cancel.clone(), false);
        let (tx, rx) = mpsc::channel();
        runtime.test_receive(rx);
        assert!(runtime.enqueue_source(&profile, Task::Snapshots, false));
        tx.send(Message::Done(Ok(Output::Completed(
            "fixture finished".into(),
        ))))
        .unwrap();
        drop(tx);
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while runtime.running() {
            runtime.poll();
            assert!(std::time::Instant::now() < deadline);
            thread::sleep(std::time::Duration::from_millis(5));
        }
        assert_eq!(runtime.jobs()[0].state, State::Succeeded);
        assert_eq!(runtime.jobs()[1].state, State::Queued);
        let saved: Journal = serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
        assert_eq!(saved.jobs[0].state, State::Succeeded);
        assert_eq!(saved.jobs[1].state, State::Queued);
    }

    #[test]
    fn scheduled_dispatch_holds_admission_and_never_advances_before_queue_is_saved() {
        use std::sync::Mutex;
        use std::time::{Duration, Instant};
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("jobs.json");
        let plans_path = root.path().join("plans.json");
        let profile = Profile {
            id: "fixture".into(),
            config: vaultbox::Config::defaults(root.path()),
        };
        let mut plans = crate::plans::Plans::load(&plans_path).unwrap();
        plans.items.push(crate::plans::Plan {
            computer: None,
            wait_for_network: false,
            conditions: Default::default(),
            source_mounts: None,
            id: "daily".into(),
            name: "Daily".into(),
            provider_id: profile.id.clone(),
            config: profile.config.clone(),
            folders: vec![root.path().into()],
            interval_hours: 24,
            enabled: true,
            next_due: 1,
            automatic_retention: None,
            hooks: Default::default(),
            retention: Default::default(),
        });
        plans.save(&plans_path).unwrap();
        let mut next = plans.clone();
        next.items[0].advance(100);
        let mut runtime = Runtime::new(path.clone());
        assert!(runtime.save_fixture());
        let (entered_tx, entered_rx) = mpsc::channel();
        let (release_tx, release_rx) = mpsc::channel();
        let release_rx = Mutex::new(release_rx);
        runtime.journal_store = Arc::new(move |journal, path| {
            entered_tx.send(()).unwrap();
            release_rx
                .lock()
                .unwrap()
                .recv_timeout(Duration::from_secs(5))
                .unwrap();
            journal.save(path)
        });
        let started = Instant::now();
        assert!(runtime.dispatch_plan(
            &profile,
            next.items[0].task(),
            next.clone(),
            plans_path.clone()
        ));
        assert!(
            started.elapsed() < Duration::from_secs(1),
            "dispatch blocked on storage"
        );
        entered_rx.recv_timeout(Duration::from_secs(2)).unwrap();
        let started = Instant::now();
        assert!(runtime.poll().is_empty());
        assert!(
            started.elapsed() < Duration::from_secs(1),
            "poll blocked on storage"
        );
        assert!(runtime.running());
        assert!(
            runtime.jobs().is_empty(),
            "Unsaved queue intent must not be launchable"
        );
        assert_eq!(
            crate::plans::Plans::load(&plans_path).unwrap().items[0].next_due,
            1
        );
        assert!(Journal::load(&path).unwrap().jobs.is_empty());
        assert!(
            runtime
                .execution()
                .acquire(Arc::new(AtomicBool::new(false)), false)
                .is_none()
        );
        assert!(!runtime.dispatch_plan(&profile, next.items[0].task(), next, plans_path.clone()));
        assert!(!runtime.enqueue_source(&profile, Task::Snapshots, false));
        assert!(!runtime.cancel_queue());
        release_tx.send(()).unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        let mut adopted = false;
        while runtime.dispatch_pending() {
            for event in runtime.poll() {
                if let Event::ScheduleSaved(saved) = event {
                    plans = saved;
                    adopted = true;
                }
            }
            assert!(Instant::now() < deadline);
            thread::sleep(Duration::from_millis(5));
        }
        assert!(adopted);
        assert_eq!(runtime.jobs().len(), 1);
        assert_eq!(runtime.jobs()[0].state, State::Queued);
        assert_eq!(plans.items[0].next_due, 86500);
        assert_eq!(
            crate::plans::Plans::load(&plans_path).unwrap().items[0].next_due,
            86500
        );
        assert_eq!(
            Journal::load(&path).unwrap().jobs[0].state,
            State::Interrupted
        );
        assert!(
            runtime
                .execution()
                .acquire(Arc::new(AtomicBool::new(false)), false)
                .is_some()
        );
    }

    #[test]
    fn durable_start_keeps_poll_responsive_and_blocks_storage_until_saved() {
        use std::sync::Mutex;
        use std::time::Duration;
        let d = tempfile::tempdir().unwrap();
        let remote = d.path().join("remote");
        std::fs::create_dir(&remote).unwrap();
        let mut config = vaultbox::Config::defaults(d.path());
        config.vault_enabled = false;
        config.quota_remote = format!(":local:{}", remote.display());
        let profile = Profile {
            id: "fixture".into(),
            config,
        };
        let path = d.path().join("jobs.json");
        let mut runtime = Runtime::new(path.clone());
        assert!(runtime.enqueue_fixture(
            &profile,
            Task::Mkdir {
                path: "created".into()
            },
            false
        ));
        let (entered_tx, entered_rx) = mpsc::channel();
        let (release_tx, release_rx) = mpsc::channel();
        let release_rx = Mutex::new(release_rx);
        runtime.journal_store = Arc::new(move |journal, path| {
            if journal.jobs.iter().any(|job| job.state == State::Running) {
                let _ = entered_tx.send(());
                let _ = release_rx.lock().unwrap().recv();
            }
            journal.save(path)
        });
        // A watchdog releases the held adapter even on failure, avoiding a hung test.
        let (returned_tx, returned_rx) = mpsc::channel();
        let watchdog = thread::spawn(move || {
            entered_rx.recv_timeout(Duration::from_secs(5)).unwrap();
            let responsive = returned_rx.recv_timeout(Duration::from_secs(2)).is_ok();
            release_tx.send(()).unwrap();
            responsive
        });
        let id = runtime.jobs()[0].id.clone();
        runtime.launch(
            &id,
            String::new(),
            &Credentials::new(d.path().join("credentials.json")),
            Retention::Once,
            || {},
        );
        runtime.poll();
        assert!(!remote.join("created").exists());
        assert!(
            runtime
                .execution()
                .acquire(Arc::new(AtomicBool::new(false)), false)
                .is_none()
        );
        // Neither a second queue write nor recovery acknowledgement may overwrite
        // the snapshot owned by the pending durable start.
        assert!(!runtime.enqueue_source(&profile, Task::Snapshots, false));
        runtime.request_cancel();
        let _ = returned_tx.send(());
        assert!(
            watchdog.join().unwrap(),
            "launch/poll waited on durable storage"
        );
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while runtime.running() {
            runtime.poll();
            assert!(std::time::Instant::now() < deadline);
            thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(runtime.jobs()[0].state, State::Cancelled);
        assert!(!remote.join("created").exists());
        assert_eq!(
            Journal::load(&path).unwrap().jobs[0].state,
            State::Cancelled
        );
    }

    #[test]
    fn recovery_hold_remains_until_review_is_saved_and_survives_save_failure() {
        use std::sync::Mutex;
        use std::time::{Duration, Instant};
        for fail in [false, true] {
            let root = tempfile::tempdir().unwrap();
            let path = root.path().join("jobs.json");
            let profile = queue_profile(root.path());
            let mut runtime = Runtime::new(path.clone());
            assert!(runtime.enqueue_fixture(
                &profile,
                Task::Mkdir {
                    path: "fixture".into()
                },
                false
            ));
            runtime.journal.jobs[0].state = State::Interrupted;
            assert!(runtime.save_fixture());
            let id = runtime.jobs()[0].id.clone();
            let (release_tx, release_rx) = mpsc::channel();
            let release_rx = Mutex::new(release_rx);
            runtime.journal_store = Arc::new(move |journal, path| {
                release_rx
                    .lock()
                    .unwrap()
                    .recv_timeout(Duration::from_secs(3))?;
                anyhow::ensure!(!fail, "fixture disk full");
                journal.save(path)
            });
            let started = Instant::now();
            runtime.acknowledge_recovery(&id);
            runtime.poll();
            assert!(started.elapsed() < Duration::from_secs(1));
            assert!(runtime.review_pending(&id));
            assert!(runtime.recovery_blocks(&profile));
            assert_eq!(runtime.recovery_count(), 1);
            assert!(!Journal::load(&path).unwrap().jobs[0].recovery_reviewed);
            assert!(
                runtime
                    .execution()
                    .acquire(Arc::new(AtomicBool::new(false)), false)
                    .is_none()
            );
            release_tx.send(()).unwrap();
            runtime.settle_state_fixture();
            assert_eq!(runtime.recovery_blocks(&profile), fail);
            assert_eq!(runtime.jobs()[0].recovery_reviewed, !fail);
            assert_eq!(
                Journal::load(&path).unwrap().jobs[0].recovery_reviewed,
                !fail
            );
            assert_eq!(runtime.blocked(), fail);
        }
    }
    #[test]
    fn preflight_holds_are_nonblocking_durable_and_cancellation_wins() {
        use std::sync::Mutex;
        use std::time::{Duration, Instant};
        for reason in 0..3 {
            for cancelled in [false, true] {
                for fail in [false, true] {
                    let root = tempfile::tempdir().unwrap();
                    let path = root.path().join("jobs.json");
                    let mut runtime = Runtime::new(path.clone());
                    assert!(runtime.enqueue_fixture(
                        &queue_profile(root.path()),
                        Task::Snapshots,
                        false
                    ));
                    runtime.journal.jobs[0].state = State::Running;
                    runtime.journal.jobs[0].started = Some(1);
                    assert!(runtime.save_fixture());
                    runtime.test_running(Some(runtime.jobs()[0].id.clone()));
                    runtime.permit = runtime.execution.acquire(runtime.cancel.clone(), false);
                    if cancelled {
                        runtime.request_cancel();
                    }
                    let (release_tx, release_rx) = mpsc::channel();
                    let release_rx = Mutex::new(release_rx);
                    runtime.journal_store = Arc::new(move |journal, path| {
                        release_rx
                            .lock()
                            .unwrap()
                            .recv_timeout(Duration::from_secs(3))?;
                        anyhow::ensure!(!fail, "fixture disk full");
                        journal.save(path)
                    });
                    let (tx, rx) = mpsc::channel();
                    runtime.test_receive(rx);
                    tx.send(match reason {
                        0 => Message::NetworkOffline,
                        1 => Message::SourceUnavailable("fixture drive disconnected".into()),
                        _ => Message::CloudLocked,
                    })
                    .unwrap();
                    drop(tx);
                    let started = Instant::now();
                    let events = runtime.poll();
                    assert!(started.elapsed() < Duration::from_secs(1));
                    assert!(
                        !events
                            .iter()
                            .any(|event| matches!(event, Event::Finished { .. }))
                    );
                    assert!(runtime.running());
                    assert!(
                        runtime
                            .execution()
                            .acquire(Arc::new(AtomicBool::new(false)), false)
                            .is_none()
                    );
                    let saved: Journal =
                        serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
                    assert_eq!(saved.jobs[0].state, State::Running);
                    if cancelled {
                        assert_eq!(runtime.jobs()[0].state, State::Cancelled);
                        assert!(runtime.jobs()[0].finished.is_some());
                        assert!(!runtime.jobs()[0].detail.contains("Waiting"));
                    }
                    release_tx.send(()).unwrap();
                    runtime.settle_state_fixture();
                    assert!(!runtime.running());
                    assert_eq!(runtime.blocked(), fail);
                    assert_eq!(
                        runtime.jobs()[0].state,
                        if fail {
                            State::Interrupted
                        } else if cancelled {
                            State::Cancelled
                        } else {
                            State::Queued
                        }
                    );
                    assert!(
                        runtime
                            .execution()
                            .acquire(Arc::new(AtomicBool::new(false)), false)
                            .is_some()
                    );
                }
            }
        }
    }

    #[test]
    fn restore_confirmation_is_nonblocking_and_visible_only_after_durable_save() {
        use std::sync::Mutex;
        use std::time::{Duration, Instant};
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("jobs.json");
        let profile = queue_profile(root.path());
        let mut runtime = Runtime::new(path.clone());
        assert!(runtime.enqueue_fixture(
            &profile,
            Task::Restore {
                snapshot: "snapshot".into(),
                paths: vec!["/sample.txt".into()],
                destination: root.path().join("restored"),
            },
            false
        ));
        runtime.journal.jobs[0].state = State::Succeeded;
        runtime.journal.jobs[0].finished = Some(1);
        assert!(runtime.save_fixture());
        let id = runtime.jobs()[0].id.clone();
        let (release_tx, release_rx) = mpsc::channel();
        let release_rx = Mutex::new(release_rx);
        runtime.journal_store = Arc::new(move |journal, path| {
            release_rx
                .lock()
                .unwrap()
                .recv_timeout(Duration::from_secs(3))?;
            journal.save(path)
        });
        let started = Instant::now();
        assert!(
            runtime.confirm_restore(&id, &profile),
            "Confirmation must be accepted without waiting on fsync"
        );
        assert!(started.elapsed() < Duration::from_secs(1));
        runtime.poll();
        assert!(runtime.jobs()[0].restore_confirmed.is_none());
        assert!(crate::backup_health::latest_confirmed_restore(runtime.jobs(), &profile).is_none());
        assert!(
            Journal::load(&path).unwrap().jobs[0]
                .restore_confirmed
                .is_none()
        );
        release_tx.send(()).unwrap();
        runtime.settle_state_fixture();
        assert!(runtime.jobs()[0].restore_confirmed.is_some());
        assert!(
            Journal::load(&path).unwrap().jobs[0]
                .restore_confirmed
                .is_some()
        );
    }

    #[test]
    fn restore_confirmation_requires_success_scope_and_durable_save() {
        let d = tempfile::tempdir().unwrap();
        let path = d.path().join("jobs.json");
        let mut runtime = Runtime::new(path.clone());
        let p = Profile {
            id: "fixture".into(),
            config: vaultbox::Config::defaults(d.path()),
        };
        assert!(runtime.enqueue_fixture(
            &p,
            Task::Restore {
                snapshot: "snapshot".into(),
                paths: vec!["/sample.txt".into()],
                destination: d.path().join("restored")
            },
            false
        ));
        let id = runtime.jobs()[0].id.clone();
        assert!(!runtime.confirm_restore(&id, &p));
        runtime.fixture().jobs[0].state = State::Failed;
        runtime.fixture().jobs[0].finished = Some(1);
        assert!(!runtime.confirm_restore(&id, &p));
        runtime.fixture().jobs[0].state = State::Succeeded;
        let mut changed = p.clone();
        changed.config.repository = "other".into();
        assert!(!runtime.confirm_restore(&id, &changed));
        runtime.fixture().jobs[0].task = Task::Check { read_data: true };
        assert!(!runtime.confirm_restore(&id, &p));
        runtime.fixture().jobs[0].task = Task::Restore {
            snapshot: "snapshot".into(),
            paths: vec!["/sample.txt".into()],
            destination: d.path().join("restored"),
        };
        assert!(runtime.confirm_restore(&id, &p));
        assert!(runtime.jobs()[0].restore_confirmed.is_none());
        runtime.settle_state_fixture();
        let persisted = Journal::load(&path).unwrap();
        assert!(persisted.jobs[0].restore_confirmed.is_some());
        assert!(crate::backup_health::latest_confirmed_restore(&persisted.jobs, &p).is_some());
        assert!(
            crate::backup_health::latest_confirmed_restore(&persisted.jobs, &changed).is_none()
        );
        runtime.fixture().jobs[0].restore_confirmed = None;
        std::fs::remove_file(&path).unwrap();
        std::fs::create_dir(&path).unwrap();
        assert!(runtime.confirm_restore(&id, &p));
        runtime.settle_state_fixture();
        assert!(runtime.jobs()[0].restore_confirmed.is_none());
        assert!(runtime.blocked());
    }

    #[test]
    fn locked_cloud_preflight_preserves_queue_without_recording_a_failed_operation() {
        let d = tempfile::tempdir().unwrap();
        let path = d.path().join("jobs.json");
        let mut runtime = Runtime::new(path.clone());
        let profile = Profile {
            id: "fixture".into(),
            config: vaultbox::Config::defaults(d.path()),
        };
        assert!(runtime.enqueue_fixture(
            &profile,
            Task::List {
                directory: String::new()
            },
            false
        ));
        runtime.test_running(Some(runtime.jobs()[0].id.clone()));
        runtime.journal.jobs[0].state = State::Running;
        let (tx, rx) = mpsc::channel();
        runtime.test_receive(rx);
        tx.send(Message::CloudLocked).unwrap();
        drop(tx);
        let events = runtime.poll();
        runtime.settle_state_fixture();
        assert!(!runtime.running());
        assert_eq!(runtime.jobs()[0].state, State::Queued);
        assert!(
            runtime.jobs()[0]
                .detail
                .contains(crate::cloud_store::WAITING)
        );
        assert!(!events.iter().any(|e| matches!(e, Event::Finished { .. })));
        let saved: Journal =
            serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(saved.jobs[0].state, State::Queued);
        assert_eq!(
            Journal::load(&path).unwrap().jobs[0].state,
            State::Interrupted
        );
    }
    #[test]
    fn cancellation_wins_over_an_offline_preflight_hold() {
        let d = tempfile::tempdir().unwrap();
        let mut runtime = Runtime::new(d.path().join("jobs.json"));
        let profile = Profile {
            id: "fixture".into(),
            config: vaultbox::Config::defaults(d.path()),
        };
        runtime.enqueue_fixture(
            &profile,
            Task::Backup {
                hooks: Default::default(),
                computer: None,
                extra_excludes: Vec::new(),
                expected_excludes: None,
                folders: vec![d.path().into()],
                tag: None,
                source_mounts: None,
                wait_for_network: true,
                conditions: Default::default(),
            },
            true,
        );
        runtime.test_running(Some(runtime.jobs()[0].id.clone()));
        runtime.journal.jobs[0].state = State::Running;
        runtime.request_cancel();
        let (tx, rx) = mpsc::channel();
        runtime.test_receive(rx);
        tx.send(Message::NetworkOffline).unwrap();
        drop(tx);
        runtime.poll();
        assert_eq!(runtime.jobs()[0].state, State::Cancelled);
        assert!(runtime.jobs()[0].finished.is_some());
        assert!(!runtime.jobs()[0].detail.contains("Waiting"));
    }
    #[test]
    fn source_disappearance_before_start_preserves_queued_intent() {
        let d = tempfile::tempdir().unwrap();
        let path = d.path().join("jobs.json");
        let mut runtime = Runtime::new(path.clone());
        let profile = Profile {
            id: "fixture".into(),
            config: vaultbox::Config::defaults(d.path()),
        };
        let guard = crate::source_mounts::Guard {
            folder: d.path().into(),
            target: d.path().into(),
            uuid: "fixture-drive".into(),
            network_source: None,
            fstype: "ext4".into(),
            fsroot: "/".into(),
        };
        runtime.enqueue_fixture(
            &profile,
            Task::Backup {
                hooks: Default::default(),
                computer: None,
                extra_excludes: Vec::new(),
                expected_excludes: None,
                folders: vec![d.path().into()],
                tag: Some("fixture-plan".into()),
                wait_for_network: true,
                conditions: Default::default(),
                source_mounts: Some(vec![guard.clone()]),
            },
            true,
        );
        runtime.test_running(Some(runtime.jobs()[0].id.clone()));
        runtime.journal.jobs[0].state = State::Running;
        let (tx, rx) = mpsc::channel();
        runtime.test_receive(rx);
        tx.send(Message::SourceUnavailable(
            "Expected drive disconnected".into(),
        ))
        .unwrap();
        drop(tx);
        let events = runtime.poll();
        runtime.settle_state_fixture();
        assert!(!runtime.running());
        assert_eq!(runtime.jobs()[0].state, State::Queued);
        assert!(!events.iter().any(|e| matches!(e, Event::Finished { .. })));
        let saved: Journal = serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
        assert_eq!(saved.jobs[0].state, State::Queued);
        assert!(
            matches!(&saved.jobs[0].task, Task::Backup { source_mounts: Some(guards), .. } if guards == &[guard])
        );
    }
    #[test]
    fn oversized_error_persists_completion_and_admits_the_next_job() {
        use std::time::{Duration, Instant};
        let d = tempfile::tempdir().unwrap();
        let path = d.path().join("jobs.json");
        let mut runtime = Runtime::new(path.clone());
        let profile = queue_profile(d.path());
        assert!(runtime.enqueue_fixture(
            &profile,
            Task::Mkdir {
                path: "fixture".into()
            },
            false
        ));
        let id = runtime.jobs()[0].id.clone();
        runtime.test_running(Some(id.clone()));
        runtime.journal.jobs[0].state = State::Running;
        runtime.permit = runtime.execution.acquire(runtime.cancel.clone(), false);
        let (tx, rx) = mpsc::channel();
        runtime.test_receive(rx);
        tx.send(Message::Done(Err(format!(
            "initial failure:{}:final tool error",
            "x".repeat(17 * 1024 * 1024)
        ))))
        .unwrap();
        drop(tx);
        let deadline = Instant::now() + Duration::from_secs(5);
        let mut finished = false;
        while !finished {
            for event in runtime.poll() {
                if let Event::Finished { job, persisted, .. } = event {
                    assert_eq!(job.id, id);
                    assert_eq!(job.state, State::Failed);
                    assert!(persisted);
                    assert!(job.detail.starts_with("initial failure:"));
                    assert!(job.detail.ends_with(":final tool error"));
                    assert!(job.detail.contains("Diagnostic shortened"));
                    finished = true;
                }
            }
            assert!(Instant::now() < deadline);
            thread::sleep(Duration::from_millis(1));
        }
        assert!(!runtime.blocked());
        assert!(!runtime.running());
        assert_eq!(Journal::load(&path).unwrap().jobs[0].state, State::Failed);
        assert!(runtime.enqueue_fixture(&profile, Task::Snapshots, false));
        assert_eq!(runtime.jobs().len(), 2);
    }
    #[test]
    fn completion_persistence_does_not_block_poll_or_release_admission_early() {
        use std::os::fd::AsRawFd;
        use std::time::{Duration, Instant};
        let d = tempfile::tempdir().unwrap();
        let mut runtime = Runtime::new(d.path().join("jobs.json"));
        let profile = Profile {
            id: "fixture".into(),
            config: vaultbox::Config::defaults(d.path()),
        };
        assert!(runtime.enqueue_fixture(
            &profile,
            Task::Backup {
                hooks: Default::default(),
                computer: None,
                extra_excludes: Vec::new(),
                expected_excludes: None,
                wait_for_network: true,
                conditions: Default::default(),
                source_mounts: None,
                folders: vec![d.path().into()],
                tag: None
            },
            false
        ));
        assert!(runtime.enqueue_fixture(&profile, Task::Snapshots, false));
        let queued = runtime.jobs()[1].id.clone();
        let id = runtime.jobs()[0].id.clone();
        runtime.test_running(Some(id));
        runtime.permit = runtime.execution.acquire(runtime.cancel.clone(), false);
        let lock = std::fs::File::create(d.path().join("history.history-lock")).unwrap();
        assert_eq!(unsafe { libc::flock(lock.as_raw_fd(), libc::LOCK_EX) }, 0);
        let (tx, rx) = mpsc::channel();
        runtime.test_receive(rx);
        tx.send(Message::Done(Ok(Output::Completed(
            "fixture complete".into(),
        ))))
        .unwrap();
        let start = Instant::now();
        runtime.poll();
        runtime.poll();
        assert!(start.elapsed() < Duration::from_millis(500));
        assert!(runtime.running());
        assert!(
            runtime
                .execution
                .acquire(Arc::new(AtomicBool::new(false)), false)
                .is_none()
        );
        assert!(!runtime.enqueue_source(&profile, Task::Snapshots, false));
        runtime.cancel(&queued);
        drop(lock);
        let until = Instant::now() + Duration::from_secs(3);
        let mut finished = false;
        while Instant::now() < until {
            finished |= runtime.poll().iter().any(|e| {
                matches!(
                    e,
                    Event::Finished {
                        persisted: true,
                        ..
                    }
                )
            });
            if finished {
                break;
            }
            thread::sleep(Duration::from_millis(10));
        }
        assert!(finished);
        runtime.settle_state_fixture();
        assert_eq!(runtime.jobs()[1].state, State::Cancelled);
        assert!(!runtime.running());
        assert!(
            runtime
                .execution
                .acquire(Arc::new(AtomicBool::new(false)), false)
                .is_some()
        );
        assert_eq!(runtime.jobs().len(), 2);
    }
    #[test]
    fn dropping_owner_releases_inherited_lock_descriptors() {
        use std::os::fd::{AsRawFd, FromRawFd};
        let d = tempfile::tempdir().unwrap();
        let path = d.path().join("jobs.json");
        let runtime = Runtime::new(path.clone());
        let fd = unsafe { libc::dup(runtime._lock.as_ref().unwrap().as_raw_fd()) };
        assert!(fd >= 0);
        let inherited = unsafe { std::fs::File::from_raw_fd(fd) };
        drop(runtime);
        let mut restarted = Runtime::new(path);
        assert!(!restarted.blocked(), "{:?}", restarted.take_error());
        drop(inherited);
    }
    #[test]
    fn local_operation_persists_completion_before_releasing_execution() {
        for fail_completion in [false, true] {
            let d = tempfile::tempdir().unwrap();
            let remote = d.path().join("remote");
            std::fs::create_dir(&remote).unwrap();
            let mut config = vaultbox::Config::defaults(d.path());
            config.vault_enabled = false;
            config.quota_remote = format!(":local:{}", remote.display());
            let profile = Profile {
                id: "fixture".into(),
                config,
            };
            let path = d.path().join("jobs.json");
            let mut runtime = Runtime::new(path.clone());
            assert!(runtime.enqueue_fixture(
                &profile,
                Task::Mkdir {
                    path: "new-folder".into()
                },
                false
            ));
            let id = runtime.jobs()[0].id.clone();
            let execution = runtime.execution();
            runtime.launch(
                &id,
                String::new(),
                &Credentials::new(d.path().join("credentials.json")),
                Retention::Once,
                || {},
            );
            assert!(runtime.running());
            assert!(
                execution
                    .acquire(Arc::new(AtomicBool::new(false)), false)
                    .is_none()
            );
            if fail_completion {
                // Wait for start persistence without consuming completion.
                let Message::StartSaved(journal) = runtime
                    .lifecycle
                    .inbox()
                    .unwrap()
                    .recv_timeout(std::time::Duration::from_secs(5))
                    .unwrap()
                else {
                    panic!("Storage worker must report durable start before operation output");
                };
                runtime.journal = journal;
                runtime.lifecycle.acknowledge_start();
                std::fs::remove_file(&path).unwrap();
                std::fs::create_dir(&path).unwrap();
            }
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(15);
            let mut completed = false;
            while runtime.running() {
                for event in runtime.poll() {
                    if let Event::Finished { job, persisted, .. } = event {
                        assert_eq!(persisted, !fail_completion);
                        assert_eq!(job.state, State::Succeeded, "{}", job.detail);
                        completed = true;
                    }
                }
                assert!(
                    std::time::Instant::now() < deadline,
                    "Local operation timed out"
                );
                thread::sleep(std::time::Duration::from_millis(10));
            }
            assert!(completed);
            assert!(remote.join("new-folder").is_dir());
            if fail_completion {
                assert!(runtime.blocked());
                execution.stop();
                assert!(
                    !runtime.cancel_queue(),
                    "Unsaved completion must block safe quit"
                );
                execution.keep_open();
            } else {
                assert_eq!(
                    Journal::load(&path).unwrap().jobs[0].state,
                    State::Succeeded
                );
            }
            assert!(
                execution
                    .acquire(Arc::new(AtomicBool::new(false)), false)
                    .is_some()
            );
        }
    }
    #[test]
    fn journal_failure_prevents_worker_and_releases_admission() {
        let d = tempfile::tempdir().unwrap();
        let path = d.path().join("jobs.json");
        let mut runtime = Runtime::new(path.clone());
        let remote = d.path().join("remote");
        std::fs::create_dir(&remote).unwrap();
        let mut config = vaultbox::Config::defaults(d.path());
        config.vault_enabled = false;
        config.quota_remote = format!(":local:{}", remote.display());
        let profile = Profile {
            id: "fixture".into(),
            config,
        };
        assert!(runtime.enqueue_fixture(
            &profile,
            Task::Mkdir {
                path: "must-not-exist".into()
            },
            false
        ));
        std::fs::remove_file(&path).unwrap();
        std::fs::create_dir(&path).unwrap();
        let id = runtime.jobs()[0].id.clone();
        runtime.launch(
            &id,
            "never-use-this".into(),
            &Credentials::new(d.path().join("credentials.json")),
            Retention::Once,
            || {},
        );
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        let mut warnings = Vec::new();
        while runtime.running() {
            warnings.extend(runtime.poll());
            assert!(std::time::Instant::now() < deadline);
            thread::sleep(std::time::Duration::from_millis(5));
        }
        assert!(!remote.join("must-not-exist").exists());
        assert!(runtime.blocked());
        assert_eq!(runtime.jobs()[0].state, State::Interrupted);
        assert!(warnings.iter().any(
            |event| matches!(event, Event::Warning(reason) if reason.contains("Cannot save"))
        ));
        assert!(
            runtime
                .execution()
                .acquire(Arc::new(AtomicBool::new(false)), false)
                .is_some()
        );
    }
    #[test]
    fn legacy_admission_and_shutdown_prevent_queued_launch() {
        let d = tempfile::tempdir().unwrap();
        let mut runtime = Runtime::new(d.path().join("jobs.json"));
        let profile = Profile {
            id: "fixture".into(),
            config: vaultbox::Config::defaults(d.path()),
        };
        runtime.enqueue_fixture(&profile, Task::Snapshots, false);
        let execution = runtime.execution();
        let cancel = Arc::new(AtomicBool::new(false));
        let legacy = execution.acquire(cancel.clone(), false).unwrap();
        let credentials = Credentials::new(d.path().join("credentials.json"));
        runtime.launch(
            &runtime.jobs()[0].id.clone(),
            String::new(),
            &credentials,
            Retention::Once,
            || {},
        );
        assert!(!runtime.running());
        assert_eq!(runtime.jobs()[0].state, State::Queued);
        execution.stop();
        drop(legacy);
        runtime.launch(
            &runtime.jobs()[0].id.clone(),
            String::new(),
            &credentials,
            Retention::Once,
            || {},
        );
        assert!(!runtime.running());
        assert!(!runtime.cancel_queue());
        runtime.settle_state_fixture();
        assert!(runtime.cancel_queue());
        assert_eq!(
            Journal::load(&d.path().join("jobs.json")).unwrap().jobs[0].state,
            State::Cancelled
        );
        assert!(execution.ready_to_close());
    }
}
