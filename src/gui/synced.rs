//! The Synced folders page: list, state, reviews and editing, plus the
//! per-frame tick that drives the sync lane.
use super::*;
use crate::{
    sync_engine::Preview,
    sync_pairs::{DEFAULT_EXCLUDES, Pair, SAFETY_DAYS},
    sync_runtime::{Notice, Review, Service, State as SyncState, SyncContext, short_time},
};

#[derive(Default)]
pub(crate) struct SyncedUi {
    draft: Option<Draft>,
    picker: crate::file_picker::Picker,
    remove: Option<String>,
    error: Option<String>,
    outbox: Option<Outbox>,
}

/// Delivers sync Activity entries and notifications on one background
/// thread, in order, and reports anything that could not be delivered.
struct Outbox {
    tx: mpsc::Sender<(PathBuf, Notice)>,
    errors: Receiver<String>,
    /// Notices sent but not delivered yet; closing waits for them.
    pending: Arc<std::sync::atomic::AtomicUsize>,
}
impl Outbox {
    fn start() -> Self {
        let (tx, rx) = mpsc::channel::<(PathBuf, Notice)>();
        let (report, errors) = mpsc::channel();
        let pending = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let delivered = pending.clone();
        thread::spawn(move || {
            for (history_path, notice) in rx {
                let failure = match notice {
                    Notice::History(entry) => {
                        history::append(&history_path, &entry).err().map(|e| {
                            format!("A synced-folder Activity entry could not be saved: {e:#}")
                        })
                    }
                    Notice::Notify { title, body } => {
                        crate::desktop_notification::send(&title, &body)
                            .err()
                            .map(|e| {
                                format!("A synced-folder notification could not be sent: {e:#}")
                            })
                    }
                };
                if let Some(failure) = failure {
                    let _ = report.send(failure);
                }
                delivered.fetch_sub(1, Ordering::SeqCst);
            }
        });
        Self {
            tx,
            errors,
            pending,
        }
    }
    fn send(&self, history_path: PathBuf, notice: Notice) {
        self.pending.fetch_add(1, Ordering::SeqCst);
        if self.tx.send((history_path, notice)).is_err() {
            self.pending.fetch_sub(1, Ordering::SeqCst);
        }
    }
}

#[derive(Clone)]
struct Draft {
    existing: Option<String>,
    name: String,
    local: String,
    provider_id: String,
    remote_path: String,
    poll_minutes: u32,
    excludes: String,
    enabled: bool,
}
impl Draft {
    fn from_pair(pair: &Pair) -> Self {
        Self {
            existing: Some(pair.id.clone()),
            name: pair.name.clone(),
            local: pair.local.display().to_string(),
            provider_id: pair.provider_id.clone(),
            remote_path: pair.remote_path.clone(),
            poll_minutes: pair.poll_minutes,
            excludes: pair.excludes.join("\n"),
            enabled: pair.enabled,
        }
    }
}

fn new_id(local: &str) -> String {
    use sha2::{Digest, Sha256};
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let digest = Sha256::digest(format!("{nanos}:{local}:{}", std::process::id()));
    format!("folder-{}", &format!("{digest:x}")[..16])
}

fn list(ui: &mut egui::Ui, title: String, items: &[String]) {
    if items.is_empty() {
        return;
    }
    ui.collapsing(title, |ui| {
        egui::ScrollArea::vertical()
            .max_height(180.)
            .id_salt(ui.next_auto_id())
            .show(ui, |ui| {
                for item in items {
                    ui.monospace(item);
                }
            });
    });
}

impl Gui {
    /// Runs `f` with the facts the sync lane needs from the rest of Vaultbox.
    fn with_sync<R>(&mut self, f: impl FnOnce(&mut Service, &SyncContext) -> R) -> R {
        let context = SyncContext {
            profiles: &self.catalog.profiles,
            network: self.workbench.network_state(),
            cloud_locked: crate::cloud_store::waiting(),
            now: history::now(),
        };
        f(&mut self.sync, &context)
    }

    /// Nothing of the sync lane is left to finish: closing may proceed.
    pub(super) fn sync_settled(&self) -> bool {
        self.sync.given_up()
            || self.sync.idle()
                && self
                    .synced_ui
                    .outbox
                    .as_ref()
                    .is_none_or(|o| o.pending.load(Ordering::SeqCst) == 0)
    }

    /// Advances synced folders every frame (also while hidden in the tray)
    /// and delivers their Activity entries and notifications.
    pub(super) fn sync_tick(&mut self) {
        self.sync.set_closing(self.execution.stopping());
        let notices = self.with_sync(|sync, context| sync.poll(context));
        let outbox = self.synced_ui.outbox.get_or_insert_with(Outbox::start);
        for notice in notices {
            match &notice {
                Notice::History(entry) => self.entries.push(entry.clone()),
                Notice::Notify { .. } if !self.catalog.settings.notifications => continue,
                Notice::Notify { .. } => {}
            }
            outbox.send(self.history_path.clone(), notice);
        }
        if let Ok(error) = outbox.errors.try_recv() {
            self.error = Some(error);
        }
        if let Some(result) = self.sync.take_edit_result() {
            match result {
                Ok(()) => {
                    self.synced_ui.draft = None;
                    self.synced_ui.error = None;
                }
                Err(error) => self.synced_ui.error = Some(error),
            }
        }
    }

    fn open_folder_in_manager(&mut self, path: &std::path::Path) {
        match vaultbox::file_manager::command(&self.catalog.settings.file_manager, path) {
            Ok(mut cmd) => match cmd
                .stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .spawn()
            {
                Ok(mut child) => {
                    thread::spawn(move || {
                        let _ = child.wait();
                    });
                }
                Err(e) => self.synced_ui.error = Some(format!("Cannot open the folder: {e}")),
            },
            Err(e) => self.synced_ui.error = Some(format!("{e:#}")),
        }
    }

    pub(super) fn synced_folders(&mut self, ui: &mut egui::Ui) {
        if let Some(result) = self.synced_ui.picker.poll() {
            match result {
                Ok(Some(path)) => {
                    if let Some(draft) = &mut self.synced_ui.draft {
                        draft.local = path.display().to_string();
                        if draft.name.trim().is_empty()
                            && let Some(name) = path.file_name()
                        {
                            draft.name = name.to_string_lossy().into_owned();
                        }
                        if draft.remote_path.trim().is_empty()
                            && let Some(name) = path.file_name()
                        {
                            draft.remote_path = name.to_string_lossy().into_owned();
                        }
                    }
                }
                Ok(None) => {}
                Err(e) => self.synced_ui.error = Some(e),
            }
        }
        egui::ScrollArea::vertical().show(ui, |ui| {
            ui.heading("Synced folders");
            ui.label("Keep a folder on this computer and a folder in your storage the same, in both directions. Change a file in either place and the other follows.");
            ui.weak(format!(
                "Sync is not a backup: it mirrors changes, including deletions. Anything a sync overwrites or deletes is kept for {SAFETY_DAYS} days in a safety folder. Keep a backup plan as well for older versions."
            ));
            ui.add_space(8.);
            if let Some(error) = self.synced_ui.error.clone() {
                ui.horizontal_wrapped(|ui| {
                    ui.colored_label(ui.visuals().error_fg_color, &error);
                    if ui.small_button("Dismiss").clicked() {
                        self.synced_ui.error = None;
                    }
                });
            }
            if let Some(error) = self.sync.load_error() {
                ui.colored_label(
                    ui.visuals().error_fg_color,
                    format!("Synced folders could not be loaded, so none are running: {error}"),
                );
            }
            for error in [self.sync.save_error(), self.sync.status_error()]
                .into_iter()
                .flatten()
            {
                ui.colored_label(ui.visuals().error_fg_color, error);
            }
            self.sync_startup_banner(ui);
            if self.synced_ui.draft.is_some() {
                self.synced_editor(ui);
            } else if crate::design::primary(ui, "Add synced folder").clicked() {
                let provider_id = self.catalog.active.clone();
                self.synced_ui.draft = Some(Draft {
                    existing: None,
                    name: String::new(),
                    local: String::new(),
                    provider_id,
                    remote_path: String::new(),
                    poll_minutes: crate::sync_pairs::poll_default(),
                    excludes: String::new(),
                    enabled: true,
                });
            }
            ui.add_space(8.);
            let pairs = self.sync.pairs().to_vec();
            if pairs.is_empty() && self.synced_ui.draft.is_none() {
                Self::card(ui, |ui| {
                    ui.strong("No synced folders yet");
                    ui.label("Add one to keep, for example, a notes folder the same on this computer and in your cloud storage.");
                });
            }
            for pair in &pairs {
                self.synced_card(ui, pair);
                ui.add_space(6.);
            }
        });
    }

    fn sync_startup_banner(&mut self, ui: &mut egui::Ui) {
        if vaultbox::sandbox::flatpak()
            || self.startup.is_none()
            || self.startup_enabled
            || self.sync.pairs().is_empty()
        {
            return;
        }
        Self::card(ui, |ui| {
            ui.strong("Folders only sync while Vaultbox is running");
            ui.label("Turn on login startup so Vaultbox starts in the tray when you log in and keeps your folders in sync.");
            ui.horizontal_wrapped(|ui| {
                if ui
                    .add_enabled(
                        self.startup_error.is_none(),
                        egui::Button::new("Enable login startup"),
                    )
                    .clicked()
                    && let Some(setup) = self.startup.clone()
                {
                    self.start(Action::Startup(
                        Box::new(setup),
                        true,
                        self.startup_revision.clone(),
                    ));
                }
                if let Some(error) = &self.startup_error {
                    ui.colored_label(ui.visuals().error_fg_color, error);
                }
            });
        });
        ui.add_space(8.);
    }

    fn synced_card(&mut self, ui: &mut egui::Ui, pair: &Pair) {
        let status = self.sync.status(&pair.id).cloned().unwrap_or_default();
        let running = self.sync.running() == Some(pair.id.as_str());
        let busy = self.sync.busy(&pair.id);
        let storage = self
            .catalog
            .profiles
            .iter()
            .find(|p| p.id == pair.provider_id)
            .map_or_else(
                || "a removed storage".to_string(),
                |p| p.config.name.clone(),
            );
        Self::card(ui, |ui| {
            ui.horizontal_wrapped(|ui| {
                ui.heading(&pair.name);
                let state = if running {
                    SyncState::Syncing
                } else {
                    status.state
                };
                let color = match state {
                    SyncState::Error | SyncState::NeedsReview => ui.visuals().warn_fg_color,
                    SyncState::Synced => ui.visuals().text_color(),
                    _ => ui.visuals().weak_text_color(),
                };
                if running {
                    ui.spinner();
                }
                ui.colored_label(color, state.label());
            });
            ui.label(format!(
                "{}  ⇄  {storage} / {}",
                pair.local.display(),
                pair.remote_path
            ));
            ui.horizontal_wrapped(|ui| {
                ui.weak(match status.last_success {
                    Some(t) => format!("Last synced {}", short_time(t)),
                    None => "Not synced yet".into(),
                });
                ui.weak(format!("· cloud check every {} min", pair.poll_minutes));
                if pair.enabled && !pair.needs_first_sync() && !self.sync.watching(&pair.id) {
                    ui.weak("· local changes picked up on the cloud check");
                }
            });
            if let Some(message) = &status.message
                && !running
                && status.state != SyncState::Synced
            {
                ui.label(message);
            }
            if status.conflicts > 0 {
                ui.colored_label(
                    ui.visuals().warn_fg_color,
                    format!(
                        "{} conflict cop{} in this folder. Files changed in both places keep the newer version under the original name; the older one is next to it as name.conflictN. Compare them and delete the copy you don't need.",
                        status.conflicts,
                        if status.conflicts == 1 { "y" } else { "ies" }
                    ),
                );
            }
            if pair.needs_first_sync() {
                self.first_sync_review(ui, pair, busy);
            } else if status.blocked {
                self.safety_review(ui, pair, busy);
            }
            ui.horizontal_wrapped(|ui| {
                if ui
                    .add_enabled(pair.enabled && !busy && !pair.needs_first_sync(), egui::Button::new("Sync now"))
                    .clicked()
                {
                    self.sync.sync_now(&pair.id);
                }
                if ui.button(if pair.enabled { "Pause" } else { "Resume" }).clicked()
                    && let Err(e) = self.sync.set_enabled(&pair.id, !pair.enabled)
                {
                    self.synced_ui.error = Some(format!("{e:#}"));
                }
                if ui.button("Open folder").clicked() {
                    self.open_folder_in_manager(&pair.local.clone());
                }
                if ui
                    .button("Open safety folder")
                    .on_hover_text(format!(
                        "Files this sync overwrote or deleted on this computer, by date, kept {SAFETY_DAYS} days. Copies from the storage side are in the hidden .vaultbox-sync-safety folder there."
                    ))
                    .clicked()
                {
                    // Checked only on click: no disk access while drawing.
                    let safety = self.sync.places().safety_dir(&pair.id);
                    if safety.is_dir() {
                        self.open_folder_in_manager(&safety);
                    } else {
                        self.synced_ui.error = Some(format!(
                            "{}: nothing has been overwritten or deleted by a sync yet, so the safety folder is empty.",
                            pair.name
                        ));
                    }
                }
                if ui.add_enabled(!busy, egui::Button::new("Edit")).clicked() {
                    self.synced_ui.draft = Some(Draft::from_pair(pair));
                }
                if self.synced_ui.remove.as_deref() == Some(pair.id.as_str()) {
                    ui.label("Stop syncing this folder? Files stay where they are.");
                    if ui.button("Remove").clicked() {
                        self.synced_ui.remove = None;
                        if let Err(e) = self.sync.remove_pair(&pair.id) {
                            self.synced_ui.error = Some(format!("{e:#}"));
                        }
                    }
                    if ui.button("Keep").clicked() {
                        self.synced_ui.remove = None;
                    }
                } else if ui.add_enabled(!busy, egui::Button::new("Remove")).clicked() {
                    self.synced_ui.remove = Some(pair.id.clone());
                }
            });
        });
    }

    fn first_sync_review(&mut self, ui: &mut egui::Ui, pair: &Pair, busy: bool) {
        ui.separator();
        ui.strong("First sync");
        match self.sync.review.get(&pair.id).cloned() {
            None => {
                ui.label("Before the first sync, Vaultbox shows what will be copied in each direction. Nothing changes until you confirm.");
                if ui
                    .add_enabled(!busy, egui::Button::new("Preview first sync"))
                    .clicked()
                {
                    self.sync.request_preview(&pair.id);
                }
            }
            Some(Review::Loading) => {
                ui.horizontal(|ui| {
                    ui.spinner();
                    ui.label("Comparing both folders…");
                });
            }
            Some(Review::Error(error)) => {
                ui.colored_label(ui.visuals().error_fg_color, error);
                if ui
                    .add_enabled(!busy, egui::Button::new("Try again"))
                    .clicked()
                {
                    self.sync.request_preview(&pair.id);
                }
            }
            Some(Review::Preview(preview)) => self.show_preview(ui, pair, preview, busy),
            Some(Review::Pending(_)) => {
                self.sync.review.remove(&pair.id);
            }
        }
    }

    fn show_preview(&mut self, ui: &mut egui::Ui, pair: &Pair, preview: Arc<Preview>, busy: bool) {
        let nothing =
            preview.to_cloud.is_empty() && preview.to_local.is_empty() && preview.differ.is_empty();
        if nothing {
            ui.label(format!(
                "Both folders already match ({} files). The first sync only records that.",
                preview.same
            ));
        }
        list(
            ui,
            format!("{} to copy to the storage", preview.to_cloud.len()),
            &preview.to_cloud,
        );
        list(
            ui,
            format!("{} to copy to this computer", preview.to_local.len()),
            &preview.to_local,
        );
        if !preview.differ.is_empty() {
            list(
                ui,
                format!("{} different in both places", preview.differ.len()),
                &preview.differ,
            );
            ui.label("For these, the newer version keeps the name in both places and the older one is kept next to it as name.conflict1. Nothing is lost.");
        }
        if preview.same > 0 && !nothing {
            ui.weak(format!("{} files are already the same.", preview.same));
        }
        ui.horizontal_wrapped(|ui| {
            if ui
                .add_enabled(
                    !busy,
                    egui::Button::new(if nothing {
                        "Start syncing"
                    } else {
                        "Start first sync"
                    }),
                )
                .clicked()
            {
                self.sync.start_first_sync(&pair.id, (*preview).clone());
            }
            if ui.button("Cancel").clicked() {
                self.sync.review.remove(&pair.id);
            }
        });
    }

    fn safety_review(&mut self, ui: &mut egui::Ui, pair: &Pair, busy: bool) {
        ui.separator();
        ui.strong("Sync stopped for your review");
        match self.sync.review.get(&pair.id).cloned() {
            None | Some(Review::Preview(_)) => {
                ui.label("Vaultbox stopped because this sync would change an unusual share of files. Check what would happen before continuing.");
                if ui
                    .add_enabled(!busy, egui::Button::new("Review changes"))
                    .clicked()
                {
                    self.sync.request_pending(&pair.id);
                }
            }
            Some(Review::Loading) => {
                ui.horizontal(|ui| {
                    ui.spinner();
                    ui.label("Listing the changes without applying them…");
                });
            }
            Some(Review::Error(error)) => {
                ui.colored_label(ui.visuals().error_fg_color, error);
                if ui
                    .add_enabled(!busy, egui::Button::new("Try again"))
                    .clicked()
                {
                    self.sync.request_pending(&pair.id);
                }
            }
            Some(Review::Pending(review)) => {
                list(
                    ui,
                    format!(
                        "{} deleted on this computer → will be deleted from the storage",
                        review.deleted_here.len()
                    ),
                    &review.deleted_here,
                );
                list(
                    ui,
                    format!(
                        "{} deleted in the storage → will be deleted here",
                        review.deleted_in_storage.len()
                    ),
                    &review.deleted_in_storage,
                );
                list(
                    ui,
                    format!("{} new or changed files", review.new_or_changed.len()),
                    &review.new_or_changed,
                );
                ui.label(format!(
                    "If you continue, deleted and overwritten files are kept for {SAFETY_DAYS} days in the safety folder. If this looks wrong (for example a drive or folder went missing), keep it stopped and check the folder first."
                ));
                ui.horizontal_wrapped(|ui| {
                    if ui
                        .add_enabled(!busy, egui::Button::new("Continue sync"))
                        .clicked()
                    {
                        self.sync.force_reviewed(&pair.id, review.changes.clone());
                    }
                    if ui.button("Keep stopped").clicked() {
                        self.sync.review.remove(&pair.id);
                    }
                });
            }
        }
    }

    fn synced_editor(&mut self, ui: &mut egui::Ui) {
        let Some(mut draft) = self.synced_ui.draft.clone() else {
            return;
        };
        let mut save = false;
        let mut cancel = false;
        let checking = self.sync.edit_checking();
        let profiles = self.catalog.profiles.clone();
        Self::card(ui, |ui| {
            ui.heading(if draft.existing.is_some() {
                "Edit synced folder"
            } else {
                "Add synced folder"
            });
            egui::Grid::new("synced-folder-editor")
                .num_columns(2)
                .spacing([12., 8.])
                .show(ui, |ui| {
                    ui.label("Name");
                    ui.add(egui::TextEdit::singleline(&mut draft.name).hint_text("Notes"));
                    ui.end_row();
                    ui.label("Folder on this computer");
                    ui.horizontal(|ui| {
                        ui.add(
                            egui::TextEdit::singleline(&mut draft.local)
                                .desired_width(320.)
                                .hint_text("/home/you/Documents/Notes"),
                        );
                        if ui
                            .add_enabled(
                                !self.synced_ui.picker.busy(),
                                egui::Button::new("Choose…"),
                            )
                            .clicked()
                        {
                            self.synced_ui.picker.open_folder(ui.ctx());
                        }
                    });
                    ui.end_row();
                    ui.label("Storage");
                    egui::ComboBox::from_id_salt("synced-folder-storage")
                        .selected_text(
                            profiles
                                .iter()
                                .find(|p| p.id == draft.provider_id)
                                .map_or("Choose a storage", |p| p.config.name.as_str()),
                        )
                        .show_ui(ui, |ui| {
                            for profile in &profiles {
                                ui.selectable_value(
                                    &mut draft.provider_id,
                                    profile.id.clone(),
                                    &profile.config.name,
                                );
                            }
                        });
                    ui.end_row();
                    ui.label("Folder in the storage");
                    ui.add(egui::TextEdit::singleline(&mut draft.remote_path).hint_text("Notes"));
                    ui.end_row();
                    ui.label("Check the storage for changes");
                    ui.add(egui::Slider::new(&mut draft.poll_minutes, 1..=60).suffix(" min"));
                    ui.end_row();
                });
            if draft.existing.is_some() {
                ui.weak(
                    "Changing the folders or the storage starts over with a reviewed first sync.",
                );
            }
            ui.collapsing("Files to skip", |ui| {
                ui.label(format!(
                    "Always skipped: {}. These are temporary files apps write while saving.",
                    DEFAULT_EXCLUDES.join("  ")
                ));
                ui.label("Also skip (one pattern per line, for example cache/** or *.log):");
                ui.add(
                    egui::TextEdit::multiline(&mut draft.excludes)
                        .desired_rows(3)
                        .desired_width(f32::INFINITY),
                );
                ui.weak("Changing this list needs a new reviewed first sync.");
            });
            ui.horizontal_wrapped(|ui| {
                if checking {
                    ui.spinner();
                    ui.label("Checking the folder and the storage…");
                } else if crate::design::primary(ui, "Save").clicked() {
                    save = true;
                }
                if ui
                    .add_enabled(!checking, egui::Button::new("Cancel"))
                    .clicked()
                {
                    cancel = true;
                }
            });
        });
        if cancel {
            self.synced_ui.draft = None;
            return;
        }
        if save {
            let Some(profile) = profiles.iter().find(|p| p.id == draft.provider_id) else {
                self.synced_ui.error = Some("Choose a storage for this folder".into());
                self.synced_ui.draft = Some(draft);
                return;
            };
            let local = draft.local.trim();
            let pair = Pair {
                id: draft.existing.clone().unwrap_or_else(|| new_id(local)),
                name: draft.name.trim().to_string(),
                provider_id: profile.id.clone(),
                config: profile.config.clone(),
                local: PathBuf::from(local.trim_end_matches('/')),
                remote_path: draft.remote_path.trim().trim_matches('/').to_string(),
                enabled: draft.enabled,
                poll_minutes: draft.poll_minutes,
                excludes: draft
                    .excludes
                    .lines()
                    .map(str::trim)
                    .filter(|l| !l.is_empty())
                    .map(String::from)
                    .collect(),
                established: None,
            };
            // The draft stays open until the background checks report back
            // (see sync_tick); a quick refusal shows at once.
            if let Err(e) = self.with_sync(|sync, context| sync.save_pair(pair, context)) {
                self.synced_ui.error = Some(format!("{e:#}"));
            }
            self.synced_ui.draft = Some(draft);
        } else {
            self.synced_ui.draft = Some(draft);
        }
    }
}
