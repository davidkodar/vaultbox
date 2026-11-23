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
    Update(Update),
    CredentialWarning(String),
    Done(Result<Output, String>),
}
pub enum Event {
    Log(String),
    Warning(String),
    Finished {
        job: Box<Job>,
        output: Option<Output>,
        entry: Option<Box<history::Entry>>,
        persisted: bool,
    },
}
pub struct Runtime {
    journal: Journal,
    path: PathBuf,
    blocked: bool,
    error: Option<String>,
    running: Option<String>,
    rx: Option<Receiver<Message>>,
    cancel: Arc<AtomicBool>,
    _lock: Option<std::fs::File>,
    execution: Execution,
    permit: Option<Permit>,
}
impl Runtime {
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
            journal,
            path,
            blocked,
            error,
            running: None,
            rx: None,
            cancel: Arc::new(AtomicBool::new(false)),
            _lock: lock,
            execution: Execution::default(),
            permit: None,
        }
    }
    pub fn jobs(&self) -> &[Job] {
        &self.journal.jobs
    }
    pub fn blocked(&self) -> bool {
        self.blocked
    }
    pub fn running(&self) -> bool {
        self.running.is_some()
    }
    pub fn active(&self) -> bool {
        self.journal.jobs.iter().any(|j| j.state.unfinished())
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
        if self.running.as_deref() == Some(id) {
            self.request_cancel();
            return;
        }
        if let Some(job) = self
            .journal
            .jobs
            .iter_mut()
            .find(|j| j.id == id && j.state == State::Queued)
        {
            job.state = State::Cancelled;
            job.finished = Some(history::now());
            self.save();
        }
    }
    pub fn cancel_queue(&mut self) -> bool {
        if self.running() || self.blocked {
            return false;
        }
        for job in &mut self.journal.jobs {
            if job.state == State::Queued {
                job.state = State::Cancelled;
                job.finished = Some(history::now());
            }
        }
        self.save()
    }
    pub fn fail_queued(&mut self, id: &str, detail: &str) {
        if let Some(job) = self
            .journal
            .jobs
            .iter_mut()
            .find(|job| job.id == id && job.state == State::Queued)
        {
            job.state = State::Failed;
            job.finished = Some(history::now());
            job.detail = detail.into();
            self.save();
        }
    }
    fn save(&mut self) -> bool {
        if let Err(e) = self.journal.save(&self.path) {
            self.error = Some(format!(
                "Cannot save job journal: {e:#}. New jobs are stopped."
            ));
            self.blocked = true;
            false
        } else {
            true
        }
    }
    pub fn enqueue_source(&mut self, p: &Profile, task: Task, automatic: bool) -> bool {
        if self.blocked {
            return false;
        }
        self.journal.jobs.push(Job {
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
            retention: None,
        });
        if !self.save() {
            self.journal.jobs.pop();
            return false;
        }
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
    pub fn acknowledge_recovery(&mut self, id: &str) {
        if let Some(index) = self
            .journal
            .jobs
            .iter()
            .position(|job| job.id == id && job.needs_recovery())
        {
            self.journal.jobs[index].recovery_reviewed = true;
            if !self.save() {
                self.journal.jobs[index].recovery_reviewed = false;
            }
        }
    }
    pub fn launch(
        &mut self,
        id: &str,
        password: String,
        credentials: &crate::credentials::Credentials,
        retention: crate::credentials::Retention,
        wake: impl Fn() + Send + Sync + 'static,
    ) {
        if self.blocked || self.running.is_some() {
            return;
        }
        let Some(index) = self.journal.jobs.iter().position(|job| job.id == id) else {
            return;
        };
        let job = &self.journal.jobs[index];
        if job.state != State::Queued {
            return;
        }
        let Some(permit) = self.execution.acquire(self.cancel.clone(), false) else {
            return;
        };
        let password = Zeroizing::new(password);
        self.journal.jobs[index].state = State::Running;
        self.journal.jobs[index].started = Some(history::now());
        // Saving can trim older completed jobs and change vector indices.
        let job = self.journal.jobs[index].clone();
        if !self.save() {
            self.journal.jobs[index].state = State::Interrupted;
            self.journal.jobs[index].detail =
                "Operation was not started because its journal entry could not be saved.".into();
            return;
        }
        self.permit = Some(permit);
        self.running = Some(job.id.clone());
        self.cancel.store(false, Ordering::Relaxed);
        let cancel = self.cancel.clone();
        let (tx, rx) = mpsc::sync_channel(128);
        self.rx = Some(rx);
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
        thread::spawn(move || {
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
            }
            .map_err(|e| format!("{e:#}"));
            let _ = tx.send(Message::Done(result));
            wake();
        });
    }
    pub fn poll(&mut self) -> Vec<Event> {
        let mut messages = Vec::new();
        if let Some(rx) = &self.rx {
            for _ in 0..128 {
                match rx.try_recv() {
                    Ok(message) => messages.push(message),
                    Err(mpsc::TryRecvError::Empty) => break,
                    Err(mpsc::TryRecvError::Disconnected) => {
                        if self.running.is_some()
                            && !messages.iter().any(|m| matches!(m, Message::Done(_)))
                        {
                            messages.push(Message::Done(Err("The job worker stopped unexpectedly. Inspect partial output before trying again.".into())));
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
                .position(|j| Some(&j.id) == self.running.as_ref())
            else {
                continue;
            };
            match message {
                Message::CredentialWarning(error) => events.push(Event::Warning(error)),
                Message::Update(Update::Log(line)) => events.push(Event::Log(line)),
                Message::Update(Update::Progress(progress)) => {
                    self.journal.jobs[index].progress = Some(progress)
                }
                Message::Done(result) => {
                    let job = &mut self.journal.jobs[index];
                    job.finished = Some(history::now());
                    let output = match result {
                        Ok(output) => {
                            job.state = State::Succeeded;
                            match &output {
                                Output::Completed(detail) => job.detail = detail.clone(),
                                Output::Retention(preview) => {
                                    job.detail = format!("Preview only. {}", preview.description());
                                    job.retention = Some(preview.clone());
                                }
                                _ => {}
                            }
                            Some(output)
                        }
                        Err(error) => {
                            job.state = if self.cancel.load(Ordering::Relaxed) {
                                State::Cancelled
                            } else {
                                State::Failed
                            };
                            job.detail = error.clone();
                            if job.state != State::Cancelled
                                || !matches!(job.task, Task::List { .. })
                            {
                                events.push(Event::Warning(format!(
                                    "{} / {}: {error}",
                                    job.provider_name,
                                    job.task.label()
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
                    // Admission remains occupied until completion is durably recorded.
                    let persisted = self.save();
                    if let Some(entry) = &entry
                        && let Err(error) =
                            history::append(&self.path.with_file_name("history.jsonl"), entry)
                    {
                        events.push(Event::Warning(format!(
                            "Job finished, but Activity could not be saved: {error:#}"
                        )));
                    }
                    self.running = None;
                    self.rx = None;
                    self.permit = None;
                    events.push(Event::Finished {
                        job: Box::new(job),
                        output,
                        entry: entry.map(Box::new),
                        persisted,
                    });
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
        self.rx = Some(rx);
    }
    #[cfg(test)]
    pub fn save_fixture(&mut self) -> bool {
        self.save()
    }
    #[cfg(test)]
    pub fn fixture(&mut self) -> &mut Journal {
        &mut self.journal
    }
    #[cfg(test)]
    pub fn test_running(&mut self, running: Option<String>) {
        self.running = running;
    }
    #[cfg(test)]
    pub fn test_unblock(&mut self) {
        self.blocked = false;
    }
    #[cfg(test)]
    pub fn test_receiver(&self) -> Option<&Receiver<Message>> {
        self.rx.as_ref()
    }
    #[cfg(test)]
    pub fn test_cancelled(&self) -> bool {
        self.cancel.load(Ordering::Relaxed)
    }
    #[cfg(test)]
    pub fn running_id(&self) -> Option<&str> {
        self.running.as_deref()
    }
}
impl Drop for Runtime {
    fn drop(&mut self) {
        self.request_cancel();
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
    use crate::credentials::{Credentials, Retention};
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
            assert!(runtime.enqueue_source(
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
        let profile = Profile {
            id: "fixture".into(),
            config: vaultbox::Config::defaults(d.path()),
        };
        assert!(runtime.enqueue_source(&profile, Task::Snapshots, false));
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
        assert!(!runtime.running());
        assert!(runtime.blocked());
        assert_eq!(runtime.jobs()[0].state, State::Interrupted);
        assert!(runtime.take_error().unwrap().contains("Cannot save"));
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
        runtime.enqueue_source(&profile, Task::Snapshots, false);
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
        assert!(runtime.cancel_queue());
        assert_eq!(
            Journal::load(&d.path().join("jobs.json")).unwrap().jobs[0].state,
            State::Cancelled
        );
        assert!(execution.ready_to_close());
    }
}
