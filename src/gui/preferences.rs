//! The sole admission point for page changes and unsaved preference decisions.
use super::*;
impl Gui {
    pub(super) fn navigate(&mut self, route: Route) {
        self.request_preference_exit(PreferenceExit::Route(route));
    }

    pub(super) fn request_preference_exit(&mut self, action: PreferenceExit) {
        if self.preference_exit.is_some() {
            return;
        }
        let leaving = match &action {
            PreferenceExit::Page(Page::Settings) => false,
            PreferenceExit::Route(route) => route.leaves_preferences(),
            _ => true,
        };
        if self.settings != self.catalog.settings && leaving {
            self.preference_exit = Some(action);
        } else {
            self.finish_preference_exit(action);
        }
    }

    pub(super) fn finish_preference_exit(&mut self, action: PreferenceExit) {
        match action {
            PreferenceExit::Route(route) => {
                match &route {
                    Route::Open(name) if name == "edit-provider" => {
                        self.edit_selected();
                        return;
                    }
                    Route::Open(name) if name == "add-provider" => {
                        self.new_provider();
                        return;
                    }
                    _ => {}
                }
                self.navigation.apply(route);
            }
            PreferenceExit::Page(page) => self.navigation.go(page),
            PreferenceExit::Provider(id) => {
                let mut catalog = self.catalog.clone();
                catalog.active = id;
                self.save_catalog(catalog);
                self.navigation.go(Page::Overview);
            }
            PreferenceExit::BackupNow(profile) | PreferenceExit::CheckBackup(profile)
                if profile.id != self.catalog.active || profile.config != self.c =>
            {
                self.error = Some("Storage changed while reviewing preferences. Choose the command again for the intended storage.".into());
            }
            PreferenceExit::BackupNow(profile) => self.review_backup(&profile),
            PreferenceExit::CheckBackup(profile) => {
                self.navigation.backups(Backup::Snapshots);
                self.workbench.start_rehearsal(&profile);
            }
            PreferenceExit::AddStorage => self.new_provider(),
            PreferenceExit::Quit => self.quit = true,
        }
    }

    pub(super) fn preference_exit_dialog(&mut self, ctx: &egui::Context) {
        if self.preference_exit.is_none() {
            return;
        }
        let mut choice = 0;
        crate::dialog::window(ctx, "Save your preference changes?")
            .id(egui::Id::new("unsaved-preferences"))
            .show(ctx, |ui| {
                ui.label("You have unsaved preferences. Save them before leaving, discard them, or keep editing.");
                ui.small("Immediate actions, such as locking credentials or changing login startup, are not undone by Discard changes.");
                let idle = self.legacy_permit.is_none() && !self.preference_exit_saving;
                if self.preference_exit_saving { ui.spinner(); ui.label("Saving preferences…"); }
                if let Some(error) = &self.error { ui.colored_label(ui.visuals().error_fg_color, error); }
                if self.workbench.active() { ui.label("Wait for current storage jobs to finish before saving."); }
                if self.excludes != self.original { ui.label("Save or discard exclusion edits before saving preferences."); }
                ui.horizontal_wrapped(|ui| {
                    if ui.add_enabled_ui(idle && !self.workbench.active() && self.excludes == self.original, |ui| crate::design::primary(ui, "Save changes")).inner.clicked() { choice = 1; }
                    if ui.add_enabled(idle, egui::Button::new("Discard changes")).clicked() { choice = 2; }
                    if ui.add_enabled(idle, egui::Button::new("Keep editing")).clicked()
                        || (idle && ui.input(|i| i.key_pressed(egui::Key::Escape))) { choice = 3; }
                });
            });
        match choice {
            1 => {
                self.error = None;
                let mut catalog = self.catalog.clone();
                catalog.settings = self.settings.clone();
                self.save_catalog(catalog);
                self.preference_exit_saving = self.legacy_permit.is_some();
            }
            2 => {
                self.settings = self.catalog.settings.clone();
                if let Some(action) = self.preference_exit.take() {
                    self.finish_preference_exit(action);
                }
            }
            3 => {
                self.preference_exit = None;
            }
            _ => {}
        }
    }
}
