//! Reviewed storage workflows and their rendering surfaces.
mod destination;
mod hook_editor;
mod plan_editor;
mod second_destination;
mod temporary_copy;
#[cfg(test)]
use crate::{job_runtime::Message, jobs::Journal};

use crate::{
    history,
    jobs::{self, Job, State, Task},
    operations::{self, FileItem, Output, Snapshot, SnapshotItem},
};
use eframe::egui;
use std::{
    path::PathBuf,
    sync::{
        atomic::AtomicBool,
        mpsc::{self, Receiver},
    },
    thread,
};
use vaultbox::catalog::Profile;
use zeroize::Zeroize;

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

/// A total is provisional while tools scan. Reaching it is not job completion.
fn compact_progress(
    progress: Option<&jobs::Progress>,
    binary: bool,
    backup: bool,
) -> (Option<f32>, String) {
    let Some(progress) = progress else {
        return (None, "Opening repository and preparing backup…".into());
    };
    if let Some(phase) = &progress.phase {
        let done = progress.files.unwrap_or(0);
        let total = progress.total_files.unwrap_or(0);
        return (
            (total > 0).then(|| (done as f32 / total as f32).clamp(0., 1.)),
            format!("{phase} · {done} of {total} files"),
        );
    }
    let processed = vaultbox::capacity::format_bytes(Some(progress.bytes), binary);
    let (fraction, mut label) = match progress.total.filter(|total| *total > 0) {
        Some(total) => {
            let fraction = (progress.bytes as f64 / total as f64).clamp(0., 1.) as f32;
            let finishing = progress.bytes >= total;
            let total = vaultbox::capacity::format_bytes(Some(total), binary);
            let phase = if finishing {
                if backup {
                    "Finalizing snapshot"
                } else {
                    "Finishing operation"
                }
            } else if backup {
                "Processing backup"
            } else {
                "Processing data"
            };
            (
                Some(fraction),
                format!(
                    "{phase} · {:.0}% · {processed} of {total}",
                    (fraction * 100.).floor()
                ),
            )
        }
        None => (
            None,
            format!(
                "{} · {processed} processed · total not yet known",
                if backup {
                    "Scanning source folders"
                } else {
                    "Processing data"
                }
            ),
        ),
    };
    if progress.errors > 0 {
        label.push_str(&format!(
            " · {} reported errors — see Activity",
            progress.errors
        ));
    }
    (fraction, label)
}

fn progress_ui(ui: &mut egui::Ui, progress: &jobs::Progress, binary: bool, backup: bool) {
    if let Some(phase) = &progress.phase {
        let (fraction, label) = compact_progress(Some(progress), binary, false);
        ui.strong(phase);
        ui.add(egui::ProgressBar::new(fraction.unwrap_or(0.)).text(label));
        for path in &progress.current_files {
            ui.add(egui::Label::new(path).truncate())
                .on_hover_text(path);
        }
        return;
    }
    if backup {
        ui.strong(match progress.total {
            Some(total) if total > 0 && progress.bytes >= total => "Finalizing snapshot",
            Some(total) if total > 0 => "Processing backup files",
            _ => "Scanning source folders",
        });
    }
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
        ui.add(egui::ProgressBar::new(0.).animate(true).text(if backup {
            "Scanning files · total size not yet known"
        } else {
            "Transferring · total size not yet known"
        }));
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

fn snapshot_breadcrumbs(directory: &str) -> Vec<(String, String)> {
    let mut path = String::new();
    directory
        .split('/')
        .filter(|part| !part.is_empty())
        .map(|part| {
            path.push('/');
            path.push_str(part);
            (part.to_owned(), path.clone())
        })
        .collect()
}

fn snapshot_item_description(item: &SnapshotItem, binary: bool) -> String {
    match item.kind.as_str() {
        "dir" => "Folder".into(),
        "file" => vaultbox::capacity::format_bytes(Some(item.size), binary),
        "symlink" => "Symbolic link".into(),
        other => other.to_owned(),
    }
}

fn visible_snapshots(snapshots: &[Snapshot], filter: &str, computer_only: bool) -> Vec<usize> {
    let query = filter.trim().to_lowercase();
    snapshots
        .iter()
        .enumerate()
        .filter_map(|(index, snapshot)| {
            if computer_only && !snapshot.computer_setup() {
                return None;
            }
            let matches = [
                &snapshot.hostname,
                &snapshot.time,
                &snapshot.id,
                &snapshot.short_id,
            ]
            .into_iter()
            .chain(snapshot.paths.iter())
            .any(|value| value.to_lowercase().contains(&query))
                || crate::design::timestamp(&snapshot.time)
                    .to_lowercase()
                    .contains(&query);
            matches.then_some(index)
        })
        .collect()
}

#[derive(Default)]
struct Browser {
    provider: String,
    config: Option<vaultbox::Config>,
    loaded: bool,
    requested: bool,
    directory: String,
    history: crate::folder_history::History,
    items: Vec<FileItem>,
    selected: Option<FileItem>,
    filter: String,
    order: FileOrder,
    visible: Vec<usize>,
    view_key: Option<(String, FileOrder)>,
    comparison: crate::snapshot_compare::View,
    backup: crate::backup_browser::Selection,
    snapshots: Vec<Snapshot>,
    snapshot_filter: String,
    find_query: String,
    find_result_query: Option<String>,
    find_matches: Vec<operations::BackupMatch>,
    find_total: usize,
    computer_only: bool,
    snapshot_view_key: Option<(String, bool)>,
    snapshot_visible: Vec<usize>,
    focus_snapshots: bool,
    snapshots_loaded: bool,
    restore_test: bool,
    focus_rehearsal: bool,
    restore_checked: Option<String>,
    open_restore_folder: Option<PathBuf>,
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
    show_browsing: bool,
    query: String,
}

fn activity_paths(task: &Task) -> String {
    match task {
        Task::List { directory }
        | Task::Analyze { directory, .. }
        | Task::SnapshotFiles { directory, .. } => directory.clone(),
        Task::Upload { source, directory } => format!("{} {directory}", source.display()),
        Task::Download {
            path, destination, ..
        } => format!("{path} {}", destination.display()),
        Task::Mkdir { path } => path.clone(),
        Task::Rename {
            source,
            destination,
            ..
        }
        | Task::Trash {
            source,
            destination,
            ..
        } => format!("{source} {destination}"),
        Task::Backup { folders, .. } => folders
            .iter()
            .map(|p| p.to_string_lossy())
            .collect::<Vec<_>>()
            .join(" "),
        Task::Restore {
            paths, destination, ..
        }
        | Task::RehearseRestore {
            paths, destination, ..
        } => format!("{} {}", paths.join(" "), destination.display()),
        Task::FindBackup { query } => query.clone(),
        _ => String::new(),
    }
}
impl JobFilter {
    fn matches(&self, job: &crate::jobs::Job, provider: &str) -> bool {
        self.matches_scope(job, provider) && !self.hides_browsing(job)
    }
    fn hides_browsing(&self, job: &crate::jobs::Job) -> bool {
        !self.show_browsing
            && job.state == State::Succeeded
            && matches!(
                job.task,
                Task::List { .. } | Task::Snapshots | Task::SnapshotFiles { .. }
            )
    }
    fn matches_scope(&self, job: &crate::jobs::Job, provider: &str) -> bool {
        let query = self.query.trim().to_lowercase();
        let search_match = query.is_empty()
            || job.task.label().to_lowercase().contains(&query)
            || job.provider_name.to_lowercase().contains(&query)
            || activity_paths(&job.task).to_lowercase().contains(&query);
        search_match
            && (!self.selected_provider || job.provider_id == provider)
            && self
                .automatic
                .is_none_or(|automatic| automatic == job.automatic)
            && match self.state {
                1 => job.state.unfinished(),
                2 => matches!(job.state, State::Failed | State::Interrupted),
                3 => job.state == State::Succeeded,
                4 => job.state == State::Cancelled,
                5 => job.state == State::Interrupted,
                _ => true,
            }
    }
}
type SourceCapture = Receiver<(
    Vec<PathBuf>,
    Result<Vec<crate::source_mounts::Guard>, String>,
)>;

pub struct Workbench {
    runtime: crate::job_runtime::Runtime,
    job_filter: JobFilter,
    path: PathBuf,
    error: Option<String>,
    error_destination: Option<crate::error_help::Destination>,
    browser: Browser,
    input: String,
    file_picker: crate::file_picker::Picker,
    upload_picker: crate::file_picker::Picker,
    upload_target: Option<(Profile, String)>,
    upload_review: Option<(Profile, String, Vec<PathBuf>)>,
    destination_picker: crate::file_picker::Picker,
    destination_target: Option<(Profile, Task)>,
    destination_pending: Option<(Profile, Task, PathBuf, String)>,
    destination_inspection: crate::inspection::Cache<PathBuf, Result<(), String>>,
    destination: String,
    review: Option<Review>,
    recovery_apply: Option<(Profile, crate::recovery_ui::Wizard)>,
    recovery_copies: crate::recovery_copies_ui::Manager,
    compose: Option<(Profile, Task)>,
    binary_units: bool,
    password: String,
    pub credentials: crate::credentials::Credentials,
    credential_retention: crate::credentials::Retention,
    credential_task: Option<Receiver<Result<(), String>>>,
    password_prompt: crate::password_prompt::Prompt,
    password_job: Option<String>,
    logs: std::collections::VecDeque<String>,
    completed: Vec<history::Entry>,
    plans: crate::plans::Plans,
    plans_error: Option<String>,
    plan_reload: Option<Receiver<Result<crate::plans::Plans, String>>>,
    plan_name: String,
    plan_editor: plan_editor::State,
    second_destination: Option<second_destination::Draft>,
    storage_profiles: Vec<Profile>,
    temporary_copies: temporary_copy::State,
    file_inspection: crate::inspection::Files,
    exclude_inspection: crate::inspection::Text,
    source_link_inspection: plan_editor::LinkInspection,
    retention_confirmation: String,
    notifications: bool,
    scheduling_paused: bool,
    notification_tx: mpsc::Sender<String>,
    notification_rx: Receiver<String>,
}
impl Workbench {
    pub fn new(path: PathBuf) -> Self {
        Self::with_runtime(path.clone(), crate::job_runtime::Runtime::new(path))
    }
    pub(crate) fn with_runtime(path: PathBuf, mut runtime: crate::job_runtime::Runtime) -> Self {
        let error = runtime.take_error();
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
            plan_reload: None,
            plan_name: String::new(),
            plan_editor: plan_editor::State::default(),
            second_destination: None,
            storage_profiles: Vec::new(),
            temporary_copies: Default::default(),
            file_inspection: crate::inspection::files(),
            exclude_inspection: crate::inspection::text(),
            source_link_inspection: plan_editor::link_inspection(),
            retention_confirmation: String::new(),
            runtime,
            path: path.clone(),
            error,
            error_destination: None,
            browser: Browser::default(),
            input: String::new(),
            file_picker: Default::default(),
            upload_picker: Default::default(),
            upload_target: None,
            upload_review: None,
            destination_picker: Default::default(),
            destination_target: None,
            destination_pending: None,
            destination_inspection: crate::inspection::Cache::new(
                std::time::Duration::from_secs(60),
                |path: PathBuf| destination::validate(&path).map_err(|e| format!("{e:#}")),
            ),
            destination: String::new(),
            review: None,
            recovery_apply: None,
            recovery_copies: Default::default(),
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
            completed: Vec::new(),
        }
    }
    pub fn take_error_destination(&mut self) -> Option<crate::error_help::Destination> {
        self.error_destination.take()
    }
    pub fn backup_overview(&self, ui: &mut egui::Ui, p: &Profile, paused: bool) {
        let plans: Vec<_> = self
            .plans
            .items
            .iter()
            .filter(|plan| plan.provider_id == p.id)
            .collect();
        let enabled = plans.iter().filter(|plan| plan.enabled).count();
        let warning = paused
            || enabled == 0
            || self.runtime.blocked()
            || self.plans_error.is_some()
            || plans
                .iter()
                .any(|plan| self.plan_readiness(plan, p, paused).warning());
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
        let jobs = self.runtime.jobs();
        if let Some(job) = crate::backup_health::latest_backup(jobs, p, true) {
            ui.label(format!(
                "Last successful backup: {}",
                job.finished
                    .map(history::local_timestamp)
                    .unwrap_or_else(|| "time unavailable".into())
            ));
        } else {
            ui.label("No successful backup recorded for this setup. Load Saved backups to discover existing snapshots.");
        }
        if let Some(job) = crate::backup_health::latest_backup(jobs, p, false)
            && job.state != State::Succeeded
        {
            ui.colored_label(
                ui.visuals().warn_fg_color,
                format!("Latest backup attempt: {}", job.state.label()),
            );
        }
        let overdue = plans
            .iter()
            .filter(|plan| {
                plan.config == p.config && crate::backup_health::overdue(plan, jobs, history::now())
            })
            .count();
        if overdue > 0 {
            ui.colored_label(
                ui.visuals().warn_fg_color,
                format!("{overdue} plan(s) due or overdue for a successful backup"),
            );
        }
        if let Some(job) = crate::backup_health::latest_confirmed_restore(jobs, p) {
            ui.label(format!(
                "Restore contents confirmed by you: {}",
                history::local_timestamp(job.restore_confirmed.unwrap())
            ));
        } else {
            ui.label("No user-confirmed restore test in retained history.");
        }
        ui.small("Based on retained Vaultbox jobs for this configuration; external backups are listed in Saved backups.");
    }
    pub fn setup_evidence(&self, p: &Profile) -> crate::getting_started::Evidence {
        crate::getting_started::Evidence {
            provider: p.config.name.clone(),
            repository_configured: p.config.backup_enabled,
            successful_backup: crate::backup_health::latest_backup(self.runtime.jobs(), p, true)
                .and_then(|job| job.finished)
                .map(history::local_timestamp),
            verified_recovery_confirmed: crate::backup_health::latest_verified_recovery(
                self.runtime.jobs(),
                p,
            )
            .is_some_and(|job| job.restore_confirmed.is_some()),
            verified_recovery: crate::backup_health::latest_verified_recovery(
                self.runtime.jobs(),
                p,
            )
            .and_then(|job| job.finished)
            .map(history::local_timestamp),
            confirmed_restore: crate::backup_health::latest_confirmed_restore(
                self.runtime.jobs(),
                p,
            )
            .and_then(|job| job.restore_confirmed)
            .map(history::local_timestamp),
        }
    }

    pub fn backup_health(&self, ui: &mut egui::Ui, p: &Profile) {
        ui.heading("Your backup protection");
        let last = crate::backup_health::latest_backup(self.runtime.jobs(), p, true)
            .and_then(|job| job.finished)
            .map(history::local_timestamp);
        let plans: Vec<_> = self
            .plans
            .items
            .iter()
            .filter(|plan| plan.provider_id == p.id && plan.enabled)
            .collect();
        let ready = plans
            .iter()
            .filter(|plan| {
                self.plan_readiness(plan, p, self.scheduling_paused)
                    == crate::scheduling::Readiness::Ready
            })
            .min_by_key(|plan| plan.next_due);
        let next = ready
            .map(|plan| {
                (
                    if plan.next_due <= history::now() {
                        "Due now".to_owned()
                    } else {
                        history::local_timestamp(plan.next_due)
                    },
                    format!("{} · Runs when Vaultbox is available", plan.name),
                )
            })
            .unwrap_or_else(|| {
                if plans.is_empty() {
                    (
                        "Not scheduled".into(),
                        "Create or enable a backup plan to protect folders automatically.".into(),
                    )
                } else {
                    let plan = plans.iter().min_by_key(|plan| plan.next_due).unwrap();
                    let readiness = self.plan_readiness(plan, p, self.scheduling_paused);
                    (
                        if self.scheduling_paused {
                            "Schedules paused"
                        } else {
                            "Waiting"
                        }
                        .into(),
                        readiness.explanation().into(),
                    )
                }
            });
        let verified = crate::backup_health::latest_verified_recovery(self.runtime.jobs(), p);
        let rehearsal = crate::backup_health::latest_rehearsal(self.runtime.jobs(), p);
        let test_summary = if let Some(job) = verified {
            let snapshot = job
                .task
                .restored_selection()
                .map(|s| s.0)
                .unwrap_or_default();
            (
                "Last verified test restore",
                history::local_timestamp(job.finished.unwrap_or(job.created)),
                format!(
                    "One file verified against snapshot {}. {}",
                    snapshot.chars().take(8).collect::<String>(),
                    if job.restore_confirmed.is_some() {
                        "You also confirmed its contents."
                    } else {
                        "Open the test result to confirm its contents."
                    }
                ),
            )
        } else {
            (
                "Last verified test restore",
                "Not tested yet".into(),
                "Choose Check my backup to restore and verify one small file. A completed backup alone does not test recovery.".into(),
            )
        };
        let summaries = [
            (
                "Last successful backup",
                last.clone().unwrap_or_else(|| "Not recorded".into()),
                if last.is_some() {
                    "Completed by Vaultbox for this setup."
                } else {
                    "Existing CLI backups can be found in Saved backups."
                }
                .to_owned(),
            ),
            ("Next automatic backup", next.0, next.1),
            test_summary,
        ];
        let card = |ui: &mut egui::Ui, summary: &(&str, String, String)| {
            egui::Frame::group(ui.style())
                .inner_margin(12.)
                .show(ui, |ui| {
                    ui.set_width((ui.available_width() - 2.).max(0.));
                    ui.weak(summary.0);
                    ui.label(egui::RichText::new(&summary.1).strong().size(18.));
                    ui.small(&summary.2);
                });
        };
        if ui.available_width() >= 760. {
            ui.columns(3, |columns| {
                for (column, summary) in columns.iter_mut().zip(&summaries) {
                    card(column, summary);
                }
            });
        } else {
            for summary in &summaries {
                card(ui, summary);
                ui.add_space(6.);
            }
        }
        if let Some(job) = rehearsal.filter(|job| job.state != State::Succeeded) {
            ui.colored_label(
                if matches!(job.state, State::Failed | State::Cancelled) {
                    ui.visuals().warn_fg_color
                } else {
                    ui.visuals().text_color()
                },
                format!("Latest recovery check: {}. Open Check my backup for details. Earlier verification covers only its original file and snapshot.", job.state.label()),
            );
        }
        let overdue = plans
            .iter()
            .filter(|plan| {
                plan.config == p.config
                    && crate::backup_health::overdue(plan, self.runtime.jobs(), history::now())
            })
            .count();
        if overdue > 0 {
            ui.colored_label(
                ui.visuals().warn_fg_color,
                format!("{overdue} plan(s) due or overdue for a successful backup."),
            );
        }
        let waiting = plans
            .iter()
            .filter(|plan| {
                self.plan_readiness(plan, p, self.scheduling_paused)
                    .warning()
            })
            .count();
        if waiting > 0 {
            ui.colored_label(
                ui.visuals().warn_fg_color,
                format!(
                    "{waiting} backup plan(s) need attention. Open Manage backup plans for details."
                ),
            );
        }
        if let Some(job) = crate::backup_health::latest_backup(self.runtime.jobs(), p, false)
            && job.state != State::Succeeded
        {
            ui.colored_label(
                ui.visuals().warn_fg_color,
                format!(
                    "Latest backup attempt: {}. Review Activity for details.",
                    job.state.label()
                ),
            );
        }
        ui.small("History reflects retained Vaultbox jobs. Scheduled times are targets, not completion guarantees.");
        ui.collapsing("Coverage and schedule details", |ui| {
            self.backup_overview(ui, p, self.scheduling_paused);
            if let Some(job) = crate::backup_health::latest_backup(self.runtime.jobs(), p, true)
                && let Task::Backup { folders, .. } = &job.task {
                ui.strong("Source folders in the last successful run");
                for folder in folders { ui.label(folder.display().to_string()); }
                ui.small("Exclusions apply. This is the run's source selection, not a guarantee that every file was included.");
            }
            if let Some(error) = &self.plans_error { ui.colored_label(ui.visuals().error_fg_color, error); }
            for plan in self.plans.items.iter().filter(|plan| plan.provider_id == p.id) {
                ui.separator();
                ui.strong(&plan.name);
                let readiness = self.plan_readiness(plan, p, self.scheduling_paused);
                ui.label(readiness.schedule_label(plan));
                ui.label(readiness.explanation());
                if plan.enabled && plan.config == p.config && crate::backup_health::overdue(plan, self.runtime.jobs(), history::now()) {
                    ui.colored_label(ui.visuals().warn_fg_color, "No successful run recorded within this plan's interval, or its first run is due. Review Plans and Activity.");
                }
            }
            if crate::cloud_store::waiting() {
                ui.colored_label(ui.visuals().warn_fg_color, "Cloud credentials are locked. Jobs that use the encrypted cloud configuration wait for unlock in Settings → Credentials.");
            }
            ui.small("Due times are scheduling targets, not guaranteed completion times. Vaultbox must be running and the computer awake. Repository integrity checks are separate from opening a restored file.");
        });
    }
    pub fn backup_progress(&mut self, ui: &mut egui::Ui, p: &Profile) {
        let matches = |j: &&Job| {
            j.provider_id == p.id && j.config == p.config && matches!(j.task, Task::Backup { .. })
        };
        let latest = self
            .runtime
            .jobs()
            .iter()
            .filter(matches)
            .find(|j| j.state == State::Running)
            .or_else(|| {
                self.runtime
                    .jobs()
                    .iter()
                    .filter(matches)
                    .find(|j| j.state == State::Queued)
            })
            .or_else(|| self.runtime.jobs().iter().rev().find(matches))
            .cloned();
        let Some(job) = latest else {
            return;
        };
        if job.state == State::Succeeded {
            ui.collapsing("Last backup details", |ui| {
                if let Task::Backup { folders, .. } = &job.task {
                    for folder in folders {
                        ui.label(folder.display().to_string());
                    }
                }
                ui.label(&job.detail);
            });
            return;
        }
        egui::Frame::group(ui.style()).inner_margin(12.).show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            ui.horizontal_wrapped(|ui| {
                ui.strong(match job.state { State::Running => "Backup in progress", State::Queued => "Backup queued", _ => "Latest backup" });
                crate::activity_ui::badge(ui, if self.password_job.as_deref() == Some(&job.id) {"Waiting for password"} else {job.state.label()});
                ui.small(if job.automatic {"Automatic"} else {"Started manually"});
            });
            if let Task::Backup { folders, .. } = &job.task {
                ui.collapsing(format!("{} source folders", folders.len()), |ui| {
                    for folder in folders { ui.add(egui::Label::new(folder.display().to_string()).wrap()); }
                });
            }
            if let Some(elapsed) = job.elapsed_seconds(history::now()) {
                ui.small(format!("Elapsed: {}m {}s", elapsed / 60, elapsed % 60));
            } else if job.started.is_some() {
                ui.small("Elapsed: unavailable — completion time was not recorded.");
            }
            if job.state == State::Running {
                if let Some(progress) = &job.progress { progress_ui(ui, progress, self.binary_units, true); }
                else { ui.add(egui::ProgressBar::new(0.).animate(true).text("Opening repository and preparing backup…")); }
            } else if job.state == State::Queued {
                ui.label(self.queue_wait_reason(&job).unwrap_or("Queued. This backup starts after earlier operations and any password request are resolved."));
            }
            if !job.detail.is_empty() {
                if job.state == State::Failed {
                    if let Some(destination) = crate::error_help::show(ui, &job.detail, true) { self.error_destination = Some(destination); }
                } else { ui.label(&job.detail); }
            }
            if job.state.unfinished() && ui.button("Cancel this backup").clicked() { self.cancel_job(&job.id); }
        });
        ui.add_space(8.);
    }
    pub fn backup_access(&mut self, ui: &mut egui::Ui, p: &Profile) {
        let repo = &p.config.repository;
        let unlocked = self.credentials.unlocked(repo);
        let remembered = self.credentials.remembered(repo);
        let file_state = p
            .config
            .password_file
            .as_ref()
            .and_then(|path| self.file_inspection.get(path.clone(), ui.ctx()).copied());
        let file = file_state == Some(true);
        ui.horizontal_wrapped(|ui| {
            ui.strong("Encrypted backups · restic");
            ui.label(if unlocked {
                "Unlocked for this session"
            } else if remembered && !self.credentials.available(repo) && !file {
                "Saved password needs attention — choose Unlock backups"
            } else if remembered {
                "Desktop keyring configured"
            } else if file {
                "Password file configured"
            } else if p.config.password_file.is_some() && file_state.is_none() {
                "Checking password file…"
            } else {
                "Password required"
            });
            if ui
                .add_enabled(
                    !self.running() && self.password_job.is_none(),
                    egui::Button::new("Unlock backups"),
                )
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
                self.browser.backup.reset();
                self.browser.snapshot_view_key = None;
                self.browser.snapshot_visible.clear();
                self.browser.find_matches.clear();
                self.browser.find_result_query = None;
                self.browser.find_total = 0;
                self.browser.comparison = Default::default();
            }
            if ui
                .add_enabled(
                    !self.running() && self.password_job.is_none(),
                    egui::Button::new("Password options…"),
                )
                .clicked()
                && self.enqueue(p, Task::Snapshots)
            {
                self.password_job = self.runtime.jobs().last().map(|j| j.id.clone());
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
                if file_state == Some(false) {
                    ui.colored_label(ui.visuals().warn_fg_color, format!("Configured password file is missing: {}. Session or keyring unlock can be used instead.", path.display()));
                } else if file_state.is_none() { ui.label("Checking password file availability…"); }
                else { ui.label("A password file stores the password on disk. Vaultbox checks ownership, private permissions (0600), file type and contents before use. Unsafe files are rejected without changing them."); }
            }
            let access = self.runtime.jobs().iter().rev().find(|j| j.config.repository == *repo && j.task.needs_password() && j.state == State::Succeeded);
            ui.label(match access {
                Some(job) => format!("Last successful repository operation: {}", history::timestamp(job.finished.unwrap_or(job.created))),
                None => "Repository access has not yet been verified by a successful Vaultbox operation.".into(),
            });
            let check = self.runtime.jobs().iter().rev().find(|j| j.config.repository == *repo && matches!(j.task, Task::Check {..}));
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
            !self.runtime.blocked() && self.plans_error.is_none() && self.plan_reload.is_none(),
            "Resolve job or backup-plan storage errors before removing a provider"
        );
        anyhow::ensure!(
            !self
                .runtime
                .jobs()
                .iter()
                .any(|job| job.provider_id == provider && job.state.unfinished()),
            "This provider still has unfinished jobs. Finish or cancel them before removing it"
        );
        anyhow::ensure!(
            self.provider_plan_names(provider).is_empty(),
            "This provider has saved backup plans. Remove its plans from Backups > Plans first; stored snapshots will be kept"
        );
        Ok(())
    }

    pub fn network_state(&self) -> crate::network_status::State {
        self.runtime.network_state()
    }
    pub fn completed(&mut self) -> Vec<history::Entry> {
        std::mem::take(&mut self.completed)
    }
    fn queue_wait_reason(&self, job: &Job) -> Option<&'static str> {
        if self.runtime.cancellation_pending(&job.id) {
            return Some("Saving cancellation…");
        }
        if job.state != State::Queued {
            return None;
        }
        if self.runtime.state_pending() {
            return Some("Saving queue changes…");
        }
        if let Some(drive) = job
            .config
            .destination_drive
            .as_ref()
            .filter(|_| job.task.needs_password())
            && self
                .runtime
                .source_problem(std::slice::from_ref(drive))
                .is_some()
        {
            return Some(if drive.is_network() {
                crate::local_backup::WAITING_NETWORK
            } else {
                crate::local_backup::WAITING
            });
        }
        if let Task::Backup {
            source_mounts: Some(guards),
            ..
        } = &job.task
            && self.runtime.source_problem(guards).is_some()
        {
            return Some(
                "Waiting for source drives — reconnect the expected drives at their original locations",
            );
        }
        if crate::job_runtime::waits_for_network(job)
            && self.runtime.network_state() == crate::network_status::State::Offline
        {
            return Some(crate::network_status::WAITING);
        }
        if crate::cloud_store::waiting() && crate::job_runtime::uses_cloud(job) {
            return Some("Waiting for cloud credentials — unlock in Settings → Credentials");
        }
        if job.automatic && matches!(job.task, Task::Backup { .. }) && self.scheduling_paused {
            return Some("Automatic backup waiting — scheduling is paused");
        }
        if job.task.needs_password()
            && !self.credentials.available(&job.config.repository)
            && job
                .config
                .password_file
                .as_ref()
                .is_some_and(|path| self.file_inspection.peek(path).is_none())
        {
            return Some("Checking backup password file…");
        }
        if job.automatic
            && job.task.needs_password()
            && crate::repository_access::needs_prompt_with_file(
                &job.config,
                &self.credentials,
                job.config
                    .password_file
                    .as_ref()
                    .and_then(|path| self.file_inspection.peek(path))
                    .copied()
                    .unwrap_or(false),
            )
        {
            return Some(
                "Automatic backup waiting — choose Unlock backups to restore password access",
            );
        }
        None
    }

    fn activity_wait_reason(&self, job: &Job) -> Option<&'static str> {
        if job.state == State::Queued && self.password_job.as_deref() == Some(&job.id) {
            Some("Waiting for your backup password — complete or cancel the unlock dialog")
        } else {
            self.queue_wait_reason(job)
        }
    }

    fn activity_status(&self, job: &Job) -> &'static str {
        if self.activity_wait_reason(job).is_some() {
            "Waiting"
        } else {
            job.state.label()
        }
    }

    pub fn provider_status(&self, p: &Profile) -> Option<&'static str> {
        let matches = |j: &&Job| j.provider_id == p.id && j.config == p.config;
        if self
            .runtime
            .jobs()
            .iter()
            .filter(matches)
            .any(|j| j.state == State::Running)
        {
            return Some("Running");
        }
        if self
            .runtime
            .jobs()
            .iter()
            .filter(matches)
            .any(|j| j.state == State::Queued)
        {
            return Some("Waiting");
        }
        if self.runtime.recovery_blocks(p)
            || self
                .runtime
                .jobs()
                .iter()
                .rev()
                .filter(matches)
                .find(|j| !j.task.read_only())
                .is_some_and(|j| j.state == State::Failed)
        {
            return Some("Needs attention");
        }
        None
    }

    pub fn waiting_for_cloud_unlock(&self) -> bool {
        crate::cloud_store::waiting()
            && self
                .runtime
                .jobs()
                .iter()
                .any(|job| job.state == State::Queued && crate::job_runtime::uses_cloud(job))
    }

    pub fn status(&self) -> String {
        if self.credential_task.is_some() {
            return "Updating desktop keyring…".into();
        }
        if self.password_job.is_some() {
            return "Waiting for backup password".into();
        }
        let queued = self
            .runtime
            .jobs()
            .iter()
            .filter(|j| j.state == State::Queued)
            .count();
        let running = self
            .runtime
            .jobs()
            .iter()
            .find(|j| j.state == State::Running);
        match running {
            Some(j) => format!("{} · {} · {queued} queued", j.task.label(), j.provider_name),
            None => self
                .runtime
                .jobs()
                .iter()
                .find_map(|job| {
                    self.queue_wait_reason(job)
                        .map(|reason| format!("{} · {reason} · {queued} queued", job.provider_name))
                })
                .unwrap_or_else(|| format!("{queued} storage jobs queued")),
        }
    }
    /// Keep real tool progress visible when the user navigates away from Activity.
    pub fn compact_progress_ui(&self, ui: &mut egui::Ui) {
        let Some(job) = self
            .runtime
            .jobs()
            .iter()
            .find(|job| job.state == State::Running)
        else {
            return;
        };
        let backup = matches!(job.task, Task::Backup { .. });
        if !backup && job.progress.is_none() {
            return;
        }
        let (fraction, label) = compact_progress(job.progress.as_ref(), self.binary_units, backup);
        ui.add(
            egui::ProgressBar::new(fraction.unwrap_or(0.))
                .animate(fraction.is_none())
                .desired_width(ui.available_width())
                .desired_height(5.),
        );
        let response = ui.add(egui::Label::new(egui::RichText::new(label).small()).wrap());
        response.on_hover_text(if backup {
            "Source data processed, not upload size. Totals may change during scanning. A full bar does not mean the snapshot is saved; wait for the job result."
        } else {
            "Progress reported by the storage tool. Wait for the job result to confirm completion."
        });
    }

    pub fn support_job_counts(&self) -> std::collections::BTreeMap<String, usize> {
        let mut counts = std::collections::BTreeMap::new();
        for job in self.runtime.jobs() {
            *counts.entry(job.state.label().to_string()).or_insert(0) += 1;
        }
        counts
    }
    pub fn running(&self) -> bool {
        self.runtime.running() || self.credential_task.is_some()
    }
    pub fn execution(&self) -> crate::execution::Execution {
        self.runtime.execution()
    }
    #[cfg(test)]
    pub fn request_cancel_for_quit(&mut self) {
        self.runtime.request_cancel();
    }
    pub fn running_backup(&self) -> bool {
        self.runtime
            .jobs()
            .iter()
            .any(|j| j.state == State::Running && matches!(j.task, Task::Backup { .. }))
    }
    pub fn recovery_count(&self) -> usize {
        self.runtime.recovery_count()
    }
    fn recovery_blocks(&self, p: &Profile) -> bool {
        self.runtime.recovery_blocks(p)
    }
    fn acknowledge_recovery(&mut self, id: &str) {
        self.runtime.acknowledge_recovery(id);
        self.runtime_error();
    }
    pub fn stop_outcome(&mut self, adapter_busy: bool) -> crate::job_runtime::StopOutcome {
        let outcome = self
            .runtime
            .stop_outcome(adapter_busy || self.credential_task.is_some());
        if outcome == crate::job_runtime::StopOutcome::Ready {
            self.password_job = None;
            self.password.zeroize();
        }
        self.runtime_error();
        outcome
    }
    #[cfg(test)]
    pub fn cancel_queued_for_quit(&mut self) -> bool {
        self.runtime.request_stop(true);
        self.stop_outcome(false) == crate::job_runtime::StopOutcome::Ready
    }
    pub fn active(&self) -> bool {
        self.credential_task.is_some() || self.runtime.active()
    }
    fn runtime_error(&mut self) {
        if let Some(error) = self.runtime.take_error() {
            self.error = Some(error);
        }
    }
    #[cfg(test)]
    fn save(&mut self) -> bool {
        let saved = self.runtime.save_fixture();
        self.runtime_error();
        saved
    }
    pub fn enqueue(&mut self, p: &Profile, task: Task) -> bool {
        self.enqueue_source(p, task, false)
    }
    fn enqueue_source(&mut self, p: &Profile, task: Task, automatic: bool) -> bool {
        let accepted = self.runtime.enqueue_source(p, task, automatic);
        if accepted
            && self.browser.provider == p.id
            && self.browser.config.as_ref() == Some(&p.config)
            && let Some(job) = self.runtime.jobs().last()
        {
            match &job.task {
                Task::SnapshotFiles {
                    snapshot,
                    directory,
                } => self
                    .browser
                    .backup
                    .request_folder(&job.id, snapshot, directory),
                Task::Snapshots => self.browser.backup.request_catalog(&job.id, false),
                Task::FindBackup { .. } => self.browser.backup.request_catalog(&job.id, true),
                Task::CompareSnapshots { .. } => self.browser.backup.request_comparison(&job.id),
                _ => {}
            }
        }
        self.runtime_error();
        accepted
    }
    fn browse_snapshot(
        &mut self,
        p: &Profile,
        snapshot: String,
        directory: String,
        paths: Vec<String>,
    ) {
        if self.enqueue(
            p,
            Task::SnapshotFiles {
                snapshot,
                directory,
            },
        ) {
            self.browser.backup.select_paths(paths);
        }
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
        if self.runtime.jobs().iter().any(|queued| {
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
        let wake = ctx.clone();
        let Some(job) = self.runtime.jobs().get(index) else {
            return;
        };
        let id = job.id.clone();
        self.runtime.launch(
            &id,
            password,
            &self.credentials,
            std::mem::take(&mut self.credential_retention),
            move || wake.request_repaint(),
        );
        self.runtime_error();
    }
    pub fn advance(
        &mut self,
        ctx: &egui::Context,
        profiles: &[Profile],
        schedules_paused: bool,
        execution_paused: bool,
    ) {
        self.storage_profiles.clear();
        self.storage_profiles.extend_from_slice(profiles);
        self.tick(ctx, execution_paused);
        self.schedule(profiles, schedules_paused);
    }

    fn reload_plans(&mut self, ctx: &egui::Context) {
        if self.plan_reload.is_some()
            || self.runtime.dispatch_pending()
            || self.plan_editor.draft.is_some()
            || self.plan_editor.removal.is_some()
        {
            return;
        }
        let path = self.path.with_file_name("plans.json");
        let wake = ctx.clone();
        let (tx, rx) = mpsc::channel();
        self.plan_reload = Some(rx);
        thread::spawn(move || {
            let result = crate::plans::Plans::load(&path)
                .map_err(|e| format!("Cannot reload backup plans: {e:#}"));
            let _ = tx.send(result);
            wake.request_repaint();
        });
    }
    fn poll_plan_reload(&mut self, ctx: &egui::Context) {
        let Some(rx) = &self.plan_reload else {
            return;
        };
        let result = match rx.try_recv() {
            Ok(result) => result,
            Err(mpsc::TryRecvError::Empty) => {
                ctx.request_repaint_after(std::time::Duration::from_millis(100));
                return;
            }
            Err(mpsc::TryRecvError::Disconnected) => {
                Err("Backup-plan loading stopped unexpectedly. Retry Reload saved plans.".into())
            }
        };
        self.plan_reload = None;
        match result {
            Ok(plans) => {
                self.plans = plans;
                self.plans_error = None;
            }
            Err(error) => self.plans_error = Some(error),
        }
    }

    pub fn tick(&mut self, ctx: &egui::Context, paused: bool) {
        self.poll_plan_reload(ctx);
        let files: Vec<_> = self
            .runtime
            .jobs()
            .iter()
            .filter(|job| job.state == State::Queued && job.task.needs_password())
            .filter_map(|job| job.config.password_file.clone())
            .collect();
        for path in files {
            self.file_inspection.get(path, ctx);
        }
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
                    if let Some((profile, task)) = target {
                        match self.destination_candidate(&profile, &task, parent) {
                            Ok(path) => {
                                self.destination_inspection.invalidate();
                                let expected = if matches!(task, Task::Restore { .. }) {
                                    self.destination.clone()
                                } else {
                                    self.input.clone()
                                };
                                self.destination_pending = Some((profile, task, path, expected));
                            }
                            Err(error) => self.error = Some(error.to_string()),
                        }
                    }
                }
                Ok(None) => {}
                Err(error) => self.error = Some(error),
            }
        }

        if let Some(result) = self.upload_picker.poll_multiple() {
            let target = self.upload_target.take();
            match (target, result) {
                (Some((profile, directory)), Ok(Some(paths))) => {
                    self.upload_review = Some((profile, directory, paths))
                }
                (_, Err(error)) => self.error = Some(error),
                _ => {}
            }
        }
        self.poll_temporary_copy(ctx);
        self.poll_destination(ctx);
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
        for event in self.runtime.tick(&self.plans.items) {
            match event {
                crate::job_runtime::Event::ScheduleSaved(plans) => self.plans = plans,
                crate::job_runtime::Event::PlanEdited {
                    plans,
                    entry,
                    warning,
                } => {
                    self.plans = plans;
                    self.plan_editor.saved();
                    self.completed.push(*entry);
                    if let Some(warning) = warning {
                        self.error = Some(warning);
                    }
                }
                crate::job_runtime::Event::PlanEditFailed(error) => {
                    self.plans_error = Some(format!(
                        "Scheduling paused after a plan-save failure: {error}"
                    ));
                    self.error = Some(error);
                    self.plan_editor.restore_failed_save();
                }
                crate::job_runtime::Event::Warning(error) => self.error = Some(error),
                crate::job_runtime::Event::Log(line) => {
                    self.logs.push_back(line);
                    while self.logs.len() > 100 {
                        self.logs.pop_front();
                    }
                }
                crate::job_runtime::Event::Finished {
                    job,
                    output,
                    entry,
                    persisted,
                } => {
                    if let Some(output) = output {
                        match output {
                            Output::Files { directory, items }
                                if job.provider_id == self.browser.provider
                                    && self.browser.config.as_ref() == Some(&job.config) =>
                            {
                                self.browser.history.loaded(&job.id, &directory);
                                if self.browser.directory != directory {
                                    self.browser.filter.clear();
                                }
                                self.browser.directory = directory;
                                self.browser.items = items;
                                self.browser.view_key = None;
                                self.browser.loaded = true;
                                self.browser.selected = None;
                            }
                            Output::BackupMatches {
                                query,
                                matches,
                                total,
                                snapshots,
                            } if job.provider_id == self.browser.provider
                                && self.browser.config.as_ref() == Some(&job.config)
                                && self.browser.backup.accepts_search(&job.id) =>
                            {
                                self.browser.find_result_query = Some(query);
                                self.browser.find_matches = matches;
                                self.browser.find_total = total;
                                if self.browser.backup.accepts_catalog(&job.id) {
                                    self.browser.snapshots = snapshots;
                                    self.browser.snapshots_loaded = true;
                                    self.browser.snapshot_view_key = None;
                                }
                            }
                            Output::Comparison(result)
                                if job.provider_id == self.browser.provider
                                    && self.browser.config.as_ref() == Some(&job.config)
                                    && self.browser.backup.accepts_comparison(&job.id) =>
                            {
                                self.browser.comparison.accept(result);
                            }
                            Output::Snapshots(items)
                                if job.provider_id == self.browser.provider
                                    && self.browser.config.as_ref() == Some(&job.config)
                                    && self.browser.backup.accepts_catalog(&job.id) =>
                            {
                                self.browser.snapshots = items;
                                self.browser.snapshot_view_key = None;
                                self.browser.focus_snapshots = true;
                                self.browser.snapshots_loaded = true;
                            }
                            Output::SnapshotFiles {
                                snapshot,
                                directory,
                                items,
                            } if job.provider_id == self.browser.provider
                                && self.browser.config.as_ref() == Some(&job.config) =>
                            {
                                self.browser
                                    .backup
                                    .accept_folder(&job.id, &snapshot, &directory, items);
                            }
                            _ => {}
                        }
                    }
                    if let Some(entry) = entry {
                        if self.notifications
                            && crate::error_help::should_notify(&job, self.runtime.jobs())
                        {
                            let tx = self.notification_tx.clone();
                            let ctx = ctx.clone();
                            let title = format!("Vaultbox · {}", job.state.label());
                            let body = if job.state == State::Failed {
                                format!(
                                    "{} · {}. Open Activity for guidance and recovery actions.",
                                    job.provider_name,
                                    crate::error_help::explain(&job.detail).title
                                )
                            } else {
                                format!(
                                    "{} · {}. Open Activity for details.",
                                    job.provider_name,
                                    job.task.label()
                                )
                            };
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

                        self.completed.push(*entry);
                    }
                    if persisted {
                        self.refresh_after_file_job(&job);
                    }
                }
            }
        }
        if paused
            || self.runtime.running()
            || self.credential_task.is_some()
            || self.runtime.blocked()
            || self.password_job.is_some()
        {
            return;
        }
        if let Some(index) = self
            .runtime
            .jobs()
            .iter()
            .position(|j| j.state == State::Queued && self.queue_wait_reason(j).is_none())
        {
            let job = &self.runtime.jobs()[index];
            let prompt = job.task.needs_password()
                && crate::repository_access::needs_prompt_with_file(
                    &job.config,
                    &self.credentials,
                    job.config
                        .password_file
                        .as_ref()
                        .and_then(|path| self.file_inspection.peek(path))
                        .copied()
                        .unwrap_or(false),
                );
            if prompt {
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
                ..Default::default()
            };
            self.input.clear();
            self.destination.clear();
            self.review = None;
        }
    }
    pub fn files(&mut self, ui: &mut egui::Ui, p: &Profile) {
        self.provider(p);
        let can_drop = self.upload_review.is_none()
            && !self.upload_picker.busy()
            && self.compose.is_none()
            && self.review.is_none();
        let drop_hovered = can_drop
            && ui.input(|input| {
                !input.raw.hovered_files.is_empty()
                    && input
                        .pointer
                        .hover_pos()
                        .is_some_and(|pos| ui.max_rect().contains(pos))
            });
        if self.upload_review.is_none()
            && !self.upload_picker.busy()
            && self.compose.is_none()
            && self.review.is_none()
        {
            let dropped = ui.input(|input| input.raw.dropped_files.clone());
            let over_files = ui
                .input(|input| input.pointer.hover_pos())
                .is_some_and(|pos| ui.max_rect().contains(pos));
            if over_files && !dropped.is_empty() {
                if dropped.iter().any(|file| file.path.is_none()) {
                    self.error = Some("Some dropped items have no local path. Use Choose files or Choose folders instead.".into());
                } else {
                    self.upload_review = Some((
                        p.clone(),
                        self.browser.directory.clone(),
                        dropped.into_iter().filter_map(|file| file.path).collect(),
                    ));
                }
            }
        }
        if !self.browser.loaded && !self.browser.requested && !self.runtime.blocked() {
            self.browser.requested = true;
            if !self.runtime.jobs().iter().any(|job| {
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
        if self.runtime.blocked() {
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
                "Live files"
            } else {
                "Provider files · Vaultbox encryption not enabled"
            });
        });
        let pending = self
            .runtime
            .jobs()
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
        let incomplete = self
            .runtime
            .jobs()
            .iter()
            .rev()
            .find(|job| {
                job.provider_id == p.id
                    && job.config == p.config
                    && matches!(job.task, Task::List { .. })
            })
            .filter(|job| {
                pending.is_none()
                    && matches!(
                        job.state,
                        State::Failed | State::Cancelled | State::Interrupted
                    )
            })
            .map(|job| {
                let Task::List { directory } = &job.task else {
                    unreachable!()
                };
                (job.state, directory.clone(), job.detail.clone())
            });
        if let Some((id, state, directory)) = &pending {
            self.browser.selected = None;
            ui.horizontal_wrapped(|ui| {
                if *state == State::Running {
                    ui.spinner();
                }
                ui.label(if *state == State::Queued {
                    format!("Waiting to load /{directory}…")
                } else if self.browser.loaded && directory == &self.browser.directory {
                    format!("Refreshing /{directory}…")
                } else {
                    format!("Connecting and loading /{directory}…")
                });
                if ui.button("Cancel loading").clicked() {
                    self.cancel_job(id);
                }
            });
            ui.weak("You can use other pages while this folder loads.");
        }
        if let Some((state, directory, detail)) = &incomplete {
            egui::Frame::group(ui.style())
                .inner_margin(12.)
                .show(ui, |ui| {
                    ui.strong(match state {
                        State::Cancelled => "Folder loading cancelled",
                        State::Interrupted => "Folder loading was interrupted",
                        _ => "Could not load folder",
                    });
                    ui.label(format!("Requested folder: /{directory}"));
                    if ui
                        .add_enabled(!self.runtime.blocked(), egui::Button::new("Retry folder"))
                        .clicked()
                    {
                        self.enqueue(
                            p,
                            Task::List {
                                directory: directory.clone(),
                            },
                        );
                    }
                    if *state != State::Cancelled
                        && let Some(destination) =
                            crate::error_help::show(ui, detail, *state == State::Failed)
                    {
                        self.error_destination = Some(destination);
                    }
                });
        }
        if self.browser.loaded && (pending.is_some() || incomplete.is_some()) {
            ui.weak(format!(
                "Showing previously loaded contents of /{}. They may be out of date.",
                self.browser.directory
            ));
        }
        let mut navigate = None;
        let back_key = ui.is_enabled()
            && pending.is_none()
            && ui.input_mut(|i| i.consume_key(egui::Modifiers::ALT, egui::Key::ArrowLeft));
        let forward_key = ui.is_enabled()
            && pending.is_none()
            && ui.input_mut(|i| i.consume_key(egui::Modifiers::ALT, egui::Key::ArrowRight));
        let mut history_requested = false;
        ui.horizontal_wrapped(|ui| {
            for (forward, label, shortcut) in
                [(false, "Back", "Alt+Left"), (true, "Forward", "Alt+Right")]
            {
                let target = self.browser.history.target(forward);
                let clicked = ui
                    .add_enabled(
                        pending.is_none() && target.is_some(),
                        egui::Button::new(label),
                    )
                    .on_hover_text(shortcut)
                    .clicked();
                if !history_requested
                    && (clicked || if forward { forward_key } else { back_key })
                    && let Some((index, directory)) = target
                    && self.enqueue(p, Task::List { directory })
                    && let Some(job) = self.runtime.jobs().last()
                {
                    self.browser.history.requested(job.id.clone(), index);
                    history_requested = true;
                }
            }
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
                    egui::Button::new("Up"),
                )
                .on_hover_text("Open the parent folder")
                .clicked()
            {
                self.enqueue(
                    p,
                    Task::List {
                        directory: operations::parent(&self.browser.directory),
                    },
                );
            }
            ui.separator();
            ui.add_enabled_ui(pending.is_none(), |ui| {
                if ui
                    .selectable_label(self.browser.directory.is_empty(), &p.config.name)
                    .on_hover_text("All files in this storage")
                    .clicked()
                {
                    navigate = Some(String::new());
                }
                let mut path = String::new();
                for segment in self.browser.directory.split('/').filter(|s| !s.is_empty()) {
                    if !path.is_empty() {
                        path.push('/');
                    }
                    path.push_str(segment);
                    ui.weak("/");
                    if ui
                        .selectable_label(path == self.browser.directory, segment)
                        .on_hover_text(format!("/{path}"))
                        .clicked()
                    {
                        navigate = Some(path.clone());
                    }
                }
            });
            if ui
                .small_button("Copy path")
                .on_hover_text("Copy the full remote path")
                .clicked()
            {
                let remote = if p.config.vault_enabled {
                    &p.config.vault_remote
                } else {
                    &p.config.quota_remote
                };
                ui.output_mut(|output| {
                    output.copied_text = format!(
                        "{}{separator}{}",
                        remote,
                        self.browser.directory,
                        separator = if remote.ends_with(':')
                            || remote.ends_with('/')
                            || self.browser.directory.is_empty()
                        {
                            ""
                        } else {
                            "/"
                        }
                    )
                });
            }
        });
        if let Some(directory) = navigate {
            self.enqueue(p, Task::List { directory });
        }
        ui.add_space(6.);
        let compact_toolbar = ui.available_width() < 820.;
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
                    pending.is_none() && !self.upload_picker.busy() && self.upload_review.is_none(),
                    egui::Button::new(
                        egui::RichText::new("Upload files…")
                            .color(crate::theme::contrast(ui.visuals().selection.bg_fill)),
                    )
                    .fill(ui.visuals().selection.bg_fill),
                )
                .clicked()
            {
                self.upload_target = Some((p.clone(), self.browser.directory.clone()));
                self.upload_picker.open_upload(ui.ctx(), false);
            }
            if ui
                .add_enabled(
                    pending.is_none() && !self.upload_picker.busy() && self.upload_review.is_none(),
                    egui::Button::new("Upload folders…"),
                )
                .clicked()
            {
                self.upload_target = Some((p.clone(), self.browser.directory.clone()));
                self.upload_picker.open_upload(ui.ctx(), true);
            }

            if compact_toolbar {
                ui.end_row();
            }
            if compact_toolbar {
                self.file_filters(ui, &p.id, true);
            } else {
                ui.add_space(
                    (ui.available_rect_before_wrap().width()
                        - 440.
                        - ui.spacing().item_spacing.x * 2.)
                        .max(0.),
                );
                ui.allocate_ui_with_layout(
                    egui::vec2(440., 0.),
                    egui::Layout::left_to_right(egui::Align::Center).with_main_wrap(true),
                    |ui| {
                        self.file_filters(ui, &p.id, false);
                    },
                );
            }
        });
        if drop_hovered {
            ui.label(
                egui::RichText::new(
                    "Drop to review uploads · Files and folders are copied only after you confirm",
                )
                .small()
                .strong()
                .color(ui.visuals().selection.stroke.color),
            );
        } else {
            ui.small("Drop local files or folders here to review an upload. Track progress and cancel in Activity.");
        }
        let key = (self.browser.filter.clone(), self.browser.order);
        if self.browser.view_key.as_ref() != Some(&key) {
            self.browser.visible = visible_files(&self.browser.items, &key.0, key.1);
            self.browser.view_key = Some(key);
        }
        if self.browser.selected.as_ref().is_some_and(|selected| {
            !self
                .browser
                .visible
                .iter()
                .any(|&i| self.browser.items[i].path == selected.path)
        }) {
            self.browser.selected = None;
        }
        let visible = &self.browser.visible;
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
        let compact_files = width < 560.;
        let widths = if compact_files {
            [width * 0.72, 0., width * 0.28, 0.]
        } else {
            [width * 0.46, width * 0.1, width * 0.16, width * 0.28]
        };
        let height = ui.spacing().interact_size.y.max(38.);
        let mut open = None;
        if !self.browser.items.is_empty() {
            ui.separator();
            ui.horizontal(|ui| {
                for (label, width) in ["Name", "Kind", "Size", "Modified"]
                    .into_iter()
                    .zip(widths)
                    .filter(|(_, width)| *width > 0.)
                {
                    file_cell(
                        ui,
                        [width, height],
                        egui::Label::new(egui::RichText::new(label).strong()).truncate(),
                    );
                }
            });
            egui::ScrollArea::vertical()
                // File clicks select rows; dragging the content must not steal
                // a click arriving from the action bar below. Wheel/scrollbar scrolling remains available.
                .drag_to_scroll(false)
                .id_salt((
                    "remote-files",
                    &self.browser.provider,
                    &self.browser.directory,
                    &self.browser.filter,
                    self.browser.order as u8,
                ))
                .max_height((ui.available_height() - 180.).clamp(80., 560.))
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
                                if (response.double_clicked()
                                    || (response.has_focus()
                                        && ui.input(|i| i.key_pressed(egui::Key::Enter))))
                                    && item.is_dir
                                {
                                    open =
                                        operations::child(&self.browser.directory, &item.path).ok();
                                }
                                if !compact_files {
                                    file_cell(
                                        ui,
                                        [widths[1], height],
                                        egui::Label::new(if item.is_dir {
                                            "Folder"
                                        } else {
                                            "File"
                                        })
                                        .truncate(),
                                    );
                                }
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
                                if !compact_files {
                                    file_cell(
                                        ui,
                                        [widths[3], height],
                                        egui::Label::new(
                                            crate::file_time::display(&item.mod_time).0,
                                        )
                                        .truncate(),
                                    )
                                    .on_hover_text(crate::file_time::display(&item.mod_time).1);
                                }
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
                    } else if incomplete.is_some() {
                        "Folder contents could not be confirmed"
                    } else if self.runtime.blocked() {
                        "Folder browsing is unavailable"
                    } else if self.browser.loaded {
                        "No files yet"
                    } else {
                        "Folder contents have not been loaded. Select Refresh folder."
                    });
                    if self.browser.loaded
                        && pending.is_none()
                        && incomplete.is_none()
                        && !self.runtime.blocked()
                    {
                        ui.label("Upload files or folders using the buttons above, or drop them into this pane.");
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
        ui.push_id(("file-selection-actions", &p.id), |ui| {
            ui.add_enabled_ui(pending.is_none(), |ui| self.file_actions(ui, p));
        });
        ui.add_space(12.);
        ui.collapsing("Storage tools and details", |ui| {
            ui.small("File browsing uses your configured rclone remote.");
            if ui.add_enabled(pending.is_none(), egui::Button::new("Vaultbox trash")).clicked() {
                self.enqueue(p, Task::List { directory: ".vaultbox-trash".into() });
            }
            self.storage_analysis(ui, p);
            ui.small("Folder moves may complete partially if interrupted. Refresh to see completed changes. Trash still uses your provider's quota.");
        });
        if drop_hovered {
            ui.painter().rect_stroke(
                ui.min_rect().expand(12.),
                8.,
                egui::Stroke::new(2_f32, ui.visuals().selection.stroke.color),
            );
        }
    }

    fn file_filters(&mut self, ui: &mut egui::Ui, provider: &str, compact: bool) {
        let search_id = ui.make_persistent_id(("file-search", provider));
        let focus_search = crate::design::search_shortcuts(ui, search_id, &mut self.browser.filter);
        let width = if compact {
            (ui.available_width() * 0.45).clamp(80., 180.)
        } else {
            200.
        };
        let search = ui
            .add(
                egui::TextEdit::singleline(&mut self.browser.filter)
                    .id(search_id)
                    .hint_text("Filter this folder")
                    .desired_width(width)
                    .margin(egui::vec2(8., 7.)),
            )
            .on_hover_text(
                "Filter filenames in this folder only. Ctrl+F to focus; Escape to clear.",
            );
        if focus_search {
            search.request_focus();
            search.scroll_to_me(Some(egui::Align::Center));
        }
        if ui
            .add_enabled(
                !self.browser.filter.is_empty(),
                egui::Button::new("Clear filter"),
            )
            .clicked()
        {
            self.browser.filter.clear();
        }
        egui::ComboBox::from_id_salt("file-order")
            .width(130.)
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
    }

    fn file_actions(&mut self, ui: &mut egui::Ui, p: &Profile) {
        let selected = self.browser.selected.clone();
        ui.separator();
        let title = selected
            .as_ref()
            .map(|item| format!("1 selected · {}", item.name))
            .unwrap_or_else(|| "No selection · Select a file or folder".into());
        let detail = selected
            .as_ref()
            .map(|item| {
                let size = if item.is_dir {
                    "Folder".into()
                } else {
                    vaultbox::capacity::format_bytes(
                        u64::try_from(item.size).ok(),
                        self.binary_units,
                    )
                };
                if item.mod_time.is_empty() {
                    size
                } else {
                    format!(
                        "{size} · Modified: {}",
                        crate::file_time::display(&item.mod_time).0
                    )
                }
            })
            .unwrap_or_else(|| "Double-click a folder to open it. Changes require review.".into());
        let timestamp_detail = selected
            .as_ref()
            .map(|item| crate::file_time::display(&item.mod_time).1)
            .unwrap_or_default();
        ui.add(egui::Label::new(egui::RichText::new(&title).strong()).truncate())
            .on_hover_text(format!("{title}\n{detail}\n{timestamp_detail}"));
        if ui.available_width() >= 600. {
            ui.add(egui::Label::new(egui::RichText::new(&detail).small()).truncate())
                .on_hover_text(format!("{detail}\n{timestamp_detail}"));
        }
        let path = selected
            .as_ref()
            .and_then(|item| operations::child(&self.browser.directory, &item.path).ok());
        let mut temporary_copy = false;
        let mut rename = false;
        let mut trash = false;
        let (open, download, clear) = ui
            .horizontal_wrapped(|ui| {
                let open = ui
                    .add_enabled(
                        path.is_some() && selected.as_ref().is_some_and(|i| i.is_dir),
                        egui::Button::new("Open folder"),
                    )
                    .clicked();
                let download = ui
                    .add_enabled(path.is_some(), egui::Button::new("Download…"))
                    .clicked();
                temporary_copy = ui
                    .add_enabled(
                        path.is_some()
                            && selected.as_ref().is_some_and(|item| !item.is_dir)
                            && self.temporary_copies.pending.is_none(),
                        egui::Button::new("Open temporary copy…"),
                    )
                    .clicked();
                if ui.button("Temporary copies…").clicked() {
                    self.temporary_copies.visible = true;
                }
                ui.add_enabled_ui(path.is_some(), |ui| {
                    ui.menu_button("More actions", |ui| {
                        if ui.button("Move / rename…").clicked() {
                            rename = true;
                            ui.close_menu();
                        }
                        if ui.button("Move to trash…").clicked() {
                            trash = true;
                            ui.close_menu();
                        }
                    });
                });
                let clear = ui
                    .add_enabled(selected.is_some(), egui::Button::new("Clear selection"))
                    .clicked();
                (open, download, clear)
            })
            .inner;
        if clear {
            self.browser.selected = None;
        }
        if let (Some(item), Some(path)) = (selected, path) {
            if temporary_copy {
                self.temporary_copies.request = Some((p.clone(), path.clone()));
                self.temporary_copies.visible = true;
            }
            if open {
                self.enqueue(
                    p,
                    Task::List {
                        directory: path.clone(),
                    },
                );
            }
            if download {
                self.compose(
                    p,
                    Task::Download {
                        path: path.clone(),
                        destination: PathBuf::from(&self.destination),
                        is_dir: item.is_dir,
                    },
                );
            }
            if rename {
                self.compose(
                    p,
                    Task::Rename {
                        source: path.clone(),
                        destination: self.destination.clone(),
                        is_dir: item.is_dir,
                    },
                );
            }
            if trash {
                self.review(
                    p,
                    Task::Trash {
                        source: path,
                        destination: format!(".vaultbox-trash/{}/{}", jobs::id(), item.name),
                        is_dir: item.is_dir,
                    },
                );
            }
        }
    }

    pub fn has_drafts(&self) -> bool {
        self.temporary_copies.request.is_some()
            || self.temporary_copies.pending.is_some()
            || self.second_destination.is_some()
            || self.upload_review.is_some()
            || self.upload_picker.busy()
            || self.password_job.is_some()
            || self.plan_editor.draft.is_some()
            || self.plan_editor.removal.is_some()
            || self.review.is_some()
            || self.recovery_apply.is_some()
            || self.compose.is_some()
    }
    fn commit_plans(
        &mut self,
        next: crate::plans::Plans,
        action: plan_editor::Action,
        plan: &crate::plans::Plan,
    ) -> bool {
        if self.runtime.dispatch_pending() || self.plan_reload.is_some() {
            self.error = Some(
                "Backup plans are being saved. Wait for it to finish before saving plan changes."
                    .into(),
            );
            return false;
        }
        if self.runtime.blocked() || self.plans_error.is_some() {
            return false;
        }
        let entry = history::Entry {
            time: history::now(),
            provider_id: plan.provider_id.clone(),
            provider_name: plan.config.name.clone(),
            action: action.label().into(),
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
        if !self.runtime.edit_plans(next, entry) {
            self.error =
                Some("Wait for the current operation to finish before saving plan changes.".into());
            return false;
        }
        self.plan_editor.submitted(action, plan.clone());
        true
    }
    fn plan_readiness(
        &self,
        plan: &crate::plans::Plan,
        profile: &Profile,
        paused: bool,
    ) -> crate::scheduling::Readiness {
        if self.plan_reload.is_some() {
            return crate::scheduling::Readiness::LoadingPlans;
        }
        crate::scheduling::readiness(
            plan,
            Some(profile),
            &self.runtime,
            &self.credentials,
            paused,
            self.plans_error.is_some(),
        )
    }
    pub fn schedule(&mut self, profiles: &[Profile], paused: bool) {
        self.scheduling_paused = paused;
        if self.plan_reload.is_some()
            || self.plans_error.is_some()
            || self.plan_editor.draft.is_some()
            || self.plan_editor.removal.is_some()
        {
            return;
        }
        if let Err(error) = crate::scheduling::dispatch_due(
            &self.plans,
            &self.path.with_file_name("plans.json"),
            profiles,
            &mut self.runtime,
            &self.credentials,
            paused,
            history::now(),
        ) {
            self.plans_error = Some(format!("{error:#}"));
        }
        self.runtime_error();
    }
    pub fn review_computer_plan(&mut self, plan: crate::plans::Plan) {
        if self.runtime.dispatch_pending() || self.plan_reload.is_some() {
            self.error = Some("Wait for backup plans to be saved before editing plans.".into());
            return;
        }
        match plan_folder_text(&plan.folders) {
            Ok(text) => {
                self.plan_editor.begin(plan, true, text);
            }
            Err(e) => self.error = Some(e.to_string()),
        }
    }
    pub fn plans(&mut self, ui: &mut egui::Ui, p: &Profile, folders: &[PathBuf]) {
        if self.plan_reload.is_some() {
            ui.heading("Backup plans");
            ui.spinner();
            ui.label("Loading saved plans… Scheduling will resume when loading finishes.");
            return;
        }
        if self.runtime.dispatch_pending() {
            ui.heading("Backup plans");
            ui.spinner();
            ui.label("Saving backup plans… Plan controls will be available when saving finishes.");
            return;
        }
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
                self.plan_editor.draft.is_none()
                    && self.plan_editor.removal.is_none()
                    && !self.runtime.dispatch_pending(),
                egui::Button::new("Reload saved plans"),
            )
            .clicked()
        {
            self.reload_plans(ui.ctx());
        }
        if let Some(error) = &self.plans_error {
            ui.colored_label(ui.visuals().error_fg_color, error);
            return;
        }
        ui.collapsing("Create a backup plan", |ui| {
            ui.label("New plans start with automatic backups off and a 24-hour interval. Edit the plan to review its schedule and enable it.");
            if folders.is_empty() { ui.label("Choose source folders above before creating a plan."); }
            ui.horizontal_wrapped(|ui| {
                ui.add(
                    egui::TextEdit::singleline(&mut self.plan_name)
                        .hint_text("Plan name, for example Documents"),
                );
                if ui
                    .add_enabled(
                        !self.runtime.blocked()
                            && !folders.is_empty()
                            && !self.plan_name.trim().is_empty(),
                        egui::Button::new("Create from selected folders"),
                    )
                    .clicked()
                {
                    let mut plan = crate::plans::Plan {
                        computer: None,
wait_for_network: true, conditions: Default::default(),
                        source_mounts: None,
                        id: jobs::id(),
                        name: self.plan_name.trim().into(),
                        provider_id: p.id.clone(),
                        config: p.config.clone(),
                        folders: folders.to_vec(),
                        interval_hours: 24,
                        enabled: false,
                        next_due: 0,
                        automatic_retention: None,
            hooks: Default::default(),
                        retention: crate::plans::Retention::default(),
                    };
                    plan.advance(history::now());
                    match plan.validate() {
                        Ok(()) => {
                            let mut next = self.plans.clone();
                            next.items.push(plan.clone());
                            if self.commit_plans(next, plan_editor::Action::Create, &plan) {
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
            ui.push_id(&plan.id, |ui| egui::Frame::group(ui.style()).inner_margin(14.).show(ui,|ui|{
                ui.set_min_width(ui.available_width());
                ui.heading(&plan.name);
                if plan.computer.is_some() { ui.label("Computer setup · fresh recovery inventory on every run"); }
                if let crate::plan_monitor::Status::Attention(reason) = self.runtime.plan_status(&plan) {
                    ui.colored_label(ui.visuals().warn_fg_color, reason);
                }
                let same = plan.config == p.config;
                let latest = self.runtime.jobs().iter().rev().find(|job|
                    job.provider_id == p.id && matches!(&job.task, Task::Backup { tag: Some(tag), .. } if tag == &plan.tag()));
                let pending = self.runtime.jobs().iter().any(|job| job.provider_id == p.id && job.state.unfinished()
                    && matches!(&job.task, Task::Backup { tag: Some(tag), .. } if tag == &plan.tag()));
                let readiness = self.plan_readiness(&plan, p, self.scheduling_paused);
                ui.strong(readiness.schedule_label(&plan));
                if readiness.warning() {
                    ui.colored_label(ui.visuals().warn_fg_color, readiness.explanation());
                } else if readiness != crate::scheduling::Readiness::Ready {
                    ui.label(readiness.explanation());
                }
                ui.small(format!("{} source {}", plan.folders.len(), if plan.folders.len() == 1 { "folder" } else { "folders" }));
                if let Some(job) = latest {
                    ui.horizontal_wrapped(|ui| {
                        ui.label("Latest backup");
                        crate::activity_ui::badge(ui, job.state.label());
                        ui.label(history::local_timestamp(job.finished.or(job.started).unwrap_or(job.created)));
                        ui.weak(if job.automatic { "Automatic" } else { "Manual" });
                    });
                    if !job.detail.is_empty() {
                        ui.collapsing("Backup result details", |ui| { ui.label(&job.detail); });
                    }
                } else { ui.small("No backup for this plan in the retained job history."); }
                if !same {ui.colored_label(ui.visuals().warn_fg_color,"Provider configuration changed. Review and create a new plan before running this one.");}
                if !plan.enabled { ui.small("Run now performs one backup. Enable scheduled backups in Edit plan for recurring protection."); }
                if plan.hooks.enabled() {ui.small("Trusted backup scripts configured. Review paths, authorization and failure rules in Edit plan.");}
                if let Some(authorization) = &plan.automatic_retention {
                    ui.small(if authorization.prune { "Automatic retention: expire older snapshots and reclaim space after successful plan backups." } else { "Automatic retention: expire older snapshots after successful plan backups; prune remains manual." });
                }
                ui.add_space(8.);
                ui.horizontal_wrapped(|ui|{
                    if ui.add_enabled(same && !self.runtime.blocked() && !pending,egui::Button::new(if self.runtime.condition_wait(&plan.conditions, &plan.config).is_some() { "Run anyway" } else { "Run now" })).on_hover_text("One manual run ignores power and metered preferences; bandwidth limits and drive/restore safeguards still apply").clicked(){self.enqueue(p,plan.task());}
                    if ui.add_enabled(same && !self.runtime.blocked(),egui::Button::new("Edit plan…")).clicked(){match plan_folder_text(&plan.folders) { Ok(text) => { self.plan_editor.begin(plan.clone(), false, text); }, Err(error) => self.error=Some(error.to_string()) }}
                    ui.menu_button("More", |ui| {
                        if ui.add_enabled(same && !self.runtime.blocked() && self.second_destination.is_none(), egui::Button::new("Add a second backup destination…")).clicked() {
                            self.exclude_inspection.invalidate();
                            self.second_destination = Some(second_destination::Draft::new(plan.clone()));
                            ui.close_menu();
                        }
                        if ui.add_enabled(same && !self.runtime.blocked(),egui::Button::new("Preview retention")).clicked(){self.enqueue(p,Task::RetentionPreview {tag:plan.tag(),policy:plan.retention.clone()});ui.close_menu();}
                        if ui.add_enabled(!self.runtime.blocked(),egui::Button::new("Remove plan…")).clicked(){self.plan_editor.remove(plan.clone());ui.close_menu();}
                    });
                });
                ui.collapsing("Source folders and scheduling details", |ui| {
                    for folder in &plan.folders { ui.label(folder.display().to_string()); }
                    if readiness == crate::scheduling::Readiness::Ready { ui.label(readiness.explanation()); }
                    if plan.wait_for_network && crate::network_status::config_uses_network(&plan.config) {
                        ui.small(match self.runtime.network_state() {
                            crate::network_status::State::Available => "Network interface available; provider reachability is checked when the backup runs.",
                            crate::network_status::State::Offline => "No active network interface detected. Reconnecting releases waiting automatic backups.",
                            crate::network_status::State::Unknown => "Network status is unknown. Repository access will be checked when the backup runs.",
                        });
                    }
                    if let Some(guards) = &plan.source_mounts {
                        ui.small("Source-drive protection enabled");
                        if let Some(problem) = self.runtime.source_problem(guards) { ui.label(problem); }
                    } else { ui.small("Source-drive protection is not configured. Use Edit plan to remember connected drives."); }
                });
            }));
            ui.add_space(8.);
        }
    }
    fn storage_analysis(&mut self, ui: &mut egui::Ui, p: &Profile) {
        ui.label("Recursively count files and their logical size in the current folder. Large scans may take time and use provider API requests. Cancel from Jobs & transfers.");
        let pending = self.runtime.jobs().iter().any(|job| {
            job.provider_id == p.id && job.config == p.config && job.state.unfinished()
                && matches!(&job.task, Task::Analyze { directory, .. } if directory == &self.browser.directory)
        });
        ui.horizontal_wrapped(|ui| {
            for (label, detailed) in [
                ("Analyze this folder", false),
                ("Analyze folders and largest files", true),
            ] {
                if ui
                    .add_enabled(
                        !self.runtime.blocked() && !pending,
                        egui::Button::new(label),
                    )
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
        analysis_results(ui, self.runtime.jobs().iter().rev().filter(|job| {
            job.provider_id == p.id && job.config == p.config
                && matches!(&job.task, Task::Analyze { directory, .. } if directory == &self.browser.directory)
        }));
    }

    pub fn integrity_checks(&mut self, ui: &mut egui::Ui, profile: &Profile) {
        ui.heading("Repository integrity");
        ui.label("Check repository structure or download and verify all stored backup data.");
        let pending = self.runtime.jobs().iter().any(|job| {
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
                    .add_enabled(
                        !self.runtime.blocked() && !pending,
                        egui::Button::new(button),
                    )
                    .clicked()
                {
                    self.enqueue(profile, Task::Check { read_data });
                }
                let latest = self.runtime.jobs().iter().rev().find(|job| {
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
        let pending = self.runtime.jobs().iter().any(|job| {
            job.provider_id == profile.id
                && job.config == profile.config
                && job.state.unfinished()
                && matches!(job.task, Task::RepositoryStats)
        });
        if ui
            .add_enabled(
                !self.runtime.blocked() && !pending,
                egui::Button::new("Analyze backup repository"),
            )
            .clicked()
        {
            self.enqueue(profile, Task::RepositoryStats);
        }
        analysis_results(
            ui,
            self.runtime.jobs().iter().rev().filter(|job| {
                job.provider_id == profile.id
                    && job.config == profile.config
                    && matches!(job.task, Task::RepositoryStats)
            }),
        );
    }

    pub fn take_restore_folder(&mut self) -> Option<PathBuf> {
        self.browser.open_restore_folder.take()
    }

    pub fn rehearsal_active(&self) -> bool {
        self.browser.restore_test
    }
    pub fn finish_rehearsal_guide(&mut self) {
        self.browser.restore_test = false;
        self.browser.focus_rehearsal = false;
    }
    pub fn start_rehearsal(&mut self, p: &Profile) {
        self.provider(p);
        self.browser.restore_test = true;
        self.browser.focus_rehearsal = true;
        self.browser.computer_only = false;
        self.browser.backup.entire(false);
        self.browser.backup.clear_paths();
        self.browser.focus_snapshots = false;
    }
    pub fn recovery_copies(&mut self, ui: &mut egui::Ui, p: &Profile) {
        let revision = format!(
            "{}:{:?}:{}",
            self.runtime.jobs().len(),
            self.runtime.jobs().last().map(|j| (&j.id, j.state)),
            self.runtime
                .jobs()
                .iter()
                .filter(|j| j.state.unfinished())
                .count()
        );
        if let Some(task) = self.recovery_copies.show(
            ui,
            self.runtime.active() || self.runtime.blocked() || self.has_drafts(),
            self.binary_units,
            revision,
        ) {
            self.review(p, task);
        }
    }
    fn restore_test(&mut self, ui: &mut egui::Ui, p: &Profile) {
        ui.checkbox(
            &mut self.browser.restore_test,
            "Guide me through a restore test",
        );
        if !self.browser.restore_test {
            return;
        }
        let guide = egui::Frame::group(ui.style()).inner_margin(12.).show(ui, |ui| {
            ui.heading("Check my backup");
            ui.label("Recover one familiar file safely, then check that it opens as expected.");
            ui.label("Readiness checks run before copying: repository access with your supplied credential, exact file availability, and destination space. Choose one regular file no larger than 100 MiB. No current settings are applied or replaced.");
            ui.strong("1. Choose a saved file");
            ui.label("Load saved backups below, select a snapshot and browse to a familiar small file.");
            ui.strong("2. Recover and verify");
            ui.label("Select the file and choose Review backup check. Vaultbox checks access and space, then restores and verifies it in a unique private temporary folder.");
            ui.strong("3. Confirm the result");
            ui.label("Open the recovered file in your usual app. If its contents look right, record your confirmation below. Test files remain until you remove them.");
            let latest = crate::backup_health::latest_rehearsal(self.runtime.jobs(), p).or_else(|| self.runtime.jobs().iter().filter(|j| j.provider_id == p.id && j.config == p.config && j.task.restored_selection().is_some()).max_by_key(|j| j.finished.or(j.started).unwrap_or(j.created))).cloned();
            if let Some(job) = latest {
                ui.separator();
                ui.label(format!("Latest restore: {}", job.state.label()));
                if matches!(job.task, Task::RehearseRestore { .. }) {
                    ui.label(&job.detail);
                    if job.state == State::Succeeded { ui.strong(if job.restore_confirmed.is_some() { "Recovery verified · contents confirmed by you" } else { "Recovery verified · please confirm the contents" }); }
                }
                if let Some((snapshot, paths, destination)) = job.task.restored_selection() {
                    ui.label(format!("Snapshot: {snapshot}"));
                    ui.label(format!("Destination: {}", destination.display()));
                    ui.small(if matches!(job.task, Task::RehearseRestore { .. }) { "Original paths are preserved under files/ inside this private test folder." } else { "Original snapshot paths are preserved inside this folder." });
                    ui.collapsing("Restored selection", |ui| {
                        if paths.is_empty() { ui.label("Entire snapshot"); }
                        for path in paths { ui.label(path); }
                    });
                    if ui.button("Open restored folder").clicked() {
                        self.browser.open_restore_folder = Some(destination.to_path_buf());
                    }
                    if ui.button("Copy destination path").clicked() { ui.output_mut(|o| o.copied_text = destination.display().to_string()); }
                }
                if let Some(confirmed) = job.restore_confirmed.filter(|_| job.state == State::Succeeded) {
                    ui.label(format!("You confirmed the contents on {}", history::local_timestamp(confirmed)));
                    if self.browser.restore_checked.as_deref() == Some(&job.id) { self.browser.restore_checked = None; }
                } else if job.state == State::Succeeded {
                    let pending = self.runtime.review_pending(&job.id);
                    if pending { ui.label("Saving your restore confirmation…"); }
                    let mut checked = self.browser.restore_checked.as_deref() == Some(&job.id);
                    if ui.add_enabled(!pending, egui::Checkbox::new(&mut checked, "I opened the restored file and its contents look correct")).changed() {
                        self.browser.restore_checked = checked.then(|| job.id.clone());
                    }
                    if ui.add_enabled(checked && !self.runtime.active() && !self.runtime.blocked(), egui::Button::new("Record my restore test")).clicked() {
                        if !self.runtime.confirm_restore(&job.id, p) {
                            self.error = Some("Could not record the restore test. Wait for active jobs to finish and check Activity for storage errors.".into());
                        }
                        self.runtime_error();
                    }
                } else {
                    ui.label("Confirmation is available only after a successful restore. Failed or interrupted output may be incomplete; use a new destination when retrying.");
                }
            } else { ui.label("No restore recorded for this setup yet."); }
            ui.small("Your confirmation applies only to this restore. It is retained with the job history, does not verify every snapshot, and does not replace repository integrity checks.");
        });
        if std::mem::take(&mut self.browser.focus_rehearsal) {
            guide.response.scroll_to_me(Some(egui::Align::Min));
        }
        ui.add_space(10.);
    }

    fn find_backup_files(&mut self, ui: &mut egui::Ui, p: &Profile) {
        ui.collapsing("Find a file across saved backups", |ui| {
            ui.label("Search filenames in this repository, including older versions. No persistent search index is created.");
            let job = self.runtime.jobs().iter().rev().find(|j| j.provider_id == p.id && j.config == p.config && matches!(j.task, Task::FindBackup { .. })).cloned();
            let pending = job.as_ref().is_some_and(|j| j.state.unfinished());
            ui.horizontal_wrapped(|ui| {
                ui.add(egui::TextEdit::singleline(&mut self.browser.find_query).hint_text("Part of a filename, e.g. report or inventory.json").desired_width(340.));
                let query = self.browser.find_query.trim();
                let valid = (2..=200).contains(&query.chars().count()) && !query.chars().any(|c| c.is_control() || c == '/');
                if ui.add_enabled(!pending && valid, egui::Button::new("Search backup files")).clicked() {
                    let query = query.to_owned();
                    if self.enqueue(p, Task::FindBackup { query }) {
                        self.browser.find_matches.clear(); self.browser.find_result_query = None;
                    }
                }
            });
            ui.small("Case-insensitive filename text, not file contents. Scans may take time; existing restic environment filters still apply. Cancel from Activity.");
            if let Some(job) = &job {
                if pending { ui.label(if job.state == State::Running { "Searching backup history…" } else { "Search queued or waiting for access. See Activity for details." }); }
                else if matches!(job.state, State::Failed | State::Cancelled | State::Interrupted) {
                    ui.colored_label(ui.visuals().warn_fg_color, "Search did not complete. Review Activity or search again; this does not mean the file is absent.");
                }
            }
            if let Some(query) = &self.browser.find_result_query {
                ui.label(format!("{} matches for ‘{}’ · Showing {}", self.browser.find_total, query, self.browser.find_matches.len()));
                if self.browser.find_total > self.browser.find_matches.len() { ui.small("Only the first 1,000 matches are shown. Refine the filename to narrow the search."); }
            }
            let mut selected = None;
            egui::ScrollArea::vertical().id_salt("backup-filename-results").max_height(260.).show_rows(ui, ui.text_style_height(&egui::TextStyle::Body) + ui.spacing().interact_size.y + 2. * ui.spacing().item_spacing.y, self.browser.find_matches.len(), |ui, range| {
                for item in &self.browser.find_matches[range] {
                    ui.push_id((&item.snapshot, &item.item.path), |ui| {
                        ui.add(egui::Label::new(&item.item.path).truncate()).on_hover_text(&item.item.path);
                        ui.horizontal(|ui| {
                            if ui.add_enabled(!pending, egui::Button::new("Select for restore")).clicked() { selected = Some(item.clone()); }
                            let date = self.browser.snapshots.iter().find(|s| s.id == item.snapshot).map(|s| crate::design::timestamp(&s.time)).unwrap_or_else(|| "Snapshot date unavailable".into());
                            let detail = format!("{} · {} · {}", date, &item.snapshot[..8], snapshot_item_description(&item.item, self.binary_units));
                            ui.add(egui::Label::new(egui::RichText::new(&detail).small()).truncate()).on_hover_text(detail);
                        });
                    });
                }
            });
            if let Some(found) = selected {
                let directory = PathBuf::from(&found.item.path).parent().and_then(|p| p.to_str()).unwrap_or("/").to_owned();
                self.browse_snapshot(p, found.snapshot, directory, vec![found.item.path]);
            }
        });
    }

    fn compare_snapshots(&mut self, ui: &mut egui::Ui, p: &Profile) {
        ui.collapsing("What changed between backups?", |ui| {
            let job = self.runtime.jobs().iter().rev().find(|j| j.provider_id == p.id
                && j.config == p.config && matches!(j.task, Task::CompareSnapshots { .. })).cloned();
            let pending = job.as_ref().is_some_and(|j| j.state.unfinished());
            if let Some(job) = &job {
                if pending {
                    ui.label(if job.state == State::Running { "Comparing snapshots…" } else { "Comparison queued or waiting for access. See Activity." });
                    if ui.button("Cancel comparison").clicked() { self.cancel_job(&job.id); }
                } else if matches!(job.state, State::Failed | State::Cancelled | State::Interrupted) {
                    ui.colored_label(ui.visuals().warn_fg_color, "Comparison did not complete. Review Activity or try again. This does not mean there are no changes.");
                }
            }
            let action = self.browser.comparison.show(ui, &self.browser.snapshots, pending);
            match action {
                Some(crate::snapshot_compare::Action::Compare { before, after }) => {
                    if self.enqueue(p, Task::CompareSnapshots { before, after }) {
                        self.browser.comparison.result = None;
                    }
                }
                Some(crate::snapshot_compare::Action::Select { snapshot, path }) => {
                    let directory = PathBuf::from(&path).parent().and_then(|p| p.to_str()).unwrap_or("/").to_owned();
                    self.browse_snapshot(p, snapshot, directory, vec![path]);
                }
                None => {}
            }
        });
    }

    pub fn browse_computer_backups(&mut self, p: &Profile) {
        self.provider(p);
        self.browser.computer_only = true;
        self.browser.snapshot_filter.clear();
        self.browser.snapshot_view_key = None;
        self.browser.focus_snapshots = true;
    }

    pub fn find_computer_backups(&mut self, p: &Profile) {
        self.browse_computer_backups(p);
        if !self.runtime.jobs().iter().any(|job| {
            job.provider_id == p.id
                && job.config == p.config
                && job.state.unfinished()
                && matches!(job.task, Task::Snapshots)
        }) {
            self.enqueue(p, Task::Snapshots);
        }
    }

    pub fn restores(&mut self, ui: &mut egui::Ui, p: &Profile) {
        self.provider(p);
        ui.heading(if self.browser.restore_test {
            "Recovery rehearsal"
        } else {
            "Saved backups"
        });
        let restored = self
            .runtime
            .jobs()
            .iter()
            .rev()
            .find(|job| {
                job.provider_id == p.id
                    && job.config == p.config
                    && job.state == State::Succeeded
                    && matches!(job.task, Task::Restore { .. })
            })
            .cloned();
        if !self.browser.restore_test
            && let Some(job) = restored
            && let Task::Restore { destination, .. } = job.task
        {
            egui::Frame::group(ui.style()).inner_margin(12.).rounding(8.).show(ui, |ui| {
                ui.strong("Your verified restore is ready to review");
                ui.small(destination.display().to_string());
                ui.label("For a computer setup backup, review its kit, reinstall apps and compare settings before applying selected files to this computer.");
                if ui.add_enabled(!self.active() && !self.has_drafts(), egui::Button::new("Review and apply recovered setup…")).clicked() {
                    self.recovery_apply = Some((p.clone(), crate::recovery_ui::Wizard::new(destination.clone(), std::env::var_os("HOME").map(PathBuf::from).unwrap_or_default())));
                }
            });
        }
        ui.horizontal_wrapped(|ui| {
            ui.selectable_value(&mut self.browser.computer_only, false, "All backups");
            ui.selectable_value(&mut self.browser.computer_only, true, "Computer setup");
        });
        if self.browser.computer_only {
            ui.label("Your saved computer setups. Choose your computer and a date to recover its backed-up files and settings.");
            ui.small("Files are restored into a separate folder first. This does not roll back your operating system or automatically reinstall apps.");
            ui.weak("The setup tag identifies the backup's purpose; it does not certify completeness or a successful restore test. Untagged and CLI backups remain under All backups.");
        }
        if self.browser.snapshots_loaded {
            let count = self
                .browser
                .snapshots
                .iter()
                .filter(|s| s.computer_setup())
                .count();
            if count > 0 {
                egui::Frame::group(ui.style()).inner_margin(12.).rounding(8.).show(ui, |ui| {
                    ui.strong(format!("Saved computer setups found: {count}"));
                    ui.label("These are saved in this repository; no history from the old Vaultbox installation is needed. Check the original computer, date and included folders before restoring.");
                    if !self.browser.computer_only && ui.button("Show computer setup backups").clicked() {
                        self.browse_computer_backups(p);
                    }
                });
            } else if self.browser.computer_only {
                ui.label("No computer setup backups were identified in the loaded list. This does not mean your files are missing: check All backups for older or CLI backups, or reconnect another repository.");
            }
        }
        ui.weak("Recovery points stored in this repository, including backups made with the restic CLI.");
        let active_test = self.browser.restore_test;
        ui.collapsing("Restore & inspection tools", |ui| {
            if !self.browser.computer_only {
                self.find_backup_files(ui, p);
            }
            self.compare_snapshots(ui, p);
            if !active_test && ui.button("Guide me through a restore test").clicked() {
                self.start_rehearsal(p);
            }
            ui.small("Browse without mounting. Restore selected files into a separate folder; your existing files stay in place.");
        });
        if self.browser.restore_test {
            self.restore_test(ui, p);
        }
        let pending = self
            .runtime
            .jobs()
            .iter()
            .rev()
            .find(|job| {
                job.provider_id == p.id
                    && job.config == p.config
                    && job.state.unfinished()
                    && matches!(job.task, Task::Snapshots | Task::SnapshotFiles { .. })
            })
            .cloned();
        let failed_list = self
            .runtime
            .jobs()
            .iter()
            .rev()
            .find(|job| {
                job.provider_id == p.id
                    && job.config == p.config
                    && matches!(job.task, Task::Snapshots)
            })
            .filter(|job| {
                matches!(
                    job.state,
                    State::Failed | State::Cancelled | State::Interrupted
                )
            })
            .cloned();
        let failed_folder = self.runtime.jobs().iter().rev().find(|job| {
            job.provider_id == p.id && job.config == p.config
                && matches!(&job.task, Task::SnapshotFiles { snapshot, .. } if snapshot == &self.browser.backup.view().snapshot)
        }).filter(|job| matches!(job.state, State::Failed | State::Cancelled | State::Interrupted)).cloned();
        if self.runtime.blocked() {
            ui.colored_label(ui.visuals().error_fg_color, "Backup browsing is unavailable. Resolve the job-journal error in Activity before continuing.");
        }
        if let Some(job) = &pending {
            ui.horizontal_wrapped(|ui| {
                if job.state == State::Running {
                    ui.spinner();
                }
                let message = if self.password_job.as_deref() == Some(&job.id) {
                    "Waiting for your backup password".to_owned()
                } else if let Some(reason) = self.queue_wait_reason(job) {
                    reason.to_owned()
                } else if job.state == State::Queued {
                    format!("Waiting to {}", job.task.label().to_lowercase())
                } else if matches!(job.task, Task::Snapshots) {
                    if self.browser.snapshots_loaded {
                        "Refreshing saved backups…"
                    } else {
                        "Loading saved backups…"
                    }
                    .into()
                } else {
                    "Loading backup folder…".into()
                };
                ui.label(message);
                if ui.button("Cancel loading backups").clicked() {
                    self.cancel_job(&job.id);
                }
            });
            ui.weak("You can use other pages while this request completes.");
        }
        if pending.is_none() {
            for job in [failed_list.as_ref(), failed_folder.as_ref()]
                .into_iter()
                .flatten()
            {
                egui::Frame::group(ui.style())
                    .inner_margin(12.)
                    .show(ui, |ui| {
                        let operation = if matches!(job.task, Task::Snapshots) {
                            "Saved backups"
                        } else {
                            "Backup folder"
                        };
                        ui.strong(format!(
                            "{operation}: {}",
                            match job.state {
                                State::Cancelled => "loading cancelled",
                                State::Interrupted => "loading interrupted",
                                _ => "could not load",
                            }
                        ));
                        if let Task::SnapshotFiles { directory, .. } = &job.task {
                            ui.label(format!("Requested folder: {directory}"));
                        }
                        let label = if matches!(job.task, Task::Snapshots) {
                            "Retry saved backups"
                        } else {
                            "Retry backup folder"
                        };
                        if ui
                            .add_enabled(!self.runtime.blocked(), egui::Button::new(label))
                            .clicked()
                        {
                            self.enqueue(p, job.task.clone());
                        }
                        if job.state != State::Cancelled
                            && let Some(destination) =
                                crate::error_help::show(ui, &job.detail, job.state == State::Failed)
                        {
                            self.error_destination = Some(destination);
                        }
                    });
            }
        }
        if self.browser.snapshots_loaded
            && (failed_list.is_some()
                || pending
                    .as_ref()
                    .is_some_and(|j| matches!(j.task, Task::Snapshots)))
        {
            ui.weak("Showing previously loaded saved backups. The repository may have changed since this list was loaded.");
        }
        if ui
            .add_enabled(
                pending.is_none() && !self.runtime.blocked(),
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
        if self.browser.snapshots.is_empty()
            && pending.is_none()
            && failed_list.is_none()
            && !self.runtime.blocked()
        {
            ui.label(if self.browser.snapshots_loaded {
                "No saved backups in this repository yet. Create a backup to add your first recovery point."
            } else {
                "Load saved backups to see dates, source computers and folders, then select a backup to browse."
            });
        }
        if self.browser.snapshots_loaded {
            ui.horizontal_wrapped(|ui| {
                let search_id = ui.make_persistent_id(("backup-search", &p.id));
                let focus_search = crate::design::search_shortcuts(
                    ui,
                    search_id,
                    &mut self.browser.snapshot_filter,
                );
                let search = ui
                    .add(
                        egui::TextEdit::singleline(&mut self.browser.snapshot_filter)
                            .id(search_id)
                            .hint_text("Find backup: computer, date, folder or ID")
                            .desired_width(ui.available_width().clamp(160., 380.)),
                    )
                    .on_hover_text(
                        "Ctrl+F: search loaded backups locally. Escape: clear the focused search.",
                    );
                if focus_search {
                    search.request_focus();
                    search.scroll_to_me(Some(egui::Align::Center));
                }
                if !self.browser.snapshot_filter.is_empty()
                    && ui.button("Clear backup search").clicked()
                {
                    self.browser.snapshot_filter.clear();
                }
            });
        }
        if self.browser.snapshot_view_key.as_ref()
            != Some(&(
                self.browser.snapshot_filter.clone(),
                self.browser.computer_only,
            ))
        {
            self.browser.snapshot_visible = visible_snapshots(
                &self.browser.snapshots,
                &self.browser.snapshot_filter,
                self.browser.computer_only,
            );
            self.browser.snapshot_view_key = Some((
                self.browser.snapshot_filter.clone(),
                self.browser.computer_only,
            ));
        }
        if self.browser.snapshots_loaded {
            ui.small(format!(
                "{} of {} saved backups",
                self.browser.snapshot_visible.len(),
                self.browser.snapshots.len()
            ));
            if self.browser.snapshot_visible.is_empty() && !self.browser.snapshots.is_empty() {
                ui.label(if self.browser.computer_only {
                    "No computer setup backups match this view. Clear the search or choose All backups to find ordinary and CLI backups. Refresh after completing a setup backup."
                } else {
                    "No backups match this search. Try a different computer, date or source folder."
                });
            }
        }
        let mut browse = None;
        let snapshot_list = egui::ScrollArea::vertical()
            .id_salt("restore-snapshots")
            .min_scrolled_height(140.)
            .max_height(170.)
            .show_rows(
                ui,
                42. + ui.text_style_height(&egui::TextStyle::Small) + ui.spacing().item_spacing.y,
                self.browser.snapshot_visible.len(),
                |ui, range| {
                    if pending.is_some() {
                        ui.disable();
                    }
                    for row in range {
                        let s = &self.browser.snapshots[self.browser.snapshot_visible[row]];
                        if crate::design::nav(
                            ui,
                            &format!(
                                "{} · {} · {}",
                                crate::design::timestamp(&s.time),
                                s.hostname,
                                s.short_id
                            ),
                            crate::design::Icon::Backup,
                            self.browser.backup.view().snapshot == s.id,
                        )
                        .on_hover_text(s.paths.join("\n"))
                        .clicked()
                        {
                            browse = Some(s.id.clone());
                        }
                        ui.add(
                            egui::Label::new(
                                egui::RichText::new(format!(
                                    "Source folders: {}",
                                    s.paths.join(", ")
                                ))
                                .small(),
                            )
                            .truncate(),
                        )
                        .on_hover_text(s.paths.join("\n"));
                    }
                },
            );
        if std::mem::take(&mut self.browser.focus_snapshots) {
            ui.scroll_to_rect(snapshot_list.inner_rect, Some(egui::Align::Min));
        }
        if let Some(snapshot) = browse {
            self.browse_snapshot(p, snapshot, "/".into(), vec![]);
        }
        if self.browser.backup.view().snapshot.is_empty() {
            return;
        }
        let snapshot_available = !self.browser.snapshots_loaded
            || self
                .browser
                .snapshots
                .iter()
                .any(|s| s.id == self.browser.backup.view().snapshot);
        ui.separator();
        ui.strong("Selected backup");
        if let Some(snapshot) = self
            .browser
            .snapshots
            .iter()
            .find(|s| s.id == self.browser.backup.view().snapshot)
        {
            ui.add(
                egui::Label::new(format!(
                    "{} · {} · {}",
                    crate::design::timestamp(&snapshot.time),
                    snapshot.hostname,
                    snapshot.short_id
                ))
                .wrap(),
            )
            .on_hover_text(&snapshot.id);
            if !self
                .browser
                .snapshot_visible
                .iter()
                .any(|&index| self.browser.snapshots[index].id == snapshot.id)
            {
                ui.colored_label(ui.visuals().warn_fg_color, "Your selected backup is hidden by the current view or search. The restore selection has not changed.");
            }
        } else {
            ui.add(egui::Label::new(&self.browser.backup.view().snapshot).truncate())
                .on_hover_text(&self.browser.backup.view().snapshot);
        }
        if !snapshot_available {
            ui.colored_label(ui.visuals().warn_fg_color, "The selected backup is no longer in the refreshed list. Select an available backup before restoring.");
        }
        let setup_snapshot = self
            .browser
            .snapshots
            .iter()
            .any(|s| s.id == self.browser.backup.view().snapshot && s.computer_setup());
        if setup_snapshot {
            ui.label("Computer setup backup · Restore RECOVERY.md and inventory.json with the selected settings. The inventory records apps at the time the kit was prepared.");
            ui.weak("Run Protect this computer again for a fresh inventory. A generic recurring plan would reuse the old kit and would not preserve this backup's extra exclusions.");
        }
        if ui
            .add_enabled(
                !setup_snapshot,
                egui::Button::new("Create plan from this backup…"),
            )
            .clicked()
            && let Some(snapshot) = self
                .browser
                .snapshots
                .iter()
                .find(|s| s.id == self.browser.backup.view().snapshot)
        {
            let plan = crate::plans::Plan {
                computer: None,
                wait_for_network: true,
                conditions: Default::default(),
                source_mounts: None,
                id: jobs::id(),
                name: format!("{} backups", p.config.name),
                provider_id: p.id.clone(),
                config: p.config.clone(),
                folders: snapshot.paths.iter().map(PathBuf::from).collect(),
                interval_hours: 24,
                enabled: false,
                next_due: 0,
                automatic_retention: None,
                hooks: Default::default(),
                retention: crate::plans::Retention::default(),
            };
            match plan_folder_text(&plan.folders) {
                Ok(text) => {
                    self.plan_editor.begin(plan, true, text);
                }
                Err(e) => self.error = Some(e.to_string()),
            }
        }
        if !setup_snapshot {
            ui.small("A plan uses the same repository. Review source folders on this computer before enabling it.");
        }
        ui.add_space(8.);
        ui.strong("Files to restore");
        let mut browse_directory = None;
        ui.horizontal_wrapped(|ui| {
            ui.add_enabled_ui(pending.is_none() && snapshot_available, |ui| {
                if ui
                    .selectable_label(
                        self.browser.backup.view().snapshot_directory == "/",
                        "Snapshot root",
                    )
                    .clicked()
                {
                    browse_directory = Some("/".to_owned());
                }
                for (label, path) in
                    snapshot_breadcrumbs(&self.browser.backup.view().snapshot_directory)
                {
                    ui.weak("/");
                    if ui
                        .selectable_label(
                            path == self.browser.backup.view().snapshot_directory,
                            label,
                        )
                        .on_hover_text(&path)
                        .clicked()
                    {
                        browse_directory = Some(path);
                    }
                }
            });
            if ui
                .add_enabled(
                    pending.is_none()
                        && snapshot_available
                        && self.browser.backup.view().snapshot_directory != "/",
                    egui::Button::new("Parent"),
                )
                .clicked()
            {
                let directory =
                    std::path::Path::new(&self.browser.backup.view().snapshot_directory)
                        .parent()
                        .and_then(|p| p.to_str())
                        .filter(|p| !p.is_empty())
                        .unwrap_or("/")
                        .to_owned();
                browse_directory = Some(directory);
            }
        });
        if let Some(directory) = browse_directory {
            self.enqueue(
                p,
                Task::SnapshotFiles {
                    snapshot: self.browser.backup.view().snapshot.clone(),
                    directory,
                },
            );
        }
        let mut entire = self.browser.backup.view().restore_entire;
        if ui
            .checkbox(&mut entire, "Restore the entire snapshot")
            .changed()
        {
            self.browser.backup.entire(entire);
        }
        let mut open = None;
        let mut selection_change = None;
        egui::ScrollArea::vertical()
            .id_salt("restore-files")
            .max_height(200.)
            .show_rows(
                ui,
                ui.spacing().interact_size.y,
                self.browser.backup.view().snapshot_items.len(),
                |ui, range| {
                    if pending.is_some() || self.browser.backup.view().restore_entire {
                        ui.disable();
                    }
                    for item in &self.browser.backup.view().snapshot_items[range] {
                        ui.horizontal(|ui| {
                            ui.style_mut().wrap_mode = Some(egui::TextWrapMode::Truncate);
                            let mut selected = self
                                .browser
                                .backup
                                .view()
                                .selected_paths
                                .contains(&item.path);
                            let path_width = (ui.available_width() - 180.).max(80.);
                            let row_height = ui.spacing().interact_size.y;
                            if file_cell(
                                ui,
                                [path_width, row_height],
                                egui::Checkbox::new(&mut selected, &item.path),
                            )
                            .on_hover_text(&item.path)
                            .changed()
                            {
                                selection_change = Some((item.path.clone(), selected));
                            }
                            ui.small(snapshot_item_description(item, self.binary_units));
                            if item.kind == "dir" && ui.small_button("Browse").clicked() {
                                open = Some(item.path.clone());
                            }
                        });
                    }
                },
            );
        if let Some((path, selected)) = selection_change {
            self.browser.backup.toggle_path(&path, selected);
        }
        if let Some(directory) = open {
            self.enqueue(
                p,
                Task::SnapshotFiles {
                    snapshot: self.browser.backup.view().snapshot.clone(),
                    directory,
                },
            );
        }
        if self.browser.backup.view().snapshot_loaded
            && (failed_folder.is_some()
                || pending
                    .as_ref()
                    .is_some_and(|j| matches!(j.task, Task::SnapshotFiles { .. })))
        {
            ui.weak(format!("Showing previously loaded contents of {}. The latest request has not confirmed these contents.", self.browser.backup.view().snapshot_directory));
        }
        if self.browser.backup.view().snapshot_loaded
            && self.browser.backup.view().snapshot_items.is_empty()
            && pending.is_none()
            && failed_folder.is_none()
            && !self.runtime.blocked()
        {
            ui.label("This snapshot folder is empty.");
        }
        ui.horizontal_wrapped(|ui| {
            ui.label(if self.browser.backup.view().restore_entire {
                "The entire snapshot will be restored.".into()
            } else {
                format!(
                    "{} selected paths across this snapshot",
                    self.browser.backup.view().selected_paths.len()
                )
            });
            if ui
                .add_enabled(
                    !self.browser.backup.view().selected_paths.is_empty(),
                    egui::Button::new("Clear selection"),
                )
                .clicked()
            {
                self.browser.backup.clear_paths();
            }
        });
        if !self.browser.backup.view().selected_paths.is_empty()
            && !self.browser.backup.view().restore_entire
        {
            ui.collapsing("Review selected paths", |ui| {
                ui.small("Selections are kept when you browse other folders. Removing a path here changes only the planned restore, not your backup.");
                let mut remove = None;
                egui::ScrollArea::vertical().id_salt("restore-selection-review").max_height(160.).show(ui, |ui| {
                    for path in &self.browser.backup.view().selected_paths {
                        ui.push_id(path, |ui| {
                            ui.horizontal(|ui| {
                                if ui.small_button("Remove").on_hover_text(format!("Remove {path} from the restore selection")).clicked() { remove = Some(path.clone()); }
                                ui.add(egui::Label::new(path).truncate()).on_hover_text(path);
                            });
                        });
                    }
                });
                if let Some(path) = remove { self.browser.backup.toggle_path(&path, false); }
                ui.small("If a selected parent folder remains, its contents are still included.");
            });
        }
        if self.browser.restore_test {
            let eligible = !self.browser.backup.view().restore_entire
                && self.browser.backup.view().selected_paths.len() == 1
                && self
                    .browser
                    .backup
                    .view()
                    .snapshot_items
                    .iter()
                    .any(|item| {
                        self.browser
                            .backup
                            .view()
                            .selected_paths
                            .contains(&item.path)
                            && item.kind == "file"
                            && item.size <= crate::rehearsal::MAX_BYTES
                    });
            ui.label("Rehearsal: select one regular file up to 100 MiB in this folder. The temporary copy is retained for inspection; you can delete its test folder afterward.");
            if ui
                .add_enabled(
                    eligible && pending.is_none() && snapshot_available && !self.runtime.blocked(),
                    egui::Button::new("Review backup check…"),
                )
                .clicked()
            {
                self.review(
                    p,
                    Task::RehearseRestore {
                        snapshot: self.browser.backup.view().snapshot.clone(),
                        paths: self.browser.backup.view().selected_paths.clone(),
                        destination: std::env::temp_dir()
                            .join(format!("vaultbox-rehearsal-{}", jobs::id())),
                    },
                );
            }
        }
        ui.add_space(8.);
        ui.strong("Restore destination on this computer");
        ui.label("Choose a new folder. Original snapshot paths will be recreated inside it.");
        ui.add(
            egui::TextEdit::singleline(&mut self.destination)
                .desired_width(f32::INFINITY)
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
                    snapshot: self.browser.backup.view().snapshot.clone(),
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
        let selected = self.browser.backup.view().restore_entire
            || !self.browser.backup.view().selected_paths.is_empty();
        if ui
            .add_enabled(
                pending.is_none()
                    && selected
                    && snapshot_available
                    && !self.runtime.blocked()
                    && !self.destination_picker.busy(),
                egui::Button::new("Review restore…"),
            )
            .clicked()
        {
            self.review(
                p,
                Task::Restore {
                    snapshot: self.browser.backup.view().snapshot.clone(),
                    paths: if self.browser.backup.view().restore_entire {
                        vec![]
                    } else {
                        self.browser.backup.view().selected_paths.clone()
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
            ui.add(egui::TextEdit::singleline(&mut self.job_filter.query)
                .hint_text("Search operations, storage or paths")
                .desired_width(260.));
            ui.menu_button("More filters", |ui| {
                ui.label("Job status");
                for (index, label) in ["All states", "Queued or running", "Needs attention", "Succeeded", "Cancelled", "Interrupted"].iter().enumerate() {
                    ui.selectable_value(&mut self.job_filter.state, index as u8, *label);
                }
            });
            ui.checkbox(&mut self.job_filter.show_browsing, "Show browsing activity")
                .on_hover_text("Include successful folder and snapshot listings. Running, failed, cancelled and interrupted jobs are never hidden by this option.");
            if ui.button("Clear filters").clicked() {
                self.job_filter = JobFilter::default();
            }
        });
        if self.job_filter.selected_provider {
            ui.small(format!("Showing jobs for {}", p.config.name));
        }
        let visible = self
            .runtime
            .jobs()
            .iter()
            .filter(|job| self.job_filter.matches(job, &p.id))
            .count();
        let pending = self
            .runtime
            .jobs()
            .iter()
            .filter(|job| job.state.unfinished())
            .count();
        let hidden = self
            .runtime
            .jobs()
            .iter()
            .filter(|job| {
                self.job_filter.matches_scope(job, &p.id) && self.job_filter.hides_browsing(job)
            })
            .count();
        ui.small(format!("{visible} operations shown · {hidden} successful browsing checks hidden · {pending} queued or running across all providers"));
        if self.job_filter.state >= 3 {
            ui.small(format!(
                "Status filter: {}",
                match self.job_filter.state {
                    3 => "Succeeded",
                    4 => "Cancelled",
                    _ => "Interrupted",
                }
            ));
        }
        if visible == 0 {
            let (title, description) = if self.runtime.jobs().is_empty() {
                (
                    "Your storage activity starts here",
                    "Browse files, run a backup or restore a file. Its progress and result will appear here.",
                )
            } else if self.job_filter.state == 1 {
                (
                    "Nothing running in this view",
                    "No queued or running jobs match the selected provider and source. Completed work is available in All jobs.",
                )
            } else if self.job_filter.state == 2 {
                (
                    "No jobs need attention in this view",
                    "No failed or interrupted jobs match these filters. This describes retained activity, not a check of your stored data.",
                )
            } else {
                (
                    "No matching jobs",
                    "Adjust your search or filters, or enable Show browsing activity to include successful folder and snapshot listings.",
                )
            };
            crate::activity_ui::empty_state(ui, title, description);
        } else {
            crate::activity_ui::table_header(ui);
        }
        let mut acknowledged = None;
        let mut retry = None;
        let mut undo = None;
        let mut recovered_setup = None;
        let mut cancel = None;
        let mut error_destination = None;
        for job in self
            .runtime
            .jobs()
            .iter()
            .rev()
            .filter(|job| self.job_filter.matches(job, &p.id))
        {
            let time = job.started.unwrap_or(job.created);
            let seconds = job
                .elapsed_seconds(history::now())
                .map(|seconds| seconds as f64);
            crate::activity_ui::row(
                ui,
                ui.make_persistent_id(("activity-job", &job.id)),
                crate::activity_ui::Row {
                    operation: job.task.label(),
                    provider: &job.provider_name,
                    status: self.activity_status(job),
                    source: if job.automatic { "Automatic" } else { "Manual" },
                    time,
                    seconds,
                },
                |ui, expanded| {
                    if let Some(reason) = self.activity_wait_reason(job) {
                        ui.label(reason);
                    }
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
                        ui.label(if job.state == State::Interrupted {
                            "Completion is unknown. Review this job before running it again."
                        } else {
                            crate::error_help::explain(&job.detail).title
                        });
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
                    if job.state == State::Failed {
                        let same = job.provider_id == p.id && job.config == p.config;
                        if let Some(destination) = crate::error_help::show(ui, &job.detail, same) {
                            error_destination = Some(destination);
                        }
                    } else if !job.detail.is_empty() {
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
                    if let Some(time) = job.started {
                        ui.small(format!("Started: {}", history::local_timestamp(time)));
                    } else {
                        ui.small("Not started. Duration is shown only after execution begins.");
                    }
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
                        if self.runtime.review_pending(&job.id) {
                            ui.small("Saving your recovery review…");
                        }
                        if ui
                            .add_enabled(
                                !self.runtime.running() && !self.runtime.blocked(),
                                egui::Button::new("I have reviewed this interruption"),
                            )
                            .clicked()
                        {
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
                    if job.state == State::Succeeded
                        && let Task::Restore { destination, .. } = &job.task
                        && ui
                            .add_enabled(
                                !self.active() && !self.has_drafts(),
                                egui::Button::new("Review this recovered setup…"),
                            )
                            .clicked()
                    {
                        recovered_setup = Some((
                            Profile {
                                id: job.provider_id.clone(),
                                config: job.config.clone(),
                            },
                            destination.clone(),
                        ));
                    }
                    if !job.state.unfinished() {
                        if let Some(plan) = job.task.recovery_summary() {
                            if ui.button("Review undo recovery…").clicked() {
                                undo = Some(Task::UndoRecovery {
                                    transaction: plan.transaction(),
                                });
                            }
                            if plan.firefox
                                && job.state == State::Succeeded
                                && ui.button("Open recovered Firefox offline…").clicked()
                            {
                                undo = Some(Task::OpenRecoveredFirefox {
                                    profile: plan.home.join(&plan.destination),
                                });
                            }
                        }
                        if let Task::UndoRecovery { transaction } = &job.task
                            && job.state != State::Succeeded
                            && ui.button("Review continuing undo…").clicked()
                        {
                            undo = Some(Task::UndoRecovery {
                                transaction: transaction.clone(),
                            });
                        }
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
        if error_destination.is_some() {
            self.error_destination = error_destination;
        }
        if let Some(id) = acknowledged {
            self.acknowledge_recovery(&id);
        }
        if let Some(id) = cancel {
            self.cancel_job(&id);
        }
        if let Some((profile, destination)) = recovered_setup {
            self.recovery_apply = Some((
                profile,
                crate::recovery_ui::Wizard::new(
                    destination,
                    std::env::var_os("HOME")
                        .map(PathBuf::from)
                        .unwrap_or_default(),
                ),
            ));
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
        self.runtime.cancel(id);
        if self.password_job.as_deref() == Some(id) {
            self.password_job = None;
            self.password.zeroize();
        }
        self.runtime_error();
    }
    pub fn dialogs(&mut self, ctx: &egui::Context, _p: &Profile) {
        if let Some((profile, directory, mut paths)) = self.upload_review.take() {
            let mut keep = true;
            crate::dialog::window(ctx, "Review uploads").default_width(580.).show(ctx, |ui| {
                ui.strong(&profile.config.name);
                ui.label(format!("Destination: /{directory}"));
                ui.label("Each selected file or folder becomes a separate job in Activity. Folders keep their name and contents; symbolic links inside folders are skipped.");
                ui.small("Existing destination names are rejected. Rename the local item or choose another destination to resolve a conflict. Failed or cancelled jobs can leave partial uploads; inspect the destination before retrying.");
                let mut remove = None;
                egui::ScrollArea::vertical().max_height(280.).show(ui, |ui| {
                    for (index, path) in paths.iter().enumerate() {
                        ui.horizontal(|ui| {
                            if ui.small_button("Remove").clicked() { remove = Some(index); }
                            ui.label(path.display().to_string());
                        });
                    }
                });
                if let Some(index) = remove { paths.remove(index); }
                let mut names = std::collections::HashSet::new();
                let valid = paths.iter().all(|path| path.is_absolute() && path.file_name().is_some_and(|name| names.insert(name.to_os_string())));
                if !valid { ui.colored_label(ui.visuals().error_fg_color, "Choose absolute paths with distinct names. Remove duplicate names before uploading."); }
                ui.small("Local originals remain unchanged. Progress and cancellation are available in Activity.");
                ui.horizontal(|ui| {
                    if ui.add_enabled(valid && !paths.is_empty(), egui::Button::new(format!("Upload {} items", paths.len()))).clicked() {
                        let mut accepted = 0;
                        for source in &paths {
                            if !self.enqueue(&profile, Task::Upload { source: source.clone(), directory: directory.clone() }) { break; }
                            accepted += 1;
                        }
                        paths.drain(..accepted);
                        keep = !paths.is_empty();
                    }
                    if ui.button("Cancel").clicked() { keep = false; }
                });
            });
            if keep {
                self.upload_review = Some((profile, directory, paths));
            }
        }
        if let Some((profile, mut wizard)) = self.recovery_apply.take() {
            match wizard.show(ctx) {
                Some(crate::recovery_ui::Choice::Close) => {}
                Some(crate::recovery_ui::Choice::Apply(plan)) => {
                    if !self.enqueue(&profile, Task::ApplyRecovered { plan }) {
                        self.recovery_apply = Some((profile, wizard));
                    }
                }
                Some(crate::recovery_ui::Choice::Install { manager, package }) => {
                    self.enqueue(&profile, Task::OpenPackageInstaller { manager, package });
                    self.recovery_apply = Some((profile, wizard));
                }
                None => self.recovery_apply = Some((profile, wizard)),
            }
        }
        self.temporary_copy_dialog(ctx);
        self.second_destination_dialog(ctx);
        self.plan_dialogs(ctx);
        if let Some(error) = self.error.clone() {
            crate::dialog::window(ctx, "Storage job needs attention")
                .default_width(560.)
                .show(ctx, |ui| {
                    crate::error_help::show(ui, &error, false);
                    if ui.button("Dismiss").clicked() {
                        self.error = None;
                    }
                });
        }
        if let Some((profile, mut task)) = self.compose.take() {
            let mut keep = true;
            crate::dialog::window(ctx, task.label())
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
                    ui.horizontal_wrapped(|ui| {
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
            crate::dialog::window(ctx, &review.title).default_width(540.).show(ctx,|ui|{
            ui.strong(if matches!(review.task, Task::UndoRecovery { .. } | Task::DeleteRecoveryCopies { .. } | Task::OpenRecoveredFirefox { .. }) { "This computer · local recovery" } else { &review.profile.config.name });
            let restoring = review.task.restored_selection().is_some();
            ui.label(if restoring { "Restore a saved copy into a new folder on this computer." } else if review.task.read_only(){"Read-only operation"}else{"Review the exact source and destination before queuing this change."});
            if let Task::Restore { snapshot, .. } = &review.task
                && review.profile.id == self.browser.provider
                && self.browser.config.as_ref() == Some(&review.profile.config)
                && let Some(saved) = self.browser.snapshots.iter().find(|saved| &saved.id == snapshot) {
                ui.label(format!("Saved backup: {} · {}", crate::design::timestamp(&saved.time), saved.hostname));
            }
            if matches!(review.task, Task::RehearseRestore { .. }) { ui.label("Check readiness, recover one small file and verify its contents. This tests the supplied credential, not whether you can recover without this computer's saved passwords. Keep an independent recovery password. Other files, applications and whole-system recovery are not tested."); }
            if review.task.needs_password() { ui.label(format!("Repository: {}", review.profile.config.repository)); }
            egui::ScrollArea::vertical().id_salt("review-operation-details").max_height((ctx.screen_rect().height()*0.4).max(100.)).show(ui, |ui| task_summary(ui,&review.task));
            let deleting_copies = matches!(review.task, Task::DeleteRecoveryCopies { .. });
            let destructive=matches!(review.task,Task::RetentionApply{..}) || deleting_copies;
            let confirmation = if deleting_copies { "DELETE UNDO COPIES" } else { "REMOVE SNAPSHOTS" };
            let valid_review = if let Task::RetentionApply { preview, .. } = &review.task {
                match preview.validate_apply() { Ok(()) => true, Err(error) => { ui.colored_label(ui.visuals().error_fg_color,error.to_string()); false } }
            } else { true };
            if destructive {ui.colored_label(ui.visuals().warn_fg_color, if deleting_copies { "You will permanently lose the ability to undo this recovery using these copies. This cannot be reversed." } else { "This permanently removes the listed snapshots, unmounts backup browsing, and prunes unreferenced data from the repository." });ui.label(format!("Type {confirmation} to confirm"));ui.add(egui::TextEdit::singleline(&mut self.retention_confirmation).hint_text(confirmation));}else if restoring {
                ui.label("The destination must be new. File contents are verified before the restore is marked successful.");
                ui.small("Follow progress in Activity. Keep Vaultbox running in the background to continue after closing the window.");
            }else{
                ui.label(match &review.task {
                    Task::Upload { .. } => "Upload a copy to this provider. The local source stays on this computer.",
                    Task::Download { .. } => "Download a copy to a new local destination. Existing destinations are rejected.",
                    Task::Mkdir { .. } => "Create this folder in the selected provider.",
                    Task::Rename { .. } => "Move or rename the provider item. A folder move may complete partially if interrupted; review the result before retrying.",
                    Task::Trash { .. } => "Move this item into Vaultbox's trash folder on the provider. It still uses storage space.",
                    _ => "Existing different files will not be overwritten.",
                });
                ui.small("Follow progress in Activity. Keep Vaultbox running in the background to continue after closing the window.");
            }
            ui.horizontal_wrapped(|ui|{if ui.add_enabled(!self.runtime.blocked() && valid_review && (!destructive || self.retention_confirmation==confirmation),egui::Button::new(review_action_label(&review.task))).clicked(){match operations::validate_local_task(&review.task) { Ok(()) => { keep = !self.enqueue(&review.profile,review.task.clone()); }, Err(error) => self.error=Some(error.to_string()) }}
if ui.button("Cancel").clicked() || ui.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::Escape)){keep=false;}});
        });
            if keep {
                self.review = Some(review);
            }
        }
        if let Some(id) = self.password_job.clone() {
            let decision = if let Some(job) = self.runtime.jobs().iter().find(|j| j.id == id) {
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
                if let Some(job) = self.runtime.jobs().iter().find(|j| j.id == id) {
                    self.credentials.allow_unlock(&job.config.repository);
                }
                self.password_job = None;
                let password = std::mem::take(&mut self.password);
                if let Some(i) = self.runtime.jobs().iter().position(|j| j.id == id) {
                    self.launch(i, password, ctx);
                }
            }
        }
    }
}
impl Drop for Workbench {
    fn drop(&mut self) {
        self.password.zeroize();
        self.runtime.request_cancel();
    }
}

fn plan_folder_text(folders: &[PathBuf]) -> anyhow::Result<String> {
    crate::path_edit::folders_text(folders)
}

fn review_action_label(task: &Task) -> &'static str {
    match task {
        Task::UndoRecovery { .. } => "Undo recovered files",
        Task::OpenRecoveredFirefox { .. } => "Open Firefox offline",
        Task::OpenPackageInstaller { .. } => "Open installer terminal",
        Task::Upload { .. } => "Upload file",
        Task::Download { .. } => "Start download",
        Task::Mkdir { .. } => "Create folder",
        Task::Rename { .. } => "Move or rename",
        Task::Trash { .. } => "Move to trash",
        Task::Restore { .. } => "Start restore",
        Task::RehearseRestore { .. } => "Check this file",
        Task::DeleteRecoveryCopies { .. } => "Delete undo copies",
        _ => "Queue operation",
    }
}

fn task_summary(ui: &mut egui::Ui, task: &Task) {
    let row = |ui: &mut egui::Ui, label: &str, value: &str| {
        ui.label(egui::RichText::new(label).small().strong());
        ui.label(value);
        ui.add_space(6.);
    };
    match task {
        Task::AutomaticRetention {
            plan_id,
            authorization,
            snapshot,
            ..
        } => {
            row(ui, "Plan", plan_id);
            row(ui, "Protected backup", snapshot);
            row(
                ui,
                "Prune",
                if authorization.prune {
                    "Authorized after expiration"
                } else {
                    "Off"
                },
            );
            ui.label("Runs only after a successful backup. Current plan authorization and snapshot scope are checked again before deletion.");
        }
        Task::CompareSnapshots { before, after } => {
            row(ui, "From snapshot", before);
            row(ui, "To snapshot", after);
            ui.label(
                "Read-only comparison of files, folders and metadata. Results remain in memory.",
            );
        }
        Task::OpenPackageInstaller { manager, package } => {
            row(ui, "Package manager", manager);
            row(ui, "Package", package);
            ui.label("The system installer opens in a terminal for its own review and administrator authentication. Launching it does not verify installation; file undo does not undo packages.");
        }
        Task::OpenRecoveredFirefox { profile } => {
            row(
                ui,
                "Separate Firefox profile",
                &profile.display().to_string(),
            );
            ui.label("Close Firefox first. Opens offline without changing the default profile. Review bookmarks, passwords and Sync before going online.");
        }
        Task::ApplyRecovered { .. } | Task::RecoveryHistory { .. } => {
            let plan = task.recovery_summary().expect("Recovery display record");
            row(ui, "Staged source", &plan.source.display().to_string());
            row(
                ui,
                "Apply to",
                &plan.home.join(&plan.destination).display().to_string(),
            );
            row(ui, "Selected files", &plan.files.to_string());
            row(
                ui,
                "Undo receipt",
                &plan.transaction().display().to_string(),
            );
        }
        Task::DeleteRecoveryCopies { transaction, .. } => {
            row(ui, "Local undo copies", &transaction.display().to_string());
            ui.label("Permanently deletes this recovery's originals, incoming copies and receipt. Current settings, staged restores and remote backups remain unchanged. Undo becomes unavailable, including for an interrupted application.");
        }
        Task::UndoRecovery { transaction } => {
            row(ui, "Undo receipt", &transaction.display().to_string());
            ui.label("Close affected apps. Undo checks every file first and refuses to overwrite later edits. It does not undo package installations or application activity.");
        }
        Task::RewritePrune { .. } => row(
            ui,
            "Maintenance",
            "Rewrite snapshots with saved exclusions, then prune. Deletion is permanent.",
        ),
        Task::RetentionApply { tag, preview, .. } => {
            row(ui, "Backup plan tag", tag);
            row(ui, "Snapshot changes", &preview.description());
        }
        Task::Backup {
            folders,
            hooks,
            extra_excludes,
            ..
        } => {
            row(
                ui,
                "Folders",
                &folders
                    .iter()
                    .map(|p| p.display().to_string())
                    .collect::<Vec<_>>()
                    .join("\n"),
            );
            if hooks.enabled() {
                for (label, path) in [
                    ("Before-backup shell script", &hooks.before),
                    ("After-success shell script", &hooks.after),
                ] {
                    if let Some(path) = path {
                        row(ui, label, &path.display().to_string());
                    }
                }
                ui.label(format!(
                    "Trusted local scripts · {} second limit per script · output not retained",
                    hooks.timeout_seconds
                ));
            }
            if !extra_excludes.is_empty() {
                row(
                    ui,
                    "Additional exclusions for this backup",
                    &extra_excludes.join("\n"),
                );
                ui.small("The provider's configured exclusions also apply.");
            }
        }
        Task::FindBackup { query } => row(ui, "Backup filename search", query),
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
        } => {
            row(ui, "Current provider path", source);
            row(ui, "New provider path", destination);
        }
        Task::Trash {
            source,
            destination,
            ..
        } => {
            row(ui, "Provider item to move", source);
            row(ui, "Vaultbox trash location", destination);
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
        }
        | Task::RehearseRestore {
            snapshot,
            paths,
            destination,
        } => {
            row(
                ui,
                "New folder on this computer",
                &destination.display().to_string(),
            );
            row(
                ui,
                "What will be restored",
                &if paths.is_empty() {
                    "Entire snapshot · All files and folders in this backup".into()
                } else {
                    format!(
                        "{} selected {}\n{}",
                        paths.len(),
                        if paths.len() == 1 { "path" } else { "paths" },
                        paths.join("\n")
                    )
                },
            );
            if let Some(path) = paths.first() {
                row(
                    ui,
                    "Example restored location",
                    &if matches!(task, Task::RehearseRestore { .. }) {
                        destination.join("files")
                    } else {
                        destination.clone()
                    }
                    .join(path.trim_start_matches('/'))
                    .display()
                    .to_string(),
                );
                ui.small("Original paths are preserved. Selecting a folder includes its contents.");
            } else {
                ui.label("The backup's original folder structure will be recreated inside the destination.");
            }
            ui.collapsing("Snapshot identifier", |ui| {
                ui.label(snapshot);
            });
            ui.small("If cancelled or interrupted, partial restored files remain for inspection. Retry into a new destination.");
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
    #[test]
    fn computer_recovery_view_filters_exact_tags_and_cannot_reuse_stale_kit_as_plan() {
        let temp = tempfile::tempdir().unwrap();
        let mut w = Workbench::new(temp.path().join("jobs.json"));
        let p = Profile {
            id: "setup".into(),
            config: vaultbox::Config::defaults(temp.path()),
        };
        w.provider(&p);
        let ordinary: Snapshot = serde_json::from_value(serde_json::json!({
            "id": "a".repeat(64), "short_id": "aaaaaaaa", "time": "2026-01-02T12:00:00Z",
            "hostname": "Laptop", "paths": ["/home/test/.config"]
        }))
        .unwrap();
        assert!(
            !ordinary.computer_setup(),
            "Older CLI snapshots need no tags field"
        );
        let mut setup = ordinary.clone();
        setup.id = "b".repeat(64);
        setup.tags = vec![crate::computer_recovery::SNAPSHOT_TAG.into()];
        let mut misleading = ordinary.clone();
        misleading.tags = vec![format!("{}-other", crate::computer_recovery::SNAPSHOT_TAG)];
        w.browser.snapshots = vec![ordinary, setup.clone(), misleading];
        w.browser.snapshots_loaded = true;
        w.browser.backup.fixture().snapshot = setup.id.clone();
        w.browser.backup.fixture().selected_paths = vec!["/home/test/.config".into()];
        w.browser.snapshot_filter = "unrelated search".into();
        w.browse_computer_backups(&p);
        let ctx = egui::Context::default();
        for _ in 0..3 {
            restore_frame(&mut w, &p, &ctx, vec![]);
        }
        assert_eq!(w.browser.snapshot_visible, vec![1]);
        assert!(w.browser.snapshot_filter.is_empty());
        click_restore_label(&mut w, &p, &ctx, "Create plan from this backup…");
        assert!(
            w.plan_editor.draft.is_none(),
            "A recurring plan must not reuse the stale kit"
        );
        assert!(w.runtime.jobs().is_empty());
        click_restore_label(&mut w, &p, &ctx, "All backups");
        assert_eq!(w.browser.snapshot_visible, vec![0, 1, 2]);
        assert_eq!(w.browser.backup.fixture().snapshot, setup.id);
        assert_eq!(
            w.browser.backup.fixture().selected_paths,
            vec!["/home/test/.config"]
        );
        assert!(w.runtime.jobs().is_empty());
        let mut changed = p.clone();
        changed.config.repository.push_str("-different");
        w.provider(&changed);
        assert!(!w.browser.computer_only);
        assert!(w.browser.snapshots.is_empty());
    }
    #[test]
    fn filename_result_selects_exact_version_without_starting_restore() {
        let temp = tempfile::tempdir().unwrap();
        let mut w = Workbench::new(temp.path().join("jobs.json"));
        let p = Profile {
            id: "search".into(),
            config: vaultbox::Config::defaults(temp.path()),
        };
        w.provider(&p);
        let snapshot = "a".repeat(64);
        w.browser.find_result_query = Some("[final]".into());
        w.browser.find_total = 1;
        w.browser.find_matches = vec![operations::BackupMatch {
            snapshot: snapshot.clone(),
            item: SnapshotItem {
                path: "/Documents/report[final].txt".into(),
                kind: "file".into(),
                size: 12,
            },
        }];
        w.browser.snapshots = vec![Snapshot {
            tags: vec![],
            id: snapshot.clone(),
            short_id: "aaaaaaaa".into(),
            time: "2026-01-01T00:00:00Z".into(),
            hostname: "fixture".into(),
            paths: vec!["/Documents".into()],
        }];
        w.browser.snapshots_loaded = true;
        w.browser.backup.fixture().selected_paths = vec!["/old/selection".into()];
        let ctx = egui::Context::default();
        for _ in 0..3 {
            restore_frame(&mut w, &p, &ctx, vec![]);
        }
        click_restore_label(&mut w, &p, &ctx, "Restore & inspection tools");
        for _ in 0..3 {
            restore_frame(&mut w, &p, &ctx, vec![]);
        }
        click_restore_label(&mut w, &p, &ctx, "Find a file across saved backups");
        for _ in 0..3 {
            restore_frame(&mut w, &p, &ctx, vec![]);
        }
        click_restore_label(&mut w, &p, &ctx, "Select for restore");
        assert_eq!(w.browser.backup.fixture().snapshot, snapshot);
        assert_eq!(
            w.browser.backup.fixture().selected_paths,
            vec!["/Documents/report[final].txt"]
        );
        assert!(!w.browser.backup.fixture().restore_entire);
        assert!(
            matches!(&w.runtime.jobs()[0].task, Task::SnapshotFiles { snapshot: id, directory } if *id == snapshot && directory == "/Documents")
        );
        assert!(
            !w.runtime
                .jobs()
                .iter()
                .any(|job| matches!(job.task, Task::Restore { .. }))
        );
    }

    #[test]
    fn activity_distinguishes_password_waits_from_queue_and_finished_jobs() {
        let temp = tempfile::tempdir().unwrap();
        let mut w = super::Workbench::new(temp.path().join("jobs.json"));
        // Queue persistence and password-file inspection finish independently.
        // Hold the inspection so this transition never depends on thread timing.
        let (file_ready, file_result) = std::sync::mpsc::channel();
        let file_result = std::sync::Mutex::new(file_result);
        w.file_inspection =
            crate::inspection::Cache::new(std::time::Duration::from_secs(5), move |_| {
                file_result.lock().unwrap().recv().unwrap_or(false)
            });
        let p = vaultbox::catalog::Profile {
            id: "fixture".into(),
            config: vaultbox::Config::defaults(temp.path()),
        };
        w.enqueue(&p, crate::jobs::Task::Snapshots);
        assert!(
            w.queue_wait_reason(&w.runtime.jobs()[0])
                .unwrap()
                .contains("Saving")
        );
        settle_manual_queue(&mut w);
        assert_eq!(w.activity_status(&w.runtime.jobs()[0]), "Waiting");
        assert!(
            w.activity_wait_reason(&w.runtime.jobs()[0])
                .unwrap()
                .contains("Checking backup password file")
        );
        file_ready.send(false).unwrap();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while w.activity_wait_reason(&w.runtime.jobs()[0]).is_some() {
            assert!(
                std::time::Instant::now() < deadline,
                "File check did not settle"
            );
            w.tick(&egui::Context::default(), true);
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        assert_eq!(w.activity_status(&w.runtime.jobs()[0]), "Queued");
        w.password_job = Some(w.runtime.jobs()[0].id.clone());
        assert_eq!(w.activity_status(&w.runtime.jobs()[0]), "Waiting");
        assert!(
            w.activity_wait_reason(&w.runtime.jobs()[0])
                .unwrap()
                .contains("backup password")
        );
        for width in [600., 1200.] {
            let ctx = egui::Context::default();
            for frame in 0..3 {
                let output = ctx.run(
                    egui::RawInput {
                        screen_rect: Some(egui::Rect::from_min_size(
                            egui::Pos2::ZERO,
                            egui::vec2(width, 900.),
                        )),
                        ..Default::default()
                    },
                    |ctx| {
                        egui::CentralPanel::default().show(ctx, |ui| w.jobs(ui, &p));
                    },
                );
                if frame == 2 {
                    let labels: Vec<_> = output
                        .shapes
                        .iter()
                        .filter_map(|shape| match &shape.shape {
                            egui::epaint::Shape::Text(text) => Some(text.galley.text()),
                            _ => None,
                        })
                        .collect();
                    assert!(labels.contains(&"Waiting"));
                    assert!(
                        labels
                            .iter()
                            .any(|text| text.contains("Waiting for your backup password"))
                    );
                    assert!(labels.contains(&"Cancel job"));
                }
            }
        }
        for state in [
            crate::jobs::State::Running,
            crate::jobs::State::Succeeded,
            crate::jobs::State::Failed,
            crate::jobs::State::Cancelled,
        ] {
            w.runtime.fixture().jobs[0].state = state;
            assert_eq!(w.activity_status(&w.runtime.jobs()[0]), state.label());
            assert!(w.activity_wait_reason(&w.runtime.jobs()[0]).is_none());
        }
    }

    #[test]
    fn keyring_work_has_a_specific_status_without_queue_counts() {
        let temp = tempfile::tempdir().unwrap();
        let mut workbench = super::Workbench::new(temp.path().join("jobs.json"));
        let (_sender, receiver) = std::sync::mpsc::channel();
        workbench.credential_task = Some(receiver);
        assert!(workbench.active());
        assert_eq!(workbench.status(), "Updating desktop keyring…");
    }

    #[test]
    fn compact_progress_distinguishes_unknown_totals_and_finalizing() {
        use super::compact_progress;
        use crate::jobs::Progress;
        assert_eq!(compact_progress(None, false, true).0, None);
        let mut progress = Progress {
            bytes: 1_000_000,
            total: Some(0),
            ..Default::default()
        };
        let (fraction, label) = compact_progress(Some(&progress), false, true);
        assert_eq!(fraction, None);
        assert!(label.contains("Scanning") && label.contains("total not yet known"));
        progress.total = Some(2_000_000);
        let (fraction, label) = compact_progress(Some(&progress), false, true);
        assert_eq!(fraction, Some(0.5));
        assert!(label.contains("50%") && label.contains("MB"));
        assert!(
            compact_progress(Some(&progress), true, true)
                .1
                .contains("KiB")
        );
        progress.bytes = 3_000_000;
        progress.errors = 2;
        let (fraction, label) = compact_progress(Some(&progress), false, true);
        assert_eq!(fraction, Some(1.));
        assert!(label.contains("Finalizing snapshot") && label.contains("2 reported errors"));
        assert!(!label.contains("Completed"));
        assert!(
            compact_progress(Some(&progress), false, false)
                .1
                .contains("Finishing operation")
        );
    }

    use super::*;
    fn settle_plan_checks(w: &mut Workbench) {
        w.runtime.watch_plans(&w.plans.items);
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
        while w
            .plans
            .items
            .iter()
            .filter(|plan| plan.enabled)
            .any(|plan| {
                matches!(
                    w.runtime.plan_status(plan),
                    crate::plan_monitor::Status::Checking
                )
            })
        {
            assert!(std::time::Instant::now() < deadline);
            w.tick(&egui::Context::default(), true);
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
    }
    fn settle_manual_queue(w: &mut Workbench) {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(8);
        while w.runtime.state_pending() {
            w.tick(&egui::Context::default(), true);
            assert!(std::time::Instant::now() < deadline, "Queue did not settle");
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
    }
    fn settle_dispatch(w: &mut Workbench) {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while w.runtime.dispatch_pending() {
            w.tick(&egui::Context::default(), true);
            assert!(
                std::time::Instant::now() < deadline,
                "Scheduled dispatch did not finish"
            );
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
    }

    #[test]
    fn restore_review_escape_cancels_and_start_queues_exact_selection() {
        let dir = tempfile::tempdir().unwrap();
        let mut w = Workbench::new(dir.path().join("jobs.json"));
        let p = Profile {
            id: "fixture".into(),
            config: vaultbox::Config::defaults(dir.path()),
        };
        let destination = dir.path().join("restored");
        let task = Task::Restore {
            snapshot: "a".repeat(64),
            paths: vec!["/Documents/file [1].txt".into()],
            destination: destination.clone(),
        };
        w.review(&p, task.clone());
        let ctx = egui::Context::default();
        assert!(w.review.is_some(), "{:?}", w.error);
        for _ in 0..2 {
            let _ = ctx.run(
                egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(
                        egui::Pos2::ZERO,
                        egui::vec2(1100., 900.),
                    )),
                    ..Default::default()
                },
                |ctx| w.dialogs(ctx, &p),
            );
        }
        let output = ctx.run(
            egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(1100., 900.),
                )),
                ..Default::default()
            },
            |ctx| w.dialogs(ctx, &p),
        );
        let labels: Vec<_> = output
            .shapes
            .iter()
            .filter_map(|s| match &s.shape {
                egui::epaint::Shape::Text(t) => Some(t.galley.text()),
                _ => None,
            })
            .collect();
        assert!(labels.contains(&"Start restore"));
        assert!(
            labels.contains(
                &destination
                    .join("Documents/file [1].txt")
                    .display()
                    .to_string()
                    .as_str()
            )
        );
        let _ = ctx.run(
            egui::RawInput {
                events: vec![egui::Event::Key {
                    key: egui::Key::Escape,
                    physical_key: None,
                    pressed: true,
                    repeat: false,
                    modifiers: egui::Modifiers::NONE,
                }],
                ..Default::default()
            },
            |ctx| w.dialogs(ctx, &p),
        );
        assert!(w.review.is_none());
        assert!(w.runtime.jobs().is_empty());
        assert!(!destination.exists());
        w.review(&p, task.clone());
        click_dialog(&mut w, &p, "Start restore");
        assert!(w.review.is_none());
        assert_eq!(w.runtime.jobs().len(), 1);
        assert_eq!(w.runtime.jobs()[0].task, task);
        assert!(
            !destination.exists(),
            "Queueing must not itself create restored files"
        );
    }

    #[test]
    fn backup_search_shortcuts_preserve_restore_selection_and_respect_disabled_ui() {
        let temp = tempfile::tempdir().unwrap();
        let mut w = Workbench::new(temp.path().join("jobs.json"));
        let p = Profile {
            id: "fixture".into(),
            config: vaultbox::Config::defaults(temp.path()),
        };
        w.provider(&p);
        w.browser.snapshots_loaded = true;
        w.browser.snapshot_filter = "old search".into();
        w.browser.backup.fixture().selected_paths = vec!["/Documents/keep.txt".into()];
        let ctx = egui::Context::default();
        let key = |key, modifiers| egui::Event::Key {
            key,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers,
        };
        restore_frame(&mut w, &p, &ctx, vec![]);
        restore_frame(
            &mut w,
            &p,
            &ctx,
            vec![key(egui::Key::Escape, egui::Modifiers::NONE)],
        );
        assert_eq!(
            w.browser.snapshot_filter, "old search",
            "Unfocused search is untouched"
        );
        restore_frame(
            &mut w,
            &p,
            &ctx,
            vec![key(egui::Key::F, egui::Modifiers::CTRL)],
        );
        restore_frame(
            &mut w,
            &p,
            &ctx,
            vec![key(egui::Key::Escape, egui::Modifiers::NONE)],
        );
        assert!(w.browser.snapshot_filter.is_empty());
        assert_eq!(
            w.browser.backup.fixture().selected_paths,
            vec!["/Documents/keep.txt"]
        );
        assert!(w.runtime.jobs().is_empty());
        w.browser.snapshot_filter = "keep disabled".into();
        let _ = ctx.run(
            egui::RawInput {
                events: vec![key(egui::Key::Escape, egui::Modifiers::NONE)],
                ..Default::default()
            },
            |ctx| {
                egui::CentralPanel::default().show(ctx, |ui| {
                    ui.disable();
                    w.restores(ui, &p);
                });
            },
        );
        assert_eq!(w.browser.snapshot_filter, "keep disabled");
    }

    #[test]
    fn backup_load_failures_preserve_selection_and_retry_exact_folder() {
        let temp = tempfile::tempdir().unwrap();
        let mut w = Workbench::new(temp.path().join("jobs.json"));
        let p = Profile {
            id: "fixture".into(),
            config: vaultbox::Config::defaults(temp.path()),
        };
        w.provider(&p);
        w.browser.snapshots_loaded = true;
        w.browser.backup.fixture().snapshot = "fixture-snapshot".into();
        w.browser.backup.fixture().snapshot_loaded = true;
        w.browser.backup.fixture().snapshot_directory = "/Documents".into();
        w.browser.backup.fixture().selected_paths = vec!["/Documents/keep.txt".into()];
        w.enqueue(&p, Task::Snapshots);
        w.runtime.fixture().jobs.last_mut().unwrap().state = State::Failed;
        w.enqueue(
            &p,
            Task::SnapshotFiles {
                snapshot: "fixture-snapshot".into(),
                directory: "/Pictures/Årsbilder [1]".into(),
            },
        );
        let ctx = egui::Context::default();
        for state in [State::Failed, State::Cancelled, State::Interrupted] {
            w.runtime.fixture().jobs.last_mut().unwrap().state = state;
            let output = restore_frame(&mut w, &p, &ctx, vec![]);
            let labels: Vec<_> = output
                .shapes
                .iter()
                .filter_map(|s| match &s.shape {
                    egui::epaint::Shape::Text(t) => Some(t.galley.text()),
                    _ => None,
                })
                .collect();
            assert!(labels.contains(&"Retry saved backups"));
            assert!(labels.contains(&"Retry backup folder"));
            assert!(!labels.contains(&"This snapshot folder is empty."));
            assert!(
                !labels
                    .iter()
                    .any(|s| s.starts_with("No saved backups in this repository"))
            );
            assert_eq!(
                w.browser.backup.fixture().selected_paths,
                vec!["/Documents/keep.txt"]
            );
        }
        for _ in 0..3 {
            restore_frame(&mut w, &p, &ctx, vec![]);
        }
        click_restore_label(&mut w, &p, &ctx, "Retry backup folder");
        assert_eq!(w.runtime.jobs().len(), 3);
        assert!(
            matches!(&w.runtime.jobs().last().unwrap().task, Task::SnapshotFiles { snapshot, directory } if snapshot == "fixture-snapshot" && directory == "/Pictures/Årsbilder [1]")
        );
        assert_eq!(w.browser.backup.fixture().snapshot_directory, "/Documents");
        assert_eq!(
            w.browser.backup.fixture().selected_paths,
            vec!["/Documents/keep.txt"]
        );
        w.password_job = Some(w.runtime.jobs().last().unwrap().id.clone());
        let output = restore_frame(&mut w, &p, &ctx, vec![]);
        assert!(output.shapes.iter().any(|s| matches!(&s.shape, egui::epaint::Shape::Text(t) if t.galley.text() == "Waiting for your backup password")));
    }

    #[test]
    fn folder_failure_is_not_empty_and_retry_targets_the_requested_folder() {
        let temp = tempfile::tempdir().unwrap();
        let mut w = Workbench::new(temp.path().join("jobs.json"));
        let p = Profile {
            id: "fixture".into(),
            config: vaultbox::Config::defaults(temp.path()),
        };
        w.provider(&p);
        w.browser.loaded = true;
        w.browser.directory = "Documents".into();
        w.enqueue(
            &p,
            Task::List {
                directory: "Pictures/Årsbilder [1]".into(),
            },
        );
        let ctx = egui::Context::default();
        let frame = |w: &mut Workbench, events| {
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
                    egui::CentralPanel::default().show(ctx, |ui| w.files(ui, &p));
                },
            )
        };
        for state in [State::Failed, State::Cancelled, State::Interrupted] {
            w.runtime.fixture().jobs.last_mut().unwrap().state = state;
            let output = frame(&mut w, vec![]);
            let labels: Vec<_> = output
                .shapes
                .iter()
                .filter_map(|s| match &s.shape {
                    egui::epaint::Shape::Text(t) => Some(t.galley.text()),
                    _ => None,
                })
                .collect();
            assert!(labels.contains(&"Folder contents could not be confirmed"));
            assert!(!labels.contains(&"No files yet"));
            assert!(
                labels
                    .iter()
                    .any(|s| s.contains("previously loaded contents of /Documents"))
            );
        }
        for _ in 0..3 {
            frame(&mut w, vec![]);
        }
        let output = frame(&mut w, vec![]);
        let pos = output
            .shapes
            .iter()
            .find_map(|s| match &s.shape {
                egui::epaint::Shape::Text(t) if t.galley.text() == "Retry folder" => {
                    Some(t.pos + t.galley.size() * 0.5)
                }
                _ => None,
            })
            .unwrap();
        for pressed in [true, false] {
            frame(
                &mut w,
                vec![
                    egui::Event::PointerMoved(pos),
                    egui::Event::PointerButton {
                        pos,
                        button: egui::PointerButton::Primary,
                        pressed,
                        modifiers: egui::Modifiers::NONE,
                    },
                ],
            );
        }
        assert_eq!(w.runtime.jobs().len(), 2);
        assert!(
            matches!(&w.runtime.jobs().last().unwrap().task, Task::List { directory } if directory == "Pictures/Årsbilder [1]")
        );
        assert_eq!(w.browser.directory, "Documents");
        w.runtime.fixture().jobs.last_mut().unwrap().state = State::Succeeded;
        let output = frame(&mut w, vec![]);
        assert!(output.shapes.iter().any(|s| matches!(&s.shape, egui::epaint::Shape::Text(t) if t.galley.text() == "No files yet")));
    }

    #[test]
    fn files_toolbar_groups_navigation_and_copies_exact_remote_paths() {
        let temp = tempfile::tempdir().unwrap();
        let mut w = Workbench::new(temp.path().join("jobs.json"));
        let mut p = Profile {
            id: "fixture".into(),
            config: vaultbox::Config::defaults(temp.path()),
        };
        p.config.name = "Test storage".into();
        p.config.vault_remote = "fixture:base".into();
        w.provider(&p);
        w.browser.loaded = true;
        w.browser.directory = "Documents/Photos".into();
        let ctx = egui::Context::default();
        let frame = |w: &mut Workbench, events| {
            ctx.run(
                egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(
                        egui::Pos2::ZERO,
                        egui::vec2(1300., 900.),
                    )),
                    events,
                    ..Default::default()
                },
                |ctx| {
                    egui::CentralPanel::default().show(ctx, |ui| w.files(ui, &p));
                },
            )
        };
        frame(&mut w, vec![]);
        let output = frame(&mut w, vec![]);
        let position = |label: &str| {
            output
                .shapes
                .iter()
                .find_map(|shape| {
                    if let egui::epaint::Shape::Text(t) = &shape.shape {
                        (t.galley.text() == label).then_some(t.pos + t.galley.size() * 0.5)
                    } else {
                        None
                    }
                })
                .unwrap_or_else(|| panic!("Missing {label}"))
        };
        assert!((position("Back").y - position("Documents").y).abs() < 3.);
        assert!(
            position("Filter this folder").x > position("Upload files…").x + 200.,
            "filter={:?} upload={:?}",
            position("Filter this folder"),
            position("Upload files…")
        );
        let copy = position("Copy path");
        frame(
            &mut w,
            vec![
                egui::Event::PointerMoved(copy),
                egui::Event::PointerButton {
                    pos: copy,
                    button: egui::PointerButton::Primary,
                    pressed: true,
                    modifiers: egui::Modifiers::NONE,
                },
            ],
        );
        let copied = frame(
            &mut w,
            vec![egui::Event::PointerButton {
                pos: copy,
                button: egui::PointerButton::Primary,
                pressed: false,
                modifiers: egui::Modifiers::NONE,
            }],
        );
        assert_eq!(
            copied.platform_output.copied_text,
            "fixture:base/Documents/Photos"
        );
        assert!(w.runtime.jobs().is_empty());
        let breadcrumb = position("Documents");
        frame(
            &mut w,
            vec![
                egui::Event::PointerMoved(breadcrumb),
                egui::Event::PointerButton {
                    pos: breadcrumb,
                    button: egui::PointerButton::Primary,
                    pressed: true,
                    modifiers: egui::Modifiers::NONE,
                },
            ],
        );
        frame(
            &mut w,
            vec![egui::Event::PointerButton {
                pos: breadcrumb,
                button: egui::PointerButton::Primary,
                pressed: false,
                modifiers: egui::Modifiers::NONE,
            }],
        );
        assert!(
            matches!(&w.runtime.jobs().last().unwrap().task,Task::List {directory} if directory=="Documents")
        );
    }

    #[test]
    fn file_actions_stay_visible_below_lists_and_filter_preserves_safe_selection() {
        let temp = tempfile::tempdir().unwrap();
        let mut w = Workbench::new(temp.path().join("jobs.json"));
        let p = Profile {
            id: "fixture".into(),
            config: vaultbox::Config::defaults(temp.path()),
        };
        w.provider(&p);
        w.browser.loaded = true;
        w.browser.directory = "Documents".into();
        w.browser.items = (0..200)
            .map(|i| FileItem {
                name: format!("report {i:03}.txt"),
                path: format!("report {i:03}.txt"),
                size: 1234,
                is_dir: false,
                mod_time: "2026-01-01T12:00:00Z".into(),
            })
            .collect();
        w.browser.selected = w.browser.items.last().cloned();
        let ctx = egui::Context::default();
        let frame = |w: &mut Workbench, events| {
            ctx.run(
                egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(
                        egui::Pos2::ZERO,
                        egui::vec2(560., 650.),
                    )),
                    events,
                    ..Default::default()
                },
                |ctx| {
                    egui::CentralPanel::default().show(ctx, |ui| w.files(ui, &p));
                },
            )
        };
        let click = |w: &mut Workbench, label: &str| {
            for _ in 0..3 {
                frame(w, vec![]);
            }
            let output = frame(w, vec![]);
            let pos = output
                .shapes
                .iter()
                .find_map(|shape| match &shape.shape {
                    egui::epaint::Shape::Text(t) if t.galley.text() == label => {
                        let pos = t.pos + t.galley.size() * 0.5;
                        assert!(shape.clip_rect.contains(pos), "Clipped action: {label}");
                        assert!(pos.y < 650., "Offscreen action: {label}");
                        Some(pos)
                    }
                    _ => None,
                })
                .unwrap_or_else(|| panic!("Missing action: {label}"));
            frame(
                w,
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
                vec![egui::Event::PointerButton {
                    pos,
                    button: egui::PointerButton::Primary,
                    pressed: false,
                    modifiers: egui::Modifiers::NONE,
                }],
            );
        };
        click(&mut w, "Download…");
        assert!(
            matches!(&w.compose, Some((_, Task::Download { path, .. })) if path == "Documents/report 199.txt")
        );
        assert!(
            w.runtime.jobs().is_empty(),
            "Download still requires review"
        );
        w.compose = None;
        let first_row_y = |output: egui::FullOutput| {
            output
                .shapes
                .iter()
                .find_map(|shape| match &shape.shape {
                    egui::epaint::Shape::Text(t) if t.galley.text() == "report 000.txt" => {
                        Some(t.pos.y)
                    }
                    _ => None,
                })
                .expect("First row is visible")
        };
        let selected_y = first_row_y(frame(&mut w, vec![]));
        click(&mut w, "Clear selection");
        let cleared_y = first_row_y(frame(&mut w, vec![]));
        assert!(
            (selected_y - cleared_y).abs() < 1.,
            "Clearing selection moved the file rows"
        );
        click(&mut w, "report 000.txt");
        assert_eq!(w.browser.selected.as_ref().unwrap().path, "report 000.txt");
        assert!(
            (first_row_y(frame(&mut w, vec![])) - cleared_y).abs() < 1.,
            "Selecting a file moved the rows"
        );
        click(&mut w, "More actions");
        click(&mut w, "Move to trash…");
        assert!(
            matches!(&w.review, Some(review) if matches!(&review.task, Task::Trash { source, .. } if source == "Documents/report 000.txt"))
        );
        assert!(
            w.runtime.jobs().is_empty(),
            "Trash still requires explicit review"
        );
        w.review = None;
        frame(
            &mut w,
            vec![egui::Event::Key {
                key: egui::Key::F,
                physical_key: None,
                pressed: true,
                repeat: false,
                modifiers: egui::Modifiers::CTRL,
            }],
        );
        frame(&mut w, vec![egui::Event::Text("no matching name".into())]);
        assert_eq!(w.browser.filter, "no matching name");
        assert!(
            w.browser.selected.is_none(),
            "Filtered-out files cannot remain actionable"
        );
        assert!(w.browser.visible.is_empty());
        click(&mut w, "Clear filter");
        assert!(w.browser.filter.is_empty());
        assert_eq!(w.browser.visible.len(), 200);
        assert!(w.runtime.jobs().is_empty());
    }

    #[test]
    fn folder_history_shortcuts_wait_for_completion_and_reset_with_storage() {
        let temp = tempfile::tempdir().unwrap();
        let mut w = Workbench::new(temp.path().join("jobs.json"));
        let p = Profile {
            id: "fixture".into(),
            config: vaultbox::Config::defaults(temp.path()),
        };
        w.provider(&p);
        w.browser.loaded = true;
        w.browser.directory = "B".into();
        for directory in ["", "A", "B"] {
            w.browser.history.loaded("fixture", directory);
        }
        w.browser.filter = "old folder filter".into();
        let ctx = egui::Context::default();
        let shortcut = |w: &mut Workbench, key| {
            let _ = ctx.run(
                egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(
                        egui::Pos2::ZERO,
                        egui::vec2(900., 700.),
                    )),
                    events: vec![egui::Event::Key {
                        key,
                        physical_key: None,
                        pressed: true,
                        repeat: false,
                        modifiers: egui::Modifiers::ALT,
                    }],
                    ..Default::default()
                },
                |ctx| {
                    egui::CentralPanel::default().show(ctx, |ui| w.files(ui, &p));
                },
            );
        };
        let complete = |w: &mut Workbench, result| {
            let job = w.runtime.fixture().jobs.last_mut().unwrap();
            job.state = State::Running;
            let id = job.id.clone();
            w.runtime.test_running(Some(id));
            let (tx, rx) = mpsc::channel();
            w.runtime.test_receive(rx);
            tx.send(Message::Done(result)).unwrap();
            settle_completion(w);
        };
        shortcut(&mut w, egui::Key::ArrowLeft);
        assert!(matches!(&w.runtime.jobs()[0].task, Task::List { directory } if directory == "A"));
        shortcut(&mut w, egui::Key::ArrowLeft);
        assert_eq!(
            w.runtime.jobs().len(),
            1,
            "Do not queue another navigation while loading"
        );
        assert_eq!(w.browser.directory, "B");
        complete(&mut w, Err("Fixture connection failed".into()));
        assert_eq!(w.browser.directory, "B");
        assert_eq!(w.browser.filter, "old folder filter");
        assert!(w.browser.history.target(true).is_none());
        shortcut(&mut w, egui::Key::ArrowLeft);
        complete(
            &mut w,
            Ok(Output::Files {
                directory: "A".into(),
                items: vec![],
            }),
        );
        assert_eq!(w.browser.directory, "A");
        assert!(w.browser.filter.is_empty());
        shortcut(&mut w, egui::Key::ArrowRight);
        assert!(
            matches!(&w.runtime.jobs().last().unwrap().task, Task::List { directory } if directory == "B")
        );
        complete(
            &mut w,
            Ok(Output::Files {
                directory: "B".into(),
                items: vec![],
            }),
        );
        w.browser.filter = "keep on refresh".into();
        w.enqueue(
            &p,
            Task::List {
                directory: "B".into(),
            },
        );
        complete(
            &mut w,
            Ok(Output::Files {
                directory: "B".into(),
                items: vec![],
            }),
        );
        assert_eq!(w.browser.filter, "keep on refresh");
        assert_eq!(w.browser.history.target(false).unwrap().1, "A");
        let mut other = p.clone();
        other.id = "other".into();
        w.provider(&other);
        assert!(w.browser.history.target(false).is_none());
        assert!(w.browser.history.target(true).is_none());
    }

    fn settle_completion(workbench: &mut Workbench) {
        let until = std::time::Instant::now() + std::time::Duration::from_secs(3);
        loop {
            workbench.tick(&egui::Context::default(), true);
            if !workbench.runtime.running() {
                break;
            }
            assert!(
                std::time::Instant::now() < until,
                "Completion was not persisted"
            );
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
    }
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
            workbench.runtime.fixture().jobs[0].state = State::Running;
            let id = workbench.runtime.jobs()[0].id.clone();
            workbench.runtime.test_running(Some(id));
            if cancelled {
                workbench.runtime.request_cancel();
            }
            let (tx, rx) = mpsc::channel();
            workbench.runtime.test_receive(rx);
            tx.send(Message::Done(Err("connection interrupted".into())))
                .unwrap();
            settle_completion(&mut workbench);
            assert_eq!(
                workbench.runtime.fixture().jobs[0].state,
                if cancelled {
                    State::Cancelled
                } else {
                    State::Failed
                }
            );
            assert_eq!(workbench.error.is_none(), cancelled);
            assert_eq!(
                workbench.runtime.fixture().jobs[0].detail,
                "connection interrupted"
            );
            assert!(!workbench.active());
        }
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
            while w.runtime.running() {
                w.tick(&ctx, true);
                assert!(Instant::now() < deadline);
                thread::sleep(Duration::from_millis(10));
            }
        };
        w.enqueue(&p, Task::Snapshots);
        w.launch(0, "incorrect-fixture".into(), &ctx);
        wait(&mut w);
        assert_eq!(w.runtime.fixture().jobs[0].state, State::Failed);
        assert!(!w.credentials.available(&p.config.repository));
        w.enqueue(&p, Task::Snapshots);
        w.launch(1, "fixture-password".into(), &ctx);
        wait(&mut w);
        assert_eq!(w.runtime.fixture().jobs[1].state, State::Succeeded);
        assert!(w.credentials.available(&p.config.repository));
        assert_eq!(w.browser.snapshots.len(), 1);
        let snapshot = w.browser.snapshots[0].id.clone();
        w.browser.backup.fixture().snapshot = snapshot.clone();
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
        assert_eq!(w.runtime.fixture().jobs[2].state, State::Succeeded);
        assert_eq!(w.browser.backup.fixture().snapshot_items.len(), 1);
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
        let id = w.runtime.fixture().jobs.last().unwrap().id.clone();
        w.password_job = Some(id.clone());
        w.password = "fixture-secret".into();
        // A live process must never be abandoned by the quit path.
        w.runtime.test_running(Some(id));
        assert!(!w.cancel_queued_for_quit());
        assert!(w.active());
        w.runtime.test_running(None);
        assert!(!w.cancel_queued_for_quit());
        settle_manual_queue(&mut w);
        assert!(w.cancel_queued_for_quit());
        assert!(!w.active());
        assert!(w.password_job.is_none());
        assert!(w.password.is_empty());
        assert_eq!(
            w.runtime.fixture().jobs.last().unwrap().state,
            State::Cancelled
        );
        drop(w);
        let mut w = Workbench::new(path);
        assert_eq!(
            w.runtime.fixture().jobs.last().unwrap().state,
            State::Cancelled
        );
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
        settle_manual_queue(&mut w);
        std::fs::remove_file(&path).unwrap();
        std::fs::create_dir(&path).unwrap();
        w.launch(0, "fixture-password".into(), &egui::Context::default());
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while w.runtime.running() {
            w.tick(&egui::Context::default(), true);
            assert!(std::time::Instant::now() < deadline);
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        assert!(w.runtime.blocked());
        assert!(!w.runtime.running());
        assert!(
            w.runtime.test_receiver().is_none(),
            "No worker may run without durable start state"
        );
        assert_eq!(w.runtime.fixture().jobs[0].state, State::Interrupted);
        assert!(w.runtime.fixture().jobs[0].detail.contains("not started"));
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
        let selected = w.runtime.fixture().jobs[0].clone();
        w.runtime.fixture().jobs.clear();
        for n in 0..260 {
            let mut old = selected.clone();
            old.id = format!("old-{n}");
            old.state = State::Succeeded;
            w.runtime.fixture().jobs.push(old);
        }
        w.runtime.fixture().jobs.push(selected.clone());
        w.launch(260, String::new(), &egui::Context::default());
        let Message::StartSaved(committed) = w
            .runtime
            .test_receiver()
            .unwrap()
            .recv_timeout(std::time::Duration::from_secs(5))
            .unwrap()
        else {
            panic!("Expected durable start before command output");
        };
        assert_eq!(committed.jobs.len(), 250);
        assert_eq!(committed.jobs.last().unwrap().id, selected.id);
        assert_eq!(w.runtime.running_id(), Some(selected.id.as_str()));
        assert_eq!(w.runtime.fixture().jobs.last().unwrap().id, selected.id);
        let saved: crate::jobs::Journal =
            serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
        assert_eq!(saved.jobs.last().unwrap().state, State::Running);
        let result = w
            .runtime
            .test_receiver()
            .unwrap()
            .recv_timeout(std::time::Duration::from_secs(5))
            .unwrap();
        assert!(matches!(result, Message::Done(Err(e)) if e.contains("Select an item")));
        assert!(!d.path().join("unused").exists());
    }

    #[test]
    fn journal_failure_preserves_intent_and_does_not_consume_schedules() {
        let d = tempfile::tempdir().unwrap();
        let mut w = Workbench::new(d.path().join("jobs.json"));
        let mut config = vaultbox::Config::defaults(d.path());
        let password = d.path().join("password");
        std::fs::write(&password, "fixture-only").unwrap();
        config.password_file = Some(password);
        config.excludes = d.path().join("excludes");
        std::fs::write(&config.excludes, "").unwrap();
        let p = Profile {
            id: "fixture".into(),
            config,
        };
        w.review(&p, Task::Snapshots);
        std::fs::create_dir(d.path().join("jobs.json")).unwrap();
        click_dialog(&mut w, &p, "Queue operation");
        settle_manual_queue(&mut w);
        assert!(
            w.review.is_none(),
            "Accepted queue intent is now visible in Activity"
        );
        assert_eq!(w.runtime.jobs().len(), 1);
        assert_eq!(w.runtime.jobs()[0].state, State::Interrupted);
        assert!(matches!(w.runtime.jobs()[0].task, Task::Snapshots));
        assert!(w.runtime.blocked());
        assert!(
            w.error
                .as_deref()
                .unwrap()
                .contains("Cannot save job journal")
        );
        w.review = None;
        w.error = None;
        w.runtime.test_unblock();
        w.runtime.fixture().jobs.clear(); // Independent scheduled-write failure scenario.
        w.plans.version = 1;
        for id in ["first", "second"] {
            w.plans.items.push(crate::plans::Plan {
                computer: None,
                wait_for_network: true,
                conditions: Default::default(),
                source_mounts: None,
                id: id.into(),
                name: id.into(),
                provider_id: p.id.clone(),
                config: p.config.clone(),
                folders: vec![d.path().into()],
                interval_hours: 24,
                enabled: true,
                next_due: 1,
                automatic_retention: None,
                hooks: Default::default(),
                retention: Default::default(),
            });
        }
        settle_plan_checks(&mut w);
        w.schedule(&[p], false);
        settle_dispatch(&mut w);
        assert!(w.runtime.blocked());
        assert!(w.runtime.fixture().jobs.is_empty());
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
        click_dialog(&mut w, &p, "Start download");
        assert!(w.review.is_some());
        assert!(w.runtime.fixture().jobs.is_empty());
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
            settle_manual_queue(&mut w);
            w.tick(&egui::Context::default(), false);
            assert!(w.password_job.is_some());
            assert!(!w.runtime.running());
            assert_eq!(w.runtime.fixture().jobs[0].state, State::Queued);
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
        w.runtime.fixture().jobs[0].state = State::Failed;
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
                        let id = ui
                            .make_persistent_id(("activity-job", &w.runtime.fixture().jobs[0].id));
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
        assert!(text.iter().any(|s| s.contains("No matching jobs")));
        assert_eq!(w.runtime.fixture().jobs.len(), 1);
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
        let mut job = w.runtime.fixture().jobs[0].clone();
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
        filter = JobFilter::default();
        job.state = State::Succeeded;
        job.task = Task::List {
            directory: "/Documents/Report".into(),
        };
        assert!(!filter.matches(&job, &p.id));
        assert!(filter.hides_browsing(&job));
        filter.show_browsing = true;
        filter.query = "documents/report".into();
        assert!(filter.matches(&job, &p.id));
        filter.query = "no matching path".into();
        assert!(!filter.matches(&job, &p.id));
        filter.query = job.provider_name.to_lowercase();
        assert!(filter.matches(&job, &p.id));
        filter = JobFilter::default();
        for state in [
            State::Queued,
            State::Running,
            State::Failed,
            State::Interrupted,
            State::Cancelled,
        ] {
            job.state = state;
            assert!(
                filter.matches(&job, &p.id),
                "Browsing status {state:?} must remain visible"
            );
        }
        job.state = State::Succeeded;
        job.task = Task::Check { read_data: true };
        assert!(
            filter.matches(&job, &p.id),
            "Integrity checks must not be treated as browsing noise"
        );
        filter.query = "check".into();
        assert!(filter.matches(&job, &p.id));
        assert_eq!(
            w.runtime.fixture().jobs[0].state,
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
        w.runtime.fixture().jobs[0].state = State::Succeeded;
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
        w.runtime.fixture().jobs[1].state = State::Failed;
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
        assert_eq!(w.runtime.fixture().jobs.len(), 1);
        click(&mut w, &p, &ctx, "Analyze folders and largest files");
        assert_eq!(
            w.runtime.fixture().jobs.len(),
            1,
            "Pending scans must not be duplicated"
        );
        w.runtime.fixture().jobs[0].state = State::Succeeded;
        w.runtime.fixture().jobs[0].detail = "Historical fixture report".into();
        click(&mut w, &p, &ctx, "Analyze folders and largest files");
        assert_eq!(w.runtime.fixture().jobs.len(), 2);
        w.runtime.fixture().jobs[1].state = State::Failed;
        w.runtime.fixture().jobs[1].detail = "Scan failed".into();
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
    fn backup_search_matches_metadata_without_changing_restore_scope() {
        let snapshots = vec![
            Snapshot {
                tags: vec![],
                id: "a".repeat(64),
                short_id: "aaaaaaaa".into(),
                time: "2026-01-02T12:00:00Z".into(),
                hostname: "Laptop".into(),
                paths: vec!["/home/test/Årsbilder".into()],
            },
            Snapshot {
                tags: vec![],
                id: "b".repeat(64),
                short_id: "bbbbbbbb".into(),
                time: "2026-02-03T13:00:00Z".into(),
                hostname: "Desktop".into(),
                paths: vec!["/home/test/Documents".into()],
            },
        ];
        for query in [
            " LAPTOP ",
            "2026-01-02",
            "2026-01-02 12:00",
            "ÅRSBILDER",
            "aaaaaaaa",
        ] {
            assert_eq!(
                visible_snapshots(&snapshots, query, false),
                vec![0],
                "{query}"
            );
        }
        assert_eq!(visible_snapshots(&snapshots, "documents", false), vec![1]);
        assert_eq!(visible_snapshots(&snapshots, "", false), vec![0, 1]);
        assert!(visible_snapshots(&snapshots, "missing", false).is_empty());
        let temp = tempfile::tempdir().unwrap();
        let mut w = Workbench::new(temp.path().join("jobs.json"));
        let p = Profile {
            id: "fixture".into(),
            config: vaultbox::Config::defaults(temp.path()),
        };
        w.provider(&p);
        w.browser.snapshots = snapshots;
        w.browser.snapshots_loaded = true;
        w.browser.backup.fixture().snapshot = "a".repeat(64);
        w.browser.backup.fixture().selected_paths =
            vec!["/home/test/Årsbilder/photo [1].jpg".into()];
        w.browser.snapshot_filter = "Desktop".into();
        w.destination = temp.path().join("restore").display().to_string();
        let ctx = egui::Context::default();
        restore_frame(&mut w, &p, &ctx, vec![]);
        let output = restore_frame(&mut w, &p, &ctx, vec![]);
        assert_eq!(w.browser.snapshot_visible, vec![1]);
        assert!(output.shapes.iter().any(|shape| matches!(&shape.shape, egui::epaint::Shape::Text(t) if t.galley.text().contains("selected backup is hidden"))));
        assert_eq!(w.browser.backup.fixture().snapshot, "a".repeat(64));
        assert_eq!(
            w.browser.backup.fixture().selected_paths,
            vec!["/home/test/Årsbilder/photo [1].jpg"]
        );
        assert!(!w.browser.backup.fixture().restore_entire);
        assert!(w.runtime.jobs().is_empty());
        click_restore_label(&mut w, &p, &ctx, "Clear backup search");
        assert_eq!(w.browser.snapshot_visible, vec![0, 1]);
        assert_eq!(w.browser.backup.fixture().snapshot, "a".repeat(64));
        assert!(w.runtime.jobs().is_empty());
        let refreshed = vec![w.browser.snapshots[1].clone()];
        w.enqueue(&p, Task::Snapshots);
        let job = w.runtime.fixture().jobs.last_mut().unwrap();
        job.state = State::Running;
        let id = job.id.clone();
        w.runtime.test_running(Some(id));
        let (tx, rx) = mpsc::channel();
        w.runtime.test_receive(rx);
        tx.send(Message::Done(Ok(Output::Snapshots(refreshed))))
            .unwrap();
        settle_completion(&mut w);
        restore_frame(&mut w, &p, &ctx, vec![]);
        assert_eq!(
            w.browser.snapshot_visible,
            vec![0],
            "Refresh invalidates cached search indices"
        );
        assert_eq!(
            w.browser.backup.fixture().snapshot,
            "a".repeat(64),
            "Refresh must not silently choose another backup"
        );
    }

    #[test]
    fn snapshot_breadcrumbs_and_selection_review_preserve_literal_restore_paths() {
        assert_eq!(
            snapshot_breadcrumbs("/Documents/Årsbilder [1]"),
            vec![
                ("Documents".into(), "/Documents".into()),
                ("Årsbilder [1]".into(), "/Documents/Årsbilder [1]".into()),
            ]
        );
        assert!(snapshot_breadcrumbs("/").is_empty());
        let mut item = SnapshotItem {
            path: "/example".into(),
            kind: "dir".into(),
            size: 0,
        };
        assert_eq!(snapshot_item_description(&item, false), "Folder");
        item.kind = "file".into();
        item.size = 1_048_576;
        assert_eq!(snapshot_item_description(&item, true), "1.00 MiB");
        assert_eq!(snapshot_item_description(&item, false), "1.05 MB");
        item.kind = "symlink".into();
        assert_eq!(snapshot_item_description(&item, false), "Symbolic link");
        let dir = tempfile::tempdir().unwrap();
        let mut w = Workbench::new(dir.path().join("jobs.json"));
        let p = Profile {
            id: "fixture".into(),
            config: vaultbox::Config::defaults(dir.path()),
        };
        w.provider(&p);
        w.browser.backup.fixture().snapshot = "a".repeat(64);
        w.browser.backup.fixture().snapshot_directory = "/Documents/Årsbilder [1]".into();
        w.browser.backup.fixture().snapshot_loaded = true;
        w.browser.backup.fixture().selected_paths =
            vec!["/Pictures/old [1].jpg".into(), "/Documents/keep.txt".into()];
        w.browser.backup.fixture().snapshot_items = vec![SnapshotItem {
            path: "/Documents/Årsbilder [1]".into(),
            kind: "dir".into(),
            size: 0,
        }];
        let ctx = egui::Context::default();
        restore_frame(&mut w, &p, &ctx, vec![]);
        let layout = restore_frame(&mut w, &p, &ctx, vec![]);
        let path_x = layout
            .shapes
            .iter()
            .find_map(|shape| match &shape.shape {
                egui::epaint::Shape::Text(t) if t.galley.text() == "/Documents/Årsbilder [1]" => {
                    Some(t.pos.x)
                }
                _ => None,
            })
            .expect("Snapshot path is rendered");
        assert!(
            path_x < 100.,
            "Snapshot checkbox must stay left-aligned: {path_x}"
        );
        click_restore_label(&mut w, &p, &ctx, "Review selected paths");
        click_restore_label(&mut w, &p, &ctx, "Remove");
        assert_eq!(
            w.browser.backup.fixture().selected_paths,
            vec!["/Documents/keep.txt"]
        );
        assert!(!w.browser.backup.fixture().restore_entire);
        assert!(
            w.runtime.jobs().is_empty(),
            "Editing selection must not change storage"
        );
        click_restore_label(&mut w, &p, &ctx, "Documents");
        assert!(
            matches!(&w.runtime.jobs()[0].task, Task::SnapshotFiles { snapshot, directory } if snapshot == &"a".repeat(64) && directory == "/Documents")
        );
        assert_eq!(
            w.browser.backup.fixture().snapshot_directory,
            "/Documents/Årsbilder [1]",
            "Wait for successful navigation"
        );
        assert_eq!(
            w.browser.backup.fixture().selected_paths,
            vec!["/Documents/keep.txt"]
        );
        click_restore_label(&mut w, &p, &ctx, "Snapshot root");
        assert_eq!(
            w.runtime.jobs().len(),
            1,
            "Pending loads block another breadcrumb request"
        );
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
        w.browser.backup.fixture().snapshot = "a".repeat(64);
        w.browser.backup.fixture().snapshot_loaded = true;
        w.browser.backup.fixture().snapshot_items = vec![SnapshotItem {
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
        assert!(w.browser.backup.fixture().restore_entire);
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
            w.runtime.fixture().jobs.is_empty(),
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
        assert_eq!(w.runtime.fixture().jobs.len(), 1);
        assert!(matches!(
            w.runtime.fixture().jobs[0].task,
            Task::SnapshotFiles { .. }
        ));
    }

    #[test]
    fn batch_picker_keeps_original_destination_and_requires_confirmation() {
        let d = tempfile::tempdir().unwrap();
        let mut w = Workbench::new(d.path().join("jobs.json"));
        let p = Profile {
            id: "provider".into(),
            config: vaultbox::Config::defaults(d.path()),
        };
        let paths = vec![d.path().join("one.txt"), d.path().join("Photos")];
        w.upload_target = Some((p.clone(), "original-folder".into()));
        w.upload_picker = crate::file_picker::Picker::multiple_for_test(paths.clone());
        w.browser.directory = "other-folder".into();
        w.tick(&egui::Context::default(), true);
        let (profile, directory, selected) = w.upload_review.as_ref().unwrap();
        assert_eq!(profile.id, p.id);
        assert_eq!(directory, "original-folder");
        assert_eq!(selected, &paths);
        assert!(w.runtime.fixture().jobs.is_empty());
        assert!(w.upload_target.is_none());
    }

    #[test]
    fn file_drag_highlights_target_without_starting_upload_and_clears_on_leave() {
        let d = tempfile::tempdir().unwrap();
        let mut w = Workbench::new(d.path().join("jobs.json"));
        let p = Profile {
            id: "provider".into(),
            config: vaultbox::Config::defaults(d.path()),
        };
        w.provider(&p);
        w.browser.loaded = true;
        let ctx = egui::Context::default();
        for hovering in [false, true, false] {
            let output = ctx.run(
                egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(
                        egui::Pos2::ZERO,
                        egui::vec2(1000., 800.),
                    )),
                    events: vec![egui::Event::PointerMoved(egui::pos2(300., 200.))],
                    hovered_files: if hovering {
                        vec![egui::HoveredFile {
                            path: None,
                            mime: "text/uri-list".into(),
                        }]
                    } else {
                        Vec::new()
                    },
                    ..Default::default()
                },
                |ctx| {
                    egui::CentralPanel::default().show(ctx, |ui| w.files(ui, &p));
                },
            );
            assert_eq!(output.shapes.iter().any(|s| matches!(&s.shape, egui::epaint::Shape::Text(t) if t.galley.text().starts_with("Drop to review uploads"))), hovering);
            assert!(w.upload_review.is_none());
            assert!(w.runtime.fixture().jobs.is_empty());
        }
    }

    #[test]
    fn dropped_files_are_reviewed_without_starting_transfers() {
        let d = tempfile::tempdir().unwrap();
        let mut w = Workbench::new(d.path().join("jobs.json"));
        let p = Profile {
            id: "provider".into(),
            config: vaultbox::Config::defaults(d.path()),
        };
        w.provider(&p);
        w.browser.loaded = true;
        w.browser.directory = "destination".into();
        let ctx = egui::Context::default();
        let paths = vec![d.path().join("one.txt"), d.path().join("folder")];
        let _ = ctx.run(
            egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(1000., 800.),
                )),
                events: vec![egui::Event::PointerMoved(egui::pos2(300., 200.))],
                dropped_files: paths
                    .iter()
                    .map(|path| egui::DroppedFile {
                        path: Some(path.clone()),
                        ..Default::default()
                    })
                    .collect(),
                ..Default::default()
            },
            |ctx| {
                egui::CentralPanel::default().show(ctx, |ui| w.files(ui, &p));
            },
        );
        let (_, directory, selected) = w.upload_review.as_ref().unwrap();
        assert_eq!(directory, "destination");
        assert_eq!(selected, &paths);
        assert!(w.runtime.fixture().jobs.is_empty());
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
        assert!(w.runtime.fixture().jobs.is_empty());
        assert!(!w.file_picker.busy());
        w.file_picker = crate::file_picker::Picker::completed_for_test(Ok(None));
        w.tick(&egui::Context::default(), true);
        assert_eq!(PathBuf::from(&w.input), selected);
        w.file_picker =
            crate::file_picker::Picker::completed_for_test(Err("Portal unavailable".into()));
        w.tick(&egui::Context::default(), true);
        assert_eq!(w.error.as_deref(), Some("Portal unavailable"));
        assert_eq!(PathBuf::from(&w.input), selected);
        assert!(w.runtime.fixture().jobs.is_empty());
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
        w.browser.backup.fixture().snapshot = "a".repeat(64);
        let restore = Task::Restore {
            snapshot: w.browser.backup.fixture().snapshot.clone(),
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
        w.browser.backup.fixture().snapshot = "b".repeat(64);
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
    fn pending_plan_reload_is_nonblocking_and_blocks_scheduling_until_complete() {
        let dir = tempfile::tempdir().unwrap();
        let mut w = Workbench::new(dir.path().join("jobs.json"));
        let ctx = egui::Context::default();
        let (tx, rx) = mpsc::channel();
        w.plan_reload = Some(rx);
        for _ in 0..100 {
            w.poll_plan_reload(&ctx);
            w.schedule(&[], false);
            w.reload_plans(&ctx); // Does not replace an in-flight read.
            assert!(w.plan_reload.is_some());
            assert!(w.runtime.jobs().is_empty());
            assert!(w.check_provider_removal("unused").is_err());
        }
        tx.send(Ok(crate::plans::Plans::default())).unwrap();
        w.poll_plan_reload(&ctx);
        assert!(w.plan_reload.is_none());
        assert!(w.check_provider_removal("unused").is_ok());
        let (tx, rx) = mpsc::channel();
        w.plan_reload = Some(rx);
        drop(tx);
        w.poll_plan_reload(&ctx);
        assert!(w.plan_reload.is_none());
        assert!(
            w.plans_error
                .as_ref()
                .unwrap()
                .contains("stopped unexpectedly")
        );
    }
    #[test]
    fn provider_removal_checks_cached_plans_and_unfinished_jobs() {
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
        w.runtime.fixture().jobs[0].state = State::Succeeded;
        assert!(w.check_provider_removal(&p.id).is_ok());
        let path = dir.path().join("plans.json");
        let mut saved = crate::plans::Plans::load(&path).unwrap();
        saved.items.push(crate::plans::Plan {
            computer: None,
            wait_for_network: true,
            conditions: Default::default(),
            source_mounts: None,
            id: "external-plan".into(),
            name: "External disabled plan".into(),
            provider_id: p.id.clone(),
            config: p.config.clone(),
            folders: vec![dir.path().join("Documents")],
            interval_hours: 24,
            enabled: false,
            next_due: 0,
            automatic_retention: None,
            hooks: Default::default(),
            retention: Default::default(),
        });
        saved.save(&path).unwrap();
        assert!(
            w.provider_plan_names(&p.id).is_empty(),
            "Fixture simulates externally added plan"
        );
        // A disk recheck is performed by the catalog worker before save.
        assert!(w.check_provider_removal(&p.id).is_ok());
        let ctx = egui::Context::default();
        w.reload_plans(&ctx);
        assert!(w.check_provider_removal(&p.id).is_err());
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
        while w.plan_reload.is_some() {
            w.poll_plan_reload(&ctx);
            assert!(std::time::Instant::now() < deadline);
            thread::sleep(std::time::Duration::from_millis(1));
        }
        assert!(
            w.check_provider_removal(&p.id).is_err(),
            "Reloaded disabled plans must remain reachable"
        );
        assert!(w.check_provider_removal("other-provider").is_ok());
        std::fs::write(&path, "invalid plan data").unwrap();
        w.reload_plans(&ctx);
        while w.plan_reload.is_some() {
            w.poll_plan_reload(&ctx);
            assert!(std::time::Instant::now() < deadline);
            thread::sleep(std::time::Duration::from_millis(1));
        }
        assert!(w.plans_error.is_some());
        assert_eq!(
            w.plans.items.len(),
            1,
            "A failed reload preserves the last plan list"
        );
        assert!(w.check_provider_removal(&p.id).is_err());
    }

    #[test]
    fn rejected_snapshot_navigation_keeps_the_current_restore_selection() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("jobs.json");
        std::fs::write(&path, "damaged").unwrap();
        let mut w = Workbench::new(path);
        let profile = Profile {
            id: "fixture".into(),
            config: vaultbox::Config::defaults(root.path()),
        };
        w.provider(&profile);
        w.browser.backup.fixture().snapshot = "original".into();
        w.browser.backup.select_paths(vec!["/keep".into()]);
        w.browse_snapshot(
            &profile,
            "replacement".into(),
            "/".into(),
            vec!["/other".into()],
        );
        assert_eq!(w.browser.backup.view().snapshot, "original");
        assert_eq!(w.browser.backup.view().selected_paths, ["/keep"]);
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
        for snapshot in ["old-snapshot", "new-snapshot"] {
            assert!(workbench.enqueue(
                &profile,
                Task::SnapshotFiles {
                    snapshot: snapshot.into(),
                    directory: "/".into(),
                }
            ));
        }
        workbench
            .browser
            .backup
            .select_paths(vec!["/keep-selection".into()]);
        settle_manual_queue(&mut workbench);
        for (index, snapshot) in ["old-snapshot", "new-snapshot"].into_iter().enumerate() {
            let job = &mut workbench.runtime.fixture().jobs[index];
            job.state = State::Running;
            let id = job.id.clone();
            workbench.runtime.test_running(Some(id));
            let (tx, rx) = mpsc::channel();
            workbench.runtime.test_receive(rx);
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
            settle_completion(&mut workbench);
            assert_eq!(workbench.browser.backup.fixture().snapshot, "new-snapshot");
            assert_eq!(
                workbench.browser.backup.fixture().selected_paths,
                vec!["/keep-selection"]
            );
            assert_eq!(
                workbench.browser.backup.fixture().snapshot_loaded,
                snapshot == "new-snapshot"
            );
        }
        assert_eq!(workbench.browser.backup.fixture().snapshot_items.len(), 1);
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
            let id = workbench.runtime.fixture().jobs[0].id.clone();
            workbench.runtime.fixture().jobs[0].state = State::Running;
            workbench.runtime.test_running(Some(id));
            let (tx, rx) = mpsc::channel();
            workbench.runtime.test_receive(rx);
            tx.send(Message::Done(if failed {
                Err("Partial move".into())
            } else {
                Ok(Output::Completed("Moved".into()))
            }))
            .unwrap();
            settle_completion(&mut workbench);
            assert_eq!(workbench.runtime.fixture().jobs.len(), 2);
            assert_eq!(
                workbench.runtime.fixture().jobs[0].state,
                if failed {
                    State::Failed
                } else {
                    State::Succeeded
                }
            );
            assert!(
                matches!(&workbench.runtime.fixture().jobs[1].task, Task::List { directory } if directory == "current")
            );
            assert!(workbench.runtime.fixture().jobs[1].automatic);
            let finished = workbench.runtime.fixture().jobs[0].clone();
            // An already queued navigation must win over the automatic refresh.
            workbench.runtime.fixture().jobs[1].task = Task::List {
                directory: "elsewhere".into(),
            };
            workbench.refresh_after_file_job(&finished);
            assert_eq!(workbench.runtime.fixture().jobs.len(), 2);
            assert!(
                matches!(&workbench.runtime.fixture().jobs[1].task, Task::List { directory } if directory == "elsewhere")
            );
            workbench.runtime.fixture().jobs.pop();
            let mut changed = profile.clone();
            changed.config.vault_remote = "other:".into();
            workbench.provider(&changed);
            workbench.refresh_after_file_job(&finished);
            assert_eq!(workbench.runtime.fixture().jobs.len(), 1);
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
    fn queued_automatic_jobs_wait_without_failing_or_blocking_manual_unlock() {
        let d = tempfile::tempdir().unwrap();
        let mut w = Workbench::new(d.path().join("jobs.json"));
        let mut config = vaultbox::Config::defaults(d.path());
        config.password_file = None;
        let p = Profile {
            id: "fixture".into(),
            config,
        };
        assert!(w.enqueue_source(
            &p,
            Task::Backup {
                hooks: Default::default(),
                computer: None,
                extra_excludes: Vec::new(),
                expected_excludes: None,
                wait_for_network: true,
                conditions: Default::default(),
                source_mounts: None,
                folders: vec![d.path().into()],
                tag: Some("vaultbox-plan-daily".into())
            },
            true
        ));
        settle_manual_queue(&mut w);
        let ctx = egui::Context::default();
        w.scheduling_paused = true;
        w.tick(&ctx, false);
        assert_eq!(w.runtime.jobs()[0].state, State::Queued);
        assert!(w.status().contains("paused"));
        w.scheduling_paused = false;
        for _ in 0..3 {
            w.tick(&ctx, false);
        }
        assert_eq!(w.runtime.jobs()[0].state, State::Queued);
        assert!(w.runtime.jobs()[0].started.is_none());
        assert!(w.password_job.is_none());
        assert!(w.error.is_none());
        assert!(w.status().contains("Unlock backups"));
        // The actual Unlock control must remain usable while automatic work waits.
        let draw = |w: &mut Workbench, events| {
            ctx.run(
                egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(
                        egui::Pos2::ZERO,
                        egui::vec2(1200., 800.),
                    )),
                    events,
                    ..Default::default()
                },
                |ctx| {
                    egui::CentralPanel::default().show(ctx, |ui| w.backup_access(ui, &p));
                },
            )
        };
        let output = draw(&mut w, vec![]);
        let pos = output
            .shapes
            .iter()
            .find_map(|shape| match &shape.shape {
                egui::epaint::Shape::Text(text) if text.galley.text() == "Unlock backups" => {
                    Some(text.pos + text.galley.size() * 0.5)
                }
                _ => None,
            })
            .expect("Unlock control");
        for pressed in [true, false] {
            draw(
                &mut w,
                vec![
                    egui::Event::PointerMoved(pos),
                    egui::Event::PointerButton {
                        pos,
                        button: egui::PointerButton::Primary,
                        pressed,
                        modifiers: egui::Modifiers::NONE,
                    },
                ],
            );
        }
        settle_manual_queue(&mut w);
        assert_eq!(w.runtime.jobs().len(), 2);
        w.tick(&ctx, false);
        assert_eq!(
            w.password_job.as_deref(),
            Some(w.runtime.jobs()[1].id.as_str())
        );
        assert_eq!(w.runtime.jobs()[0].state, State::Queued);
        assert!(!w.running());
        w.credentials
            .validated(
                &p.config.repository,
                "fixture",
                crate::credentials::Retention::Session,
                w.credentials.generation(&p.config.repository),
                &AtomicBool::new(false),
            )
            .unwrap();
        assert!(w.queue_wait_reason(&w.runtime.jobs()[0]).is_none());
        w.scheduling_paused = true;
        assert!(w.queue_wait_reason(&w.runtime.jobs()[0]).is_some());
        assert!(w.queue_wait_reason(&w.runtime.jobs()[1]).is_none());
    }

    #[test]
    fn schedule_catches_up_once_and_never_runs_changed_provider() {
        let d = tempfile::tempdir().unwrap();
        let mut w = Workbench::new(d.path().join("jobs.json"));
        let mut config = vaultbox::Config::defaults(d.path());
        let password = d.path().join("password");
        std::fs::write(&password, "fixture").unwrap();
        config.password_file = Some(password);
        config.excludes = d.path().join("excludes");
        std::fs::write(&config.excludes, "").unwrap();
        let profile = Profile {
            id: "fixture".into(),
            config: config.clone(),
        };
        w.plans.items.push(crate::plans::Plan {
            computer: None,
            wait_for_network: true,
            conditions: Default::default(),
            source_mounts: None,
            id: "plan".into(),
            name: "Test".into(),
            provider_id: profile.id.clone(),
            config,
            folders: vec![d.path().into()],
            interval_hours: 24,
            enabled: true,
            next_due: 1,
            automatic_retention: None,
            hooks: Default::default(),
            retention: Default::default(),
        });
        settle_plan_checks(&mut w);
        w.schedule(std::slice::from_ref(&profile), false);
        settle_dispatch(&mut w);
        settle_plan_checks(&mut w);
        w.schedule(std::slice::from_ref(&profile), false);
        settle_dispatch(&mut w);
        assert_eq!(w.runtime.fixture().jobs.len(), 1);
        assert!(w.runtime.fixture().jobs[0].automatic);
        assert!(w.plans.items[0].next_due > history::now());
        w.runtime.fixture().jobs[0].state = State::Succeeded;
        w.plans.items[0].next_due = 1;
        let mut changed = profile;
        changed.config.repository = "different-repository".into();
        settle_plan_checks(&mut w);
        w.schedule(&[changed], false);
        settle_dispatch(&mut w);
        assert_eq!(
            w.runtime.fixture().jobs.len(),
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
        config.excludes = d.path().join("excludes");
        std::fs::write(&config.excludes, "").unwrap();
        let p = Profile {
            id: "fixture".into(),
            config: config.clone(),
        };
        w.enqueue(
            &p,
            Task::Backup {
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
        );
        let id = w.runtime.fixture().jobs[0].id.clone();
        w.runtime.fixture().jobs[0].state = State::Running;
        w.runtime.fixture().jobs[0].started = Some(1);
        w.runtime.test_running(Some(id.clone()));
        w.request_cancel_for_quit();
        assert!(w.runtime.test_cancelled());
        assert!(
            !w.cancel_queued_for_quit(),
            "Must wait for worker completion"
        );
        assert!(w.save());
        drop(w);
        let mut w = Workbench::new(path.clone());
        assert_eq!(w.recovery_count(), 1);
        assert_eq!(w.runtime.fixture().jobs[0].state, State::Interrupted);
        w.plans.items.push(crate::plans::Plan {
            computer: None,
            wait_for_network: true,
            conditions: Default::default(),
            source_mounts: None,
            id: "plan".into(),
            name: "Test".into(),
            provider_id: p.id.clone(),
            config,
            folders: vec![d.path().into()],
            interval_hours: 24,
            enabled: true,
            next_due: 1,
            automatic_retention: None,
            hooks: Default::default(),
            retention: Default::default(),
        });
        settle_plan_checks(&mut w);
        w.schedule(std::slice::from_ref(&p), false);
        settle_dispatch(&mut w);
        assert_eq!(w.runtime.fixture().jobs.len(), 1);
        assert_eq!(w.plans.items[0].next_due, 1);
        w.acknowledge_recovery(&id);
        assert_eq!(w.recovery_count(), 1);
        settle_manual_queue(&mut w);
        assert_eq!(w.recovery_count(), 0);
        let persisted = Journal::load(&path).unwrap();
        assert_eq!(persisted.jobs[0].state, State::Interrupted);
        assert!(persisted.jobs[0].recovery_reviewed);
        settle_plan_checks(&mut w);
        w.schedule(std::slice::from_ref(&p), false);
        settle_dispatch(&mut w);
        assert_eq!(w.runtime.fixture().jobs.len(), 2);
        assert!(w.runtime.fixture().jobs[1].automatic);
        assert!(!w.cancel_queued_for_quit());
        settle_manual_queue(&mut w);
        assert!(w.cancel_queued_for_quit());
        assert_eq!(w.runtime.fixture().jobs[1].state, State::Cancelled);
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
            assert!(w.runtime.fixture().jobs.is_empty());
        }
        w.retention_confirmation = "REMOVE SNAPSHOTS".into();
        click_dialog(&mut w, &profile, "Queue operation");
        assert!(w.review.is_none());
        assert_eq!(w.runtime.fixture().jobs.len(), 1);
        assert_eq!(w.runtime.fixture().jobs[0].task, task);
        assert_eq!(w.runtime.fixture().jobs[0].state, State::Queued);
        w.review(&profile, task);
        assert!(
            w.retention_confirmation.is_empty(),
            "Each new review requires fresh confirmation"
        );
        click_dialog(&mut w, &profile, "Cancel");
        assert!(w.review.is_none());
        assert_eq!(w.runtime.fixture().jobs.len(), 1);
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
            computer: None,
            wait_for_network: true,
            conditions: Default::default(),
            source_mounts: None,
            id: "stable".into(),
            name: "Original".into(),
            provider_id: profile.id.clone(),
            config: profile.config.clone(),
            folders: vec![d.path().into()],
            interval_hours: 24,
            enabled: false,
            next_due: 1,
            automatic_retention: None,
            hooks: Default::default(),
            retention: Default::default(),
        };
        assert!(w.commit_plans(
            crate::plans::Plans {
                version: 1,
                items: vec![plan.clone()],
                revision: None
            },
            plan_editor::Action::Create,
            &plan
        ));
        settle_dispatch(&mut w);
        let original = std::fs::read(d.path().join("plans.json")).unwrap();
        let mut draft = plan.clone();
        draft.name = "Renamed".into();
        draft.interval_hours = 48;
        let spaced_folder = d.path().join("folder with trailing space ");
        std::fs::create_dir(&spaced_folder).unwrap();
        w.plan_editor.begin(
            draft.clone(),
            false,
            spaced_folder.to_str().unwrap().to_owned(),
        );
        click_dialog(&mut w, &profile, "Cancel");
        assert!(w.plan_editor.draft.is_none());
        assert_eq!(
            std::fs::read(d.path().join("plans.json")).unwrap(),
            original
        );
        let mut invalid = plan.clone();
        invalid.name.clear();
        w.plan_editor
            .begin(invalid, false, spaced_folder.to_str().unwrap().to_owned());
        click_dialog(&mut w, &profile, "Save plan");
        assert!(
            w.plan_editor.draft.is_some(),
            "Invalid drafts must stay open"
        );
        assert!(w.error.as_deref().unwrap().contains("name"));
        assert_eq!(
            std::fs::read(d.path().join("plans.json")).unwrap(),
            original
        );
        w.error = None;
        w.plan_editor
            .begin(draft, false, spaced_folder.to_str().unwrap().to_owned());
        click_dialog(&mut w, &profile, "Save plan");
        assert!(
            w.plan_editor.draft.is_none(),
            "Valid Save must close the editor: {:?}",
            w.error
        );
        settle_dispatch(&mut w);
        let saved = crate::plans::Plans::load(&d.path().join("plans.json")).unwrap();
        assert_eq!(saved.items[0].name, "Renamed");
        assert_eq!(saved.items[0].interval_hours, 48);
        assert_eq!(saved.items[0].folders, vec![spaced_folder]);
        assert_eq!(saved.items[0].tag(), plan.tag());
        w.plan_editor.removal = Some(saved.items[0].clone());
        click_dialog(&mut w, &profile, "Keep plan");
        assert!(w.plan_editor.removal.is_none());
        assert_eq!(w.plans.items.len(), 1);
        w.enqueue(
            &profile,
            Task::Backup {
                hooks: Default::default(),
                computer: None,
                extra_excludes: Vec::new(),
                expected_excludes: None,
                wait_for_network: true,
                conditions: Default::default(),
                source_mounts: None,
                folders: plan.folders.clone(),
                tag: Some(plan.tag()),
            },
        );
        w.plan_editor.removal = Some(saved.items[0].clone());
        click_dialog(&mut w, &profile, "Remove plan");
        assert!(w.plan_editor.removal.is_some());
        assert_eq!(w.plans.items.len(), 1);
        settle_manual_queue(&mut w);
        w.runtime.fixture().jobs.last_mut().unwrap().state = State::Cancelled;
        click_dialog(&mut w, &profile, "Remove plan");
        assert!(w.plan_editor.removal.is_none());
        settle_dispatch(&mut w);
        assert!(
            crate::plans::Plans::load(&d.path().join("plans.json"))
                .unwrap()
                .items
                .is_empty()
        );
        assert_eq!(
            w.runtime.fixture().jobs.len(),
            1,
            "Removing a plan must retain job history"
        );
    }
    #[test]
    fn plan_edits_commit_before_changing_memory_and_keep_snapshot_tag() {
        let d = tempfile::tempdir().unwrap();
        let mut w = Workbench::new(d.path().join("jobs.json"));
        let plan = crate::plans::Plan {
            computer: None,
            wait_for_network: true,
            conditions: Default::default(),
            source_mounts: None,
            id: "stable".into(),
            name: "Original".into(),
            provider_id: "fixture".into(),
            config: vaultbox::Config::defaults(d.path()),
            folders: vec![d.path().into()],
            interval_hours: 24,
            enabled: false,
            next_due: 1,
            automatic_retention: None,
            hooks: Default::default(),
            retention: Default::default(),
        };
        let next = crate::plans::Plans {
            version: 1,
            items: vec![plan.clone()],
            revision: None,
        };
        assert!(w.commit_plans(next, plan_editor::Action::Create, &plan));
        settle_dispatch(&mut w);
        let mut changed = plan.clone();
        changed.name = "Renamed".into();
        changed.interval_hours = 48;
        let mut next = w.plans.clone();
        next.items[0] = changed.clone();
        assert!(w.commit_plans(next, plan_editor::Action::Update, &changed));
        settle_dispatch(&mut w);
        assert_eq!(w.plans.items[0].tag(), plan.tag());
        let path = d.path().join("plans.json");
        let saved = std::fs::read(&path).unwrap();
        std::fs::remove_file(&path).unwrap();
        std::fs::create_dir(&path).unwrap();
        let mut next = w.plans.clone();
        next.items[0].name = "Not saved".into();
        assert!(w.commit_plans(next, plan_editor::Action::Update, &changed));
        settle_dispatch(&mut w);
        assert!(w.plans_error.is_some());
        assert_eq!(w.plan_editor.draft.as_ref().unwrap().name, changed.name);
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
        assert!(w.commit_plans(next, plan_editor::Action::Remove, &changed));
        settle_dispatch(&mut w);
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
        assert!(!first.runtime.blocked());
        let mut second = Workbench::new(d.path().join("jobs.json"));
        assert!(second.runtime.blocked());
        second.enqueue(
            &Profile {
                id: "p".into(),
                config: vaultbox::Config::defaults(d.path()),
            },
            Task::Snapshots,
        );
        assert!(second.runtime.jobs().is_empty());
    }
}
