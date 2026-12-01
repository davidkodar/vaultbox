//! Reviewed plan duplication without changing either storage configuration.
use super::*;

pub(super) struct Draft {
    source: crate::plans::Plan,
    target_id: String,
    name: String,
    interval: u32,
    accept_different_rules: bool,
}
impl Draft {
    pub(super) fn new(source: crate::plans::Plan) -> Self {
        Self {
            name: format!("{} — second destination", source.name),
            interval: source.interval_hours,
            source,
            target_id: String::new(),
            accept_different_rules: false,
        }
    }
    fn plan(
        &self,
        target: &Profile,
        source_rules: &str,
        target_rules: &str,
    ) -> anyhow::Result<crate::plans::Plan> {
        anyhow::ensure!(
            target.config.backup_enabled,
            "Set up a backup repository for this storage first."
        );
        anyhow::ensure!(
            target.id != self.source.provider_id
                && target.config.repository.trim_end_matches('/')
                    != self.source.config.repository.trim_end_matches('/'),
            "Choose a different storage and repository."
        );
        anyhow::ensure!(
            source_rules == target_rules || self.accept_different_rules,
            "Review the different destination exclusion rules first."
        );
        let mut plan = self.source.clone();
        plan.id = jobs::id();
        plan.provider_id = target.id.clone();
        plan.config = target.config.clone();
        plan.name = self.name.trim().to_owned();
        plan.interval_hours = self.interval;
        plan.enabled = false;
        plan.automatic_retention = None;
        plan.hooks = Default::default();
        plan.advance(history::now());
        if let Some(recipe) = &mut plan.computer {
            recipe.expected_excludes = target_rules.to_owned();
        }
        plan.validate()?;
        Ok(plan)
    }
}

impl Workbench {
    pub(super) fn second_destination_dialog(&mut self, ctx: &egui::Context) {
        let Some(mut draft) = self.second_destination.take() else {
            return;
        };
        let mut keep = true;
        crate::dialog::window(ctx, "Add a second backup destination")
            .default_width(620.)
            .max_height(ctx.available_rect().height() * 0.85)
            .show(ctx, |ui| {
                ui.label(format!("Copy the plan “{}” to another storage.", draft.source.name));
                ui.small("This creates independent future backups of your local sources. It does not copy existing snapshots or prove that the two destinations are physically independent.");
                ui.separator();
                ui.strong("1. Choose another storage");
                let selected = self.storage_profiles.iter().find(|p| p.id == draft.target_id).map(|p| p.config.name.as_str()).unwrap_or("Choose storage…");
                egui::ComboBox::from_id_salt("second_destination_storage").selected_text(selected).width(300.).show_ui(ui, |ui| {
                    for target in &self.storage_profiles {
                        if target.id == draft.source.provider_id || !target.config.backup_enabled { continue; }
                        if ui.selectable_value(&mut draft.target_id, target.id.clone(), &target.config.name).changed() {
                            draft.accept_different_rules = false;
                            self.exclude_inspection.invalidate();
                        }
                    }
                });
                ui.small("Only storage with backup support enabled is listed. Add storage and configure its repository first if it is missing.");
                let target = self.storage_profiles.iter().find(|p| p.id == draft.target_id).cloned();
                let Some(target) = target else {
                    if ui.button("Cancel").clicked() { keep = false; }
                    return;
                };
                ui.label(format!("Repository: {}", target.config.repository));
                ui.label("Uses this destination's own backup password and connection settings. No credentials are copied from the original plan.");
                ui.label(if target.config.password_file.is_some() {
                    "Unlock method: destination password file (availability is checked when running)."
                } else if self.credentials.remembered(&target.config.repository) {
                    "Unlock method: remembered destination credential (the keyring must be available)."
                } else {
                    "Unlock method: password required when running. Unlock this destination before enabling unattended backups."
                });
                ui.small("Saving does not unlock or initialize the repository. Run a small backup and test a restore before enabling this plan's schedule.");
                ui.separator();
                ui.strong("2. Review sources and exclusions");
                ui.collapsing(format!("{} source folders", draft.source.folders.len()), |ui| {
                    for path in &draft.source.folders { ui.label(path.display().to_string()); }
                    ui.small("Source-drive guards, computer-setup recipe, network and bandwidth preferences are retained.");
                });
                let source_rules = self.exclude_inspection.get(draft.source.config.excludes.clone(), ctx).cloned();
                let target_rules = self.exclude_inspection.get(target.config.excludes.clone(), ctx).cloned();
                let rules = match (source_rules, target_rules) {
                    (Some(Ok(source)), Some(Ok(target))) => Some((source, target)),
                    (Some(Err(error)), _) | (_, Some(Err(error))) => { ui.colored_label(ui.visuals().error_fg_color, error); None }
                    _ => { ui.label("Reading exclusion rules…"); None }
                };
                if let Some((source, target)) = &rules {
                    if source == target { ui.label("Exclusion rules match. The new plan keeps the same exclusions."); }
                    ui.collapsing("Review exclusion rules", |ui| {
                        ui.label("Original storage"); ui.monospace(source);
                        ui.label("Destination storage"); ui.monospace(target);
                    });
                    if source != target {
                        ui.colored_label(ui.visuals().warn_fg_color, "The destination excludes different files. Its other plans are left unchanged.");
                        ui.checkbox(&mut draft.accept_different_rules, "I reviewed the differences and want to use the destination's rules");
                    }
                    ui.small("Ordinary plans use their storage's exclusion file on each run. Changing that file later changes future backups.");
                }
                ui.separator();
                ui.strong("3. Review the new plan");
                ui.label("Plan name"); ui.text_edit_singleline(&mut draft.name);
                ui.horizontal(|ui| { ui.label("Interval when enabled"); ui.add(egui::DragValue::new(&mut draft.interval).range(1..=8760).suffix(" hours")); });
                let r = &draft.source.retention;
                ui.label(format!("Retention: {} latest, {} daily, {} weekly, {} monthly", r.last, r.daily, r.weekly, r.monthly));
                ui.small("Retention remains manual. This plan has its own snapshot tag; no existing snapshots are changed.");
                ui.strong("Automatic backups will be off.");
                ui.label("Find the new plan under the destination's Backups → Plans. Review it there before enabling its schedule.");
                let candidate = rules.as_ref().map(|(source, target_rules)| draft.plan(&target, source, target_rules));
                if let Some(Err(error)) = &candidate { ui.colored_label(ui.visuals().warn_fg_color, error.to_string()); }
                ui.horizontal(|ui| {
                    if ui.add_enabled(candidate.as_ref().is_some_and(Result::is_ok) && !self.runtime.dispatch_pending(), egui::Button::new("Create paused plan")).clicked() && let Some(Ok(plan)) = candidate {
                            let mut next = self.plans.clone(); next.items.push(plan.clone());
                            if self.commit_plans(next, plan_editor::Action::Create, &plan) { keep = false; }
                    }
                    if ui.button("Cancel").clicked() { keep = false; }
                });
            });
        if keep {
            self.second_destination = Some(draft);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture() -> (Draft, Profile) {
        let mut source_config = vaultbox::Config::defaults(std::path::Path::new("/tmp/source"));
        source_config.repository = "sftp:original:backups".into();
        source_config.password_file = Some("/tmp/original-password".into());
        let source = crate::plans::Plan {
            id: "original".into(),
            name: "Documents".into(),
            provider_id: "original-storage".into(),
            config: source_config,
            folders: vec!["/home/example/Documents".into()],
            source_mounts: None,
            computer: None,
            wait_for_network: true,
            conditions: Default::default(),
            interval_hours: 48,
            enabled: true,
            next_due: 1,
            automatic_retention: None,
            hooks: Default::default(),
            retention: Default::default(),
        };
        let mut config = vaultbox::Config::defaults(std::path::Path::new("/tmp/second"));
        config.repository = "sftp:second:backups".into();
        config.password_file = Some("/tmp/destination-password".into());
        (
            Draft::new(source),
            Profile {
                id: "second-storage".into(),
                config,
            },
        )
    }

    #[test]
    fn new_plan_is_independent_paused_and_uses_destination_credentials() {
        let (mut draft, target) = fixture();
        draft.source.automatic_retention = Some(crate::plans::AutomaticRetention {
            policy: draft.source.retention.clone(),
            prune: true,
        });
        draft.source.hooks.before = Some("/tmp/source-only-hook.sh".into());
        let before = serde_json::to_string(&draft.source).unwrap();
        let plan = draft.plan(&target, "cache\n", "cache\n").unwrap();
        assert!(!plan.enabled);
        assert!(plan.automatic_retention.is_none());
        assert!(!plan.hooks.enabled());
        assert_ne!(plan.id, draft.source.id);
        assert_ne!(plan.tag(), draft.source.tag());
        assert_eq!(plan.config, target.config);
        assert_eq!(plan.provider_id, target.id);
        assert_eq!(plan.folders, draft.source.folders);
        assert_eq!(plan.retention, draft.source.retention);
        assert_eq!(plan.interval_hours, 48);
        assert!(plan.next_due > history::now());
        assert_eq!(serde_json::to_string(&draft.source).unwrap(), before);
        assert!(matches!(plan.task(), Task::Backup { tag: Some(tag), .. } if tag == plan.tag()));
    }

    #[test]
    fn differences_require_explicit_review_and_same_repository_is_rejected() {
        let (mut draft, mut target) = fixture();
        assert!(draft.plan(&target, "cache\n", "Pictures\n").is_err());
        draft.accept_different_rules = true;
        assert!(draft.plan(&target, "cache\n", "Pictures\n").is_ok());
        target.config.repository = format!("{}/", draft.source.config.repository);
        assert!(draft.plan(&target, "", "").is_err());
        target.config.repository = "sftp:second:backups".into();
        target.id = draft.source.provider_id.clone();
        assert!(draft.plan(&target, "", "").is_err());
        target.id = "another".into();
        target.config.backup_enabled = false;
        assert!(draft.plan(&target, "", "").is_err());
    }
}
