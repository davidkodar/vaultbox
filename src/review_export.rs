//! Shared reviewed, private, non-overwriting document export.
use anyhow::{Result, ensure};
use eframe::egui;
use std::{
    fs,
    io::Write,
    os::unix::fs::{DirBuilderExt, OpenOptionsExt},
    path::{Path, PathBuf},
    sync::mpsc,
};
pub(crate) fn export(parent: &Path, files: &[(String, Vec<u8>)]) -> Result<PathBuf> {
    ensure!(
        parent.is_absolute() && parent.is_dir(),
        "Choose an existing local destination folder"
    );
    let target = parent.join(format!("vaultbox-export-{}", crate::jobs::id()));
    fs::DirBuilder::new().mode(0o700).create(&target)?;
    let result = (|| -> Result<()> {
        for (name, content) in files {
            ensure!(
                Path::new(name).components().count() == 1
                    && matches!(
                        Path::new(name).components().next(),
                        Some(std::path::Component::Normal(_))
                    ),
                "Invalid export filename"
            );
            let mut f = fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o600)
                .open(target.join(name))?;
            f.write_all(content)?;
            f.sync_all()?;
        }
        fs::File::open(&target)?.sync_all()?;
        fs::File::open(parent)?.sync_all()?;
        Ok(())
    })();
    if result.is_err() {
        let _ = fs::remove_dir_all(&target);
    }
    result?;
    Ok(target)
}
pub struct Content {
    pub title: &'static str,
    pub heading: &'static str,
    pub explanation: &'static str,
    pub review: &'static str,
    pub footer: &'static str,
    pub action: &'static str,
}
pub struct Dialog {
    content: Content,
    files: Vec<(String, Vec<u8>)>,
    destination: String,
    picker: crate::file_picker::Picker,
    pending: Option<mpsc::Receiver<Result<PathBuf, String>>>,
    exported: Option<PathBuf>,
    error: Option<String>,
    reviewed: bool,
}
impl Dialog {
    pub fn new(content: Content, result: Result<Vec<(String, Vec<u8>)>>) -> Self {
        let (files, error) = match result {
            Ok(files) => (files, None),
            Err(e) => (vec![], Some(e.to_string())),
        };
        Self {
            content,
            files,
            destination: String::new(),
            picker: Default::default(),
            pending: None,
            exported: None,
            error,
            reviewed: false,
        }
    }
    pub fn busy(&self) -> bool {
        self.pending.is_some() || self.picker.busy()
    }
    pub fn poll(&mut self) {
        if let Some(result) = self.picker.poll() {
            match result {
                Ok(Some(path)) => self.destination = path.display().to_string(),
                Ok(None) => {}
                Err(e) => self.error = Some(e),
            }
        }
        if let Some(rx) = &self.pending {
            match rx.try_recv() {
                Ok(result) => {
                    self.pending = None;
                    match result {
                        Ok(path) => self.exported = Some(path),
                        Err(e) => self.error = Some(e),
                    }
                }
                Err(mpsc::TryRecvError::Disconnected) => {
                    self.pending = None;
                    self.error = Some(
                        "Export worker stopped. Check the destination before retrying.".into(),
                    );
                }
                Err(mpsc::TryRecvError::Empty) => {}
            }
        }
    }
    pub fn show(&mut self, ctx: &egui::Context) -> (bool, Option<PathBuf>) {
        let mut close = false;
        let mut open = None;
        crate::dialog::window(ctx, self.content.title)
            .default_width(680.)
            .show(ctx, |ui| {
                ui.heading(self.content.heading);
                ui.label(self.content.explanation);
                ui.label(
                    "Review the complete text before copying or exporting. Nothing is uploaded.",
                );
                egui::ScrollArea::vertical()
                    .max_height(300.)
                    .show(ui, |ui| {
                        if let Some((_, text)) = self.files.first() {
                            ui.label(String::from_utf8_lossy(text));
                        }
                    });
                ui.separator();
                ui.checkbox(&mut self.reviewed, self.content.review);
                ui.horizontal(|ui| {
                    ui.label("Save inside");
                    ui.text_edit_singleline(&mut self.destination);
                    if ui
                        .add_enabled(!self.busy(), egui::Button::new("Choose folder…"))
                        .clicked()
                    {
                        self.picker.open_destination_folder(ctx);
                    }
                });
                ui.small(self.content.footer);
                if let Some(error) = &self.error {
                    ui.colored_label(ui.visuals().error_fg_color, error);
                }
                if let Some(path) = &self.exported {
                    ui.label(format!("Saved: {}", path.display()));
                    if ui.button("Open exported folder").clicked() {
                        open = Some(path.clone());
                    }
                }
                ui.horizontal(|ui| {
                    if ui
                        .add_enabled(
                            self.reviewed && !self.files.is_empty(),
                            egui::Button::new("Copy reviewed text"),
                        )
                        .clicked()
                    {
                        ui.output_mut(|o| {
                            o.copied_text = String::from_utf8_lossy(&self.files[0].1).into_owned()
                        });
                    }
                    if ui
                        .add_enabled(
                            self.reviewed
                                && !self.busy()
                                && !self.files.is_empty()
                                && !self.destination.is_empty(),
                            egui::Button::new(self.content.action),
                        )
                        .clicked()
                    {
                        let files = self.files.clone();
                        let parent = PathBuf::from(&self.destination);
                        let (tx, rx) = mpsc::channel();
                        self.pending = Some(rx);
                        self.error = None;
                        std::thread::spawn(move || {
                            let _ = tx.send(export(&parent, &files).map_err(|e| format!("{e:#}")));
                        });
                    }
                    if ui
                        .add_enabled(!self.busy(), egui::Button::new("Close"))
                        .clicked()
                    {
                        close = true;
                    }
                });
            });
        (close, open)
    }
}
