//! Serialized, persisted storage jobs and their review surfaces.
use crate::{
    history,
    jobs::{self, Job, Journal, State, Task},
    operations::{self, FileItem, Output, Snapshot, SnapshotItem, Update},
};
use eframe::egui;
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
use zeroize::{Zeroize, Zeroizing};

enum Message {
    Update(Update),
    CredentialWarning(String),
    Done(Result<Output, String>),
}
#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum FileOrder {
    #[default]
    Name,
    NameDescending,
    Smallest,
    Largest,
}
impl FileOrder {
    fn label(self) -> &'static str {
        match self {
            Self::Name => "Name: A to Z",
            Self::NameDescending => "Name: Z to A",
            Self::Smallest => "Size: smallest first",
            Self::Largest => "Size: largest first",
        }
    }
}

#[cfg(test)]
fn plan_readiness(
    plan: &crate::plans::Plan,
    profile: &Profile,
    paused: bool,
    blocked: bool,
) -> (bool, &'static str) {
    plan_readiness_with_keyring(plan, profile, paused, blocked, false)
}
fn plan_readiness_with_keyring(
    plan: &crate::plans::Plan,
    profile: &Profile,
    paused: bool,
    blocked: bool,
    keyring: bool,
) -> (bool, &'static str) {
    if !plan.enabled {
        return (false, "Automatic backups are disabled for this plan.");
    }
    if plan.config != profile.config {
        return (
            true,
            "Blocked: the provider connection changed. Review and create a replacement plan.",
        );
    }
    if blocked {
        return (
            true,
            "Blocked: resolve the job or backup-plan storage error.",
        );
    }
    if !keyring
        && !plan
            .config
            .password_file
            .as_ref()
            .is_some_and(|path| path.is_file())
    {
        return (
            true,
            "Blocked: scheduled backups need a saved keyring password or an existing private password file. Unlock backups to configure credentials.",
        );
    }
    if paused {
        return (
            false,
            "Scheduling is temporarily paused. Running backups continue.",
        );
    }
    (
        false,
        "Scheduling enabled while Vaultbox is running. Repository access and credentials are checked when each backup runs.",
    )
}

fn plan_schedule_label(plan: &crate::plans::Plan, paused: bool, blocked: bool) -> String {
    if !plan.enabled {
        format!(
            "Automatic backups are off · Saved interval: every {} hours · No backup is scheduled",
            plan.interval_hours
        )
    } else if blocked || paused {
        format!(
            "Schedule {} · Every {} hours · Next run waits until this is resolved",
            if blocked {
                "blocked"
            } else {
                "paused for this session"
            },
            plan.interval_hours
        )
    } else {
        format!(
            "Automatic backups on · Every {} hours · Next due {}",
            plan.interval_hours,
            history::local_timestamp(plan.next_due)
        )
    }
}

fn progress_ui(ui: &mut egui::Ui, progress: &jobs::Progress, binary: bool, backup: bool) {
    if let Some(total) = progress.total.filter(|n| *n > 0) {
        ui.add(
            egui::ProgressBar::new((progress.bytes as f64 / total as f64).clamp(0., 1.) as f32)
                .show_percentage(),
        );
        ui.label(format!(
            "{} of {} {}",
            vaultbox::capacity::format_bytes(Some(progress.bytes), binary),
            vaultbox::capacity::format_bytes(Some(total), binary),
            if backup { "processed" } else { "transferred" }
        ));
        if backup && progress.bytes >= total {
            ui.label("Finishing the snapshot; waiting for restic to confirm completion.");
        }
    } else {
        ui.add(
            egui::ProgressBar::new(0.)
                .animate(true)
                .text("Scanning files · total size not yet known"),
        );
        ui.label(format!(
            "{} processed so far",
            vaultbox::capacity::format_bytes(Some(progress.bytes), binary)
        ));
    }
    ui.horizontal_wrapped(|ui| {
        if let Some(files) = progress.files {
            ui.label(match progress.total_files {
                Some(total) => format!("{files} of {total} files processed"),
                None => format!("{files} files processed"),
            });
        }
        if let Some(eta) = progress.eta.filter(|n| n.is_finite() && *n >= 0.) {
            ui.label(format!(
                "Estimated time remaining: {}m {}s",
                eta as u64 / 60,
                eta as u64 % 60
            ));
        }
        if !backup && let Some(speed) = progress.speed.filter(|n| n.is_finite() && *n >= 0.) {
            ui.label(format!(
                "{}/s",
                vaultbox::capacity::format_bytes(Some(speed as u64), binary)
            ));
        }
    });
    for file in progress.current_files.iter().take(3) {
        ui.add(egui::Label::new(format!("Reading: {file}")).truncate())
            .on_hover_text(file);
    }
    if progress.current_files.len() > 3 {
        ui.small("Additional files are being read in parallel.");
    }
    if progress.errors > 0 {
        ui.colored_label(
            ui.visuals().warn_fg_color,
            format!(
                "{} read errors reported so far; review the final job result.",
                progress.errors
            ),
        );
    }
    if backup {
        ui.small("Progress measures source data processed, not upload size. Totals can change while scanning.");
    }
}

fn file_cell(ui: &mut egui::Ui, size: [f32; 2], widget: impl egui::Widget) -> egui::Response {
    ui.allocate_ui_with_layout(
        size.into(),
        egui::Layout::left_to_right(egui::Align::Center)
            .with_main_align(egui::Align::Min)
            .with_main_justify(true),
        |ui| ui.add(widget),
    )
    .inner
}

// Sorting changes presentation only: actions continue to use the provider path.
fn visible_files(items: &[FileItem], filter: &str, order: FileOrder) -> Vec<usize> {
    let filter = filter.to_lowercase();
    let names: Vec<_> = items.iter().map(|item| item.name.to_lowercase()).collect();
    let mut indices: Vec<_> = (0..items.len())
        .filter(|&i| names[i].contains(&filter))
        .collect();
    indices.sort_by(|&a, &b| {
        let left = &items[a];
        let right = &items[b];
        right.is_dir.cmp(&left.is_dir).then_with(|| {
            let name = names[a]
                .cmp(&names[b])
                .then_with(|| left.path.cmp(&right.path));
            match order {
                FileOrder::Name => name,
                FileOrder::NameDescending => name.reverse(),
                FileOrder::Smallest | FileOrder::Largest if !left.is_dir => {
                    // Unknown sizes stay last in either direction.
                    (left.size < 0).cmp(&(right.size < 0)).then_with(|| {
                        let size = if order == FileOrder::Largest {
                            right.size.cmp(&left.size)
                        } else {
                            left.size.cmp(&right.size)
                        };
                        size.then(name)
                    })
                }
                _ => name,
            }
        })
    });
    indices
}

#[derive(Default)]
struct Browser {
    provider: String,
    config: Option<vaultbox::Config>,
    loaded: bool,
    requested: bool,
    directory: String,
    items: Vec<FileItem>,
    selected: Option<FileItem>,
    filter: String,
    order: FileOrder,
    visible: Vec<usize>,
    view_key: Option<(String, FileOrder)>,
    snapshots: Vec<Snapshot>,
    snapshots_loaded: bool,
    snapshot_loaded: bool,
    restore_entire: bool,
    snapshot: String,
    snapshot_directory: String,
    snapshot_items: Vec<SnapshotItem>,
    selected_paths: Vec<String>,
}
struct Review {
    profile: Profile,
    title: String,
    task: Task,
}
#[derive(Default)]
struct JobFilter {
    selected_provider: bool,
    automatic: Option<bool>,
    state: u8,
}
impl JobFilter {
    fn matches(&self, job: &crate::jobs::Job, provider: &str) -> bool {
        (!self.selected_provider || job.provider_id == provider)
            && self
                .automatic
                .is_none_or(|automatic| automatic == job.automatic)
            && match self.state {
                1 => job.state.unfinished(),
                2 => matches!(job.state, State::Failed | State::Interrupted),
                3 => job.state == State::Succeeded,
                4 => job.state == State::Cancelled,
                _ => true,
            }
    }
}
pub struct Workbench {
    journal: Journal,
    job_filter: JobFilter,
    path: PathBuf,
    blocked: bool,
    error: Option<String>,
    running: Option<String>,
    rx: Option<Receiver<Message>>,
    cancel: Arc<AtomicBool>,
    browser: Browser,
    input: String,
    file_picker: crate::file_picker::Picker,
    destination_picker: crate::file_picker::Picker,
    destination_target: Option<(Profile, Task)>,
    destination: String,
    review: Option<Review>,
    compose: Option<(Profile, Task)>,
    binary_units: bool,
    password: String,
    pub credentials: crate::credentials::Credentials,
    credential_retention: crate::credentials::Retention,
    credential_task: Option<Receiver<Result<(), String>>>,
    password_prompt: crate::password_prompt::Prompt,
    password_job: Option<String>,
    logs: std::collections::VecDeque<String>,
    lock: Option<std::fs::File>,
    completed: Vec<history::Entry>,
    plans: crate::plans::Plans,
    plans_error: Option<String>,
    plan_name: String,
    plan_new: bool,
    plan_edit: Option<crate::plans::Plan>,
    plan_remove: Option<crate::plans::Plan>,
    plan_folders: String,
    retention_confirmation: String,
    notifications: bool,
    scheduling_paused: bool,
    notification_tx: mpsc::Sender<String>,
    notification_rx: Receiver<String>,
}
impl Workbench {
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
        let (plans, plans_error) =
            match crate::plans::Plans::load(&path.with_file_name("plans.json")) {
                Ok(p) => (p, None),
                Err(e) => (crate::plans::Plans::default(), Some(format!("{e:#}"))),
            };
        let (notification_tx, notification_rx) = mpsc::channel();
        Self {
            job_filter: JobFilter::default(),
            notifications: false,
            scheduling_paused: false,
            notification_tx,
            notification_rx,
            plans,
            plans_error,
            plan_name: String::new(),
            plan_new: false,
            plan_edit: None,
            plan_remove: None,
            plan_folders: String::new(),
            retention_confirmation: String::new(),
            journal,
            path: path.clone(),
            blocked,
            error,
            running: None,
            rx: None,
            cancel: Arc::new(AtomicBool::new(false)),
            browser: Browser::default(),
            input: String::new(),
            file_picker: Default::default(),
            destination_picker: Default::default(),
            destination_target: None,
            destination: String::new(),
            review: None,
            compose: None,
            binary_units: false,
            credentials: crate::credentials::Credentials::new(
                path.with_file_name("credentials.json"),
            ),
            credential_retention: Default::default(),
            credential_task: None,
            password: String::new(),
            password_prompt: Default::default(),
            password_job: None,
            logs: Default::default(),
            lock,
            completed: Vec::new(),
        }
    }
    pub fn backup_overview(&self, ui: &mut egui::Ui, p: &Profile, paused: bool) {
        let plans: Vec<_> = self
            .plans
            .items
            .iter()
            .filter(|plan| plan.provider_id == p.id)
            .collect();
        let enabled = plans.iter().filter(|plan| plan.enabled).count();
        let warning = self.recovery_blocks(p)
            || paused
            || enabled == 0
            || self.blocked
            || self.plans_error.is_some()
            || plans.iter().any(|plan| {
                plan.enabled
                    && plan_readiness_with_keyring(
                        plan,
                        p,
                        paused,
                        self.blocked,
                        self.credentials.remembered(&plan.config.repository),
                    )
                    .0
            });
        let label = if paused {
            "Schedules paused for this session".into()
        } else if enabled == 0 {
            "Automatic backups are off".into()
        } else if warning {
            "Backup plans need attention".into()
        } else {
            format!("{enabled} active backup plan(s)")
        };
        if warning {
            ui.colored_label(ui.visuals().warn_fg_color, label);
        } else {
            ui.label(label);
        }
        if let Some(job) = self.journal.jobs.iter().rev().find(|j| {
            j.provider_id == p.id
                && j.config == p.config
                && matches!(j.task, Task::Backup { .. })
                && j.state == State::Succeeded
        }) {
            ui.small(format!(
                "Last completed: {}",
                history::local_timestamp(job.finished.unwrap_or_default())
            ));
        } else {
            ui.small("Open Saved backups to discover existing recovery points.");
        }
    }
    pub fn backup_progress(&mut self, ui: &mut egui::Ui, p: &Profile) {
        let matches = |j: &&Job| {
            j.provider_id == p.id && j.config == p.config && matches!(j.task, Task::Backup { .. })
        };
        let latest = self
            .journal
            .jobs
            .iter()
            .filter(matches)
            .find(|j| j.state == State::Running)
            .or_else(|| {
                self.journal
                    .jobs
                    .iter()
                    .filter(matches)
                    .find(|j| j.state == State::Queued)
            })
            .or_else(|| self.journal.jobs.iter().rev().find(matches))
            .cloned();
        let Some(job) = latest else {
            return;
        };
        egui::Frame::group(ui.style()).inner_margin(12.).show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            ui.horizontal_wrapped(|ui| {
                ui.strong(if job.state.unfinished() {"Backup in progress"} else {"Latest backup"});
                ui.label(if self.password_job.as_deref() == Some(&job.id) {"Waiting for repository password"} else {job.state.label()});
                ui.small(if job.automatic {"Automatic"} else {"Started manually"});
            });
            if let Task::Backup { folders, .. } = &job.task {
                ui.label(format!("Source folders: {}", folders.iter().map(|p| p.display().to_string()).collect::<Vec<_>>().join(" · ")));
            }
            if let Some(started) = job.started {
                let elapsed = job.finished.unwrap_or_else(history::now).saturating_sub(started);
                ui.small(format!("Elapsed: {}m {}s", elapsed / 60, elapsed % 60));
            }
            if job.state == State::Running {
                if let Some(progress) = &job.progress { progress_ui(ui, progress, self.binary_units, true); }
                else { ui.add(egui::ProgressBar::new(0.).animate(true).text("Opening repository and preparing backup…")); }
            } else if job.state == State::Queued {
                ui.label("Queued. This backup starts after earlier operations and any password request are resolved.");
            }
            if !job.detail.is_empty() { ui.label(&job.detail); }
            if job.state.unfinished() && ui.button("Cancel this backup").clicked() { self.cancel_job(&job.id); }
        });
        ui.add_space(8.);
    }
    pub fn backup_access(&mut self, ui: &mut egui::Ui, p: &Profile) {
        let repo = &p.config.repository;
        let unlocked = self.credentials.unlocked(repo);
        let remembered = self.credentials.remembered(repo);
        let file = p.config.password_file.as_ref().is_some_and(|p| p.is_file());
        ui.horizontal_wrapped(|ui| {
            ui.strong("Encrypted backups · restic");
            ui.label(if unlocked {
                "Unlocked for this session"
            } else if remembered {
                "Desktop keyring configured"
            } else if file {
                "Password file configured"
            } else {
                "Password required"
            });
            if ui
                .add_enabled(!self.active(), egui::Button::new("Unlock backups"))
                .clicked()
            {
                self.credentials.allow_unlock(repo);
                self.enqueue(p, Task::Snapshots);
            }
            if ui
                .add_enabled(
                    unlocked && !self.active(),
                    egui::Button::new("Lock session"),
                )
                .on_hover_text(
                    "Clear the in-memory password. Saved keyring credentials remain stored.",
                )
                .clicked()
            {
                self.credentials.lock(repo);
                self.browser.snapshots.clear();
                self.browser.snapshots_loaded = false;
                self.browser.snapshot.clear();
                self.browser.snapshot_items.clear();
            }
            if ui
                .add_enabled(!self.active(), egui::Button::new("Password options…"))
                .clicked()
                && self.enqueue(p, Task::Snapshots)
            {
                self.password_job = self.journal.jobs.last().map(|j| j.id.clone());
            }
        });
        if let Some(error) = self.credentials.error() {
            ui.colored_label(ui.visuals().error_fg_color, error);
        }
        ui.collapsing("Encryption, credentials and verification", |ui| {
            ui.label("Restic encrypts backup contents and file metadata on this computer before uploading.");
            ui.label("Encryption: AES-256-CTR. Authentication: Poly1305-AES. Password key derivation: scrypt.");
            ui.label("SSH keys secure access to Hetzner; the separate backup password unlocks the repository.");
            ui.small("Encryption describes the restic format, not a completed integrity check. Restoring creates decrypted local files.");
            ui.hyperlink_to("Restic encryption specification", "https://restic.readthedocs.io/en/stable/100_references.html");
            if let Some(path) = &p.config.password_file {
                if !path.is_file() {
                    ui.colored_label(ui.visuals().warn_fg_color, format!("Configured password file is missing: {}. Session or keyring unlock can be used instead.", path.display()));
                } else { ui.label("A password file stores the password on disk. Keep it private (permissions 0600)."); }
            }
            let access = self.journal.jobs.iter().rev().find(|j| j.config.repository == *repo && j.task.needs_password() && j.state == State::Succeeded);
            ui.label(match access {
                Some(job) => format!("Last successful repository operation: {}", history::timestamp(job.finished.unwrap_or(job.created))),
                None => "Repository access has not yet been verified by a successful Vaultbox operation.".into(),
            });
            let check = self.journal.jobs.iter().rev().find(|j| j.config.repository == *repo && matches!(j.task, Task::Check {..}));
            ui.label(match check {
                Some(job) => format!("Latest integrity check: {} · {} · {}", job.state.label(), if matches!(job.task, Task::Check {read_data:true}) {"full data read"} else {"repository structure"}, history::timestamp(job.finished.unwrap_or(job.created))),
                None => "No integrity check recorded. Run one under Maintenance.".into(),
            });
            ui.small("Session unlock expires after 15 minutes without credential use and when Vaultbox quits. Scheduled backups need the desktop keyring or a password file; a session password alone is not enough after restart.");
            if remembered && ui.add_enabled(self.credential_task.is_none() && !self.active(), egui::Button::new("Forget saved keyring password"))
                .on_hover_text("Remove only Vaultbox's saved password for this repository. Backups are unchanged; you will need the password again.")
                .clicked() {
                let credentials = self.credentials.clone();
                let repo = repo.clone();
                let (tx, rx) = mpsc::channel();
                self.credential_task = Some(rx);
                let ctx = ui.ctx().clone();
                thread::spawn(move || {
                    let result = credentials.forget(&repo, &AtomicBool::new(false)).map_err(|e| e.to_string());
                    let _ = tx.send(result); ctx.request_repaint();
                });
            }
            if self.credential_task.is_some() { ui.label("Updating desktop keyring…"); }
        });
    }
    pub fn provider_plan_names(&self, provider: &str) -> Vec<String> {
        self.plans
            .items
            .iter()
            .filter(|plan| plan.provider_id == provider)
            .map(|plan| plan.name.clone())
            .collect()
    }
    pub fn check_provider_removal(&self, provider: &str) -> anyhow::Result<()> {
        anyhow::ensure!(
            !self.blocked && self.plans_error.is_none(),
            "Resolve job or backup-plan storage errors before removing a provider"
        );
        anyhow::ensure!(
            !self
                .journal
                .jobs
                .iter()
                .any(|job| job.provider_id == provider && job.state.unfinished()),
            "This provider still has unfinished jobs. Finish or cancel them before removing it"
        );
        let saved = crate::plans::Plans::load(&self.path.with_file_name("plans.json"))?;
        anyhow::ensure!(
            self.provider_plan_names(provider).is_empty()
                && !saved.items.iter().any(|plan| plan.provider_id == provider),
            "This provider has saved backup plans. Remove its plans from Backups > Plans first; stored snapshots will be kept"
        );
        Ok(())
    }

    pub fn completed(&mut self) -> Vec<history::Entry> {
        std::mem::take(&mut self.completed)
    }
    pub fn status(&self) -> String {
        if self.password_job.is_some() {
            return "Waiting for backup password".into();
        }
        let queued = self
            .journal
            .jobs
            .iter()
            .filter(|j| j.state == State::Queued)
            .count();
        let running = self.journal.jobs.iter().find(|j| j.state == State::Running);
        match running {
            Some(j) => format!("{} · {} · {queued} queued", j.task.label(), j.provider_name),
            None => format!("{queued} storage jobs queued"),
        }
    }
    pub fn running(&self) -> bool {
        self.running.is_some() || self.credential_task.is_some()
    }
    pub fn request_cancel_for_quit(&mut self) {
        self.cancel.store(true, Ordering::Relaxed);
    }
    pub fn running_backup(&self) -> bool {
        self.journal
            .jobs
            .iter()
            .any(|job| job.state == State::Running && matches!(job.task, Task::Backup { .. }))
    }
    pub fn recovery_count(&self) -> usize {
        self.journal
            .jobs
            .iter()
            .filter(|job| job.needs_recovery())
            .count()
    }
    fn recovery_blocks(&self, profile: &Profile) -> bool {
        self.journal.jobs.iter().any(|job| {
            job.needs_recovery()
                && (job.provider_id == profile.id
                    || job.config.repository == profile.config.repository)
        })
    }
    fn acknowledge_recovery(&mut self, id: &str) {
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
    pub fn cancel_queued_for_quit(&mut self) -> bool {
        if self.running() {
            return false;
        }
        let ids: Vec<_> = self
            .journal
            .jobs
            .iter()
            .filter(|job| job.state == State::Queued)
            .map(|job| job.id.clone())
            .collect();
        for id in ids {
            self.cancel_job(&id);
        }
        !self.blocked
    }
    pub fn active(&self) -> bool {
        self.credential_task.is_some() || self.journal.jobs.iter().any(|j| j.state.unfinished())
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
    pub fn enqueue(&mut self, p: &Profile, task: Task) -> bool {
        self.enqueue_source(p, task, false)
    }
    fn enqueue_source(&mut self, p: &Profile, task: Task, automatic: bool) -> bool {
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
    fn refresh_after_file_job(&mut self, job: &Job) {
        if job.provider_id != self.browser.provider
            || self.browser.config.as_ref() != Some(&job.config)
            || !matches!(
                job.task,
                Task::Upload { .. } | Task::Mkdir { .. } | Task::Rename { .. } | Task::Trash { .. }
            )
        {
            return;
        }
        // Failed or cancelled transfers can still have changed remote contents.
        self.browser.selected = None;
        if self.journal.jobs.iter().any(|queued| {
            queued.provider_id == job.provider_id
                && queued.config == job.config
                && queued.state.unfinished()
                && matches!(queued.task, Task::List { .. })
        }) {
            return;
        }
        self.enqueue_source(
            &Profile {
                id: job.provider_id.clone(),
                config: job.config.clone(),
            },
            Task::List {
                directory: self.browser.directory.clone(),
            },
            true,
        );
    }

    fn compose(&mut self, p: &Profile, task: Task) {
        self.input.clear();
        self.compose = Some((p.clone(), task));
    }
    pub fn set_notifications(&mut self, enabled: bool) {
        self.notifications = enabled;
    }
    pub fn set_units(&mut self, binary: bool) {
        self.binary_units = binary;
    }
    fn review(&mut self, p: &Profile, task: Task) {
        if let Err(error) = operations::validate_local_task(&task) {
            self.error = Some(error.to_string());
            return;
        }
        self.retention_confirmation.clear();
        self.review = Some(Review {
            profile: p.clone(),
            title: task.label().into(),
            task,
        });
    }
    fn launch(&mut self, index: usize, password: String, ctx: &egui::Context) {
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
        self.running = Some(job.id.clone());
        self.cancel.store(false, Ordering::Relaxed);
        let cancel = self.cancel.clone();
        let (tx, rx) = mpsc::sync_channel(128);
        self.rx = Some(rx);
        let ctx = ctx.clone();
        let credentials = self.credentials.clone();
        let retention = self.credential_retention;
        self.credential_retention = Default::default();
        let generation = credentials.generation(&job.config.repository);
        thread::spawn(move || {
            let updates = tx.clone();
            let repaint = ctx.clone();
            let resolved = if password.is_empty()
                && job.task.needs_password()
                && credentials.available(&job.config.repository)
            {
                credentials.resolve(&job.config.repository, &cancel)
            } else {
                Ok(password)
            };
            let result = resolved.and_then(|password| {
            let result = operations::execute(
                &job.task,
                &operations::Runtime {
                    config: &job.config,
                    password: &password,
                    rclone_config: None,
                },
                &cancel,
                move |u| {
                    let _ = updates.send(Message::Update(u));
                    repaint.request_repaint();
                },
            )
            ;
            if result.is_ok() && job.task.needs_password()
                && let Err(error) = credentials.validated(&job.config.repository, &password, retention, generation, &cancel) {
                let _ = tx.send(Message::CredentialWarning(format!("The operation succeeded, but the password could not be remembered: {error}")));
            }
            result
            }).map_err(|e| format!("{e:#}"));
            if result.is_err() && job.task.needs_password() {
                credentials.reject(&job.config.repository);
            }
            let _ = tx.send(Message::Done(result));
            ctx.request_repaint();
        });
    }
    fn apply_destination_pick(
        &mut self,
        profile: &Profile,
        task: &Task,
        parent: PathBuf,
    ) -> anyhow::Result<()> {
        anyhow::ensure!(
            parent.is_absolute() && parent.is_dir(),
            "Choose an existing local parent folder"
        );
        let restore = matches!(task, Task::Restore { .. });
        let name = match task {
            Task::Restore { snapshot, .. } => {
                anyhow::ensure!(
                    profile.id == self.browser.provider
                        && self.browser.config.as_ref() == Some(&profile.config)
                        && snapshot == &self.browser.snapshot,
                    "The provider or snapshot changed. Choose the destination again"
                );
                format!("restored-{}", snapshot.chars().take(8).collect::<String>())
            }
            Task::Download { path, .. } => {
                anyhow::ensure!(
                    self.compose
                        .as_ref()
                        .is_some_and(|(p, current)| p.id == profile.id
                            && p.config == profile.config
                            && current == task),
                    "The download form changed. Choose the destination again"
                );
                path.rsplit('/').next().unwrap_or("").into()
            }
            _ => anyhow::bail!("Unsupported destination selection"),
        };
        anyhow::ensure!(
            !name.is_empty() && name != "." && name != ".." && !name.contains('/'),
            "Invalid destination name"
        );
        let destination = parent.join(name);
        match std::fs::symlink_metadata(&destination) {
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(error.into()),
            Ok(_) => anyhow::bail!(
                "The proposed destination already exists. Enter a different new destination path"
            ),
        }
        let destination = destination.into_os_string().into_string().map_err(|_| {
            anyhow::anyhow!("The destination path must be valid UTF-8 for this editor")
        })?;
        if restore {
            self.destination = destination;
        } else {
            self.input = destination;
        }
        Ok(())
    }

    pub fn tick(&mut self, ctx: &egui::Context, paused: bool) {
        self.credentials.expire();
        if let Some(rx) = &self.credential_task {
            match rx.try_recv() {
                Ok(result) => {
                    self.credential_task = None;
                    if let Err(e) = result {
                        self.error = Some(e);
                    }
                }
                Err(mpsc::TryRecvError::Disconnected) => {
                    self.credential_task = None;
                    self.error = Some("Credential worker stopped unexpectedly.".into());
                }
                Err(mpsc::TryRecvError::Empty) => {}
            }
        }

        if let Some(result) = self.destination_picker.poll() {
            let target = self.destination_target.take();
            match result {
                Ok(Some(parent)) => {
                    if let Some((profile, task)) = target
                        && let Err(error) = self.apply_destination_pick(&profile, &task, parent)
                    {
                        self.error = Some(error.to_string());
                    }
                }
                Ok(None) => {}
                Err(error) => self.error = Some(error),
            }
        }

        if let Some(result) = self.file_picker.poll() {
            match result {
                Ok(Some(path)) if matches!(self.compose, Some((_, Task::Upload { .. }))) => {
                    match path.into_os_string().into_string() {
                        Ok(path) => self.input = path,
                        Err(_) => self.error = Some("This filename cannot be represented in the path editor. Rename it to valid UTF-8 before selecting it.".into()),
                    }
                }
                Ok(_) => {}
                Err(error) => self.error = Some(error),
            }
        }

        if let Ok(error) = self.notification_rx.try_recv() {
            self.error = Some(error);
        }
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
                Message::CredentialWarning(error) => self.error = Some(error),
                Message::Update(Update::Progress(p)) => self.journal.jobs[index].progress = Some(p),
                Message::Update(Update::Log(line)) => {
                    self.logs.push_back(line);
                    while self.logs.len() > 100 {
                        self.logs.pop_front();
                    }
                }
                Message::Done(result) => {
                    let job = &mut self.journal.jobs[index];
                    job.finished = Some(history::now());
                    match result {
                        Ok(output) => {
                            job.state = State::Succeeded;
                            match output {
                                Output::Completed(detail) => job.detail = detail,
                                Output::Retention(preview) => {
                                    job.detail = format!("Preview only. {}", preview.description());
                                    job.retention = Some(preview);
                                }
                                Output::Files { directory, items }
                                    if job.provider_id == self.browser.provider
                                        && self.browser.config.as_ref() == Some(&job.config) =>
                                {
                                    self.browser.directory = directory;
                                    self.browser.items = items;
                                    self.browser.view_key = None;
                                    self.browser.loaded = true;
                                    self.browser.selected = None;
                                }
                                Output::Snapshots(items)
                                    if job.provider_id == self.browser.provider
                                        && self.browser.config.as_ref() == Some(&job.config) =>
                                {
                                    self.browser.snapshots = items;
                                    self.browser.snapshots_loaded = true;
                                }
                                Output::SnapshotFiles {
                                    snapshot,
                                    directory,
                                    items,
                                } if job.provider_id == self.browser.provider
                                    && self.browser.config.as_ref() == Some(&job.config)
                                    && self.browser.snapshot == snapshot =>
                                {
                                    self.browser.snapshot_loaded = true;
                                    self.browser.snapshot_directory = directory;
                                    self.browser.snapshot_items = items;
                                }
                                _ => {}
                            }
                        }
                        Err(e) => {
                            job.state = if self.cancel.load(Ordering::Relaxed) {
                                State::Cancelled
                            } else {
                                State::Failed
                            };
                            job.detail = e.clone();
                            if job.state != State::Cancelled
                                || !matches!(job.task, Task::List { .. })
                            {
                                self.error = Some(format!(
                                    "{} / {}: {e}",
                                    job.provider_name,
                                    job.task.label()
                                ));
                            }
                        }
                    }
                    if !job.task.read_only() || matches!(job.task, Task::Check { .. }) {
                        if self.notifications {
                            let tx = self.notification_tx.clone();
                            let ctx = ctx.clone();
                            let title = format!("Vaultbox · {}", job.state.label());
                            let body = format!(
                                "{} · {}. Open Activity for details.",
                                job.provider_name,
                                job.task.label()
                            );
                            thread::spawn(move || {
                                let mut cmd = std::process::Command::new("notify-send");
                                cmd.args([
                                    "--app-name=Vaultbox",
                                    "--icon=vaultbox",
                                    "--",
                                    &title,
                                    &body,
                                ]);
                                if let Err(e) = crate::process::run(
                                    &mut cmd,
                                    std::time::Duration::from_secs(10),
                                    &AtomicBool::new(false),
                                    |_| {},
                                ) {
                                    let _=tx.send(format!("The job finished, but its desktop notification could not be sent: {e:#}"));
                                    ctx.request_repaint();
                                }
                            });
                        }

                        let entry = history::Entry {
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
                        };
                        if let Err(e) =
                            history::append(&self.path.with_file_name("history.jsonl"), &entry)
                        {
                            self.error = Some(format!(
                                "Job finished, but Activity could not be saved: {e:#}"
                            ));
                        }
                        self.completed.push(entry);
                    }
                    let finished = job.clone();
                    self.running = None;
                    self.rx = None;
                    if self.save() {
                        self.refresh_after_file_job(&finished);
                    }
                }
            }
        }
        if paused
            || self.running.is_some()
            || self.credential_task.is_some()
            || self.blocked
            || self.password_job.is_some()
        {
            return;
        }
        if let Some(index) = self
            .journal
            .jobs
            .iter()
            .position(|j| j.state == State::Queued)
        {
            let job = &self.journal.jobs[index];
            let prompt = job.task.needs_password()
                && !self.credentials.available(&job.config.repository)
                && !job
                    .config
                    .password_file
                    .as_ref()
                    .is_some_and(|p| p.is_file())
                && [
                    "RESTIC_PASSWORD",
                    "RESTIC_PASSWORD_FILE",
                    "RESTIC_PASSWORD_COMMAND",
                ]
                .iter()
                .all(|k| std::env::var_os(k).is_none_or(|value| value.is_empty()));
            if prompt && job.automatic {
                self.journal.jobs[index].state = State::Failed;
                self.journal.jobs[index].finished = Some(history::now());
                self.journal.jobs[index].detail = "Scheduled backup could not start: unlock backups or restore access to the saved keyring/password file.".into();
                self.error = Some(self.journal.jobs[index].detail.clone());
                self.save();
            } else if prompt {
                self.password_job = Some(job.id.clone());
            } else {
                self.launch(index, String::new(), ctx);
            }
        }
    }
    fn provider(&mut self, p: &Profile) {
        if self.browser.provider != p.id || self.browser.config.as_ref() != Some(&p.config) {
            self.browser = Browser {
                provider: p.id.clone(),
                config: Some(p.config.clone()),
                snapshot_directory: "/".into(),
                ..Default::default()
            };
            self.input.clear();
            self.destination.clear();
            self.review = None;
        }
    }
    pub fn files(&mut self, ui: &mut egui::Ui, p: &Profile) {
        self.provider(p);
        if !self.browser.loaded && !self.browser.requested && !self.blocked {
            self.browser.requested = true;
            if !self.journal.jobs.iter().any(|job| {
                job.provider_id == p.id
                    && job.config == p.config
                    && job.state.unfinished()
                    && matches!(job.task, Task::List { .. })
            }) {
                self.enqueue(
                    p,
                    Task::List {
                        directory: self.browser.directory.clone(),
                    },
                );
            }
        }
        if self.blocked {
            ui.colored_label(
                ui.visuals().error_fg_color,
                "Storage jobs are unavailable. Resolve the job-journal error before continuing.",
            );
        }
        ui.horizontal(|ui| {
            let (rect, _) = ui.allocate_exact_size(egui::vec2(18., 18.), egui::Sense::hover());
            crate::design::icon(
                ui,
                rect,
                crate::design::Icon::Shield,
                ui.visuals().text_color(),
            );
            ui.weak(if p.config.vault_enabled {
                "Live drive · Uses your configured rclone remote"
            } else {
                "Provider files · Vaultbox encryption not enabled"
            });
        });
        let pending = self
            .journal
            .jobs
            .iter()
            .rev()
            .find(|job| {
                job.provider_id == p.id
                    && job.config == p.config
                    && job.state.unfinished()
                    && matches!(job.task, Task::List { .. })
            })
            .map(|job| {
                let Task::List { directory } = &job.task else {
                    unreachable!()
                };
                (job.id.clone(), job.state, directory.clone())
            });
        if let Some((id, state, directory)) = &pending {
            self.browser.selected = None;
            ui.horizontal_wrapped(|ui| {
                ui.spinner();
                ui.label(if *state == State::Queued {
                    format!("Waiting to load /{directory}…")
                } else {
                    format!("Connecting and loading /{directory}…")
                });
                if ui.button("Cancel loading").clicked() {
                    self.cancel_job(id);
                }
            });
            ui.weak("You can use other pages while this folder loads.");
        }
        if pending.is_none()
            && let Some(job) = self.journal.jobs.iter().rev().find(|job| {
                job.provider_id == p.id
                    && job.config == p.config
                    && matches!(job.task, Task::List { .. })
            })
            && matches!(
                job.state,
                State::Failed | State::Cancelled | State::Interrupted
            )
        {
            if job.state == State::Cancelled {
                ui.weak("Folder loading cancelled. Select Refresh folder to try again.");
            } else {
                ui.colored_label(
                    ui.visuals().warn_fg_color,
                    format!(
                        "Folder load {}. Displayed contents may be out of date. {}",
                        job.state.label().to_lowercase(),
                        job.detail
                    ),
                );
            }
        }
        ui.horizontal_wrapped(|ui| {
            if ui
                .add_enabled(pending.is_none(), egui::Button::new("Refresh folder"))
                .clicked()
            {
                self.enqueue(
                    p,
                    Task::List {
                        directory: self.browser.directory.clone(),
                    },
                );
            }
            if ui
                .add_enabled(
                    pending.is_none() && !self.browser.directory.is_empty(),
                    egui::Button::new("Parent folder"),
                )
                .clicked()
            {
                self.enqueue(
                    p,
                    Task::List {
                        directory: operations::parent(&self.browser.directory),
                    },
                );
            }
            if ui
                .add_enabled(pending.is_none(), egui::Button::new("Vaultbox trash"))
                .clicked()
            {
                self.enqueue(
                    p,
                    Task::List {
                        directory: ".vaultbox-trash".into(),
                    },
                );
            }
            ui.strong(if self.browser.directory.is_empty() {
                "All files".to_owned()
            } else {
                format!("All files / {}", self.browser.directory)
            });
        });
        let compact_toolbar = ui.available_width() < 740.;
        ui.horizontal_wrapped(|ui| {
            if ui
                .add_enabled(pending.is_none(), egui::Button::new("New folder…"))
                .clicked()
            {
                self.compose(
                    p,
                    Task::Mkdir {
                        path: self.browser.directory.clone(),
                    },
                );
            }
            if ui
                .add_enabled(
                    pending.is_none(),
                    egui::Button::new(
                        egui::RichText::new("Upload file…")
                            .color(crate::theme::contrast(ui.visuals().selection.bg_fill)),
                    )
                    .fill(ui.visuals().selection.bg_fill),
                )
                .clicked()
            {
                self.compose(
                    p,
                    Task::Upload {
                        source: PathBuf::new(),
                        directory: self.browser.directory.clone(),
                    },
                );
            }

            if compact_toolbar {
                ui.end_row();
            }
            egui::Frame::group(ui.style())
                .fill(ui.visuals().extreme_bg_color)
                .inner_margin(8.)
                .show(ui, |ui| {
                    ui.add(
                        egui::TextEdit::singleline(&mut self.browser.filter)
                            .hint_text("Search in this folder")
                            .desired_width(if compact_toolbar { 180. } else { 260. })
                            .frame(false),
                    );
                });
            egui::ComboBox::from_id_salt("file-order")
                .selected_text(self.browser.order.label())
                .show_ui(ui, |ui| {
                    for order in [
                        FileOrder::Name,
                        FileOrder::NameDescending,
                        FileOrder::Smallest,
                        FileOrder::Largest,
                    ] {
                        ui.selectable_value(&mut self.browser.order, order, order.label());
                    }
                });
        });
        let key = (self.browser.filter.clone(), self.browser.order);
        if self.browser.view_key.as_ref() != Some(&key) {
            self.browser.visible = visible_files(&self.browser.items, &key.0, key.1);
            self.browser.view_key = Some(key);
        }
        let visible = &self.browser.visible;
        if self.browser.selected.as_ref().is_some_and(|selected| {
            !visible
                .iter()
                .any(|&i| self.browser.items[i].path == selected.path)
        }) {
            self.browser.selected = None;
        }
        if self.browser.loaded {
            ui.small(format!(
                "{} of {} items · Folders first",
                visible.len(),
                self.browser.items.len()
            ));
        } else {
            ui.small("Folder contents unknown · Folders first");
        }
        let width = (ui.available_width() - ui.spacing().item_spacing.x * 3.).max(1.);
        let widths = [width * 0.46, width * 0.1, width * 0.16, width * 0.28];
        let height = ui.spacing().interact_size.y.max(38.);
        let mut open = None;
        if !self.browser.items.is_empty() {
            ui.separator();
            ui.horizontal(|ui| {
                for (label, width) in ["Name", "Kind", "Size", "Modified"].into_iter().zip(widths) {
                    file_cell(
                        ui,
                        [width, height],
                        egui::Label::new(egui::RichText::new(label).strong()).truncate(),
                    );
                }
            });
            egui::ScrollArea::vertical()
                .id_salt((
                    "remote-files",
                    &self.browser.provider,
                    &self.browser.directory,
                    &self.browser.filter,
                    self.browser.order as u8,
                ))
                .max_height((ui.available_height() - 100.).clamp(240., 560.))
                .show_rows(ui, height, visible.len(), |ui, rows| {
                    if pending.is_some() {
                        ui.disable();
                    }
                    ui.style_mut().wrap_mode = Some(egui::TextWrapMode::Truncate);
                    for row in rows {
                        let item = &self.browser.items[visible[row]];
                        ui.push_id(&item.path, |ui| {
                            let selected = self
                                .browser
                                .selected
                                .as_ref()
                                .is_some_and(|s| s.path == item.path);
                            let rect = egui::Rect::from_min_size(
                                ui.cursor().min,
                                egui::vec2(ui.available_width(), height),
                            );
                            if selected || row % 2 == 0 {
                                ui.painter().rect_filled(
                                    rect,
                                    3.,
                                    if selected {
                                        ui.visuals().selection.bg_fill.gamma_multiply(0.22)
                                    } else {
                                        ui.visuals().panel_fill
                                    },
                                );
                            }
                            ui.horizontal(|ui| {
                                let response = ui
                                    .allocate_ui_with_layout(
                                        egui::vec2(widths[0], height),
                                        egui::Layout::left_to_right(egui::Align::Center),
                                        |ui| {
                                            let (rect, _) = ui.allocate_exact_size(
                                                egui::vec2(20., 20.),
                                                egui::Sense::hover(),
                                            );
                                            crate::design::icon(
                                                ui,
                                                rect,
                                                if item.is_dir {
                                                    crate::design::Icon::Folder
                                                } else {
                                                    crate::design::Icon::File
                                                },
                                                ui.visuals().text_color(),
                                            );
                                            file_cell(
                                                ui,
                                                [(widths[0] - 30.).max(1.), height],
                                                egui::SelectableLabel::new(
                                                    self.browser
                                                        .selected
                                                        .as_ref()
                                                        .is_some_and(|s| s.path == item.path),
                                                    &item.name,
                                                ),
                                            )
                                        },
                                    )
                                    .inner
                                    .on_hover_text(&item.name);
                                if response.clicked() {
                                    self.browser.selected = Some(item.clone());
                                }
                                if response.double_clicked() && item.is_dir {
                                    open =
                                        operations::child(&self.browser.directory, &item.path).ok();
                                }
                                file_cell(
                                    ui,
                                    [widths[1], height],
                                    egui::Label::new(if item.is_dir { "Folder" } else { "File" })
                                        .truncate(),
                                );
                                let size = if item.is_dir {
                                    "—".into()
                                } else if item.size < 0 {
                                    "Unknown".into()
                                } else {
                                    vaultbox::capacity::format_bytes(
                                        Some(item.size as u64),
                                        self.binary_units,
                                    )
                                };
                                file_cell(
                                    ui,
                                    [widths[2], height],
                                    egui::Label::new(size).truncate(),
                                );
                                file_cell(
                                    ui,
                                    [widths[3], height],
                                    egui::Label::new(crate::design::timestamp(&item.mod_time))
                                        .truncate(),
                                )
                                .on_hover_text(&item.mod_time);
                            });
                        });
                    }
                });
        }
        if self.browser.items.is_empty() {
            egui::Frame::group(ui.style()).show(ui, |ui| {
                ui.set_min_width((ui.available_width() - 16.).max(0.));
                ui.add_space(64.);
                ui.vertical_centered(|ui| {
                    ui.heading(if pending.is_some() {
                        "Waiting for folder contents…"
                    } else if self.browser.loaded {
                        "No files yet"
                    } else {
                        "Folder contents have not been loaded. Select Refresh folder."
                    });
                    if self.browser.loaded && pending.is_none() {
                        ui.label("Upload a file or create a folder using the buttons above.");
                        if p.config.vault_enabled {
                            ui.label("Looking for an earlier backup? Choose Browse saved backups.");
                        }
                    }
                });
                ui.add_space(64.);
            });
        } else if visible.is_empty() {
            ui.label("No items match this filter.");
        }
        if let Some(directory) = open {
            self.enqueue(p, Task::List { directory });
        }
        if let Some(item) = self.browser.selected.clone() {
            ui.label(format!("Selected: {}", item.name));
            if let Ok(path) = operations::child(&self.browser.directory, &item.path) {
                ui.horizontal_wrapped(|ui| {
                    if item.is_dir && ui.button("Open folder").clicked() {
                        self.enqueue(
                            p,
                            Task::List {
                                directory: path.clone(),
                            },
                        );
                    }
                    if ui.button("Download…").clicked() {
                        self.compose(
                            p,
                            Task::Download {
                                path: path.clone(),
                                destination: PathBuf::from(&self.destination),
                                is_dir: item.is_dir,
                            },
                        );
                    }
                    if ui.button("Move / rename…").clicked() {
                        self.compose(
                            p,
                            Task::Rename {
                                source: path.clone(),
                                destination: self.destination.clone(),
                                is_dir: item.is_dir,
                            },
                        );
                    }
                    if ui.button("Move to trash…").clicked() {
                        self.review(
                            p,
                            Task::Trash {
                                source: path.clone(),
                                destination: format!(
                                    ".vaultbox-trash/{}/{}",
                                    jobs::id(),
                                    item.name
                                ),
                                is_dir: item.is_dir,
                            },
                        );
                    }
                });
            }
        }
        ui.add_space(12.);
        ui.collapsing("Storage tools and details", |ui| {
            self.storage_analysis(ui, p);
            ui.small("Folder moves may complete partially if interrupted. Refresh to see completed changes. Trash still uses your provider's quota.");
        });
    }

    pub fn has_drafts(&self) -> bool {
        self.password_job.is_some()
            || self.plan_edit.is_some()
            || self.plan_remove.is_some()
            || self.review.is_some()
            || self.compose.is_some()
    }
    fn commit_plans(
        &mut self,
        mut next: crate::plans::Plans,
        action: &str,
        plan: &crate::plans::Plan,
    ) -> bool {
        if self.blocked || self.plans_error.is_some() {
            return false;
        }
        if let Err(e) = next.save(&self.path.with_file_name("plans.json")) {
            self.error = Some(format!("Plan changes were not saved: {e:#}"));
            self.plans_error = Some(format!(
                "Scheduling paused after a plan-save failure: {e:#}"
            ));
            return false;
        }
        self.plans = next;
        let entry = history::Entry {
            time: history::now(),
            provider_id: plan.provider_id.clone(),
            provider_name: plan.config.name.clone(),
            action: action.into(),
            source: "Manual".into(),
            outcome: "Succeeded".into(),
            seconds: 0.,
            detail: format!(
                "Plan: {}. Scheduled: {}. Interval: {} hours. Source folders: {}. Existing snapshots were not changed.",
                plan.name,
                plan.enabled,
                plan.interval_hours,
                plan.folders.len()
            ),
        };
        if let Err(e) = history::append(&self.path.with_file_name("history.jsonl"), &entry) {
            self.error = Some(format!(
                "Plan saved, but Activity could not be saved: {e:#}"
            ));
        }
        self.completed.push(entry);
        true
    }
    fn save_plans(&mut self) -> bool {
        if self.blocked || self.plans_error.is_some() {
            return false;
        }
        match self.plans.save(&self.path.with_file_name("plans.json")) {
            Ok(()) => true,
            Err(e) => {
                self.plans_error = Some(format!("Cannot save backup plans: {e:#}"));
                false
            }
        }
    }
    pub fn schedule(&mut self, profiles: &[Profile], paused: bool) {
        self.scheduling_paused = paused;
        if paused
            || self.blocked
            || self.plans_error.is_some()
            || self.plan_edit.is_some()
            || self.plan_remove.is_some()
        {
            return;
        }
        let now = history::now();
        for index in 0..self.plans.items.len() {
            let plan = self.plans.items[index].clone();
            if !plan.enabled || plan.next_due > now {
                continue;
            }
            let pending = self.journal.jobs.iter().any(|j| {
                j.state.unfinished()
                    && matches!(&j.task,Task::Backup{tag:Some(tag),..} if *tag==plan.tag())
            });
            if pending {
                continue;
            }
            let Some(profile) = profiles.iter().find(|p| p.id == plan.provider_id) else {
                continue;
            };
            if self.recovery_blocks(profile) {
                continue;
            }
            if serde_json::to_value(&profile.config).ok() != serde_json::to_value(&plan.config).ok()
            {
                continue;
            }
            if !self.credentials.remembered(&plan.config.repository)
                && !plan
                    .config
                    .password_file
                    .as_ref()
                    .is_some_and(|p| p.is_file())
            {
                continue;
            }
            // Advance before queueing: crashes never cause a burst of duplicate catch-up runs.
            self.plans.items[index].advance(now);
            if !self.save_plans() {
                return;
            }
            if !self.enqueue_source(
                profile,
                Task::Backup {
                    folders: plan.folders.clone(),
                    tag: Some(plan.tag()),
                },
                true,
            ) {
                // No job was persisted. Preserve its due time and stop before
                // advancing other plans while the journal is unavailable.
                self.plans.items[index].next_due = plan.next_due;
                // The journal failure intentionally blocks normal saves. This
                // rollback only restores the due time already persisted above.
                if let Err(error) = self.plans.save(&self.path.with_file_name("plans.json")) {
                    self.plans_error = Some(format!(
                        "The backup was not queued and its due time could not be restored: {error:#}. Reload plans and review the next scheduled time."
                    ));
                }
                return;
            }
        }
    }
    pub fn plans(&mut self, ui: &mut egui::Ui, p: &Profile, folders: &[PathBuf]) {
        if self.recovery_blocks(p) {
            ui.colored_label(ui.visuals().warn_fg_color,"Automatic backups are held until interrupted storage jobs are reviewed in Activity.");
        }

        ui.heading("Backup plans");
        ui.label("Use this repository for future backups. Creating a plan does not recreate or delete existing snapshots.");
        if !self.plans.items.iter().any(|plan| plan.provider_id == p.id) {
            ui.label("No backup plan is configured for this provider. A manual snapshot is not a schedule.");
            ui.label("Choose source folders here, or open Saved backups, select a snapshot and choose Create plan from this backup.");
        }
        ui.collapsing("How scheduling works", |ui| {
            ui.label("Schedules run while Vaultbox is running, including in the background. Enable Start at login in Settings for automatic startup.");
        });
        if ui
            .add_enabled(
                self.plan_edit.is_none() && self.plan_remove.is_none(),
                egui::Button::new("Reload saved plans"),
            )
            .clicked()
        {
            match crate::plans::Plans::load(&self.path.with_file_name("plans.json")) {
                Ok(plans) => {
                    self.plans = plans;
                    self.plans_error = None;
                }
                Err(e) => self.plans_error = Some(format!("Cannot reload backup plans: {e:#}")),
            }
        }
        if let Some(error) = &self.plans_error {
            ui.colored_label(ui.visuals().error_fg_color, error);
            return;
        }
        ui.collapsing("Create a backup plan", |ui| {
            ui.horizontal(|ui| {
                ui.add(
                    egui::TextEdit::singleline(&mut self.plan_name)
                        .hint_text("Plan name, for example Documents"),
                );
                if ui
                    .add_enabled(
                        !self.blocked && !folders.is_empty() && !self.plan_name.trim().is_empty(),
                        egui::Button::new("Create from selected folders"),
                    )
                    .clicked()
                {
                    let mut plan = crate::plans::Plan {
                        id: jobs::id(),
                        name: self.plan_name.trim().into(),
                        provider_id: p.id.clone(),
                        config: p.config.clone(),
                        folders: folders.to_vec(),
                        interval_hours: 24,
                        enabled: false,
                        next_due: 0,
                        retention: crate::plans::Retention::default(),
                    };
                    plan.advance(history::now());
                    match plan.validate() {
                        Ok(()) => {
                            let mut next = self.plans.clone();
                            next.items.push(plan.clone());
                            if self.commit_plans(next, "Create backup plan", &plan) {
                                self.plan_name.clear();
                            }
                        }
                        Err(e) => self.error = Some(e.to_string()),
                    }
                }
            });
        });
        for index in 0..self.plans.items.len() {
            if self.plans.items[index].provider_id != p.id {
                continue;
            }
            let plan = self.plans.items[index].clone();
            egui::Frame::group(ui.style()).inner_margin(14.).show(ui,|ui|{
                ui.set_min_width(ui.available_width());ui.strong(&plan.name);
                ui.label(plan.folders.iter().map(|p|p.display().to_string()).collect::<Vec<_>>().join(" · "));
                let same = plan.config == p.config;
                let latest = self.journal.jobs.iter().rev().find(|job|
                    job.provider_id == p.id && matches!(&job.task, Task::Backup { tag: Some(tag), .. } if tag == &plan.tag()));
                let pending = self.journal.jobs.iter().any(|job| job.provider_id == p.id && job.state.unfinished()
                    && matches!(&job.task, Task::Backup { tag: Some(tag), .. } if tag == &plan.tag()));
                let (warning, readiness) = plan_readiness_with_keyring(&plan, p, self.scheduling_paused, self.blocked, self.credentials.remembered(&plan.config.repository));
                if warning { ui.colored_label(ui.visuals().warn_fg_color, readiness); } else { ui.label(readiness); }
                if let Some(job) = latest {
                    ui.label(format!("Latest recorded backup: {} · {} · {}", job.state.label(),
                        history::timestamp(job.finished.or(job.started).unwrap_or(job.created)),
                        if job.automatic { "Automatic" } else { "Manual" }));
                    if !job.detail.is_empty() {
                        egui::CollapsingHeader::new("Backup result details").id_salt(("plan-result", &plan.id)).show(ui, |ui| { ui.label(&job.detail); });
                    }
                } else { ui.small("No backup for this plan in the retained job history."); }
                if pending { ui.label("A backup for this plan is already queued or running."); }
                if !same {ui.colored_label(ui.visuals().warn_fg_color,"Provider configuration changed. Review and create a new plan before running this one.");}
                ui.horizontal_wrapped(|ui|{
                    if ui.add_enabled(same && !self.blocked && !pending,egui::Button::new("Run now")).clicked(){self.enqueue(p,Task::Backup {folders:plan.folders.clone(),tag:Some(plan.tag())});}
                    if ui.add_enabled(same && !self.blocked,egui::Button::new("Preview retention")).clicked(){self.enqueue(p,Task::RetentionPreview {tag:plan.tag(),policy:plan.retention.clone()});}
                });
                ui.label(plan_schedule_label(&plan, self.scheduling_paused, warning));
                if !plan.enabled { ui.small("Run now starts one backup only. Open Edit plan and select Enable scheduled backups to turn on the recurring schedule."); }
                ui.horizontal_wrapped(|ui|{
                    if ui.add_enabled(same && !self.blocked,egui::Button::new("Edit plan…")).clicked(){match plan_folder_text(&plan.folders) { Ok(text) => { self.plan_folders=text;self.plan_new=false;self.plan_edit=Some(plan.clone()); }, Err(error) => self.error=Some(error.to_string()) }}
                    if ui.add_enabled(!self.blocked,egui::Button::new("Remove plan…")).clicked(){self.plan_remove=Some(plan.clone());}
                });
            });
        }
    }
    fn storage_analysis(&mut self, ui: &mut egui::Ui, p: &Profile) {
        ui.label("Recursively count files and their logical size in the current folder. Large scans may take time and use provider API requests. Cancel from Jobs & transfers.");
        let pending = self.journal.jobs.iter().any(|job| {
            job.provider_id == p.id && job.config == p.config && job.state.unfinished()
                && matches!(&job.task, Task::Analyze { directory, .. } if directory == &self.browser.directory)
        });
        ui.horizontal_wrapped(|ui| {
            for (label, detailed) in [
                ("Analyze this folder", false),
                ("Analyze folders and largest files", true),
            ] {
                if ui
                    .add_enabled(!self.blocked && !pending, egui::Button::new(label))
                    .clicked()
                {
                    self.enqueue(
                        p,
                        Task::Analyze {
                            directory: self.browser.directory.clone(),
                            detailed,
                        },
                    );
                }
            }
        });
        if pending {
            ui.small("A scan for this folder is queued or running. View progress or cancel it in Jobs & transfers.");
        }
        ui.small("Detailed analysis reports the largest 20 files and 20 top-level groups. Listing responses above 32 MiB fail explicitly; use totals-only analysis for very large accounts. Scans do not change storage. Logical file size is separate from provider quota.");
        analysis_results(ui, self.journal.jobs.iter().rev().filter(|job| {
            job.provider_id == p.id && job.config == p.config
                && matches!(&job.task, Task::Analyze { directory, .. } if directory == &self.browser.directory)
        }));
    }

    pub fn integrity_checks(&mut self, ui: &mut egui::Ui, profile: &Profile) {
        ui.heading("Repository integrity");
        ui.label("Check repository structure or download and verify all stored backup data.");
        let pending = self.journal.jobs.iter().any(|job| {
            job.provider_id == profile.id
                && job.config == profile.config
                && job.state.unfinished()
                && matches!(job.task, Task::Check { .. })
        });
        for (read_data, button, label) in [
            (false, "Check repository integrity", "Structure check"),
            (true, "Verify all stored backup data", "Full data check"),
        ] {
            ui.push_id(read_data, |ui| {
                if ui
                    .add_enabled(!self.blocked && !pending, egui::Button::new(button))
                    .clicked()
                {
                    self.enqueue(profile, Task::Check { read_data });
                }
                let latest = self.journal.jobs.iter().rev().find(|job| {
                    job.provider_id == profile.id
                        && job.config == profile.config
                        && matches!(job.task, Task::Check { read_data: mode } if mode == read_data)
                });
                if let Some(job) = latest {
                    let status = format!(
                        "{label}: {} · {}",
                        job.state.label(),
                        history::timestamp(job.finished.unwrap_or(job.created))
                    );
                    if job.state == State::Failed {
                        ui.colored_label(ui.visuals().error_fg_color, status);
                    } else {
                        ui.label(status);
                    }
                    if !job.detail.is_empty() {
                        ui.collapsing("Check details", |ui| {
                            ui.label(&job.detail);
                            if ui.button("Copy check details").clicked() {
                                ui.output_mut(|output| output.copied_text = job.detail.clone());
                            }
                        });
                    }
                } else {
                    ui.small(format!(
                        "{label}: no result recorded for this repository configuration."
                    ));
                }
                ui.add_space(6.);
            });
        }
        if pending {
            ui.small("An integrity check is queued or running. View progress or cancel it in Jobs & transfers.");
        }
        ui.small("A structure check does not verify all stored file data. A full data check downloads and validates every stored pack and can take time and bandwidth. Results describe the repository at the time of the check; a test restore also verifies your recovery workflow.");
    }

    pub fn repository_stats(&mut self, ui: &mut egui::Ui, profile: &Profile) {
        ui.heading("Repository statistics");
        ui.label("Compare snapshot restore size with deduplicated blob data. This reads repository metadata and can take time on large repositories.");
        let pending = self.journal.jobs.iter().any(|job| {
            job.provider_id == profile.id
                && job.config == profile.config
                && job.state.unfinished()
                && matches!(job.task, Task::RepositoryStats)
        });
        if ui
            .add_enabled(
                !self.blocked && !pending,
                egui::Button::new("Analyze backup repository"),
            )
            .clicked()
        {
            self.enqueue(profile, Task::RepositoryStats);
        }
        analysis_results(
            ui,
            self.journal.jobs.iter().rev().filter(|job| {
                job.provider_id == profile.id
                    && job.config == profile.config
                    && matches!(job.task, Task::RepositoryStats)
            }),
        );
    }

    pub fn restores(&mut self, ui: &mut egui::Ui, p: &Profile) {
        self.provider(p);
        ui.heading("Saved backups");
        ui.weak("Recovery points stored in this repository, including backups made with the restic CLI.");
        ui.collapsing("About browsing and restoring", |ui| {
            ui.label("Browse without mounting. Files are decrypted locally when restored to a destination you choose.");
            ui.label("Activity shows Vaultbox operations; this list shows the backups actually stored in the repository.");
        });
        let pending = self
            .journal
            .jobs
            .iter()
            .rev()
            .find(|job| {
                job.provider_id == p.id
                    && job.config == p.config
                    && job.state.unfinished()
                    && matches!(job.task, Task::Snapshots | Task::SnapshotFiles { .. })
            })
            .map(|job| format!("{}: {}", job.state.label(), job.task.label()));
        if let Some(status) = &pending {
            ui.label(status);
        }
        if ui
            .add_enabled(
                pending.is_none(),
                egui::Button::new(if self.browser.snapshots_loaded {
                    "Refresh saved backups"
                } else {
                    "Load saved backups"
                }),
            )
            .clicked()
        {
            self.enqueue(p, Task::Snapshots);
        }
        if self.browser.snapshots.is_empty() && pending.is_none() {
            ui.label(if self.browser.snapshots_loaded {
                "This repository has no snapshots."
            } else {
                "Load saved backups to see dates, source computers and folders, then select a backup to browse."
            });
        }
        if pending.is_none()
            && let Some(job) = self.journal.jobs.iter().rev().find(|job| {
                job.provider_id == p.id
                    && job.config == p.config
                    && matches!(job.task, Task::Snapshots | Task::SnapshotFiles { .. })
            })
            && matches!(
                job.state,
                State::Failed | State::Cancelled | State::Interrupted
            )
        {
            ui.colored_label(
                ui.visuals().warn_fg_color,
                format!("{}: {}", job.state.label(), job.detail),
            );
        }
        if self.browser.snapshots_loaded {
            ui.label(format!("{} saved backups", self.browser.snapshots.len()));
        }
        let mut browse = None;
        egui::ScrollArea::vertical()
            .id_salt("restore-snapshots")
            .max_height(170.)
            .show(ui, |ui| {
                if pending.is_some() {
                    ui.disable();
                }
                for s in &self.browser.snapshots {
                    if crate::design::nav(
                        ui,
                        &format!(
                            "{} · {} · {}",
                            crate::design::timestamp(&s.time),
                            s.hostname,
                            s.short_id
                        ),
                        crate::design::Icon::Backup,
                        self.browser.snapshot == s.id,
                    )
                    .on_hover_text(s.paths.join("\n"))
                    .clicked()
                    {
                        browse = Some(s.id.clone());
                    }
                    ui.small(format!("Source folders: {}", s.paths.join(", ")));
                }
            });
        if let Some(snapshot) = browse {
            self.browser.snapshot = snapshot.clone();
            self.browser.snapshot_directory = "/".into();
            self.browser.snapshot_loaded = false;
            self.browser.restore_entire = false;
            self.browser.selected_paths.clear();
            self.browser.snapshot_items.clear();
            self.enqueue(
                p,
                Task::SnapshotFiles {
                    snapshot,
                    directory: "/".into(),
                },
            );
        }
        if self.browser.snapshot.is_empty() {
            return;
        }
        if ui.button("Create plan from this backup…").clicked()
            && let Some(snapshot) = self
                .browser
                .snapshots
                .iter()
                .find(|s| s.id == self.browser.snapshot)
        {
            let plan = crate::plans::Plan {
                id: jobs::id(),
                name: format!("{} backups", p.config.name),
                provider_id: p.id.clone(),
                config: p.config.clone(),
                folders: snapshot.paths.iter().map(PathBuf::from).collect(),
                interval_hours: 24,
                enabled: false,
                next_due: 0,
                retention: crate::plans::Retention::default(),
            };
            match plan_folder_text(&plan.folders) {
                Ok(text) => {
                    self.plan_folders = text;
                    self.plan_new = true;
                    self.plan_edit = Some(plan);
                }
                Err(e) => self.error = Some(e.to_string()),
            }
        }
        ui.small("A plan uses the same repository. Review source folders on this computer before enabling it.");
        ui.horizontal(|ui| {
            ui.label(&self.browser.snapshot_directory);
            if ui
                .add_enabled(
                    pending.is_none() && self.browser.snapshot_directory != "/",
                    egui::Button::new("Parent"),
                )
                .clicked()
            {
                let directory = std::path::Path::new(&self.browser.snapshot_directory)
                    .parent()
                    .and_then(|p| p.to_str())
                    .filter(|p| !p.is_empty())
                    .unwrap_or("/")
                    .to_owned();
                self.enqueue(
                    p,
                    Task::SnapshotFiles {
                        snapshot: self.browser.snapshot.clone(),
                        directory,
                    },
                );
            }
        });
        ui.checkbox(
            &mut self.browser.restore_entire,
            "Restore the entire snapshot",
        );
        let mut open = None;
        egui::ScrollArea::vertical()
            .id_salt("restore-files")
            .max_height(200.)
            .show(ui, |ui| {
                if pending.is_some() || self.browser.restore_entire {
                    ui.disable();
                }
                for item in &self.browser.snapshot_items {
                    ui.horizontal(|ui| {
                        let mut selected = self.browser.selected_paths.contains(&item.path);
                        if ui.checkbox(&mut selected, &item.path).changed() {
                            if selected {
                                self.browser.selected_paths.push(item.path.clone());
                            } else {
                                self.browser.selected_paths.retain(|p| p != &item.path);
                            }
                        }
                        ui.small(format!("{} · {} bytes", item.kind, item.size));
                        if item.kind == "dir" && ui.small_button("Browse").clicked() {
                            open = Some(item.path.clone());
                        }
                    });
                }
            });
        if let Some(directory) = open {
            self.enqueue(
                p,
                Task::SnapshotFiles {
                    snapshot: self.browser.snapshot.clone(),
                    directory,
                },
            );
        }
        if self.browser.snapshot_loaded
            && self.browser.snapshot_items.is_empty()
            && pending.is_none()
        {
            ui.label("This snapshot folder is empty.");
        }
        ui.horizontal(|ui| {
            ui.label(if self.browser.restore_entire {
                "The entire snapshot will be restored.".into()
            } else {
                format!(
                    "{} selected paths across this snapshot",
                    self.browser.selected_paths.len()
                )
            });
            if ui
                .add_enabled(
                    !self.browser.selected_paths.is_empty(),
                    egui::Button::new("Clear selection"),
                )
                .clicked()
            {
                self.browser.selected_paths.clear();
            }
        });
        if !self.browser.selected_paths.is_empty() && !self.browser.restore_entire {
            ui.collapsing("Review selected paths", |ui| {
                for path in &self.browser.selected_paths {
                    ui.label(path);
                }
            });
        }
        ui.add(
            egui::TextEdit::singleline(&mut self.destination)
                .hint_text("New absolute destination folder (must not exist)"),
        );
        if ui
            .add_enabled(
                !self.destination_picker.busy(),
                egui::Button::new("Choose parent folder…"),
            )
            .clicked()
        {
            self.destination_target = Some((
                p.clone(),
                Task::Restore {
                    snapshot: self.browser.snapshot.clone(),
                    paths: vec![],
                    destination: PathBuf::new(),
                },
            ));
            self.destination_picker.open_destination_folder(ui.ctx());
        }
        ui.small("The picker proposes a new restored-snapshot folder inside the selected parent. Review or edit the full path above.");
        if self.destination_picker.busy() {
            ui.label("Choose or cancel in the desktop destination picker.");
        }
        let selected = self.browser.restore_entire || !self.browser.selected_paths.is_empty();
        if ui
            .add_enabled(
                pending.is_none() && selected && !self.blocked && !self.destination_picker.busy(),
                egui::Button::new("Review restore…"),
            )
            .clicked()
        {
            self.review(
                p,
                Task::Restore {
                    snapshot: self.browser.snapshot.clone(),
                    paths: if self.browser.restore_entire {
                        vec![]
                    } else {
                        self.browser.selected_paths.clone()
                    },
                    destination: PathBuf::from(&self.destination),
                },
            );
        }
        ui.small("Restores preserve snapshot paths inside a new folder and verify restored data. Existing destinations are rejected. Failed or cancelled restores retain partial data for inspection.");
    }
    pub fn job_state_filter(&self) -> u8 {
        self.job_filter.state
    }
    pub fn show_recovery(&mut self) {
        self.job_filter = JobFilter {
            state: 2,
            ..Default::default()
        };
    }
    pub fn filter_jobs(&mut self, state: u8) {
        self.job_filter.state = state;
    }
    pub fn jobs(&mut self, ui: &mut egui::Ui, p: &Profile) {
        ui.horizontal_wrapped(|ui| {
            egui::ComboBox::from_id_salt("jobs-provider-filter")
                .selected_text(if self.job_filter.selected_provider {
                    "Selected provider"
                } else {
                    "All providers"
                })
                .show_ui(ui, |ui| {
                    ui.selectable_value(
                        &mut self.job_filter.selected_provider,
                        false,
                        "All providers",
                    );
                    ui.selectable_value(
                        &mut self.job_filter.selected_provider,
                        true,
                        "Selected provider",
                    );
                });
            egui::ComboBox::from_id_salt("jobs-source-filter")
                .selected_text(match self.job_filter.automatic {
                    None => "Manual and automatic",
                    Some(false) => "Manual",
                    Some(true) => "Automatic",
                })
                .show_ui(ui, |ui| {
                    ui.selectable_value(
                        &mut self.job_filter.automatic,
                        None,
                        "Manual and automatic",
                    );
                    ui.selectable_value(&mut self.job_filter.automatic, Some(false), "Manual");
                    ui.selectable_value(&mut self.job_filter.automatic, Some(true), "Automatic");
                });
            let states = [
                "All states",
                "Queued or running",
                "Needs attention",
                "Succeeded",
                "Cancelled",
            ];
            egui::ComboBox::from_id_salt("jobs-state-filter")
                .selected_text(states[self.job_filter.state as usize])
                .show_ui(ui, |ui| {
                    for (index, label) in states.iter().enumerate() {
                        ui.selectable_value(&mut self.job_filter.state, index as u8, *label);
                    }
                });
            if ui.button("Clear filters").clicked() {
                self.job_filter = JobFilter::default();
            }
        });
        let visible = self
            .journal
            .jobs
            .iter()
            .filter(|job| self.job_filter.matches(job, &p.id))
            .count();
        let pending = self
            .journal
            .jobs
            .iter()
            .filter(|job| job.state.unfinished())
            .count();
        ui.small(format!(
            "{visible} of {} retained jobs · {pending} queued or running across all providers",
            self.journal.jobs.len()
        ));
        if visible == 0 {
            ui.label(if self.journal.jobs.is_empty() {
                "No jobs recorded yet."
            } else {
                "No jobs match these filters. Clear filters to see the full retained history."
            });
        }
        crate::activity_ui::table_header(ui);
        let mut acknowledged = None;
        let mut retry = None;
        let mut undo = None;
        let mut cancel = None;
        for job in self
            .journal
            .jobs
            .iter()
            .rev()
            .filter(|job| self.job_filter.matches(job, &p.id))
        {
            let time = job.started.unwrap_or(job.created);
            let seconds = job
                .started
                .zip(
                    job.finished
                        .or_else(|| (job.state == State::Running).then(history::now)),
                )
                .map(|(start, end)| end.saturating_sub(start) as f64);
            crate::activity_ui::row(
                ui,
                ui.make_persistent_id(("activity-job", &job.id)),
                crate::activity_ui::Row {
                    operation: job.task.label(),
                    provider: &job.provider_name,
                    status: job.state.label(),
                    source: if job.automatic { "Automatic" } else { "Manual" },
                    time,
                    seconds,
                },
                |ui, expanded| {
                    if job.state == State::Running {
                        if let Some(progress) = &job.progress {
                            progress_ui(
                                ui,
                                progress,
                                self.binary_units,
                                matches!(job.task, Task::Backup { .. }),
                            );
                        } else {
                            ui.horizontal(|ui| {
                                ui.spinner();
                                ui.label("Preparing operation…");
                            });
                        }
                    }
                    if !expanded && matches!(job.state, State::Failed | State::Interrupted) {
                        if let Some(line) = job.detail.lines().find(|line| !line.trim().is_empty())
                        {
                            ui.add(egui::Label::new(line).truncate()).on_hover_text(
                                "Expand this row for full diagnostics and recovery actions",
                            );
                        }
                    } else if !expanded
                        && job.state == State::Succeeded
                        && matches!(job.task, Task::Backup { .. })
                    {
                        for line in job
                            .detail
                            .lines()
                            .filter(|line| {
                                line.starts_with("Files:") || line.starts_with("Data processed:")
                            })
                            .take(2)
                        {
                            ui.add(egui::Label::new(egui::RichText::new(line).small()).truncate())
                                .on_hover_text(line);
                        }
                    }
                    if job.state.unfinished() && ui.button("Cancel job").clicked() {
                        cancel = Some(job.id.clone());
                    }
                },
                |ui| {
                    if !job.detail.is_empty() {
                        ui.strong("Result details");
                        ui.add(egui::Label::new(&job.detail).wrap());
                        if ui.small_button("Copy result details").clicked() {
                            ui.output_mut(|o| o.copied_text = job.detail.clone());
                        }
                        ui.separator();
                    }
                    ui.strong("Operation details");
                    task_summary(ui, &job.task);
                    ui.small(format!("Queued: {}", history::local_timestamp(job.created)));
                    if let Some(time) = job.finished {
                        ui.small(format!("Finished: {}", history::local_timestamp(time)));
                    }
                    let same = job.provider_id == p.id
                        && serde_json::to_value(&job.config).ok()
                            == serde_json::to_value(&p.config).ok();
                    if matches!(
                        job.state,
                        State::Failed | State::Cancelled | State::Interrupted
                    ) {
                        ui.label(job.task.recovery_guidance());
                        if same {
                            if let Some(inspection) = job.task.recovery_inspection()
                                && ui.button("Review result inspection…").clicked()
                            {
                                retry = Some(inspection);
                            }
                        } else {
                            ui.small("Select the original provider with matching settings to inspect or retry this job.");
                        }
                    }
                    if same
                        && matches!(
                            job.state,
                            State::Failed | State::Cancelled | State::Interrupted
                        )
                        && matches!(job.task, Task::Backup { .. })
                        && ui.button("Review new backup with these folders…").clicked()
                    {
                        retry = Some(job.task.clone());
                    }
                    if job.needs_recovery() {
                        ui.small("After inspecting the result, acknowledge this interruption to release the automatic-backup hold. This does not mark the job successful.");
                        if ui.button("I have reviewed this interruption").clicked() {
                            acknowledged = Some(job.id.clone());
                        }
                    } else if job.state == State::Interrupted && job.recovery_reviewed {
                        ui.small("Interruption reviewed. The original job remains interrupted.");
                    }
                    if same
                        && matches!(
                            job.state,
                            State::Failed | State::Cancelled | State::Interrupted
                        )
                        && job.task.retryable()
                        && ui.button("Review retry…").clicked()
                    {
                        retry = Some(job.task.clone());
                    }
                    if same
                        && job.state == State::Succeeded
                        && let (Task::RetentionPreview { tag, policy }, Some(preview)) =
                            (&job.task, &job.retention)
                        && !preview.remove.is_empty()
                        && ui.button("Review snapshot deletion…").clicked()
                    {
                        undo = Some(Task::RetentionApply {
                            tag: tag.clone(),
                            policy: policy.clone(),
                            preview: preview.clone(),
                        });
                    }
                    if same
                        && job.state == State::Succeeded
                        && let Task::Trash {
                            source,
                            destination,
                            is_dir,
                        } = &job.task
                        && ui.button("Review undo trash…").clicked()
                    {
                        undo = Some(Task::Rename {
                            source: destination.clone(),
                            destination: source.clone(),
                            is_dir: *is_dir,
                        });
                    }
                },
            );
        }
        if let Some(id) = acknowledged {
            self.acknowledge_recovery(&id);
        }
        if let Some(id) = cancel {
            self.cancel_job(&id);
        }
        if let Some(task) = retry.or(undo) {
            self.review(p, task);
        }
        ui.collapsing("Live tool output", |ui| {
            ui.small(
                "Live output is shared across providers and is not changed by the history filters.",
            );
            for line in &self.logs {
                ui.monospace(line);
            }
        });
    }
    fn cancel_job(&mut self, id: &str) {
        if self.running.as_deref() == Some(id) {
            self.cancel.store(true, Ordering::Relaxed);
            return;
        }
        if let Some(j) = self.journal.jobs.iter_mut().find(|j| j.id == id) {
            j.state = State::Cancelled;
            j.finished = Some(history::now());
        }
        if self.password_job.as_deref() == Some(id) {
            self.password_job = None;
            self.password.zeroize();
        }
        self.save();
    }
    pub fn dialogs(&mut self, ctx: &egui::Context, _p: &Profile) {
        if let Some(mut plan) = self.plan_edit.take() {
            let mut keep = true;
            crate::dialog::window(if self.plan_new {"Create plan from existing backup"} else {"Edit backup plan"}).collapsible(false).default_width(560.).show(ctx,|ui| {
                ui.label("Use the existing repository; saved snapshots are kept. No retention deletion runs automatically.");
                ui.label("Plan name");ui.text_edit_singleline(&mut plan.name);
                ui.label("Source folders — one absolute path per line");ui.add(egui::TextEdit::multiline(&mut self.plan_folders).desired_rows(3).desired_width(f32::INFINITY));
                let credentials=plan.config.password_file.as_ref().is_some_and(|p|p.is_file()) || self.credentials.remembered(&plan.config.repository);
                ui.add_enabled(credentials || plan.enabled,egui::Checkbox::new(&mut plan.enabled,"Enable scheduled backups"));
                if !credentials{ui.small("Remember a validated password in the desktop keyring, or configure a private password file, before enabling unattended backups.");}
                ui.horizontal(|ui|{ui.label("Every");ui.add(egui::DragValue::new(&mut plan.interval_hours).range(1..=8760).suffix(" hours"));});
                ui.label("Retention policy — preview and review are required before deleting snapshots");
                ui.horizontal_wrapped(|ui|{for (label,value) in [("Latest",&mut plan.retention.last),("Daily",&mut plan.retention.daily),("Weekly",&mut plan.retention.weekly),("Monthly",&mut plan.retention.monthly)]{ui.label(label);ui.add(egui::DragValue::new(value).range(0..=10000));}});
                ui.small("Changing folders preserves this plan's snapshot tag. Retention previews include its earlier backups. Already queued jobs keep their original settings.");
                if ui.button("Save plan").clicked(){
                    plan.folders=self.plan_folders.split('\n').filter(|s|!s.is_empty()).map(PathBuf::from).collect();
                    match plan_folder_text(&plan.folders).and_then(|_|plan.validate()){Err(e)=>self.error=Some(e.to_string()),Ok(())=>{
                        let mut next=self.plans.clone();
                        if let Some(old)=next.items.iter_mut().find(|p|p.id==plan.id){
                            if plan.interval_hours!=old.interval_hours || (plan.enabled && !old.enabled){plan.advance(history::now());}
                            *old=plan.clone();if self.commit_plans(next,"Update backup plan",&plan){keep=false;}
                        }else if self.plan_new {
                            if plan.folders.iter().all(|path| path.is_dir()) {
                                plan.advance(history::now()); next.items.push(plan.clone());
                                if self.commit_plans(next,"Create backup plan",&plan){keep=false;self.plan_new=false;}
                            } else {self.error=Some("Some snapshot source folders do not exist on this computer. Review the paths before saving this plan.".into());}
                        }else{self.error=Some("Plan no longer exists".into());}
                    }}
                }
                if ui.button("Cancel").clicked(){keep=false;}
            });
            if keep {
                self.plan_edit = Some(plan);
            }
        }
        if let Some(plan) = self.plan_remove.clone() {
            crate::dialog::window("Remove backup plan?").collapsible(false).show(ctx,|ui|{
                ui.strong(&plan.name);ui.label("Remove this schedule and its saved policy. Existing snapshots, restored files and activity history are kept.");
                let pending=self.journal.jobs.iter().any(|j|j.state.unfinished() && matches!(&j.task,Task::Backup{tag:Some(tag),..} if *tag==plan.tag()));
                if pending{ui.label("Finish or cancel this plan's queued and running backups before removing it.");}
                if ui.add_enabled(!pending,egui::Button::new("Remove plan")).clicked(){let mut next=self.plans.clone();next.items.retain(|p|p.id!=plan.id);if self.commit_plans(next,"Remove backup plan",&plan){self.plan_remove=None;}}
                if ui.button("Keep plan").clicked(){self.plan_remove=None;}
            });
        }
        if let Some(error) = self.error.clone() {
            crate::dialog::window("Storage job needs attention")
                .collapsible(false)
                .show(ctx, |ui| {
                    ui.label(&error);
                    if ui.button("Copy details").clicked() {
                        ui.output_mut(|o| o.copied_text = error.clone());
                    }
                    if ui.button("Dismiss").clicked() {
                        self.error = None;
                    }
                });
        }
        if let Some((profile, mut task)) = self.compose.take() {
            let mut keep = true;
            crate::dialog::window(task.label())
                .collapsible(false)
                .default_width(520.)
                .show(ctx, |ui| {
                    ui.strong(&profile.config.name);
                    ui.label(match &task {
                        Task::Mkdir { .. } => "Folder name",
                        Task::Upload { .. } => "Absolute path of a local file",
                        Task::Download { .. } => "New absolute local destination",
                        _ => "Destination path relative to this provider's root",
                    });
                    ui.add(
                        egui::TextEdit::singleline(&mut self.input).desired_width(f32::INFINITY),
                    );
                    if matches!(task, Task::Upload { .. }) {
                        if ui
                            .add_enabled(
                                !self.file_picker.busy(),
                                egui::Button::new("Choose file…"),
                            )
                            .clicked()
                        {
                            self.file_picker.open_file(ctx);
                        }
                        if self.file_picker.busy() {
                            ui.label("Choose or cancel in the desktop file picker.");
                        }
                    }

                    if matches!(task, Task::Download { .. }) {
                        if ui.add_enabled(!self.destination_picker.busy(), egui::Button::new("Choose parent folder…")).clicked() {
                            self.destination_target = Some((profile.clone(), task.clone()));
                            self.destination_picker.open_destination_folder(ctx);
                        }
                        ui.small("The remote file or folder name is appended to the selected parent. Existing destinations are rejected.");
                    }
                    ui.horizontal(|ui| {
                        if ui
                            .add_enabled(
                                !self.input.is_empty() && !self.file_picker.busy() && !self.destination_picker.busy(),
                                egui::Button::new("Review…"),
                            )
                            .clicked()
                        {
                            let result = match &mut task {
                                Task::Mkdir { path } => {
                                    operations::child(&self.browser.directory, &self.input)
                                        .map(|v| *path = v)
                                }
                                Task::Upload { source, .. } => {
                                    *source = PathBuf::from(&self.input);
                                    Ok(())
                                }
                                Task::Download { destination, .. } => {
                                    *destination = PathBuf::from(&self.input);
                                    Ok(())
                                }
                                Task::Rename { destination, .. } => {
                                    operations::validate_path(&self.input)
                                        .map(|()| *destination = self.input.clone())
                                }
                                _ => Ok(()),
                            };
                            match result {
                                Ok(()) => {
                                    self.review(&profile, task.clone());
                                    keep = self.review.is_none();
                                }
                                Err(e) => self.error = Some(e.to_string()),
                            }
                        }
                        if ui
                            .add_enabled(!self.file_picker.busy() && !self.destination_picker.busy(), egui::Button::new("Cancel"))
                            .clicked()
                        {
                            keep = false;
                        }
                    });
                });
            if keep {
                self.compose = Some((profile, task));
            }
        }
        if let Some(review) = self.review.take() {
            let mut keep = true;
            crate::dialog::window(&review.title).collapsible(false).default_width(540.).show(ctx,|ui|{
            ui.strong(&review.profile.config.name);ui.label(if review.task.read_only(){"Read-only operation"}else{"Review the exact source and destination before queuing this change."});
            if review.task.needs_password() { ui.label(format!("Repository: {}", review.profile.config.repository)); }
            egui::ScrollArea::vertical().id_salt("review-operation-details").max_height((ctx.screen_rect().height()*0.4).max(100.)).show(ui, |ui| task_summary(ui,&review.task));
            let destructive=matches!(review.task,Task::RetentionApply{..});
            let valid_review = if let Task::RetentionApply { preview, .. } = &review.task {
                match preview.validate_apply() { Ok(()) => true, Err(error) => { ui.colored_label(ui.visuals().error_fg_color,error.to_string()); false } }
            } else { true };
            if destructive {ui.colored_label(ui.visuals().warn_fg_color,"This permanently removes the listed snapshots, unmounts backup browsing, and prunes unreferenced data from the repository.");ui.label("Type REMOVE SNAPSHOTS to confirm");ui.text_edit_singleline(&mut self.retention_confirmation);}else{ui.label("Existing different files will not be overwritten. Jobs continue when the window closes. Quit Vaultbox explicitly to stop the app.");}
            ui.horizontal(|ui|{if ui.add_enabled(!self.blocked && valid_review && (!destructive || self.retention_confirmation=="REMOVE SNAPSHOTS"),egui::Button::new("Queue operation")).clicked(){match operations::validate_local_task(&review.task) { Ok(()) => { keep = !self.enqueue(&review.profile,review.task.clone()); }, Err(error) => self.error=Some(error.to_string()) }}
if ui.button("Cancel").clicked(){keep=false;}});
        });
            if keep {
                self.review = Some(review);
            }
        }
        if let Some(id) = self.password_job.clone() {
            let decision = if let Some(job) = self.journal.jobs.iter().find(|j| j.id == id) {
                self.password_prompt.show(
                    ctx,
                    &id,
                    &job.provider_name,
                    &job.config.repository,
                    job.task.label(),
                    &mut self.password,
                )
            } else {
                crate::password_prompt::Decision::Cancel
            };
            let cancel = decision == crate::password_prompt::Decision::Cancel;
            let submit = decision == crate::password_prompt::Decision::Submit;
            if cancel {
                self.cancel_job(&id);
            } else if submit {
                self.credential_retention = self.password_prompt.retention;
                if let Some(job) = self.journal.jobs.iter().find(|j| j.id == id) {
                    self.credentials.allow_unlock(&job.config.repository);
                }
                self.password_job = None;
                let password = std::mem::take(&mut self.password);
                if let Some(i) = self.journal.jobs.iter().position(|j| j.id == id) {
                    self.launch(i, password, ctx);
                }
            }
        }
    }
}
impl Drop for Workbench {
    fn drop(&mut self) {
        self.password.zeroize();
        self.cancel.store(true, Ordering::Relaxed);
        let _ = &self.lock;
    }
}

fn plan_folder_text(folders: &[PathBuf]) -> anyhow::Result<String> {
    folders.iter().map(|path| {
        let text = path.to_str().ok_or_else(|| anyhow::anyhow!("This plan contains a non-UTF-8 folder path that the text editor cannot preserve. Its saved folders were not changed."))?;
        anyhow::ensure!(!text.contains(['\n', '\r']), "This plan contains a folder path with a line break that the text editor cannot preserve. Its saved folders were not changed.");
        Ok(text)
    }).collect::<anyhow::Result<Vec<_>>>().map(|paths| paths.join("\n"))
}

fn task_summary(ui: &mut egui::Ui, task: &Task) {
    let row = |ui: &mut egui::Ui, label: &str, value: &str| {
        ui.label(egui::RichText::new(label).small().strong());
        ui.label(value);
        ui.add_space(6.);
    };
    match task {
        Task::RetentionApply { tag, preview, .. } => {
            row(ui, "Backup plan tag", tag);
            row(ui, "Snapshot changes", &preview.description());
        }
        Task::Backup { folders, .. } => row(
            ui,
            "Folders",
            &folders
                .iter()
                .map(|p| p.display().to_string())
                .collect::<Vec<_>>()
                .join("\n"),
        ),
        Task::RepositoryStats => {
            ui.label("Read restore-size and raw-data statistics for the current repository snapshot selection.");
        }
        Task::Check { read_data } => row(
            ui,
            "Verification",
            if *read_data {
                "Repository structure and all data"
            } else {
                "Repository structure"
            },
        ),
        Task::RetentionPreview { policy, .. } => row(
            ui,
            "Keep policy",
            &format!(
                "{} latest, {} daily, {} weekly, {} monthly. Preview only.",
                policy.last, policy.daily, policy.weekly, policy.monthly
            ),
        ),
        Task::Analyze { directory, .. } | Task::List { directory } => {
            row(ui, "Folder", &format!("/{directory}"))
        }
        Task::Upload { source, directory } => {
            row(ui, "Local file", &source.display().to_string());
            row(ui, "Provider folder", &format!("/{directory}"));
        }
        Task::Download {
            path, destination, ..
        } => {
            row(ui, "Provider item", path);
            row(ui, "Local destination", &destination.display().to_string());
        }
        Task::Mkdir { path } => row(ui, "New provider folder", path),
        Task::Rename {
            source,
            destination,
            ..
        }
        | Task::Trash {
            source,
            destination,
            ..
        } => {
            row(ui, "From", source);
            row(ui, "To", destination);
        }
        Task::Snapshots => {
            ui.label("Read the available backup snapshots.");
        }
        Task::SnapshotFiles {
            snapshot,
            directory,
        } => {
            row(ui, "Snapshot", snapshot);
            row(ui, "Folder", directory);
        }
        Task::Restore {
            snapshot,
            paths,
            destination,
        } => {
            row(ui, "Snapshot", snapshot);
            row(
                ui,
                "Restore",
                &if paths.is_empty() {
                    "Entire snapshot".into()
                } else {
                    paths.join("\n")
                },
            );
            row(ui, "New local folder", &destination.display().to_string());
            ui.label("Restored file contents will be verified before this job succeeds.");
        }
    }
}

fn analysis_results<'a>(ui: &mut egui::Ui, mut jobs: impl Iterator<Item = &'a crate::jobs::Job>) {
    let Some(latest) = jobs.next() else {
        ui.small("No analysis recorded for this location yet.");
        return;
    };
    ui.label(format!(
        "Latest scan: {} · {}",
        latest.state.label(),
        history::timestamp(latest.finished.unwrap_or(latest.created))
    ));
    if latest.state == State::Succeeded {
        ui.strong(latest.task.label());
        ui.label(&latest.detail);
        if ui.button("Copy report").clicked() {
            ui.output_mut(|output| output.copied_text = latest.detail.clone());
        }
        ui.small("This report reflects the scan time. Files and available capacity may have changed since then.");
    } else {
        if !latest.detail.is_empty() {
            ui.label(&latest.detail);
        }
        if let Some(previous) = jobs.find(|job| job.state == State::Succeeded) {
            ui.collapsing(
                format!(
                    "Previous successful report · {}",
                    history::timestamp(previous.finished.unwrap_or(previous.created))
                ),
                |ui| {
                    ui.small("Historical result: this is not the result of the latest scan.");
                    ui.strong(previous.task.label());
                    ui.label(&previous.detail);
                    if ui.button("Copy previous report").clicked() {
                        ui.output_mut(|output| output.copied_text = previous.detail.clone());
                    }
                },
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn cancelling_folder_load_is_quiet_but_connection_errors_still_surface() {
        for cancelled in [false, true] {
            let dir = tempfile::tempdir().unwrap();
            let mut workbench = Workbench::new(dir.path().join("jobs.json"));
            let profile = Profile {
                id: "test".into(),
                config: vaultbox::Config::defaults(dir.path()),
            };
            workbench.enqueue(
                &profile,
                Task::List {
                    directory: String::new(),
                },
            );
            workbench.journal.jobs[0].state = State::Running;
            workbench.running = Some(workbench.journal.jobs[0].id.clone());
            workbench.cancel.store(cancelled, Ordering::Relaxed);
            let (tx, rx) = mpsc::channel();
            workbench.rx = Some(rx);
            tx.send(Message::Done(Err("connection interrupted".into())))
                .unwrap();
            workbench.tick(&egui::Context::default(), true);
            assert_eq!(
                workbench.journal.jobs[0].state,
                if cancelled {
                    State::Cancelled
                } else {
                    State::Failed
                }
            );
            assert_eq!(workbench.error.is_none(), cancelled);
            assert_eq!(workbench.journal.jobs[0].detail, "connection interrupted");
            assert!(!workbench.active());
        }
    }
    #[test]
    fn paused_plan_does_not_advertise_a_due_time() {
        let d = tempfile::tempdir().unwrap();
        let plan = crate::plans::Plan {
            id: "fixture".into(),
            name: "Example".into(),
            provider_id: "fixture".into(),
            config: vaultbox::Config::defaults(d.path()),
            folders: vec![d.path().into()],
            interval_hours: 24,
            enabled: false,
            next_due: 123456,
            retention: Default::default(),
        };
        let text = plan_schedule_label(&plan, false, false);
        assert!(text.contains("No backup is scheduled"));
        assert!(!text.contains("Next due"));
        let mut plan = plan;
        plan.enabled = true;
        assert!(!plan_schedule_label(&plan, true, false).contains("Next due"));
        assert!(!plan_schedule_label(&plan, false, true).contains("Next due"));
        assert!(plan_schedule_label(&plan, false, false).contains("Next due"));
    }
    #[test]
    #[ignore = "requires installed restic; isolated local repository"]
    fn cli_snapshot_browsing_reuses_validated_session_without_mounting() {
        use std::{
            process::Command,
            time::{Duration, Instant},
        };
        let d = tempfile::tempdir().unwrap();
        let repo = d.path().join("repository");
        let source = d.path().join("source");
        std::fs::create_dir(&source).unwrap();
        std::fs::write(source.join("sample.txt"), "fixture data").unwrap();
        for args in [
            vec!["init".to_owned()],
            vec!["backup".to_owned(), source.to_string_lossy().into_owned()],
        ] {
            let output = Command::new("restic")
                .arg("-r")
                .arg(&repo)
                .args(args)
                .env_remove("RESTIC_PASSWORD_FILE")
                .env_remove("RESTIC_PASSWORD_COMMAND")
                .env("RESTIC_PASSWORD", "fixture-password")
                .output()
                .unwrap();
            assert!(output.status.success(), "local restic fixture failed");
        }
        let mut config = vaultbox::Config::defaults(d.path());
        config.repository = repo.to_string_lossy().into_owned();
        config.password_file = None;
        let p = Profile {
            id: "fixture".into(),
            config,
        };
        let path = d.path().join("jobs.json");
        let mut w = Workbench::new(path.clone());
        let ctx = egui::Context::default();
        w.provider(&p);
        let wait = |w: &mut Workbench| {
            let deadline = Instant::now() + Duration::from_secs(20);
            while w.running.is_some() {
                w.tick(&ctx, true);
                assert!(Instant::now() < deadline);
                thread::sleep(Duration::from_millis(10));
            }
        };
        w.enqueue(&p, Task::Snapshots);
        w.launch(0, "incorrect-fixture".into(), &ctx);
        wait(&mut w);
        assert_eq!(w.journal.jobs[0].state, State::Failed);
        assert!(!w.credentials.available(&p.config.repository));
        w.enqueue(&p, Task::Snapshots);
        w.launch(1, "fixture-password".into(), &ctx);
        wait(&mut w);
        assert_eq!(w.journal.jobs[1].state, State::Succeeded);
        assert!(w.credentials.available(&p.config.repository));
        assert_eq!(w.browser.snapshots.len(), 1);
        let snapshot = w.browser.snapshots[0].id.clone();
        w.browser.snapshot = snapshot.clone();
        w.enqueue(
            &p,
            Task::SnapshotFiles {
                snapshot,
                directory: source.to_string_lossy().into_owned(),
            },
        );
        w.tick(&ctx, false);
        assert!(
            w.password_job.is_none(),
            "Browsing must reuse the validated session"
        );
        wait(&mut w);
        assert_eq!(w.journal.jobs[2].state, State::Succeeded);
        assert_eq!(w.browser.snapshot_items.len(), 1);
        assert!(!p.config.backup_mount.exists());
        let journal = std::fs::read_to_string(path).unwrap();
        assert!(!journal.contains("fixture-password"));
        w.credentials.lock(&p.config.repository);
        w.enqueue(&p, Task::Snapshots);
        w.tick(&ctx, false);
        assert!(
            w.password_job.is_some(),
            "Explicit lock must require unlock"
        );
    }
    #[test]
    fn quitting_cancels_password_wait_without_starting_job() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("jobs.json");
        let mut w = Workbench::new(path.clone());
        let p = Profile {
            id: "fixture".into(),
            config: vaultbox::Config::defaults(dir.path()),
        };
        assert!(w.enqueue(&p, Task::Snapshots));
        let id = w.journal.jobs.last().unwrap().id.clone();
        w.password_job = Some(id.clone());
        w.password = "fixture-secret".into();
        // A live process must never be abandoned by the quit path.
        w.running = Some(id);
        assert!(!w.cancel_queued_for_quit());
        assert!(w.active());
        w.running = None;
        assert!(w.cancel_queued_for_quit());
        assert!(!w.active());
        assert!(w.password_job.is_none());
        assert!(w.password.is_empty());
        assert_eq!(w.journal.jobs.last().unwrap().state, State::Cancelled);
        drop(w);
        let w = Workbench::new(path);
        assert_eq!(w.journal.jobs.last().unwrap().state, State::Cancelled);
    }
    fn restore_frame(
        w: &mut Workbench,
        p: &Profile,
        ctx: &egui::Context,
        events: Vec<egui::Event>,
    ) -> egui::FullOutput {
        ctx.run(
            egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(1100., 900.),
                )),
                events,
                ..Default::default()
            },
            |ctx| {
                egui::CentralPanel::default().show(ctx, |ui| w.restores(ui, p));
            },
        )
    }
    fn click_restore_label(w: &mut Workbench, p: &Profile, ctx: &egui::Context, label: &str) {
        let output = restore_frame(w, p, ctx, vec![]);
        let pos = output
            .shapes
            .iter()
            .find_map(|shape| match &shape.shape {
                egui::epaint::Shape::Text(text) if text.galley.text() == label => {
                    Some(text.pos + text.galley.size() * 0.5)
                }
                _ => None,
            })
            .unwrap_or_else(|| panic!("Missing control: {label}"));
        restore_frame(
            w,
            p,
            ctx,
            vec![
                egui::Event::PointerMoved(pos),
                egui::Event::PointerButton {
                    pos,
                    button: egui::PointerButton::Primary,
                    pressed: true,
                    modifiers: egui::Modifiers::NONE,
                },
            ],
        );
        restore_frame(
            w,
            p,
            ctx,
            vec![egui::Event::PointerButton {
                pos,
                button: egui::PointerButton::Primary,
                pressed: false,
                modifiers: egui::Modifiers::NONE,
            }],
        );
    }
    #[test]
    fn launch_save_failure_never_starts_worker() {
        let d = tempfile::tempdir().unwrap();
        let path = d.path().join("jobs.json");
        let mut w = Workbench::new(path.clone());
        let p = Profile {
            id: "fixture".into(),
            config: vaultbox::Config::defaults(d.path()),
        };
        assert!(w.enqueue(&p, Task::Snapshots));
        std::fs::remove_file(&path).unwrap();
        std::fs::create_dir(&path).unwrap();
        w.launch(0, "fixture-password".into(), &egui::Context::default());
        assert!(w.blocked);
        assert!(w.running.is_none());
        assert!(
            w.rx.is_none(),
            "No worker may run without durable start state"
        );
        assert_eq!(w.journal.jobs[0].state, State::Interrupted);
        assert!(w.journal.jobs[0].detail.contains("not started"));
        assert!(!w.error.as_deref().unwrap().contains("fixture-password"));
    }

    #[test]
    fn launch_preserves_job_identity_when_save_trims_history() {
        let d = tempfile::tempdir().unwrap();
        let path = d.path().join("jobs.json");
        let mut w = Workbench::new(path.clone());
        let p = Profile {
            id: "fixture".into(),
            config: vaultbox::Config::defaults(d.path()),
        };
        // Empty remote path fails before any external command or file write.
        assert!(w.enqueue(
            &p,
            Task::Download {
                path: String::new(),
                destination: d.path().join("unused"),
                is_dir: false,
            }
        ));
        let selected = w.journal.jobs[0].clone();
        w.journal.jobs.clear();
        for n in 0..260 {
            let mut old = selected.clone();
            old.id = format!("old-{n}");
            old.state = State::Succeeded;
            w.journal.jobs.push(old);
        }
        w.journal.jobs.push(selected.clone());
        w.launch(260, String::new(), &egui::Context::default());
        assert_eq!(w.journal.jobs.len(), 250);
        assert_eq!(w.running.as_deref(), Some(selected.id.as_str()));
        assert_eq!(w.journal.jobs.last().unwrap().id, selected.id);
        let saved: crate::jobs::Journal =
            serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
        assert_eq!(saved.jobs.last().unwrap().state, State::Running);
        let result =
            w.rx.as_ref()
                .unwrap()
                .recv_timeout(std::time::Duration::from_secs(5))
                .unwrap();
        assert!(matches!(result, Message::Done(Err(e)) if e.contains("Select an item")));
        assert!(!d.path().join("unused").exists());
    }

    #[test]
    fn journal_failure_keeps_review_and_does_not_consume_schedules() {
        let d = tempfile::tempdir().unwrap();
        let mut w = Workbench::new(d.path().join("jobs.json"));
        let mut config = vaultbox::Config::defaults(d.path());
        let password = d.path().join("password");
        std::fs::write(&password, "fixture-only").unwrap();
        config.password_file = Some(password);
        let p = Profile {
            id: "fixture".into(),
            config,
        };
        w.review(&p, Task::Snapshots);
        std::fs::create_dir(d.path().join("jobs.json")).unwrap();
        click_dialog(&mut w, &p, "Queue operation");
        assert!(w.review.is_some(), "Failed enqueue must retain review");
        assert!(w.journal.jobs.is_empty());
        assert!(w.blocked);
        assert!(
            w.error
                .as_deref()
                .unwrap()
                .contains("Cannot save job journal")
        );
        w.review = None;
        w.error = None;
        w.blocked = false;
        w.plans.version = 1;
        for id in ["first", "second"] {
            w.plans.items.push(crate::plans::Plan {
                id: id.into(),
                name: id.into(),
                provider_id: p.id.clone(),
                config: p.config.clone(),
                folders: vec![d.path().into()],
                interval_hours: 24,
                enabled: true,
                next_due: 1,
                retention: Default::default(),
            });
        }
        w.schedule(&[p], false);
        assert!(w.blocked);
        assert!(w.journal.jobs.is_empty());
        assert!(w.plans.items.iter().all(|plan| plan.next_due == 1));
        let saved = crate::plans::Plans::load(&d.path().join("plans.json")).unwrap();
        assert!(saved.items.iter().all(|plan| plan.next_due == 1));
    }
    #[test]
    fn destination_review_rejects_existing_paths_and_rechecks_before_queueing() {
        let d = tempfile::tempdir().unwrap();
        let mut w = Workbench::new(d.path().join("jobs.json"));
        let p = Profile {
            id: "fixture".into(),
            config: vaultbox::Config::defaults(d.path()),
        };
        let destination = d.path().join("download");
        let task = Task::Download {
            path: "remote-file".into(),
            destination: destination.clone(),
            is_dir: false,
        };
        w.review(&p, task.clone());
        assert!(w.review.is_some());
        assert!(!destination.exists(), "Review must not create destinations");
        std::fs::write(&destination, "existing data").unwrap();
        click_dialog(&mut w, &p, "Queue operation");
        assert!(w.review.is_some());
        assert!(w.journal.jobs.is_empty());
        assert!(w.error.as_deref().unwrap().contains("already exists"));
        assert_eq!(
            std::fs::read_to_string(&destination).unwrap(),
            "existing data"
        );
        w.review = None;
        w.error = None;
        w.review(&p, task.clone());
        assert!(w.review.is_none());
        std::fs::remove_file(&destination).unwrap();
        std::os::unix::fs::symlink(d.path().join("missing"), &destination).unwrap();
        w.review(&p, task);
        assert!(
            w.review.is_none(),
            "Dangling symlinks are occupied destinations"
        );
        w.review(
            &p,
            Task::Upload {
                source: d.path().join("missing-file"),
                directory: String::new(),
            },
        );
        assert!(w.review.is_none());
    }
    #[test]
    fn plan_folder_editor_never_lossily_rewrites_paths() {
        use std::os::unix::ffi::OsStringExt;
        let paths = vec![PathBuf::from("/tmp/folder "), PathBuf::from("/tmp/åäö")];
        let text = plan_folder_text(&paths).unwrap();
        assert_eq!(
            text.split('\n').map(PathBuf::from).collect::<Vec<_>>(),
            paths
        );
        assert!(plan_folder_text(&[PathBuf::from("/tmp/line\nbreak")]).is_err());
        assert!(plan_folder_text(&[PathBuf::from("/tmp/carriage\rreturn")]).is_err());
        assert!(
            plan_folder_text(&[PathBuf::from(std::ffi::OsString::from_vec(
                b"/tmp/invalid-\xff".to_vec()
            ))])
            .is_err()
        );
    }
    #[test]
    fn empty_environment_password_does_not_suppress_job_prompt() {
        const MARKER: &str = "VAULTBOX_EMPTY_PASSWORD_TEST_CHILD";
        if std::env::var_os(MARKER).is_some() {
            let d = tempfile::tempdir().unwrap();
            let mut w = Workbench::new(d.path().join("jobs.json"));
            let mut config = vaultbox::Config::defaults(d.path());
            config.password_file = None;
            let p = Profile {
                id: "fixture".into(),
                config,
            };
            w.enqueue(&p, Task::Snapshots);
            w.tick(&egui::Context::default(), false);
            assert!(w.password_job.is_some());
            assert!(w.running.is_none());
            assert_eq!(w.journal.jobs[0].state, State::Queued);
            return;
        }
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "workbench::tests::empty_environment_password_does_not_suppress_job_prompt",
            ])
            .env(MARKER, "1")
            .env("RESTIC_PASSWORD", "")
            .env_remove("RESTIC_PASSWORD_FILE")
            .env_remove("RESTIC_PASSWORD_COMMAND")
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "Empty credential prompt regression failed"
        );
    }
    #[test]
    fn job_recovery_requires_original_provider_configuration_even_with_all_history_visible() {
        let d = tempfile::tempdir().unwrap();
        let mut w = Workbench::new(d.path().join("jobs.json"));
        let mut p = Profile {
            id: "fixture".into(),
            config: vaultbox::Config::defaults(d.path()),
        };
        w.enqueue(&p, Task::Snapshots);
        w.journal.jobs[0].state = State::Failed;
        fn labels(w: &mut Workbench, p: &Profile, expanded: bool) -> Vec<String> {
            let ctx = egui::Context::default();
            ctx.run(
                egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(
                        egui::Pos2::ZERO,
                        egui::vec2(1100., 900.),
                    )),
                    ..Default::default()
                },
                |ctx| {
                    egui::CentralPanel::default().show(ctx, |ui| {
                        let id = ui.make_persistent_id(("activity-job", &w.journal.jobs[0].id));
                        let mut state =
                            egui::collapsing_header::CollapsingState::load_with_default_open(
                                ctx, id, expanded,
                            );
                        state.set_open(expanded);
                        state.store(ctx);
                        w.jobs(ui, p);
                    });
                },
            )
            .shapes
            .into_iter()
            .filter_map(|shape| match shape.shape {
                egui::epaint::Shape::Text(text) => Some(text.galley.text().to_owned()),
                _ => None,
            })
            .collect()
        }
        assert!(
            !labels(&mut w, &p, false)
                .iter()
                .any(|s| s == "Review retry…")
        );
        assert!(
            labels(&mut w, &p, true)
                .iter()
                .any(|s| s == "Review retry…")
        );
        p.config.repository = "rclone:different:repo".into();
        let text = labels(&mut w, &p, true);
        assert!(!text.iter().any(|s| s == "Review retry…"));
        assert!(
            text.iter()
                .any(|s| s.contains("Select the original provider"))
        );
        w.job_filter.selected_provider = true;
        p.id = "other".into();
        let text = labels(&mut w, &p, true);
        assert!(
            text.iter()
                .any(|s| s.contains("No jobs match these filters"))
        );
        assert_eq!(w.journal.jobs.len(), 1);
        assert!(w.review.is_none());
    }
    #[test]
    fn job_filters_keep_provider_source_and_outcome_independent() {
        let d = tempfile::tempdir().unwrap();
        let mut w = Workbench::new(d.path().join("jobs.json"));
        let p = Profile {
            id: "fixture".into(),
            config: vaultbox::Config::defaults(d.path()),
        };
        w.enqueue(&p, Task::Snapshots);
        let mut job = w.journal.jobs[0].clone();
        let mut filter = JobFilter::default();
        assert!(filter.matches(&job, "other"));
        filter.selected_provider = true;
        assert!(!filter.matches(&job, "other"));
        filter.automatic = Some(true);
        assert!(!filter.matches(&job, &p.id));
        job.automatic = true;
        assert!(filter.matches(&job, &p.id));
        filter.state = 2;
        for state in [
            State::Queued,
            State::Running,
            State::Succeeded,
            State::Cancelled,
            State::Failed,
            State::Interrupted,
        ] {
            job.state = state;
            assert_eq!(
                filter.matches(&job, &p.id),
                matches!(state, State::Failed | State::Interrupted)
            );
        }
        filter.state = 1;
        job.state = State::Running;
        assert!(filter.matches(&job, &p.id));
        job.state = State::Cancelled;
        assert!(!filter.matches(&job, &p.id));
        filter.state = 4;
        assert!(filter.matches(&job, &p.id));
        assert_eq!(
            w.journal.jobs[0].state,
            State::Queued,
            "Filtering must not change jobs"
        );
    }
    #[test]
    fn integrity_results_distinguish_structure_data_and_changed_repository() {
        let d = tempfile::tempdir().unwrap();
        let mut w = Workbench::new(d.path().join("jobs.json"));
        let mut p = Profile {
            id: "fixture".into(),
            config: vaultbox::Config::defaults(d.path()),
        };
        w.enqueue(&p, Task::Check { read_data: false });
        w.journal.jobs[0].state = State::Succeeded;
        fn labels(w: &mut Workbench, p: &Profile) -> Vec<String> {
            let ctx = egui::Context::default();
            ctx.run(
                egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(
                        egui::Pos2::ZERO,
                        egui::vec2(1100., 900.),
                    )),
                    ..Default::default()
                },
                |ctx| {
                    egui::CentralPanel::default().show(ctx, |ui| w.integrity_checks(ui, p));
                },
            )
            .shapes
            .into_iter()
            .filter_map(|shape| match shape.shape {
                egui::epaint::Shape::Text(text) => Some(text.galley.text().to_owned()),
                _ => None,
            })
            .collect()
        }
        let text = labels(&mut w, &p);
        assert!(
            text.iter()
                .any(|s| s.starts_with("Structure check: Succeeded"))
        );
        assert!(
            text.iter()
                .any(|s| s.starts_with("Full data check: no result"))
        );
        w.enqueue(&p, Task::Check { read_data: true });
        w.journal.jobs[1].state = State::Failed;
        let text = labels(&mut w, &p);
        assert!(
            text.iter()
                .any(|s| s.starts_with("Full data check: Failed"))
        );
        p.config.repository = "rclone:other:repository".into();
        let text = labels(&mut w, &p);
        assert_eq!(
            text.iter()
                .filter(|s| s.contains("no result recorded"))
                .count(),
            2
        );
        assert!(
            !text
                .iter()
                .any(|s| s.contains("Succeeded") || s.contains("Failed"))
        );
    }
    #[test]
    fn analysis_disables_duplicate_scans_and_retains_historical_results() {
        let d = tempfile::tempdir().unwrap();
        let mut w = Workbench::new(d.path().join("jobs.json"));
        let p = Profile {
            id: "fixture".into(),
            config: vaultbox::Config::defaults(d.path()),
        };
        w.provider(&p);
        let ctx = egui::Context::default();
        fn frame(
            w: &mut Workbench,
            p: &Profile,
            ctx: &egui::Context,
            events: Vec<egui::Event>,
        ) -> egui::FullOutput {
            ctx.run(
                egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(
                        egui::Pos2::ZERO,
                        egui::vec2(1100., 900.),
                    )),
                    events,
                    ..Default::default()
                },
                |ctx| {
                    egui::CentralPanel::default().show(ctx, |ui| w.storage_analysis(ui, p));
                },
            )
        }
        fn click(w: &mut Workbench, p: &Profile, ctx: &egui::Context, label: &str) {
            let output = frame(w, p, ctx, vec![]);
            let pos = output
                .shapes
                .iter()
                .find_map(|shape| match &shape.shape {
                    egui::epaint::Shape::Text(text) if text.galley.text() == label => {
                        Some(text.pos + text.galley.size() * 0.5)
                    }
                    _ => None,
                })
                .expect("Analysis button is rendered");
            frame(
                w,
                p,
                ctx,
                vec![
                    egui::Event::PointerMoved(pos),
                    egui::Event::PointerButton {
                        pos,
                        button: egui::PointerButton::Primary,
                        pressed: true,
                        modifiers: egui::Modifiers::NONE,
                    },
                ],
            );
            frame(
                w,
                p,
                ctx,
                vec![egui::Event::PointerButton {
                    pos,
                    button: egui::PointerButton::Primary,
                    pressed: false,
                    modifiers: egui::Modifiers::NONE,
                }],
            );
        }
        click(&mut w, &p, &ctx, "Analyze this folder");
        assert_eq!(w.journal.jobs.len(), 1);
        click(&mut w, &p, &ctx, "Analyze folders and largest files");
        assert_eq!(
            w.journal.jobs.len(),
            1,
            "Pending scans must not be duplicated"
        );
        w.journal.jobs[0].state = State::Succeeded;
        w.journal.jobs[0].detail = "Historical fixture report".into();
        click(&mut w, &p, &ctx, "Analyze folders and largest files");
        assert_eq!(w.journal.jobs.len(), 2);
        w.journal.jobs[1].state = State::Failed;
        w.journal.jobs[1].detail = "Scan failed".into();
        let output = frame(&mut w, &p, &ctx, vec![]);
        let labels: Vec<_> = output
            .shapes
            .iter()
            .filter_map(|shape| match &shape.shape {
                egui::epaint::Shape::Text(text) => Some(text.galley.text().to_owned()),
                _ => None,
            })
            .collect();
        assert!(
            labels
                .iter()
                .any(|text| text.contains("Latest scan: Failed"))
        );
        assert!(
            labels
                .iter()
                .any(|text| text.contains("Previous successful report"))
        );
        assert!(labels.iter().any(|text| text == "Scan failed"));
    }
    #[test]
    fn restore_pointer_flow_requires_explicit_scope_and_preserves_literal_path() {
        let dir = tempfile::tempdir().unwrap();
        let mut w = Workbench::new(dir.path().join("jobs.json"));
        let p = Profile {
            id: "preview".into(),
            config: vaultbox::Config::defaults(dir.path()),
        };
        w.provider(&p);
        w.browser.snapshot = "a".repeat(64);
        w.browser.snapshot_loaded = true;
        w.browser.snapshot_items = vec![SnapshotItem {
            path: "/Documents/file [1].txt".into(),
            kind: "file".into(),
            size: 12,
        }];
        w.destination = dir.path().join("restored").display().to_string();
        let ctx = egui::Context::default();
        click_restore_label(&mut w, &p, &ctx, "Review restore…");
        assert!(
            w.review.is_none(),
            "Empty scope must not become an entire restore"
        );
        click_restore_label(&mut w, &p, &ctx, "Restore the entire snapshot");
        assert!(w.browser.restore_entire);
        click_restore_label(&mut w, &p, &ctx, "Review restore…");
        assert!(
            matches!(&w.review.as_ref().unwrap().task, Task::Restore { paths, .. } if paths.is_empty())
        );
        w.review = None;
        click_restore_label(&mut w, &p, &ctx, "Restore the entire snapshot");
        click_restore_label(&mut w, &p, &ctx, "/Documents/file [1].txt");
        click_restore_label(&mut w, &p, &ctx, "Review restore…");
        assert!(
            matches!(&w.review.as_ref().unwrap().task, Task::Restore { paths, snapshot, .. }
            if paths == &["/Documents/file [1].txt"] && snapshot == &"a".repeat(64))
        );
        w.review = None;
        click_restore_label(&mut w, &p, &ctx, "Clear selection");
        click_restore_label(&mut w, &p, &ctx, "Review restore…");
        assert!(w.review.is_none());
        assert!(
            w.journal.jobs.is_empty(),
            "Review must never execute a restore"
        );
        click_restore_label(&mut w, &p, &ctx, "Restore the entire snapshot");
        w.enqueue(
            &p,
            Task::SnapshotFiles {
                snapshot: "a".repeat(64),
                directory: "/Documents".into(),
            },
        );
        click_restore_label(&mut w, &p, &ctx, "Review restore…");
        assert!(
            w.review.is_none(),
            "Pending snapshot loads must block restore review"
        );
        assert_eq!(w.journal.jobs.len(), 1);
        assert!(matches!(w.journal.jobs[0].task, Task::SnapshotFiles { .. }));
    }

    #[test]
    fn portal_selection_fills_upload_form_without_queuing_and_cancel_preserves_input() {
        let d = tempfile::tempdir().unwrap();
        let mut w = Workbench::new(d.path().join("jobs.json"));
        let p = Profile {
            id: "provider".into(),
            config: vaultbox::Config::defaults(d.path()),
        };
        w.compose = Some((
            p,
            Task::Upload {
                source: PathBuf::new(),
                directory: "target-folder".into(),
            },
        ));
        let selected = d.path().join("file [1].txt");
        std::fs::write(&selected, "fixture").unwrap();
        w.file_picker = crate::file_picker::Picker::completed_for_test(Ok(Some(selected.clone())));
        w.tick(&egui::Context::default(), true);
        assert_eq!(PathBuf::from(&w.input), selected);
        assert!(w.review.is_none());
        assert!(w.journal.jobs.is_empty());
        assert!(!w.file_picker.busy());
        w.file_picker = crate::file_picker::Picker::completed_for_test(Ok(None));
        w.tick(&egui::Context::default(), true);
        assert_eq!(PathBuf::from(&w.input), selected);
        w.file_picker =
            crate::file_picker::Picker::completed_for_test(Err("Portal unavailable".into()));
        w.tick(&egui::Context::default(), true);
        assert_eq!(w.error.as_deref(), Some("Portal unavailable"));
        assert_eq!(PathBuf::from(&w.input), selected);
        assert!(w.journal.jobs.is_empty());
    }

    #[test]
    fn destination_selection_never_reuses_existing_paths_or_changed_context() {
        let d = tempfile::tempdir().unwrap();
        let mut w = Workbench::new(d.path().join("jobs.json"));
        let p = Profile {
            id: "provider".into(),
            config: vaultbox::Config::defaults(d.path()),
        };
        w.provider(&p);
        w.browser.snapshot = "a".repeat(64);
        let restore = Task::Restore {
            snapshot: w.browser.snapshot.clone(),
            paths: vec![],
            destination: PathBuf::new(),
        };
        w.apply_destination_pick(&p, &restore, d.path().into())
            .unwrap();
        assert_eq!(
            PathBuf::from(&w.destination),
            d.path().join("restored-aaaaaaaa")
        );
        assert!(
            !PathBuf::from(&w.destination).exists(),
            "Picking must not create destination"
        );
        std::fs::create_dir(&w.destination).unwrap();
        assert!(
            w.apply_destination_pick(&p, &restore, d.path().into())
                .is_err()
        );
        w.browser.snapshot = "b".repeat(64);
        assert!(
            w.apply_destination_pick(&p, &restore, d.path().into())
                .is_err()
        );
        let download = Task::Download {
            path: "photos/file [1].jpg".into(),
            destination: PathBuf::new(),
            is_dir: false,
        };
        w.compose = Some((p.clone(), download.clone()));
        w.apply_destination_pick(&p, &download, d.path().into())
            .unwrap();
        assert_eq!(PathBuf::from(&w.input), d.path().join("file [1].jpg"));
        std::os::unix::fs::symlink(d.path().join("missing"), d.path().join("file [1].jpg"))
            .unwrap();
        assert!(
            w.apply_destination_pick(&p, &download, d.path().into())
                .is_err()
        );
        w.compose = None;
        assert!(
            w.apply_destination_pick(&p, &download, d.path().into())
                .is_err()
        );
    }

    #[test]
    fn plan_readiness_distinguishes_disabled_missing_credentials_pause_and_config_change() {
        let dir = tempfile::tempdir().unwrap();
        let mut p = Profile {
            id: "preview".into(),
            config: vaultbox::Config::defaults(dir.path()),
        };
        p.config.password_file = Some(dir.path().join("password"));
        let mut plan = crate::plans::Plan {
            id: "plan".into(),
            name: "Documents".into(),
            provider_id: p.id.clone(),
            config: p.config.clone(),
            folders: vec![dir.path().join("Documents")],
            interval_hours: 24,
            enabled: false,
            next_due: 0,
            retention: Default::default(),
        };
        assert_eq!(
            plan_readiness(&plan, &p, false, false).1,
            "Automatic backups are disabled for this plan."
        );
        plan.enabled = true;
        assert!(plan_readiness(&plan, &p, false, false).0);
        std::fs::write(p.config.password_file.as_ref().unwrap(), "fixture-only").unwrap();
        assert!(!plan_readiness(&plan, &p, false, false).0);
        assert!(
            plan_readiness(&plan, &p, true, false)
                .1
                .contains("temporarily paused")
        );
        assert!(plan_readiness(&plan, &p, false, true).0);
        p.config.repository = "changed-repository".into();
        assert!(
            plan_readiness(&plan, &p, false, false)
                .1
                .contains("connection changed")
        );
    }

    #[test]
    fn provider_removal_checks_saved_plans_and_unfinished_jobs() {
        let dir = tempfile::tempdir().unwrap();
        let mut w = Workbench::new(dir.path().join("jobs.json"));
        let p = Profile {
            id: "preview".into(),
            config: vaultbox::Config::defaults(dir.path()),
        };
        assert!(w.check_provider_removal(&p.id).is_ok());
        w.enqueue(
            &p,
            Task::List {
                directory: String::new(),
            },
        );
        assert!(w.check_provider_removal(&p.id).is_err());
        w.journal.jobs[0].state = State::Succeeded;
        assert!(w.check_provider_removal(&p.id).is_ok());
        let path = dir.path().join("plans.json");
        let mut saved = crate::plans::Plans::load(&path).unwrap();
        saved.items.push(crate::plans::Plan {
            id: "external-plan".into(),
            name: "External disabled plan".into(),
            provider_id: p.id.clone(),
            config: p.config.clone(),
            folders: vec![dir.path().join("Documents")],
            interval_hours: 24,
            enabled: false,
            next_due: 0,
            retention: Default::default(),
        });
        saved.save(&path).unwrap();
        assert!(
            w.provider_plan_names(&p.id).is_empty(),
            "Fixture simulates externally added plan"
        );
        assert!(
            w.check_provider_removal(&p.id).is_err(),
            "Even disabled saved plans must remain reachable"
        );
        assert!(w.check_provider_removal("other-provider").is_ok());
        std::fs::write(&path, "invalid plan data").unwrap();
        assert!(w.check_provider_removal(&p.id).is_err());
    }

    #[test]
    fn stale_snapshot_result_cannot_replace_current_selection() {
        let dir = tempfile::tempdir().unwrap();
        let mut workbench = Workbench::new(dir.path().join("jobs.json"));
        let profile = Profile {
            id: "preview".into(),
            config: vaultbox::Config::defaults(dir.path()),
        };
        workbench.provider(&profile);
        workbench.browser.snapshot = "new-snapshot".into();
        workbench.browser.selected_paths = vec!["/keep-selection".into()];
        for snapshot in ["old-snapshot", "new-snapshot"] {
            workbench.enqueue(
                &profile,
                Task::SnapshotFiles {
                    snapshot: snapshot.into(),
                    directory: "/".into(),
                },
            );
            let job = workbench.journal.jobs.last_mut().unwrap();
            job.state = State::Running;
            workbench.running = Some(job.id.clone());
            let (tx, rx) = mpsc::channel();
            workbench.rx = Some(rx);
            tx.send(Message::Done(Ok(Output::SnapshotFiles {
                snapshot: snapshot.into(),
                directory: "/".into(),
                items: vec![SnapshotItem {
                    path: "/loaded-file".into(),
                    kind: "file".into(),
                    size: 12,
                }],
            })))
            .unwrap();
            workbench.tick(&egui::Context::default(), true);
            assert_eq!(workbench.browser.snapshot, "new-snapshot");
            assert_eq!(workbench.browser.selected_paths, vec!["/keep-selection"]);
            assert_eq!(
                workbench.browser.snapshot_loaded,
                snapshot == "new-snapshot"
            );
        }
        assert_eq!(workbench.browser.snapshot_items.len(), 1);
    }

    #[test]
    fn file_completion_refreshes_without_repeating_mutation_or_overriding_navigation() {
        for failed in [false, true] {
            let dir = tempfile::tempdir().unwrap();
            let mut workbench = Workbench::new(dir.path().join("jobs.json"));
            let profile = Profile {
                id: "preview".into(),
                config: vaultbox::Config::defaults(dir.path()),
            };
            workbench.provider(&profile);
            workbench.browser.directory = "current".into();
            workbench.enqueue(
                &profile,
                Task::Rename {
                    source: "current/a".into(),
                    destination: "current/b".into(),
                    is_dir: false,
                },
            );
            let id = workbench.journal.jobs[0].id.clone();
            workbench.journal.jobs[0].state = State::Running;
            workbench.running = Some(id);
            let (tx, rx) = mpsc::channel();
            workbench.rx = Some(rx);
            tx.send(Message::Done(if failed {
                Err("Partial move".into())
            } else {
                Ok(Output::Completed("Moved".into()))
            }))
            .unwrap();
            workbench.tick(&egui::Context::default(), true);
            assert_eq!(workbench.journal.jobs.len(), 2);
            assert_eq!(
                workbench.journal.jobs[0].state,
                if failed {
                    State::Failed
                } else {
                    State::Succeeded
                }
            );
            assert!(
                matches!(&workbench.journal.jobs[1].task, Task::List { directory } if directory == "current")
            );
            assert!(workbench.journal.jobs[1].automatic);
            let finished = workbench.journal.jobs[0].clone();
            // An already queued navigation must win over the automatic refresh.
            workbench.journal.jobs[1].task = Task::List {
                directory: "elsewhere".into(),
            };
            workbench.refresh_after_file_job(&finished);
            assert_eq!(workbench.journal.jobs.len(), 2);
            assert!(
                matches!(&workbench.journal.jobs[1].task, Task::List { directory } if directory == "elsewhere")
            );
            workbench.journal.jobs.pop();
            let mut changed = profile.clone();
            changed.config.vault_remote = "other:".into();
            workbench.provider(&changed);
            workbench.refresh_after_file_job(&finished);
            assert_eq!(workbench.journal.jobs.len(), 1);
        }
    }

    #[test]
    fn large_folder_renders_only_visible_rows_and_updates_filter() {
        let dir = tempfile::tempdir().unwrap();
        let mut workbench = Workbench::new(dir.path().join("jobs.json"));
        let profile = Profile {
            id: "preview".into(),
            config: vaultbox::Config::defaults(dir.path()),
        };
        workbench.provider(&profile);
        workbench.browser.loaded = true;
        workbench.browser.items = (0..10_000)
            .map(|i| FileItem {
                path: format!("file-{i:05}"),
                name: format!("file-{i:05}"),
                size: i,
                is_dir: false,
                mod_time: String::new(),
            })
            .collect();
        let ctx = egui::Context::default();
        let draw = |workbench: &mut Workbench| {
            ctx.run(
                egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(
                        egui::Pos2::ZERO,
                        egui::vec2(1000., 800.),
                    )),
                    ..Default::default()
                },
                |ctx| {
                    egui::CentralPanel::default().show(ctx, |ui| workbench.files(ui, &profile));
                },
            )
        };
        let output = draw(&mut workbench);
        assert_eq!(workbench.browser.visible.len(), 10_000);
        assert!(
            output.shapes.len() < 500,
            "Offscreen rows must not be painted"
        );
        workbench.browser.selected = Some(workbench.browser.items[0].clone());
        workbench.browser.filter = "file-09999".into();
        draw(&mut workbench);
        assert_eq!(workbench.browser.visible, vec![9999]);
        assert!(workbench.browser.selected.is_none());
    }

    #[test]
    fn provider_config_change_discards_old_listing_and_selection() {
        let dir = tempfile::tempdir().unwrap();
        let mut workbench = Workbench::new(dir.path().join("jobs.json"));
        let mut profile = Profile {
            id: "same-provider".into(),
            config: vaultbox::Config::defaults(dir.path()),
        };
        workbench.provider(&profile);
        workbench.browser.loaded = true;
        workbench.browser.directory = "old-folder".into();
        workbench.browser.selected = Some(FileItem {
            path: "old-file".into(),
            name: "old-file".into(),
            size: 4,
            is_dir: false,
            mod_time: String::new(),
        });
        profile.config.vault_remote = "replacement:".into();
        workbench.provider(&profile);
        assert!(!workbench.browser.loaded);
        assert!(workbench.browser.directory.is_empty());
        assert!(workbench.browser.selected.is_none());
        assert_eq!(workbench.browser.config.as_ref(), Some(&profile.config));
    }

    #[test]
    fn file_order_preserves_paths_and_keeps_unknown_sizes_last() {
        let items: Vec<FileItem> = [
            ("z.txt", "provider-z", 2, false),
            ("A.txt", "provider-a", 20, false),
            ("unknown", "provider-u", -1, false),
            ("Folder", "provider-dir", -1, true),
        ]
        .into_iter()
        .map(|(name, path, size, is_dir)| FileItem {
            name: name.into(),
            path: path.into(),
            size,
            is_dir,
            mod_time: String::new(),
        })
        .collect();
        assert_eq!(visible_files(&items, "", FileOrder::Name), vec![3, 1, 2, 0]);
        assert_eq!(
            visible_files(&items, "", FileOrder::NameDescending),
            vec![3, 0, 2, 1]
        );
        assert_eq!(
            visible_files(&items, "", FileOrder::Smallest),
            vec![3, 0, 1, 2]
        );
        assert_eq!(
            visible_files(&items, "", FileOrder::Largest),
            vec![3, 1, 0, 2]
        );
        let filtered = visible_files(&items, "a.TXT", FileOrder::Largest);
        assert_eq!(filtered, vec![1]);
        assert_eq!(items[filtered[0]].path, "provider-a");
        assert!(visible_files(&items, "missing", FileOrder::Name).is_empty());
    }

    #[test]
    fn schedule_catches_up_once_and_never_runs_changed_provider() {
        let d = tempfile::tempdir().unwrap();
        let mut w = Workbench::new(d.path().join("jobs.json"));
        let mut config = vaultbox::Config::defaults(d.path());
        let password = d.path().join("password");
        std::fs::write(&password, "fixture").unwrap();
        config.password_file = Some(password);
        let profile = Profile {
            id: "fixture".into(),
            config: config.clone(),
        };
        w.plans.items.push(crate::plans::Plan {
            id: "plan".into(),
            name: "Test".into(),
            provider_id: profile.id.clone(),
            config,
            folders: vec![d.path().into()],
            interval_hours: 24,
            enabled: true,
            next_due: 1,
            retention: Default::default(),
        });
        w.schedule(std::slice::from_ref(&profile), false);
        w.schedule(std::slice::from_ref(&profile), false);
        assert_eq!(w.journal.jobs.len(), 1);
        assert!(w.journal.jobs[0].automatic);
        assert!(w.plans.items[0].next_due > history::now());
        w.journal.jobs[0].state = State::Succeeded;
        w.plans.items[0].next_due = 1;
        let mut changed = profile;
        changed.config.repository = "different-repository".into();
        w.schedule(&[changed], false);
        assert_eq!(
            w.journal.jobs.len(),
            1,
            "Changed provider must not be used by an old plan"
        );
    }
    #[test]
    fn interruption_holds_schedules_until_durable_review_and_quit_waits_for_worker() {
        let d = tempfile::tempdir().unwrap();
        let path = d.path().join("jobs.json");
        let mut w = Workbench::new(path.clone());
        let mut config = vaultbox::Config::defaults(d.path());
        let password = d.path().join("password");
        std::fs::write(&password, "fixture").unwrap();
        config.password_file = Some(password);
        let p = Profile {
            id: "fixture".into(),
            config: config.clone(),
        };
        w.enqueue(
            &p,
            Task::Backup {
                folders: vec![d.path().into()],
                tag: None,
            },
        );
        let id = w.journal.jobs[0].id.clone();
        w.journal.jobs[0].state = State::Running;
        w.journal.jobs[0].started = Some(1);
        w.running = Some(id.clone());
        w.request_cancel_for_quit();
        assert!(w.cancel.load(Ordering::Relaxed));
        assert!(
            !w.cancel_queued_for_quit(),
            "Must wait for worker completion"
        );
        assert!(w.save());
        drop(w);
        let mut w = Workbench::new(path.clone());
        assert_eq!(w.recovery_count(), 1);
        assert_eq!(w.journal.jobs[0].state, State::Interrupted);
        w.plans.items.push(crate::plans::Plan {
            id: "plan".into(),
            name: "Test".into(),
            provider_id: p.id.clone(),
            config,
            folders: vec![d.path().into()],
            interval_hours: 24,
            enabled: true,
            next_due: 1,
            retention: Default::default(),
        });
        w.schedule(std::slice::from_ref(&p), false);
        assert_eq!(w.journal.jobs.len(), 1);
        assert_eq!(w.plans.items[0].next_due, 1);
        w.acknowledge_recovery(&id);
        assert_eq!(w.recovery_count(), 0);
        let persisted = Journal::load(&path).unwrap();
        assert_eq!(persisted.jobs[0].state, State::Interrupted);
        assert!(persisted.jobs[0].recovery_reviewed);
        w.schedule(std::slice::from_ref(&p), false);
        assert_eq!(w.journal.jobs.len(), 2);
        assert!(w.journal.jobs[1].automatic);
        assert!(w.cancel_queued_for_quit());
        assert_eq!(w.journal.jobs[1].state, State::Cancelled);
    }

    fn click_dialog(w: &mut Workbench, p: &Profile, label: &str) {
        let ctx = egui::Context::default();
        fn frame(
            w: &mut Workbench,
            p: &Profile,
            ctx: &egui::Context,
            events: Vec<egui::Event>,
        ) -> egui::FullOutput {
            ctx.run(
                egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(
                        egui::Pos2::ZERO,
                        egui::vec2(1100., 900.),
                    )),
                    events,
                    ..Default::default()
                },
                |ctx| w.dialogs(ctx, p),
            )
        }
        frame(w, p, &ctx, vec![]);
        let output = frame(w, p, &ctx, vec![]);
        let pos = output
            .shapes
            .iter()
            .find_map(|shape| match &shape.shape {
                egui::epaint::Shape::Text(text) if text.galley.text() == label => {
                    Some(text.pos + text.galley.size() * 0.5)
                }
                _ => None,
            })
            .unwrap_or_else(|| panic!("Missing dialog control: {label}"));
        assert!(
            egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(1100., 900.)).contains(pos),
            "Dialog control must remain visible: {label} at {pos:?}"
        );
        frame(
            w,
            p,
            &ctx,
            vec![
                egui::Event::PointerMoved(pos),
                egui::Event::PointerButton {
                    pos,
                    button: egui::PointerButton::Primary,
                    pressed: true,
                    modifiers: egui::Modifiers::NONE,
                },
            ],
        );
        frame(
            w,
            p,
            &ctx,
            vec![egui::Event::PointerButton {
                pos,
                button: egui::PointerButton::Primary,
                pressed: false,
                modifiers: egui::Modifiers::NONE,
            }],
        );
    }
    #[test]
    fn retention_review_requires_exact_confirmation_and_preserves_reviewed_ids() {
        let d = tempfile::tempdir().unwrap();
        let mut w = Workbench::new(d.path().join("jobs.json"));
        let profile = Profile {
            id: "fixture".into(),
            config: vaultbox::Config::defaults(d.path()),
        };
        let task = Task::RetentionApply {
            tag: "vaultbox-plan-fixture".into(),
            policy: Default::default(),
            preview: crate::retention::Preview {
                keep: vec!["a".repeat(64)],
                remove: (0..1000).map(|id| format!("{id:064x}")).collect(),
            },
        };
        w.review(&profile, task.clone());
        let ctx = egui::Context::default();
        let mut output = None;
        for _ in 0..2 {
            output = Some(ctx.run(
                egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(
                        egui::Pos2::ZERO,
                        egui::vec2(1100., 900.),
                    )),
                    ..Default::default()
                },
                |ctx| w.dialogs(ctx, &profile),
            ));
        }
        let labels: Vec<_> = output
            .unwrap()
            .shapes
            .into_iter()
            .filter_map(|shape| match shape.shape {
                egui::epaint::Shape::Text(text) => Some(text.galley.text().to_owned()),
                _ => None,
            })
            .collect();
        assert!(labels.contains(&format!("Repository: {}", profile.config.repository)));
        assert!(labels.contains(&"vaultbox-plan-fixture".to_owned()));
        for confirmation in ["", "remove snapshots", "REMOVE SNAPSHOTS "] {
            w.retention_confirmation = confirmation.into();
            click_dialog(&mut w, &profile, "Queue operation");
            assert!(w.review.is_some());
            assert!(w.journal.jobs.is_empty());
        }
        w.retention_confirmation = "REMOVE SNAPSHOTS".into();
        click_dialog(&mut w, &profile, "Queue operation");
        assert!(w.review.is_none());
        assert_eq!(w.journal.jobs.len(), 1);
        assert_eq!(w.journal.jobs[0].task, task);
        assert_eq!(w.journal.jobs[0].state, State::Queued);
        w.review(&profile, task);
        assert!(
            w.retention_confirmation.is_empty(),
            "Each new review requires fresh confirmation"
        );
        click_dialog(&mut w, &profile, "Cancel");
        assert!(w.review.is_none());
        assert_eq!(w.journal.jobs.len(), 1);
    }
    #[test]
    fn plan_dialog_buttons_save_cancel_and_guard_removal() {
        let d = tempfile::tempdir().unwrap();
        let mut w = Workbench::new(d.path().join("jobs.json"));
        let profile = Profile {
            id: "fixture".into(),
            config: vaultbox::Config::defaults(d.path()),
        };
        let plan = crate::plans::Plan {
            id: "stable".into(),
            name: "Original".into(),
            provider_id: profile.id.clone(),
            config: profile.config.clone(),
            folders: vec![d.path().into()],
            interval_hours: 24,
            enabled: false,
            next_due: 1,
            retention: Default::default(),
        };
        assert!(w.commit_plans(
            crate::plans::Plans {
                version: 1,
                items: vec![plan.clone()],
                revision: None
            },
            "Create backup plan",
            &plan
        ));
        let original = std::fs::read(d.path().join("plans.json")).unwrap();
        let mut draft = plan.clone();
        draft.name = "Renamed".into();
        draft.interval_hours = 48;
        let spaced_folder = d.path().join("folder with trailing space ");
        std::fs::create_dir(&spaced_folder).unwrap();
        w.plan_folders = spaced_folder.to_str().unwrap().to_owned();
        w.plan_edit = Some(draft.clone());
        click_dialog(&mut w, &profile, "Cancel");
        assert!(w.plan_edit.is_none());
        assert_eq!(
            std::fs::read(d.path().join("plans.json")).unwrap(),
            original
        );
        let mut invalid = plan.clone();
        invalid.name.clear();
        w.plan_edit = Some(invalid);
        click_dialog(&mut w, &profile, "Save plan");
        assert!(w.plan_edit.is_some(), "Invalid drafts must stay open");
        assert!(w.error.as_deref().unwrap().contains("name"));
        assert_eq!(
            std::fs::read(d.path().join("plans.json")).unwrap(),
            original
        );
        w.error = None;
        w.plan_edit = Some(draft);
        click_dialog(&mut w, &profile, "Save plan");
        assert!(
            w.plan_edit.is_none(),
            "Valid Save must close the editor: {:?}",
            w.error
        );
        let saved = crate::plans::Plans::load(&d.path().join("plans.json")).unwrap();
        assert_eq!(saved.items[0].name, "Renamed");
        assert_eq!(saved.items[0].interval_hours, 48);
        assert_eq!(saved.items[0].folders, vec![spaced_folder]);
        assert_eq!(saved.items[0].tag(), plan.tag());
        w.plan_remove = Some(saved.items[0].clone());
        click_dialog(&mut w, &profile, "Keep plan");
        assert!(w.plan_remove.is_none());
        assert_eq!(w.plans.items.len(), 1);
        w.enqueue(
            &profile,
            Task::Backup {
                folders: plan.folders.clone(),
                tag: Some(plan.tag()),
            },
        );
        w.plan_remove = Some(saved.items[0].clone());
        click_dialog(&mut w, &profile, "Remove plan");
        assert!(w.plan_remove.is_some());
        assert_eq!(w.plans.items.len(), 1);
        w.journal.jobs.last_mut().unwrap().state = State::Cancelled;
        click_dialog(&mut w, &profile, "Remove plan");
        assert!(w.plan_remove.is_none());
        assert!(
            crate::plans::Plans::load(&d.path().join("plans.json"))
                .unwrap()
                .items
                .is_empty()
        );
        assert_eq!(
            w.journal.jobs.len(),
            1,
            "Removing a plan must retain job history"
        );
    }
    #[test]
    fn plan_edits_commit_before_changing_memory_and_keep_snapshot_tag() {
        let d = tempfile::tempdir().unwrap();
        let mut w = Workbench::new(d.path().join("jobs.json"));
        let plan = crate::plans::Plan {
            id: "stable".into(),
            name: "Original".into(),
            provider_id: "fixture".into(),
            config: vaultbox::Config::defaults(d.path()),
            folders: vec![d.path().into()],
            interval_hours: 24,
            enabled: false,
            next_due: 1,
            retention: Default::default(),
        };
        let next = crate::plans::Plans {
            version: 1,
            items: vec![plan.clone()],
            revision: None,
        };
        assert!(w.commit_plans(next, "Create backup plan", &plan));
        let mut changed = plan.clone();
        changed.name = "Renamed".into();
        changed.interval_hours = 48;
        let mut next = w.plans.clone();
        next.items[0] = changed.clone();
        assert!(w.commit_plans(next, "Update backup plan", &changed));
        assert_eq!(w.plans.items[0].tag(), plan.tag());
        let path = d.path().join("plans.json");
        let saved = std::fs::read(&path).unwrap();
        std::fs::remove_file(&path).unwrap();
        std::fs::create_dir(&path).unwrap();
        let mut next = w.plans.clone();
        next.items[0].name = "Not saved".into();
        assert!(!w.commit_plans(next, "Update backup plan", &changed));
        assert_eq!(w.plans.items[0].name, "Renamed");
        assert_eq!(w.completed.len(), 2);
        std::fs::remove_dir(&path).unwrap();
        std::fs::write(&path, saved).unwrap();
        w.plans = crate::plans::Plans::load(&path).unwrap();
        w.plans_error = None;
        let snapshot = d.path().join("snapshot-fixture");
        std::fs::write(&snapshot, "keep").unwrap();
        let mut next = w.plans.clone();
        next.items.clear();
        assert!(w.commit_plans(next, "Remove backup plan", &changed));
        assert!(w.plans.items.is_empty());
        assert_eq!(std::fs::read_to_string(snapshot).unwrap(), "keep");
        assert_eq!(
            history::load(&d.path().join("history.jsonl"))
                .unwrap()
                .len(),
            3
        );
    }
    #[test]
    fn second_window_cannot_write_queue() {
        let d = tempfile::tempdir().unwrap();
        let first = Workbench::new(d.path().join("jobs.json"));
        assert!(!first.blocked);
        let mut second = Workbench::new(d.path().join("jobs.json"));
        assert!(second.blocked);
        second.enqueue(
            &Profile {
                id: "p".into(),
                config: vaultbox::Config::defaults(d.path()),
            },
            Task::Snapshots,
        );
        assert!(second.journal.jobs.is_empty());
    }
}
