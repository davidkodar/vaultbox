//! Local recovery-copy inventory loaded off the UI thread.
use crate::{
    jobs::Task,
    recovery_apply::management::{self, Inventory},
};
use eframe::egui;
use std::{
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc::{self, Receiver},
    },
};

#[derive(Default)]
pub struct Manager {
    inventory: Option<Inventory>,
    receiver: Option<Receiver<Result<Inventory, String>>>,
    cancel: Arc<AtomicBool>,
    error: Option<String>,
    revision: String,
}
impl Manager {
    fn refresh(&mut self, ctx: &egui::Context) {
        let home = PathBuf::from(std::env::var_os("HOME").unwrap_or_default());
        let (tx, rx) = mpsc::channel();
        self.receiver = Some(rx);
        self.error = None;
        let cancel = self.cancel.clone();
        let ctx = ctx.clone();
        std::thread::spawn(move || {
            let _ = tx.send(management::scan(&home, &cancel).map_err(|e| format!("{e:#}")));
            ctx.request_repaint();
        });
    }
    pub fn show(
        &mut self,
        ui: &mut egui::Ui,
        busy: bool,
        binary: bool,
        revision: String,
    ) -> Option<Task> {
        if vaultbox::sandbox::flatpak() {
            ui.label(vaultbox::sandbox::COMPUTER);
            return None;
        }
        if let Some(rx) = &self.receiver {
            match rx.try_recv() {
                Ok(result) => {
                    self.receiver = None;
                    match result {
                        Ok(inventory) => self.inventory = Some(inventory),
                        Err(error) => self.error = Some(error),
                    }
                }
                Err(mpsc::TryRecvError::Disconnected) => {
                    self.receiver = None;
                    self.error =
                        Some("Recovery-copy inspection stopped. Refresh to try again.".into());
                }
                Err(mpsc::TryRecvError::Empty) => {
                    ui.ctx()
                        .request_repaint_after(std::time::Duration::from_millis(100));
                }
            }
        }
        if self.receiver.is_none() && self.revision != revision {
            self.inventory = None;
            self.error = None;
            self.revision = revision;
        }
        ui.heading("Recovery copies");
        ui.label("Preserved originals and recovered copies from this computer, across all storage providers. These are local files, separate from your remote backups.");
        ui.small("Undo restores the previous files and refuses to discard later edits. Deleting copies permanently removes that undo option; current settings stay as they are. Copies may contain private data and are protected by file permissions, not encryption.");
        if (self.inventory.is_none() && self.receiver.is_none() && self.error.is_none())
            || ui
                .add_enabled(
                    self.receiver.is_none(),
                    egui::Button::new("Refresh recovery copies"),
                )
                .clicked()
        {
            self.refresh(ui.ctx());
        }
        if self.receiver.is_some() {
            ui.horizontal(|ui| {
                ui.spinner();
                ui.label("Reading local receipts and disk usage…");
            });
        }
        if let Some(error) = &self.error {
            ui.colored_label(ui.visuals().error_fg_color, error);
        }
        let mut action = None;
        if let Some(inventory) = &self.inventory {
            let total = inventory
                .copies
                .iter()
                .fold(0u64, |sum, item| sum.saturating_add(item.disk_bytes));
            ui.strong(format!(
                "{} {} · {} estimated disk use",
                inventory.copies.len(),
                if inventory.copies.len() == 1 {
                    "recovery"
                } else {
                    "recoveries"
                },
                vaultbox::capacity::format_bytes(Some(total), binary)
            ));
            if inventory.copies.is_empty() {
                ui.label("No readable recovery copies found. Applying recovered settings creates them automatically.");
            }
            for item in &inventory.copies {
                ui.push_id(&item.transaction, |ui| {
                    egui::Frame::group(ui.style())
                        .inner_margin(12.)
                        .show(ui, |ui| {
                            ui.set_width(ui.available_width());
                            ui.strong(item.destination.display().to_string());
                            let status = if item.deleting {
                                "Cleanup interrupted · undo unavailable"
                            } else if item.undone {
                                "Undone · copies retained"
                            } else if item.complete {
                                "Applied · undo copies retained"
                            } else {
                                "Application interrupted · review before undo"
                            };
                            ui.label(status);
                            if item.created > 0 {
                                ui.small(format!(
                                    "Recovery created {}",
                                    crate::history::local_timestamp(item.created)
                                ));
                            }
                            ui.small(format!(
                                "{} selected {} · {} estimated disk use",
                                item.files,
                                if item.files == 1 { "file" } else { "files" },
                                vaultbox::capacity::format_bytes(Some(item.disk_bytes), binary)
                            ));
                            ui.collapsing("Receipt location", |ui| {
                                ui.label(item.transaction.display().to_string());
                            });
                            ui.horizontal_wrapped(|ui| {
                                if ui
                                    .add_enabled(
                                        !busy
                                            && self.receiver.is_none()
                                            && !item.deleting
                                            && !item.undone,
                                        egui::Button::new("Review undo…"),
                                    )
                                    .clicked()
                                {
                                    action = Some(Task::UndoRecovery {
                                        transaction: item.transaction.clone(),
                                    });
                                }
                                if ui
                                    .add_enabled(
                                        !busy && self.receiver.is_none(),
                                        egui::Button::new(if item.deleting {
                                            "Review remaining cleanup…"
                                        } else {
                                            "Review deleting copies…"
                                        }),
                                    )
                                    .clicked()
                                {
                                    action = Some(Task::DeleteRecoveryCopies {
                                        transaction: item.transaction.clone(),
                                        receipt_hash: item.receipt_hash.clone(),
                                    });
                                }
                            });
                        });
                });
                ui.add_space(8.);
            }
            for notice in &inventory.notices {
                ui.colored_label(ui.visuals().warn_fg_color, notice);
            }
        }
        if action.is_some() {
            self.inventory = None;
        }
        action
    }
}
impl Drop for Manager {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Relaxed);
    }
}
