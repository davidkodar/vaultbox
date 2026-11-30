//! Preference surfaces; persistence and navigation are handled by the parent adapters.
use super::*;
impl Gui {
    pub(super) fn settings_actions(&mut self, ui: &mut egui::Ui) {
        let changed = self.settings != self.catalog.settings;
        if !changed {
            return;
        }
        let blocked = if self.legacy_permit.is_some() {
            Some("Wait for the current operation to finish before saving.")
        } else if self.workbench.active() {
            Some("Save becomes available when the current storage jobs finish.")
        } else if self.excludes != self.original {
            Some("Save or discard your exclusion edits before saving preferences.")
        } else {
            None
        };
        egui::Frame::group(ui.style())
            .inner_margin(12.)
            .show(ui, |ui| {
                ui.horizontal_wrapped(|ui| {
                    ui.strong(if changed {
                        "Unsaved preferences"
                    } else {
                        "Preferences saved"
                    });
                    if ui
                        .add_enabled_ui(changed && blocked.is_none(), |ui| {
                            if changed {
                                crate::design::primary(ui, "Save settings")
                            } else {
                                ui.button("Save settings")
                            }
                        })
                        .inner
                        .clicked()
                    {
                        let mut catalog = self.catalog.clone();
                        catalog.settings = self.settings.clone();
                        self.save_catalog(catalog);
                    }
                    if ui
                        .add_enabled(
                            changed && self.legacy_permit.is_none(),
                            egui::Button::new("Discard changes"),
                        )
                        .clicked()
                    {
                        self.settings = self.catalog.settings.clone();
                    }
                });
                if changed {
                    let saved = &self.catalog.settings;
                    let draft = &self.settings;
                    let mut groups = Vec::new();
                    if draft.binary_units != saved.binary_units
                        || draft.file_manager != saved.file_manager
                        || draft.refresh_seconds != saved.refresh_seconds
                    {
                        groups.push("General");
                    }
                    if draft.appearance != saved.appearance
                        || draft.text_scale != saved.text_scale
                        || draft.background_opacity != saved.background_opacity
                    {
                        groups.push("Appearance");
                    }
                    if draft.notifications != saved.notifications
                        || draft.automatic_update_checks != saved.automatic_update_checks
                    {
                        groups.push("Notifications");
                    }
                    if !groups.is_empty() {
                        ui.label(format!("Changed: {}", groups.join(", ")));
                    }

                    ui.small(
                        "Changes stay in this window until saved. Appearance previews immediately.",
                    );
                    if let Some(reason) = blocked {
                        ui.label(reason);
                    }
                }
            });
        ui.add_space(12.);
    }

    pub(super) fn settings_header(&mut self, ui: &mut egui::Ui) {
        if vaultbox::sandbox::flatpak() {
            Self::card(ui, |ui| {
                ui.strong("Vaultbox · Flatpak preview");
                ui.label("Cloud files, selected-folder backups and restores are available. Host drive mounts, login startup and computer setup recovery use the native package.");
                ui.hyperlink_to(
                    "Flatpak support and permissions",
                    "https://github.com/davidkodar/vaultbox/blob/main/docs/FLATPAK.md",
                );
            });
        }
        Self::heading(
            ui,
            "Settings",
            "Preferences for this installation of Vaultbox.",
        );
        ui.horizontal_wrapped(|ui| {
            for (index, label) in [
                (Preferences::General, "General"),
                (Preferences::Appearance, "Appearance"),
                (Preferences::Background, "Background"),
                (Preferences::Notifications, "Notifications"),
                (Preferences::Credentials, "Credentials"),
                (Preferences::About, "About"),
            ] {
                if ui
                    .selectable_label(self.navigation.settings() == index as usize, label)
                    .clicked()
                {
                    self.navigate(Route::Preferences(index));
                }
            }
        });
        ui.separator();
        ui.add_space(12.);
    }

    pub(super) fn settings_page(&mut self, ui: &mut egui::Ui) {
        if self.navigation.settings() == 5 {
            let idle =
                !self.workbench.running() && self.legacy_permit.is_none() && self.wizard.is_none();
            self.cloud_credentials.show(ui, idle);
            return;
        }
        if self.navigation.settings() == 4 {
            self.about(ui);
            return;
        }
        if self.navigation.settings() == 1 {
            Self::card(ui, |ui| {
                ui.heading("Appearance");
                egui::ComboBox::from_id_salt("appearance")
                    .width(ui.available_width().min(280.))
                    .selected_text(appearance_name(self.settings.appearance))
                    .show_ui(ui, |ui| {
                        for a in [
                            Appearance::Automatic,
                            Appearance::System,
                            Appearance::Light,
                            Appearance::Dark,
                        ] {
                            ui.selectable_value(
                                &mut self.settings.appearance,
                                a,
                                appearance_name(a),
                            );
                        }
                    });
                ui.label(format!("Currently using: {}", self.theme.source));
                ui.add_space(12.);
                ui.strong("Interface size");
                ui.label("Scale text, icons and controls together. This is in addition to your desktop's display scaling.");
                let mut percent = (self.settings.text_scale * 100.).round();
                if ui
                    .add(
                        egui::Slider::new(&mut percent, 50.0..=400.0)
                            .step_by(5.)
                            .suffix("%")
                            .text("UI scale"),
                    )
                    .changed()
                {
                    self.settings.text_scale = percent / 100.;
                }
                ui.horizontal_wrapped(|ui| {
                    for (label, value) in [
                        ("0.5×", 0.5),
                        ("0.8×", 0.8),
                        ("1×", 1.0),
                        ("1.25×", 1.25),
                        ("1.6×", 1.6),
                        ("2×", 2.0),
                        ("3×", 3.0),
                        ("4×", 4.0),
                    ] {
                        if ui
                            .selectable_label(
                                (self.settings.text_scale - value).abs() < 0.001,
                                label,
                            )
                            .clicked()
                        {
                            self.settings.text_scale = value;
                        }
                    }
                });
                ui.small("Preview changes immediately. Ctrl+0 resets to 1×. Save settings remembers the size; Discard changes restores the saved size.");
                ui.add_space(12.);
                ui.strong("Background transparency");
                ui.add_enabled_ui(self.transparency_supported, |ui| {
                    let mut opacity = self.settings.background_opacity * 100.;
                    if ui
                        .add(
                            egui::Slider::new(&mut opacity, 70.0..=100.0)
                                .step_by(1.)
                                .suffix("%")
                                .text("Background opacity"),
                        )
                        .changed()
                    {
                        self.settings.background_opacity = opacity / 100.;
                    }
                    if ui.button("Opaque background").clicked() {
                        self.settings.background_opacity = 1.;
                    }
                });
                if !self.transparency_supported {
                    ui.small(
                        "This display configuration does not support a transparent window surface.",
                    );
                }
                ui.small("100% is opaque. Text, cards and dialogs stay solid. Wallpaper visibility and blur depend on your desktop compositor; desktop window-opacity rules also apply.");
                ui.label("Automatic follows the active Omarchy palette. Other desktops use the appearance portal or window-system light/dark preference; arbitrary GTK/Qt widget themes are not reproduced.");
            });
        }
        if self.navigation.settings() == 2 {
            Self::card(ui, |ui| {
                ui.heading("Start at login");
                if vaultbox::sandbox::flatpak() {
                    ui.label(vaultbox::sandbox::STARTUP);
                    return;
                }
                ui.weak("Applies immediately");
                ui.horizontal_wrapped(|ui| {
                    ui.strong(if self.startup_enabled {
                        "Login startup: enabled"
                    } else {
                        "Login startup: disabled"
                    });
                    if ui
                        .add_enabled(
                            self.startup_error.is_none(),
                            egui::Button::new(if self.startup_enabled {
                                "Disable login startup"
                            } else {
                                "Enable login startup"
                            }),
                        )
                        .clicked()
                        && let Some(setup) = self.startup.clone()
                    {
                        self.start(Action::Startup(
                            Box::new(setup),
                            !self.startup_enabled,
                            self.startup_revision.clone(),
                        ));
                    }
                    if ui.button("Refresh startup status").clicked() {
                        self.refresh_startup();
                    }
                });
                ui.small("Starts Vaultbox without a window after you sign in. Takes effect immediately; other preferences use Save settings.");
                if let Some(error) = &self.startup_error {
                    ui.colored_label(ui.visuals().error_fg_color, error);
                }
            });
            Self::card(ui, |ui| {
                ui.heading("Scheduled backups");
                ui.weak("Applies immediately · this session");
                ui.checkbox(
                    &mut self.schedules_paused,
                    "Pause scheduled backups for this session",
                );
                ui.label("Pausing prevents new scheduled backups. Existing transfers continue. This control takes effect immediately for this session.");
            });
            Self::card(ui, |ui| {
                ui.heading("Window and tray");
                ui.label(
                    "Closing the window asks whether to quit or keep running in the background.",
                );
                ui.label("The Vaultbox icon appears in your desktop's tray area, including the Omarchy top bar. Click it to reopen Vaultbox; its menu offers Activity, Backups, Settings and schedule controls.");
                ui.small("Requires a desktop with StatusNotifier tray support. If your desktop does not show a tray, reopen Vaultbox from the launcher. Background jobs require your computer to stay on and your session active.");
                if let Some(error) = self.host.as_ref().and_then(|h| h.tray_error.as_ref()) {
                    ui.colored_label(ui.visuals().warn_fg_color, error);
                }
                if ui.button("Quit Vaultbox…").clicked() {
                    self.quit = true;
                }
            });
        }
        if self.navigation.settings() == 3 {
            Self::card(ui, |ui| {
                ui.heading("Notifications");
                ui.checkbox(
                    &mut self.settings.notifications,
                    "Desktop notifications when storage jobs finish",
                );
                ui.small("Notifications show the provider and operation, without paths or error details. Requires notify-send and a desktop notification service.");
                ui.separator();
                ui.add_enabled_ui(!vaultbox::sandbox::flatpak(), |ui| {
                    ui.checkbox(
                        &mut self.settings.automatic_update_checks,
                        "Check for Vaultbox updates automatically",
                    );
                });
                ui.small("Optional: checks GitHub when Vaultbox starts, then once every 24 hours while running. Shows an update indicator without interrupting jobs. No storage settings or credentials are sent; GitHub receives the connection's IP address. Downloads and installation remain manual. Save settings to apply.");
                if vaultbox::sandbox::flatpak() {
                    ui.small("Flatpak updates are managed by your software manager.");
                }
            });
        }
        if self.navigation.settings() == 0 {
            Self::card(ui, |ui| {
                ui.heading("Storage display");
                ui.radio_value(
                    &mut self.settings.binary_units,
                    false,
                    "Decimal · GB / TB (1 GB = 1,000,000,000 bytes)",
                );
                ui.radio_value(
                    &mut self.settings.binary_units,
                    true,
                    "Binary · GiB / TiB (1 GiB = 1,073,741,824 bytes)",
                );
                ui.add(
                    egui::Slider::new(&mut self.settings.refresh_seconds, 15..=3600)
                        .text("Refresh interval")
                        .suffix(" s")
                        .logarithmic(true),
                );
                ui.horizontal_wrapped(|ui| {
                    ui.label("Presets");
                    for (label, seconds) in [
                        ("30 seconds", 30),
                        ("1 minute", 60),
                        ("5 minutes", 300),
                        ("15 minutes", 900),
                    ] {
                        ui.selectable_value(&mut self.settings.refresh_seconds, seconds, label);
                    }
                });
            });
            Self::card(ui, |ui| {
                ui.heading("Opening files");
                if vaultbox::sandbox::flatpak() {
                    ui.label("System file manager · desktop portal");
                    ui.small("Your desktop chooses the file manager. A native-app override does not apply inside Flatpak.");
                    return;
                }
                let selected = match self.settings.file_manager.as_str() {
                    "system" => "System default file manager".to_owned(),
                    "yazi" => "Yazi in a terminal".to_owned(),
                    value => self
                        .file_managers
                        .iter()
                        .find(|app| format!("desktop:{}", app.id) == value)
                        .map(|app| app.name.clone())
                        .unwrap_or_else(|| value.to_owned()),
                };
                egui::ComboBox::from_id_salt("preferred-file-manager")
                    .selected_text(selected)
                    .width(ui.available_width().min(280.))
                    .show_ui(ui, |ui| {
                        ui.selectable_value(
                            &mut self.settings.file_manager,
                            "system".into(),
                            "System default file manager",
                        );
                        for app in &self.file_managers {
                            ui.selectable_value(
                                &mut self.settings.file_manager,
                                format!("desktop:{}", app.id),
                                &app.name,
                            );
                        }
                        ui.selectable_value(
                            &mut self.settings.file_manager,
                            "yazi".into(),
                            "Yazi in a terminal",
                        );
                    });
                if self.settings.file_manager == "nautilus" {
                    ui.label("Saved legacy preference: Nautilus. Select System default or an installed app above to change it.");
                }
                ui.label("System default follows your desktop's folder association. An explicit selection applies only to Vaultbox.");
                if ui.button("Refresh installed file managers").clicked() {
                    self.file_manager_inspection.invalidate();
                    self.file_managers_loading = true;
                }
            });
        }
        Self::card(ui, |ui| {
            ui.collapsing("Local configuration and privacy", |ui| {
                crate::design::path_field(ui, "Settings file", &self.path);
                crate::design::path_field(ui, "Private local activity", &self.history_path);
                ui.small("These local files can contain storage names and paths. Review them before sharing.");
            });
        });
    }
    pub(super) fn provider_brand(&self, profile: &Profile) -> Option<crate::provider_logo::Brand> {
        if profile.config.destination_drive.is_some() {
            return None;
        }
        let remote = profile.config.quota_remote.split(':').next().unwrap_or("");
        crate::provider_logo::resolve(
            self.catalog
                .settings
                .provider_logos
                .get(&profile.id)
                .map(String::as_str),
            self.account_types
                .as_ref()
                .and_then(|types| types.get(remote))
                .map(String::as_str),
            &profile.config.name,
        )
    }

    pub(super) fn recheck_after_reconnection(&mut self) {
        self.status_cancel.store(true, Ordering::Relaxed);
        self.status_refresh = None;
        self.status = Status::default();
        self.last_capacity = None;
        self.refresh_status();
    }

    pub(super) fn reconnect_account(&mut self, profile: Profile) {
        if !self
            .catalog
            .profiles
            .iter()
            .any(|p| p.id == profile.id && p.config == profile.config)
        {
            self.error = Some(
                "The provider settings changed. Reopen reconnection for the current setup.".into(),
            );
            return;
        }
        if self.legacy_permit.is_some()
            || self.pending.is_some()
            || self.workbench.active()
            || self.wizard.is_some()
            || self.local_backup.is_some()
        {
            self.error = Some(
                "Wait for the current operation to finish before reconnecting this account.".into(),
            );
            return;
        }
        let Some(types) = &self.account_types else {
            self.reconnect_pending = Some(profile);
            self.start(Action::AccountTypes);
            return;
        };
        let remote = profile.config.quota_remote.split(':').next().unwrap_or("");
        let provider = types.get(remote).and_then(|kind| {
            crate::onboarding::PROVIDERS
                .iter()
                .position(|provider| provider.backend == kind && provider.oauth())
        });
        let Some(provider) = provider else {
            self.error = Some("Guided reconnection is available for named Google Drive, OneDrive and Dropbox accounts. Review this provider in Manage storage accounts.".into());
            return;
        };
        let mut wizard = crate::onboarding::Wizard::new(remote.into());
        wizard.audit = Some(crate::onboarding::Audit {
            path: self.history_path.clone(),
            provider_id: profile.id,
        });
        wizard.name = profile.config.name;
        wizard.provider = provider;
        wizard.renewal = true;
        self.wizard = Some(wizard);
    }
}
