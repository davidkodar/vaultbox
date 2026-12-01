//! Local script approval stays separate from saved/imported plan data.
use crate::{
    backup_hooks::{self, Request, Review},
    plans::Plan,
};
use eframe::egui;
use std::sync::mpsc::{self, Receiver};
#[derive(Default)]
pub(super) struct Panel {
    result: Option<(String, Review)>,
    pending: Option<(String, Receiver<Result<Review, String>>)>,
    confirmation: String,
    error: Option<String>,
}
fn key(plan: &Plan) -> String {
    serde_json::to_string(&Request::from_plan(plan)).expect("Serializable hook request")
}
impl Panel {
    pub(super) fn ensure_authorized(&self, plan: &Plan) -> anyhow::Result<()> {
        anyhow::ensure!(
            !plan.hooks.enabled()
                || self
                    .result
                    .as_ref()
                    .is_some_and(|(k, r)| *k == key(plan) && r.trusted),
            "Review and authorize the selected hooks, or clear their paths before saving"
        );
        Ok(())
    }
    fn start(&mut self, plan: &Plan, digest: Option<String>) {
        let request = Request::from_plan(plan);
        let (tx, rx) = mpsc::channel();
        self.pending = Some((key(plan), rx));
        self.error = None;
        self.confirmation.clear();
        std::thread::spawn(move || {
            let result = match digest {
                Some(digest) => backup_hooks::authorize(&request, &digest),
                None => backup_hooks::review(&request),
            };
            let _ = tx.send(result.map_err(|e| format!("{e:#}")));
        });
    }
    pub(super) fn show(&mut self, ui: &mut egui::Ui, plan: &mut Plan) {
        if let Some((_, rx)) = &self.pending {
            match rx.try_recv() {
                Ok(result) => {
                    let (old_key, _) = self.pending.take().unwrap();
                    if old_key == key(plan) {
                        match result {
                            Ok(review) => self.result = Some((old_key, review)),
                            Err(error) => self.error = Some(error),
                        }
                    }
                }
                Err(mpsc::TryRecvError::Disconnected) => {
                    self.pending = None;
                    self.error = Some("Hook review stopped; try again.".into());
                }
                Err(mpsc::TryRecvError::Empty) => {
                    ui.ctx()
                        .request_repaint_after(std::time::Duration::from_millis(100));
                }
            }
        }
        ui.collapsing("Advanced: trusted backup scripts", |ui| {
            if vaultbox::sandbox::flatpak() {ui.label("Backup hooks require a native installation. Clear existing hook paths outside Flatpak before using this plan here."); return;}
            ui.label("Scripts run as you and can access your files and credentials. This is not a sandbox. Only authorize shell scripts you have read and trust, including the programs they invoke.");
            ui.small("Before: failure stops the backup. After: runs only after a successful backup; failure marks the job failed with the saved snapshot in its details and prevents automatic retention. Neither script is a guaranteed cleanup handler after cancellation or power loss.");
            for (label, path) in [("Before backup · shell script", &mut plan.hooks.before), ("After successful backup · shell script", &mut plan.hooks.after)] {
                ui.label(label);
                let mut text = path.as_ref().map(|p| p.display().to_string()).unwrap_or_default();
                if ui.add(egui::TextEdit::singleline(&mut text).hint_text("Optional absolute path to a local shell script").desired_width(f32::INFINITY)).changed() {
                    *path = (!text.is_empty()).then(|| text.into());
                    self.result = None;
                    self.confirmation.clear();
                }
            }
            ui.horizontal(|ui| {ui.label("Time limit per script"); if ui.add(egui::DragValue::new(&mut plan.hooks.timeout_seconds).range(1..=3600).suffix(" seconds")).changed() {self.result = None; self.confirmation.clear();}});
            ui.small("Uses /bin/sh with a pinned copy of the approved script, HOME as working directory, and PATH=/usr/bin:/bin. No shell command textbox or inherited cloud/backup passwords. Script output is not retained; use your own private diagnostics if needed.");
            if plan.hooks.enabled() {
                if ui.add_enabled(self.pending.is_none(), egui::Button::new("Review local script authorization")).clicked() { self.start(plan, None); }
                if let Some((_, review)) = self.result.clone().filter(|(k, _)| *k == key(plan)) {
                    ui.label(format!("Script/settings fingerprint: {}…", &review.digest[..16])).on_hover_text(&review.digest);
                    if review.trusted {ui.strong("Locally authorized at last review. Files are rechecked when the backup starts. Save plan to use these settings.");}
                    else {
                        ui.label("Read both selected scripts before approving. Edits to either script or these settings require another review. Trust is saved locally, separately from plan data.");
                        ui.label("Type TRUST BACKUP SCRIPTS");
                        ui.text_edit_singleline(&mut self.confirmation);
                        if ui.add_enabled(self.pending.is_none() && self.confirmation == "TRUST BACKUP SCRIPTS", egui::Button::new("Authorize these scripts locally")).clicked() {self.start(plan, Some(review.digest));}
                    }
                }
            } else {ui.label("Hooks are off. No scripts will run for this plan.");}
            if self.pending.is_some() {ui.spinner(); ui.label("Checking local scripts…");}
            if let Some(error) = &self.error {ui.colored_label(ui.visuals().error_fg_color, error);}
        });
    }
}
