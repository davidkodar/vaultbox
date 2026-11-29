//! Plan editing, inspection and review before the durable runtime commit.
use super::*;
impl Workbench {
    pub(super) fn plan_dialogs(&mut self, ctx: &egui::Context) {
        if let Some(mut plan) = self.plan_edit.take() {
            let mut keep = true;
            if let Some(rx) = &self.source_capture {
                match rx.try_recv() {
                    Ok((folders, result)) => {
                        self.source_capture = None;
                        let current: Vec<PathBuf> = self
                            .plan_folders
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
                        self.source_capture = None;
                        self.error = Some("Source-drive detection stopped. Try again.".into());
                    }
                    Err(mpsc::TryRecvError::Empty) => {
                        ctx.request_repaint_after(std::time::Duration::from_millis(100));
                    }
                }
            }
            crate::dialog::window(ctx, if self.plan_new && plan.computer.is_some() {"Create computer backup plan"} else if self.plan_new {"Create plan from existing backup"} else {"Edit backup plan"}).default_width(560.).max_height(ctx.available_rect().height() * 0.85).show(ctx,|ui| {
                ui.label("Use the existing repository; saved snapshots are kept. No retention deletion runs automatically.");
                if let Some(recipe) = &mut plan.computer {
                    ui.strong("Recurring computer setup");
                    ui.label("Every run refreshes the app inventory and shell files before backing up these folders. No application is closed automatically. Fresh kits remain locally for inspection.");
                    ui.collapsing("Reviewed computer-backup exclusions", |ui| {
                        for pattern in &recipe.extra_excludes { ui.label(pattern); }
                        ui.monospace(&recipe.expected_excludes);
                        if ui.add_enabled(self.plan_excludes_pending.is_none(), egui::Button::new("Review current exclusion file for this plan")).clicked() { self.exclude_inspection.invalidate(); self.plan_excludes_pending = Some((plan.id.clone(), plan.config.excludes.clone())); }
                        if self.plan_excludes_pending.as_ref().is_some_and(|(id, path)| id == &plan.id && path == &plan.config.excludes) {
                            match self.exclude_inspection.get(plan.config.excludes.clone(), ctx).cloned() {
                                Some(Ok(text)) => { recipe.expected_excludes = text; self.plan_excludes_pending = None; }
                                Some(Err(error)) => { self.error = Some(error); self.plan_excludes_pending = None; }
                                None => { ui.label("Reading exclusions…"); }
                            }
                        }
                        ui.small("Review the displayed rules before saving. Changes apply to future runs only.");
                    });
                }
                ui.label("Plan name");ui.text_edit_singleline(&mut plan.name);
                ui.label("Source folders — one absolute path per line");ui.add(egui::TextEdit::multiline(&mut self.plan_folders).desired_rows(3).desired_width(f32::INFINITY));
                ui.separator();
                ui.strong("Source-drive protection");
                ui.small("Connect ALL intended source drives before remembering them. Vaultbox cannot tell whether an empty mount folder is intentional during setup. Only UUID-backed local filesystems are supported.");
                if let Some(guards) = &plan.source_mounts {
                    egui::ScrollArea::vertical().id_salt("source-drives").max_height(90.).show(ui, |ui| {
                        for guard in guards { ui.label(format!("{} · Mounted at {} · UUID {}", guard.folder.display(), guard.target.display(), guard.uuid)); }
                    });
                } else { ui.label("Not configured — folders are checked for access only."); }
                if ui.add_enabled(self.source_capture.is_none(), egui::Button::new("Remember connected source drives")).clicked() {
                    let folders: Vec<PathBuf> = self.plan_folders.split('\n').filter(|s| !s.is_empty()).map(PathBuf::from).collect();
                    let (tx, rx) = mpsc::channel(); self.source_capture = Some(rx);
                    let repaint = ctx.clone();
                    std::thread::spawn(move || { let result = crate::source_mounts::capture(&folders).map_err(|e| format!("{e:#}")); let _ = tx.send((folders, result)); repaint.request_repaint(); });
                }
                if self.source_capture.is_some() { ui.label("Detecting source filesystems…"); }
                if plan.source_mounts.is_some() && ui.add_enabled(self.source_capture.is_none(), egui::Button::new("Remove drive protection")).clicked() { plan.source_mounts = None; }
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
                ui.small("Changing folders preserves this plan's snapshot tag. Retention previews include its earlier backups. Already queued jobs keep their original settings.");
                if ui.add_enabled(self.source_capture.is_none(), egui::Button::new("Save plan")).clicked(){
                    plan.folders=self.plan_folders.split('\n').filter(|s|!s.is_empty()).map(PathBuf::from).collect();
                    match plan_folder_text(&plan.folders).and_then(|_|plan.validate()){Err(e)=>self.error=Some(e.to_string()),Ok(())=>{
                        let mut next=self.plans.clone();
                        if let Some(old)=next.items.iter_mut().find(|p|p.id==plan.id){
                            if plan.interval_hours!=old.interval_hours || (plan.enabled && !old.enabled){plan.advance(history::now());}
                            *old=plan.clone();if self.commit_plans(next,"Update backup plan",&plan){keep=false;}
                        }else if self.plan_new {
                            plan.advance(history::now()); next.items.push(plan.clone());
                            if self.commit_plans(next,"Create backup plan",&plan){keep=false;self.plan_new=false;}
                        }else{self.error=Some("Plan no longer exists".into());}
                    }}
                }
                if ui.button("Cancel").clicked(){keep=false;}
            });
            if keep {
                self.plan_edit = Some(plan);
            } else {
                self.source_capture = None;
                self.plan_excludes_pending = None;
            }
        }
        if let Some(plan) = self.plan_remove.clone() {
            crate::dialog::window(ctx, "Remove backup plan?").show(ctx,|ui|{
                ui.strong(&plan.name);ui.label("Remove this schedule and its saved policy. Existing snapshots, restored files and activity history are kept.");
                let pending=self.runtime.jobs().iter().any(|j|j.state.unfinished() && matches!(&j.task,Task::Backup{tag:Some(tag),..} if *tag==plan.tag()));
                if pending{ui.label("Finish or cancel this plan's queued and running backups before removing it.");}
                if ui.add_enabled(!pending,egui::Button::new("Remove plan")).clicked(){let mut next=self.plans.clone();next.items.retain(|p|p.id!=plan.id);if self.commit_plans(next,"Remove backup plan",&plan){self.plan_remove=None;}}
                if ui.button("Keep plan").clicked(){self.plan_remove=None;}
            });
        }
    }
}
