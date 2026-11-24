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
    rx: Option<mpsc::Receiver<Result<String, String>>>,
}
impl Default for Panel {
    fn default() -> Self {
        Self {
            password: String::new(),
            confirm: String::new(),
            remember: false,
            recovery: false,
            copy_existing: true,
            remove_ack: false,
            result: None,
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
                    self.result = Some(result.unwrap_or_else(|e| e));
                    self.rx = None;
                }
                Err(mpsc::TryRecvError::Disconnected) => {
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
        action: impl FnOnce() -> anyhow::Result<String> + Send + 'static,
    ) {
        let (tx, rx) = mpsc::channel();
        self.rx = Some(rx);
        self.result = None;
        let ctx = ctx.clone();
        thread::spawn(move || {
            let _ = tx.send(action().map_err(|e| format!("{e:#}")));
            ctx.request_repaint();
        });
    }
    pub fn show(&mut self, ui: &mut egui::Ui, idle: bool) {
        self.poll(ui.ctx());
        let enabled = crate::cloud_store::enabled();
        ui.heading("Cloud credential protection");
        ui.label(if enabled {
            if crate::cloud_store::unlocked() {
                "Encrypted · unlocked for this session"
            } else {
                "Encrypted · locked"
            }
        } else {
            "Encrypted credential storage is not set up"
        });
        ui.label("Protect cloud passwords, tokens and encryption secrets in an encrypted configuration. The recovery passphrase unlocks this computer's credential store; it is not your Apple or backup password.");
        ui.small("Authenticated XSalsa20-Poly1305 encryption · Argon2id passphrase protection. An unlocked computer can still expose secrets to malicious software running as you or as administrator.");
        let ctx = ui.ctx().clone();
        ui.add_enabled_ui(!self.busy() && idle,|ui|{
            if !enabled || !crate::cloud_store::unlocked(){
                ui.label(if enabled{"Recovery passphrase (leave empty to use the desktop keyring)"}else{"Create recovery passphrase · at least 16 characters"});
                ui.add(egui::TextEdit::singleline(&mut self.password).password(true).hint_text("Credential-store recovery passphrase").desired_width(450.));
                if !enabled {
                    ui.label("Confirm recovery passphrase");ui.add(egui::TextEdit::singleline(&mut self.confirm).password(true).desired_width(450.));
                    ui.checkbox(&mut self.recovery,"I saved this recovery passphrase in a separate password manager");
                    ui.checkbox(&mut self.copy_existing,"Copy existing rclone connections into encrypted storage");
                    ui.small("Original files and existing mount services remain unchanged. Until you remove original credential copies, those copies retain their previous protection. An already-encrypted external configuration must be migrated separately.");
                }
                ui.checkbox(&mut self.remember,"Remember unlock key in the desktop keyring");
                ui.small("Without a saved key, enter the recovery passphrase after restarting Vaultbox. Background jobs wait while credentials are locked. A missing or locked wallet never causes an unencrypted fallback.");
                let allowed=enabled || (self.recovery && self.password.chars().count()>=16 && self.password==self.confirm);
                if ui.add_enabled(allowed,egui::Button::new(if enabled{"Unlock credentials"}else{"Enable encrypted storage"})).clicked(){
                    let password=Zeroizing::new(std::mem::take(&mut self.password));self.confirm.zeroize();self.confirm.clear();let remember=self.remember;let copy=self.copy_existing;
                    self.run(&ctx,move||{let cancel=AtomicBool::new(false);if enabled{crate::cloud_store::unlock(&password,remember,&cancel)?;}else{let source=if copy{Some(crate::provision::config_path(&cancel)?)}else{None};crate::cloud_store::setup(&password,remember,source.as_deref(),&cancel)?;}Ok("Cloud credentials are encrypted and unlocked. Keep your recovery passphrase safe.".into())});
                }
            }else{
                if ui.button("Lock cloud credentials").clicked(){crate::cloud_store::lock();self.result=Some("Credentials locked. Existing mounts have their own processes and must be stopped separately.".into());}
                if ui.button("Forget saved unlock key and lock").clicked(){self.run(&ctx,||{crate::cloud_store::forget(&AtomicBool::new(false))?;Ok("Saved unlock key removed. Use the recovery passphrase next time.".into())});}
            }
            if let Some(source)=crate::cloud_store::original_path(){
                ui.separator();ui.strong("Original credential copy still exists");ui.label(source.display().to_string());
                ui.label("Existing CLI tools and older mount services may still depend on this file. Test the encrypted connections and update or stop those services before removing it. Backups and filesystem snapshots may retain earlier copies; removal is not secure erasure.");
                ui.checkbox(&mut self.remove_ack,"I verified the encrypted connections and no tools or services need the original file");
                if ui.add_enabled(self.remove_ack && crate::cloud_store::unlocked(),egui::Button::new("Remove verified original configuration")).clicked(){self.run(&ctx,||{crate::cloud_store::remove_original()?;Ok("Original configuration removed after checking the encrypted copy. Earlier backups may still contain it.".into())});}
            }
        });
        if !idle {
            ui.label(
                "Finish active operations and connection setup before changing credential storage.",
            );
        }
        if self.busy() {
            ui.horizontal(|ui| {
                ui.spinner();
                ui.label("Working with encrypted storage / desktop keyring…");
            });
        }
        if let Some(result) = &self.result {
            ui.separator();
            ui.label(result);
        }
        ui.collapsing("Recovery and background mounts",|ui|{ui.label("Back up the cloud credential folder (rclone.conf and store.json) together, and keep the recovery passphrase separately. A new Vaultbox-managed mount uses the saved desktop-keyring key. If the wallet is locked, unlock it before starting the mount. Session-only unlock is for Vaultbox operations, not independent systemd services.");if let Some(path)=crate::cloud_store::path(){ui.label(path.parent().unwrap_or(&PathBuf::new()).display().to_string());}});
    }
}
