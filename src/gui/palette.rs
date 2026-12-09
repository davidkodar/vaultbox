//! Searchable navigation that reuses the normal preference and action guards.
use super::*;

#[derive(Clone)]
enum Command {
    Page(Page),
    Backups(Backup),
    Preferences(Preferences),
    Provider(String),
    AddStorage,
    BackupNow(Box<Profile>),
    CheckBackup(Box<Profile>),
}
struct Entry {
    label: String,
    detail: String,
    keywords: String,
    command: Command,
    enabled: bool,
}
impl Entry {
    fn new(label: &str, detail: &str, keywords: &str, command: Command, enabled: bool) -> Self {
        Self {
            label: label.into(),
            detail: detail.into(),
            keywords: keywords.into(),
            command,
            enabled,
        }
    }
    fn matches(&self, query: &str) -> bool {
        let text = format!("{} {} {}", self.label, self.detail, self.keywords).to_lowercase();
        query
            .split_whitespace()
            .all(|word| text.contains(&word.to_lowercase()))
    }
}
#[derive(Default)]
pub(super) struct Palette {
    pub(super) open: bool,
    query: String,
    selected: usize,
    focus: bool,
}
impl Palette {
    pub(super) fn toggle(&mut self) {
        self.open = !self.open;
        if self.open {
            self.query.clear();
            self.selected = 0;
            self.focus = true;
        }
    }
    fn show(&mut self, ctx: &egui::Context, entries: &[Entry]) -> Option<Command> {
        if !self.open {
            return None;
        }
        if ctx.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::Escape)) {
            self.open = false;
            return None;
        }
        let down = ctx.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::ArrowDown));
        let up = ctx.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::ArrowUp));
        let enter = ctx.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::Enter));
        let mut chosen = None;
        crate::dialog::window(ctx, "Search commands")
            .id(egui::Id::new("command-palette"))
            .default_width(620.)
            .max_height(ctx.available_rect().height() * 0.75)
            .show(ctx, |ui| {
                let search = ui.add(
                    egui::TextEdit::singleline(&mut self.query)
                        .hint_text("Search pages, storage accounts or actions…")
                        .desired_width(f32::INFINITY),
                );
                if self.focus {
                    search.request_focus();
                    self.focus = false;
                }
                if search.changed() {
                    self.selected = 0;
                }
                let results: Vec<_> = entries.iter().filter(|e| e.matches(&self.query)).collect();
                self.selected = self.selected.min(results.len().saturating_sub(1));
                if down && !results.is_empty() {
                    self.selected = (self.selected + 1) % results.len();
                }
                if up && !results.is_empty() {
                    self.selected = (self.selected + results.len() - 1) % results.len();
                }
                ui.small("Up/Down to select · Enter to choose · Escape to close");
                if results.is_empty() {
                    ui.label("No matching commands. Try a page or storage name.");
                }
                egui::ScrollArea::vertical()
                    .max_height(380.)
                    .show(ui, |ui| {
                        for (index, entry) in results.iter().enumerate() {
                            let response = ui.add_enabled(
                                entry.enabled,
                                egui::Button::new(format!("{}\n{}", entry.label, entry.detail))
                                    .selected(self.selected == index)
                                    .min_size(egui::vec2(ui.available_width(), 48.)),
                            );
                            if (down || up || search.changed()) && index == self.selected {
                                response.scroll_to_me(Some(egui::Align::Center));
                            }
                            if response.clicked()
                                || (enter && self.selected == index && entry.enabled)
                            {
                                chosen = Some(entry.command.clone());
                            }
                        }
                    });
                if ui.button("Close").clicked() {
                    self.open = false;
                }
            });
        if chosen.is_some() {
            self.open = false;
        }
        chosen
    }
}
impl Gui {
    fn palette_entries(&self) -> Vec<Entry> {
        let mut entries = vec![
            Entry::new(
                "Overview",
                "Selected storage",
                "dashboard capacity status",
                Command::Page(Page::Overview),
                true,
            ),
            Entry::new(
                "Files",
                "Browse selected storage",
                "cloud drive folders upload download",
                Command::Page(Page::Files),
                true,
            ),
            Entry::new(
                "Synced folders",
                "Keep a folder the same here and in your storage",
                "sync bisync two-way mirror notes",
                Command::Page(Page::Synced),
                true,
            ),
            Entry::new(
                "Saved backups",
                "Browse snapshots and restore files",
                "restic restore recovery",
                Command::Backups(Backup::Snapshots),
                self.c.backup_enabled,
            ),
            Entry::new(
                "Backup plans",
                "Schedules and second destinations",
                "automatic schedule duplicate",
                Command::Backups(Backup::Plans),
                self.c.backup_enabled,
            ),
            Entry::new(
                "Backup settings",
                "Choose source folders and exclusions",
                "sources folders exclude",
                Command::Backups(Backup::Settings),
                self.c.backup_enabled,
            ),
            Entry::new(
                "Connection & security",
                "Inspect selected storage",
                "encryption ssh diagnostics",
                Command::Page(Page::Security),
                true,
            ),
            Entry::new(
                "Activity",
                "All storage jobs and transfers",
                "history progress errors cancel",
                Command::Page(Page::Activity),
                true,
            ),
            Entry::new(
                "Getting started",
                "Guides and first backup",
                "help onboarding",
                Command::Page(Page::Guide),
                true,
            ),
        ];
        for (page, label, keywords) in [
            (
                Preferences::General,
                "General settings",
                "preferences units file manager",
            ),
            (
                Preferences::Appearance,
                "Appearance",
                "theme scale size colors",
            ),
            (
                Preferences::Background,
                "Background settings",
                "startup tray schedule",
            ),
            (
                Preferences::Notifications,
                "Notifications",
                "alerts messages",
            ),
            (
                Preferences::Credentials,
                "Credentials",
                "password unlock keyring cloud",
            ),
            (
                Preferences::About,
                "About Vaultbox",
                "version credits updates github",
            ),
        ] {
            entries.push(Entry::new(
                label,
                "Settings",
                keywords,
                Command::Preferences(page),
                true,
            ));
        }
        let switchable = !self.workbench.active() && self.legacy_permit.is_none();
        entries.push(Entry::new(
            "Add storage",
            if switchable {
                "Connect another provider"
            } else {
                "Wait for current storage jobs to finish"
            },
            "account provider cloud usb nas",
            Command::AddStorage,
            switchable,
        ));
        for profile in &self.catalog.profiles {
            entries.push(Entry::new(
                &profile.config.name,
                if switchable {
                    "Switch storage account"
                } else {
                    "Wait for current storage jobs to finish"
                },
                "provider account storage",
                Command::Provider(profile.id.clone()),
                switchable,
            ));
        }
        if let Some(profile) = self
            .catalog
            .profiles
            .iter()
            .find(|p| p.id == self.catalog.active)
        {
            entries.push(Entry::new(
                "Back up now…",
                &format!("{} · Review folders before starting", profile.config.name),
                "backup manual run",
                Command::BackupNow(Box::new(profile.clone())),
                self.c.backup_enabled && self.legacy_permit.is_none(),
            ));
            entries.push(Entry::new(
                "Check my backup…",
                &format!("{} · Guided restore test", profile.config.name),
                "verify recovery rehearsal",
                Command::CheckBackup(Box::new(profile.clone())),
                self.c.backup_enabled && self.legacy_permit.is_none(),
            ));
        }
        entries
    }
    pub(super) fn command_palette(&mut self, ctx: &egui::Context) {
        if !self.palette.open {
            return;
        }
        let entries = self.palette_entries();
        let Some(command) = self.palette.show(ctx, &entries) else {
            return;
        };
        match command {
            Command::Page(page) => self.navigate(Route::Page(page)),
            Command::Backups(page) => self.navigate(Route::Backup(page)),
            Command::Preferences(page) => self.navigate(Route::Preferences(page)),
            Command::Provider(id) => self.request_preference_exit(PreferenceExit::Provider(id)),
            Command::AddStorage => self.request_preference_exit(PreferenceExit::AddStorage),
            Command::BackupNow(profile) => {
                self.request_preference_exit(PreferenceExit::BackupNow(profile))
            }
            Command::CheckBackup(profile) => {
                self.request_preference_exit(PreferenceExit::CheckBackup(profile))
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn entry() -> Entry {
        Entry::new(
            "Résumé storage",
            "Switch account",
            "provider cloud",
            Command::Page(Page::Overview),
            true,
        )
    }
    #[test]
    fn search_matches_all_words_case_insensitively_in_labels_and_aliases() {
        assert!(entry().matches("RÉSUMÉ cloud"));
        assert!(entry().matches("  account   storage "));
        assert!(entry().matches(""));
        assert!(!entry().matches("cloud missing"));
    }
    #[test]
    fn opening_resets_stale_search_and_keyboard_selection() {
        let mut palette = Palette {
            query: "old".into(),
            selected: 20,
            ..Default::default()
        };
        palette.toggle();
        assert!(palette.open && palette.focus);
        assert!(palette.query.is_empty());
        assert_eq!(palette.selected, 0);
        palette.toggle();
        assert!(!palette.open);
    }
    #[test]
    fn keyboard_skips_execution_of_disabled_commands_and_escape_cancels() {
        let ctx = egui::Context::default();
        let mut palette = Palette::default();
        palette.toggle();
        let mut disabled = entry();
        disabled.enabled = false;
        let entries = vec![entry(), disabled, entry()];
        let frame = |palette: &mut Palette, keys: &[egui::Key]| {
            let mut selected = None;
            let _ = ctx.run(
                egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(
                        egui::Pos2::ZERO,
                        egui::vec2(900., 700.),
                    )),
                    events: keys
                        .iter()
                        .flat_map(|key| {
                            [true, false].map(|pressed| egui::Event::Key {
                                key: *key,
                                physical_key: None,
                                pressed,
                                repeat: false,
                                modifiers: egui::Modifiers::NONE,
                            })
                        })
                        .collect(),
                    ..Default::default()
                },
                |ctx| {
                    selected = palette.show(ctx, &entries);
                },
            );
            selected
        };
        assert!(frame(&mut palette, &[]).is_none());
        frame(&mut palette, &[egui::Key::ArrowDown]);
        assert_eq!(palette.selected, 1);
        assert!(frame(&mut palette, &[egui::Key::Enter]).is_none());
        assert!(palette.open);
        frame(&mut palette, &[egui::Key::ArrowDown]);
        assert!(frame(&mut palette, &[egui::Key::Enter]).is_some());
        assert!(!palette.open);
        palette.toggle();
        assert!(frame(&mut palette, &[egui::Key::Escape]).is_none());
        assert!(!palette.open);
        palette.toggle();
        palette.query = "no matches".into();
        assert!(frame(&mut palette, &[egui::Key::ArrowDown, egui::Key::Enter]).is_none());
        assert!(palette.open);
    }
}
