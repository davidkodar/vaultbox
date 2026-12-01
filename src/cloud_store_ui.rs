//! Credential settings keep wallet access and key derivation off the rendering thread.
use eframe::egui;
use std::{
    path::PathBuf,
    sync::{atomic::AtomicBool, mpsc},
    thread,
};
use zeroize::{Zeroize, Zeroizing};
pub struct Panel {
    password: String,
    confirm: String,
    remember: bool,
    recovery: bool,
    copy_existing: bool,
    remove_ack: bool,
    result: Option<String>,
    result_failed: bool,
    reveal_result: bool,
    rx: Option<mpsc::Receiver<Result<String, String>>>,
}
impl Default for Panel {
    fn default() -> Self {
        Self {
            password: String::new(),
            confirm: String::new(),
            remember: true,
            recovery: false,
            copy_existing: true,
            remove_ack: false,
            result: None,
            result_failed: false,
            reveal_result: false,
            rx: None,
        }
    }
}
impl Drop for Panel {
    fn drop(&mut self) {
        self.password.zeroize();
        self.confirm.zeroize();
    }
}
impl Panel {
    pub fn poll(&mut self, ctx: &egui::Context) {
        if let Some(rx) = &self.rx {
            match rx.try_recv() {
                Ok(result) => {
                    self.result_failed = result.is_err();
                    self.reveal_result = true;
                    self.result = Some(result.unwrap_or_else(|e| e));
                    self.rx = None;
                }
                Err(mpsc::TryRecvError::Disconnected) => {
                    self.result_failed = true;
                    self.reveal_result = true;
                    self.result=Some("Credential operation stopped unexpectedly. Existing files were preserved; review storage before retrying.".into());
                    self.rx = None;
                }
                Err(mpsc::TryRecvError::Empty) => {
                    ctx.request_repaint_after(std::time::Duration::from_millis(100))
                }
            }
        }
    }
    pub fn busy(&self) -> bool {
        self.rx.is_some()
    }
    fn run(
        &mut self,
        ctx: &egui::Context,
        action: impl FnOnce(crate::cloud_store::Session) -> anyhow::Result<String> + Send + 'static,
    ) {
        let (tx, rx) = mpsc::channel();
        self.rx = Some(rx);
        self.result = None;
        let ctx = ctx.clone();
        let session = crate::cloud_store::session();
        thread::spawn(move || {
            let _ = tx.send(
                session
                    .ok_or_else(|| anyhow::anyhow!("Cloud credential storage is not configured"))
                    .and_then(action)
                    .map_err(|e| format!("{e:#}")),
            );
            ctx.request_repaint();
        });
    }
    pub fn prepare_guided(&mut self, ctx: &egui::Context) {
        if self.busy() {
            return;
        }
        self.clear_input();
        self.result = None;
        if crate::cloud_store::enabled()
            && !crate::cloud_store::unlocked()
            && !crate::cloud_store::waiting()
        {
            self.run(ctx, |session| {
                session.key(&AtomicBool::new(false))?;
                Ok(
                    "Unlocked using your desktop keyring. No recovery passphrase was needed."
                        .into(),
                )
            });
        }
    }
    pub fn clear_input(&mut self) {
        self.password.zeroize();
        self.password.clear();
        self.confirm.zeroize();
        self.confirm.clear();
    }
    pub fn show_guided(&mut self, ui: &mut egui::Ui, idle: bool) {
        self.render(ui, idle, true);
    }
    pub fn show(&mut self, ui: &mut egui::Ui, idle: bool) {
        self.render(ui, idle, false);
    }
    fn render(&mut self, ui: &mut egui::Ui, idle: bool, guided: bool) {
        self.poll(ui.ctx());
        let enabled = crate::cloud_store::enabled();
        let unlocked = crate::cloud_store::unlocked();
        ui.heading(if guided {
            "One-time protection, everyday convenience"
        } else {
            "Cloud credential protection"
        });
        ui.label(if enabled {
            if unlocked {
                "Encrypted · unlocked for this session"
            } else {
                "Encrypted · locked"
            }
        } else {
            "Set up once before connecting your first cloud account"
        });
        if let Some(result) = &self.result {
            ui.add_space(8.);
            let response = ui.colored_label(
                if self.result_failed {
                    ui.visuals().error_fg_color
                } else {
                    ui.visuals().text_color()
                },
                result,
            );
            if self.reveal_result {
                response.scroll_to_me(Some(egui::Align::Min));
                self.reveal_result = false;
            }
            if self.result_failed && !unlocked && !self.busy() {
                ui.small("If the desktop keyring is unavailable, unlock your wallet and retry, or turn off remembering to use session-only access. Vaultbox never falls back to unencrypted storage.");
            }
        }
        ui.add_space(8.);
        ui.weak("Credential actions apply immediately; they do not use Save settings.");
        ui.label("Google, Microsoft and Dropbox sign-in happens in your browser with the provider. Vaultbox receives access tokens so you do not have to sign in for every action.");
        ui.label("This local encrypted store protects those tokens and other connection secrets on this computer. It is shared by your cloud connections.");
        ui.small("Its recovery passphrase is a new Vaultbox secret, separate from your Google, Apple or backup password. Protecting credentials does not encrypt files already in your cloud account.");
        let ctx = ui.ctx().clone();
        ui.add_enabled_ui(!self.busy() && idle, |ui| {
            if !guided {
                let mut automatic = crate::cloud_store::idle_lock_enabled();
                if ui.checkbox(&mut automatic, "Lock after 15 minutes without cloud credential use (this app session)").changed() {
                    crate::cloud_store::set_idle_lock(automatic);
                }
                ui.small("Off by default for background backups. When enabled, future cloud jobs wait for unlock after inactivity; running jobs and independent mounts keep their own credentials. This choice resets when Vaultbox exits.");
            }
            if !enabled || !unlocked {
                ui.add_space(12.);
                egui::Frame::group(ui.style()).rounding(10.).inner_margin(14.).show(ui, |ui| {
                    ui.strong(if enabled { "Unlock this computer's credential store" } else { "1. Save your recovery passphrase" });
                    ui.label(if enabled { "Recovery passphrase · leave empty to use your desktop keyring" } else { "Create a unique recovery passphrase · at least 16 characters" });
                    crate::password_prompt::field(ui, "store-password", "Recovery passphrase", "Enter your credential-store passphrase", &mut self.password, true);
                    if !enabled {
                        crate::password_prompt::field(ui, "store-confirm", "Confirm recovery passphrase", "Enter the same passphrase again", &mut self.confirm, true);
                        ui.checkbox(&mut self.recovery, "I saved this recovery passphrase in a separate password manager");
                        if !self.confirm.is_empty() && self.password != self.confirm {
                            ui.colored_label(ui.visuals().warn_fg_color, "The passphrases do not match yet.");
                        }
                    }
                });
                ui.add_space(10.);
                egui::Frame::group(ui.style()).rounding(10.).inner_margin(14.).show(ui, |ui| {
                    ui.strong(if enabled { "Convenient access on this computer" } else { "2. Choose how to unlock next time" });
                    ui.checkbox(&mut self.remember, "Remember unlock key in the desktop keyring (recommended)");
                    ui.label(if self.remember {
                        "Vaultbox can unlock automatically when your desktop wallet is available. You normally will not need this recovery passphrase again on this installation."
                    } else {
                        "Enter your recovery passphrase once after restarting Vaultbox. It stays unlocked while the app runs, including in the background."
                    });
                    ui.small("Your desktop may ask to unlock its wallet. Manual locking, a missing saved key or reinstalling can require your recovery passphrase again.");
                });
                if !enabled {
                    ui.add_space(8.);
                    ui.checkbox(&mut self.copy_existing, "Copy existing rclone connections into encrypted storage");
                    ui.small("Keep this selected if you already use rclone. Existing files and mount services stay unchanged; their original credential copies retain their previous protection.");
                }
                ui.add_space(10.);
                let allowed = enabled || (self.recovery && self.password.chars().count() >= 16 && self.password == self.confirm);
                if !allowed {
                    ui.small("To continue: enter at least 16 characters, repeat the passphrase, and confirm that you saved it.");
                }
                if ui.add_enabled(allowed, egui::Button::new(if enabled { "Unlock credentials" } else { "Enable encrypted storage" })).clicked() {
                    let password = Zeroizing::new(std::mem::take(&mut self.password));
                    self.confirm.zeroize();
                    self.confirm.clear();
                    let remember = self.remember;
                    let copy = self.copy_existing;
                    self.run(&ctx, move |session| {
                        let cancel = AtomicBool::new(false);
                        if enabled {
                            session.unlock(&password, remember, &cancel)?;
                        } else {
                            let source = if copy { Some(crate::provision::config_path(&cancel)?) } else { None };
                            session.setup(&password, remember, source.as_deref(), &cancel)?;
                        }
                        Ok(if remember {
                            "Protection is ready. The unlock key is saved in your desktop keyring. Keep the recovery passphrase separately."
                        } else {
                            "Protection is ready for this session. Enter the recovery passphrase again after restarting Vaultbox."
                        }.into())
                    });
                }
            } else if !guided {
                if ui.button("Lock cloud credentials").clicked() {
                    crate::cloud_store::lock();
                    self.result_failed = false;
                    self.result = Some("Credentials locked. Existing mounts have their own processes and must be stopped separately.".into());
                }
                if ui.button("Forget saved unlock key and lock").clicked() {
                    self.run(&ctx, |session| {
                        session.forget(&AtomicBool::new(false))?;
                        Ok("Saved unlock key removed. Use the recovery passphrase next time.".into())
                    });
                }
            } else {
                ui.add_space(10.);
                ui.strong("Protection is ready");
                ui.label("Continue to your provider's connection steps. You do not need a new recovery passphrase for each account.");
            }
            if !guided && let Some(source) = crate::cloud_store::original_path() {
                ui.add_space(16.);
                egui::Frame::group(ui.style()).inner_margin(14.).rounding(10.).show(ui, |ui| {
                ui.strong("Original credential copy still exists");
                ui.small("Optional cleanup · separate from locking and unlocking");
                crate::design::path_field(ui, "Original rclone configuration", &source);
                ui.label("Existing CLI tools and older mount services may still depend on this file. Test the encrypted connections and update or stop those services before removing it. Backups and filesystem snapshots may retain earlier copies; removal is not secure erasure.");
                ui.checkbox(&mut self.remove_ack, "I verified the encrypted connections and no tools or services need the original file");
                if ui.add_enabled(self.remove_ack && crate::cloud_store::unlocked(), egui::Button::new("Remove verified original configuration")).clicked() {
                    self.run(&ctx, |session| {
                        session.remove_original()?;
                        Ok("Original configuration removed after checking the encrypted copy. Earlier backups may still contain it.".into())
                    });
                }
                });
            }
        });
        if !idle {
            ui.label("Finish active operations before changing credential storage. Your connection setup is kept here.");
        }
        if self.busy() {
            ui.horizontal(|ui| {
                ui.spinner();
                ui.label("Protecting credentials / contacting your desktop keyring…");
            });
        }
        ui.collapsing("Protection details and recovery", |ui| {
            ui.label("Authenticated XSalsa20-Poly1305 encryption with Argon2id passphrase protection. Malicious software running as you or as administrator can still access secrets on an unlocked computer.");
            ui.label("Back up the cloud credential folder (rclone.conf and store.json) together, and keep the recovery passphrase separately. New Vaultbox-managed mounts need the saved desktop-keyring key. Unlock the wallet before starting a mount. Session-only unlock is for Vaultbox operations, not independent services.");
            if let Some(path) = crate::cloud_store::path() {
                crate::design::path_field(ui, "Encrypted credential folder", path.parent().unwrap_or(&PathBuf::new()));
            }
        });
    }
}
