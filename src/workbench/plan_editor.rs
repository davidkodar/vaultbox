//! Plan editing, inspection and review before the durable runtime commit.
use super::*;

pub(super) type LinkInspection =
    crate::inspection::Cache<String, Result<vaultbox::backup_sources::LinkReview, String>>;
pub(super) fn link_inspection() -> LinkInspection {
    crate::inspection::Cache::new(std::time::Duration::from_secs(3600), |text: String| {
        let folders: Vec<_> = text
            .split('\n')
            .filter(|line| !line.is_empty())
            .map(PathBuf::from)
            .collect();
        vaultbox::backup_sources::review_links(&folders).map_err(|error| format!("{error:#}"))
    })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Action {
    Create,
    Update,
    Remove,
}
impl Action {
    pub(super) fn label(self) -> &'static str {
        match self {
            Self::Create => "Create backup plan",
            Self::Update => "Update backup plan",
            Self::Remove => "Remove backup plan",
        }
    }
}

/// Owns the editable draft and its asynchronous observations. The runtime owns
/// durable writes; this state retains the submitted intent until acknowledgement.
#[derive(Default)]
pub(super) struct State {
    pub(super) creating: bool,
    pub(super) draft: Option<crate::plans::Plan>,
    pub(super) removal: Option<crate::plans::Plan>,
    pub(super) folders: String,
    pub(super) source_capture: Option<SourceCapture>,
    pub(super) excludes_pending: Option<(String, PathBuf)>,
    pending: Option<(Action, crate::plans::Plan)>,
    link_review: Option<String>,
    automatic_confirmation: String,
    automatic_prune: bool,
    hooks: super::hook_editor::Panel,
}
impl State {
    pub(super) fn begin(&mut self, plan: crate::plans::Plan, creating: bool, folders: String) {
        self.close();
        self.creating = creating;
        self.folders = folders;
        self.draft = Some(plan);
    }
    pub(super) fn remove(&mut self, plan: crate::plans::Plan) {
        self.close();
        self.removal = Some(plan);
    }
    fn close(&mut self) {
        self.draft = None;
        self.removal = None;
        self.creating = false;
        self.folders.clear();
        self.source_capture = None;
        self.excludes_pending = None;
        self.link_review = None;
        self.automatic_confirmation.clear();
        self.automatic_prune = false;
        self.hooks = Default::default();
    }
    fn confirm_links(
        &mut self,
        selected: &str,
        review: &vaultbox::backup_sources::LinkReview,
        plan: &mut crate::plans::Plan,
    ) -> anyhow::Result<()> {
        anyhow::ensure!(
            self.link_review.as_deref() == Some(selected) && self.folders == selected,
            "Folders changed. Review symbolic links again."
        );
        anyhow::ensure!(
            self.source_capture.is_none(),
            "Wait for source-drive detection to finish."
        );
        let text = plan_folder_text(&review.folders)?;
        self.folders = text;
        plan.source_mounts = None;
        plan.enabled = false;
        self.link_review = None;
        Ok(())
    }
    pub(super) fn submitted(&mut self, action: Action, plan: crate::plans::Plan) {
        self.close();
        self.pending = Some((action, plan));
    }
    pub(super) fn saved(&mut self) {
        self.pending = None;
    }
    pub(super) fn restore_failed_save(&mut self) {
        if let Some((action, plan)) = self.pending.take() {
            match action {
                Action::Remove => self.remove(plan),
                Action::Create | Action::Update => {
                    let folders = plan_folder_text(&plan.folders).unwrap_or_default();
                    self.begin(plan, action == Action::Create, folders);
                }
            }
        }
    }
}

impl Workbench {
    fn automatic_retention_editor(&mut self, ui: &mut egui::Ui, plan: &mut crate::plans::Plan) {
        if plan
            .automatic_retention
            .as_ref()
            .is_some_and(|authorization| authorization.policy != plan.retention)
        {
            plan.automatic_retention = None;
            self.plan_editor.automatic_confirmation.clear();
        }
        ui.collapsing("Automatic retention after successful backups", |ui| {
                    ui.label("Optional permanent expiration of this plan's older snapshots after a successful Vaultbox backup. Failed, cancelled, interrupted and external CLI backups do not trigger it. The newly saved snapshot is protected.");
                    if let Some(authorization) = &plan.automatic_retention {
                        ui.strong(if authorization.prune { "Authorized: expire snapshots and reclaim space" } else { "Authorized: expire snapshots only; prune remains manual" });
                        ui.small("Changing the keep policy turns this authorization off. Save plan to persist changes. Queued cleanup checks the saved authorization again.");
                        if ui.button("Turn off automatic retention").clicked() { plan.automatic_retention = None; }
                    } else if self.plan_editor.creating {
                        ui.label("Save the new plan first, then edit it to preview and authorize automatic retention.");
                    } else {
                        let profile = Profile { id: plan.provider_id.clone(), config: plan.config.clone() };
                        let pending = self.runtime.jobs().iter().any(|job| job.provider_id == profile.id && job.state.unfinished() && matches!(&job.task, Task::RetentionPreview { tag, policy } if tag == &plan.tag() && policy == &plan.retention));
                        if ui.add_enabled(!pending, egui::Button::new("Generate retention preview")).clicked() {
                            self.plan_editor.automatic_confirmation.clear();
                            self.enqueue(&profile, Task::RetentionPreview { tag: plan.tag(), policy: plan.retention.clone() });
                        }
                        if pending { ui.label("Preview queued or running; unlock the repository if requested."); }
                        let preview = self.runtime.jobs().iter().rev().find(|job| job.provider_id == profile.id && job.config == profile.config && job.state == crate::jobs::State::Succeeded && job.finished.is_some_and(|finished| history::now().saturating_sub(finished) < 900) && matches!(&job.task, Task::RetentionPreview { tag, policy } if tag == &plan.tag() && policy == &plan.retention)).and_then(|job| job.retention.clone());
                        if let Some(preview) = preview {
                            ui.label(format!("Current preview: keep {} snapshots, expire {} snapshots.", preview.keep.len(), preview.remove.len()));
                            ui.collapsing("Snapshot IDs in this preview", |ui| { ui.monospace(preview.description()); });
                            ui.small("This authorizes the policy for future backups, not only today's listed IDs. Each cleanup computes a fresh scoped preview; no snapshots are deleted when you save this setting.");
                            ui.checkbox(&mut self.plan_editor.automatic_prune, "Also reclaim space with prune after expiration");
                            ui.small("Prune can be slow and needs an exclusive repository lock. It reclaims unreferenced data across the repository. Backup browsing is unmounted before cleanup; other clients' locks are respected.");
                            ui.label("Type ENABLE AUTOMATIC RETENTION to authorize");
                            ui.text_edit_singleline(&mut self.plan_editor.automatic_confirmation);
                            if ui.add_enabled(!pending && self.plan_editor.automatic_confirmation == "ENABLE AUTOMATIC RETENTION", egui::Button::new("Authorize this policy")).clicked() {
                                plan.automatic_retention = Some(crate::plans::AutomaticRetention { policy: plan.retention.clone(), prune: self.plan_editor.automatic_prune });
                                self.plan_editor.automatic_confirmation.clear();
                            }
                        } else { ui.small("A successful preview from the last 15 minutes is required. Changing the policy requires a matching preview."); }
                    }
                });
    }

    pub(super) fn plan_dialogs(&mut self, ctx: &egui::Context) {
        if let Some(mut plan) = self.plan_editor.draft.take() {
            let mut keep = true;
            if let Some(rx) = &self.plan_editor.source_capture {
                match rx.try_recv() {
                    Ok((folders, result)) => {
                        self.plan_editor.source_capture = None;
                        let current: Vec<PathBuf> = self
                            .plan_editor
                            .folders
                            .split('\n')
                            .filter(|s| !s.is_empty())
                            .map(PathBuf::from)
                            .collect();
                        if current != folders {
                            self.error = Some("Folders changed during detection. Remember the connected drives again.".into());
                        } else {
                            match result {
                                Ok(guards) => plan.source_mounts = Some(guards),
                                Err(error) => self.error = Some(error),
                            }
                        }
                    }
                    Err(mpsc::TryRecvError::Disconnected) => {
                        self.plan_editor.source_capture = None;
                        self.error = Some("Source-drive detection stopped. Try again.".into());
                    }
                    Err(mpsc::TryRecvError::Empty) => {
                        ctx.request_repaint_after(std::time::Duration::from_millis(100));
                    }
                }
            }
            crate::dialog::window(ctx, if self.plan_editor.creating && plan.computer.is_some() {"Create computer backup plan"} else if self.plan_editor.creating {"Create plan from existing backup"} else {"Edit backup plan"}).default_width(560.).max_height(ctx.available_rect().height() * 0.85).show(ctx,|ui| {
                ui.label("Use the existing repository; saved snapshots are kept. Automatic retention is off unless explicitly authorized for this plan.");
                if let Some(recipe) = &mut plan.computer {
                    ui.strong("Recurring computer setup");
                    ui.label("Every run refreshes the app inventory and shell files before backing up these folders. No application is closed automatically. Fresh kits remain locally for inspection.");
                    ui.collapsing("Reviewed computer-backup exclusions", |ui| {
                        for pattern in &recipe.extra_excludes { ui.label(pattern); }
                        ui.monospace(&recipe.expected_excludes);
                        if ui.add_enabled(self.plan_editor.excludes_pending.is_none(), egui::Button::new("Review current exclusion file for this plan")).clicked() { self.exclude_inspection.invalidate(); self.plan_editor.excludes_pending = Some((plan.id.clone(), plan.config.excludes.clone())); }
                        if self.plan_editor.excludes_pending.as_ref().is_some_and(|(id, path)| id == &plan.id && path == &plan.config.excludes) {
                            match self.exclude_inspection.get(plan.config.excludes.clone(), ctx).cloned() {
                                Some(Ok(text)) => { recipe.expected_excludes = text; self.plan_editor.excludes_pending = None; }
                                Some(Err(error)) => { self.error = Some(error); self.plan_editor.excludes_pending = None; }
                                None => { ui.label("Reading exclusions…"); }
                            }
                        }
                        ui.small("Review the displayed rules before saving. Changes apply to future runs only.");
                    });
                }
                ui.label("Plan name");ui.text_edit_singleline(&mut plan.name);
                ui.label("Source folders — one absolute path per line");ui.add(egui::TextEdit::multiline(&mut self.plan_editor.folders).desired_rows(3).desired_width(f32::INFINITY));
                if ui.button("Review symbolic links…").clicked() {
                    self.source_link_inspection.invalidate();
                    self.plan_editor.link_review = Some(self.plan_editor.folders.clone());
                }
                if let Some(selected) = self.plan_editor.link_review.clone() {
                    if selected != self.plan_editor.folders {
                        self.plan_editor.link_review = None;
                    } else {
                        ui.group(|ui| {
                            ui.strong("Review actual backup folders");
                            match self.source_link_inspection.get(selected.clone(), ctx).cloned() {
                                None => { ui.spinner(); ui.label("Checking source folders…"); }
                                Some(Err(error)) => { ui.label(error); }
                                Some(Ok(review)) => {
                                    if review.replacements.is_empty() { ui.label("These selected folders are not symbolic links."); }
                                    else {
                                        ui.label("A selected symbolic link saves the link itself, not its contents. To back up the files, use the actual folder shown below.");
                                        for (link, target) in &review.replacements {
                                            ui.label("Selected link"); ui.monospace(link.display().to_string());
                                            ui.label("Actual folder to back up"); ui.monospace(target.display().to_string());
                                        }
                                        ui.small("This updates the draft, turns off its schedule and clears remembered source drives. Review drive protection and re-enable scheduling before saving. Later link changes will not redirect the saved backup.");
                                        if ui.add_enabled(self.plan_editor.source_capture.is_none(), egui::Button::new("Use these actual folders")).clicked()
                                            && let Err(error) = self.plan_editor.confirm_links(&selected, &review, &mut plan) {
                                            self.error = Some(error.to_string());
                                        }
                                    }
                                }
                            }
                            if ui.button("Close folder review").clicked() { self.plan_editor.link_review = None; }
                        });
                    }
                }
                ui.separator();
                ui.strong("Source-drive protection");
                ui.small("Connect ALL intended source drives before remembering them. Vaultbox cannot tell whether an empty mount folder is intentional during setup. Only UUID-backed local filesystems are supported.");
                if let Some(guards) = &plan.source_mounts {
                    egui::ScrollArea::vertical().id_salt("source-drives").max_height(90.).show(ui, |ui| {
                        for guard in guards { ui.label(format!("{} · Mounted at {} · {}", guard.folder.display(), guard.target.display(), guard.label())); }
                    });
                } else { ui.label("Not configured — folders are checked for access only."); }
                if ui.add_enabled(self.plan_editor.source_capture.is_none(), egui::Button::new("Remember connected source drives")).clicked() {
                    let folders: Vec<PathBuf> = self.plan_editor.folders.split('\n').filter(|s| !s.is_empty()).map(PathBuf::from).collect();
                    let (tx, rx) = mpsc::channel(); self.plan_editor.source_capture = Some(rx);
                    let repaint = ctx.clone();
                    std::thread::spawn(move || { let result = crate::source_mounts::capture(&folders).map_err(|e| format!("{e:#}")); let _ = tx.send((folders, result)); repaint.request_repaint(); });
                }
                if self.plan_editor.source_capture.is_some() { ui.label("Detecting source filesystems…"); }
                if plan.source_mounts.is_some() && ui.add_enabled(self.plan_editor.source_capture.is_none(), egui::Button::new("Remove drive protection")).clicked() { plan.source_mounts = None; }
                ui.small("Review the detected filesystems, then Save plan. Already queued jobs retain their original protection.");
                ui.separator();
                let credentials=plan.config.password_file.as_ref().and_then(|p| self.file_inspection.get(p.clone(), ctx)).copied().unwrap_or(false) || self.credentials.remembered(&plan.config.repository);
                ui.add_enabled(credentials || plan.enabled,egui::Checkbox::new(&mut plan.enabled,"Enable scheduled backups"));
                ui.checkbox(&mut plan.wait_for_network, "Wait for a network connection before automatic remote backups");
                ui.collapsing("Laptop and bandwidth preferences", |ui| {
                    ui.checkbox(&mut plan.conditions.ac_only, "Start automatic backups only on AC power");
                    ui.checkbox(&mut plan.conditions.avoid_metered, "Wait for an unmetered connection for automatic remote backups");
                    ui.small("Unknown readings wait. Metered detection requires NetworkManager/nmcli. These checks apply before starting; an ongoing backup is not cancelled when power or network changes.");
                    ui.horizontal_wrapped(|ui| { ui.label("Upload KiB/s"); ui.add(egui::DragValue::new(&mut plan.conditions.upload_kib).range(0..=1_000_000)); ui.label("Download KiB/s"); ui.add(egui::DragValue::new(&mut plan.conditions.download_kib).range(0..=1_000_000)); });
                    ui.small("0 means unlimited. Limits apply to this plan's restic backups, including manual Run anyway. Local filesystem traffic may not be throttled by the backend.");
                });
                ui.small("Manual Run now and local repositories remain available. No external connectivity probe is sent. Turn this off for loopback services or unusual network setups.");
                if !credentials{ui.small("Remember a validated password in the desktop keyring, or configure a private password file, before enabling unattended backups.");}
                ui.horizontal(|ui|{ui.label("Every");ui.add(egui::DragValue::new(&mut plan.interval_hours).range(1..=8760).suffix(" hours"));});
                ui.label("Retention policy — preview and review are required before deleting snapshots");
                ui.horizontal_wrapped(|ui|{for (label,value) in [("Latest",&mut plan.retention.last),("Daily",&mut plan.retention.daily),("Weekly",&mut plan.retention.weekly),("Monthly",&mut plan.retention.monthly)]{ui.label(label);ui.add(egui::DragValue::new(value).range(0..=10000));}});
                self.automatic_retention_editor(ui, &mut plan);
                self.plan_editor.hooks.show(ui, &mut plan);
                ui.small("Changing folders preserves this plan's snapshot tag. Retention previews include its earlier backups. Already queued jobs keep their original settings.");
                if ui.add_enabled(self.plan_editor.source_capture.is_none(), egui::Button::new("Save plan")).clicked(){
                    plan.folders=self.plan_editor.folders.split('\n').filter(|s|!s.is_empty()).map(PathBuf::from).collect();
                    match plan_folder_text(&plan.folders).and_then(|_|plan.validate()).and_then(|_|self.plan_editor.hooks.ensure_authorized(&plan)){Err(e)=>self.error=Some(e.to_string()),Ok(())=>{
                        let mut next=self.plans.clone();
                        if let Some(old)=next.items.iter_mut().find(|p|p.id==plan.id){
                            if plan.interval_hours!=old.interval_hours || (plan.enabled && !old.enabled){plan.advance(history::now());}
                            *old=plan.clone();if self.commit_plans(next,plan_editor::Action::Update,&plan){keep=false;}
                        }else if self.plan_editor.creating {
                            plan.advance(history::now()); next.items.push(plan.clone());
                            if self.commit_plans(next,plan_editor::Action::Create,&plan){keep=false;self.plan_editor.creating=false;}
                        }else{self.error=Some("Plan no longer exists".into());}
                    }}
                }
                if ui.button("Cancel").clicked(){keep=false;}
            });
            if keep {
                self.plan_editor.draft = Some(plan);
            } else {
                self.plan_editor.close();
            }
        }
        if let Some(plan) = self.plan_editor.removal.clone() {
            crate::dialog::window(ctx, "Remove backup plan?").show(ctx,|ui|{
                ui.strong(&plan.name);ui.label("Remove this schedule and its saved policy. Existing snapshots, restored files and activity history are kept.");
                let pending=self.runtime.jobs().iter().any(|j|j.state.unfinished() && matches!(&j.task,Task::Backup{tag:Some(tag),..} if *tag==plan.tag()));
                if pending{ui.label("Finish or cancel this plan's queued and running backups before removing it.");}
                if ui.add_enabled(!pending,egui::Button::new("Remove plan")).clicked(){let mut next=self.plans.clone();next.items.retain(|p|p.id!=plan.id);if self.commit_plans(next,plan_editor::Action::Remove,&plan){self.plan_editor.removal=None;}}
                if ui.button("Keep plan").clicked(){self.plan_editor.removal=None;}
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn plan() -> crate::plans::Plan {
        crate::plans::Plan {
            id: "draft".into(),
            name: "My backup".into(),
            provider_id: "local".into(),
            config: vaultbox::Config::defaults(std::path::Path::new("/tmp/vaultbox-editor")),
            folders: vec![PathBuf::from("/tmp/source with trailing space ")],
            interval_hours: 24,
            enabled: false,
            next_due: 0,
            automatic_retention: None,
            hooks: Default::default(),
            retention: Default::default(),
            computer: None,
            wait_for_network: true,
            conditions: Default::default(),
            source_mounts: None,
        }
    }

    #[test]
    fn confirming_links_requires_current_review_and_preserves_saved_intent_until_save() {
        let mut state = State::default();
        let mut draft = plan();
        draft.enabled = true;
        draft.source_mounts = Some(vec![]);
        let original = draft.folders.clone();
        state.begin(draft.clone(), false, "/tmp/link".into());
        state.link_review = Some("/tmp/link".into());
        let review = vaultbox::backup_sources::LinkReview {
            folders: vec!["/tmp/actual".into()],
            replacements: vec![("/tmp/link".into(), "/tmp/actual".into())],
        };
        state.folders = "/tmp/different".into();
        assert!(
            state
                .confirm_links("/tmp/link", &review, &mut draft)
                .is_err()
        );
        assert!(draft.enabled);
        state.folders = "/tmp/link".into();
        state
            .confirm_links("/tmp/link", &review, &mut draft)
            .unwrap();
        assert_eq!(state.folders, "/tmp/actual");
        assert_eq!(draft.folders, original); // Save applies the edited text.
        assert!(!draft.enabled);
        assert!(draft.source_mounts.is_none());
        assert!(state.link_review.is_none());
        assert!(
            state
                .confirm_links("/tmp/link", &review, &mut draft)
                .is_err()
        );
    }

    #[test]
    fn failed_write_restores_typed_intent_and_exact_source_paths() {
        for action in [Action::Create, Action::Update, Action::Remove] {
            let mut state = State::default();
            state.submitted(action, plan());
            assert!(state.draft.is_none());
            state.restore_failed_save();
            if action == Action::Remove {
                assert_eq!(state.removal.as_ref().unwrap().id, "draft");
                assert!(state.draft.is_none());
            } else {
                assert_eq!(state.creating, action == Action::Create);
                assert_eq!(state.draft.as_ref().unwrap().name, "My backup");
                assert_eq!(state.folders, "/tmp/source with trailing space ");
                assert!(state.removal.is_none());
            }
            assert!(state.pending.is_none());
        }
    }

    #[test]
    fn switching_or_closing_a_draft_retires_its_observations() {
        let mut state = State::default();
        state.begin(plan(), true, "old folders".into());
        let (tx, rx) = mpsc::channel();
        state.source_capture = Some(rx);
        state.excludes_pending = Some(("draft".into(), PathBuf::from("/tmp/excludes")));
        state.begin(plan(), false, "new folders".into());
        assert!(tx.send((vec![], Ok(vec![]))).is_err());
        assert!(state.excludes_pending.is_none());
        assert!(!state.creating);
        assert_eq!(state.folders, "new folders");
        state.remove(plan());
        assert!(state.draft.is_none());
        assert!(state.folders.is_empty());
        state.close();
        assert!(state.removal.is_none());
    }

    #[test]
    fn acknowledged_save_cannot_resurrect_a_draft() {
        let mut state = State::default();
        state.submitted(Action::Create, plan());
        state.saved();
        state.restore_failed_save();
        assert!(state.draft.is_none());
        assert!(state.removal.is_none());
    }
}
