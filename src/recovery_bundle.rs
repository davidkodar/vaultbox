//! Reviewed recovery instructions. Never reads keyrings, credential files or backup data.
use anyhow::{Result, ensure};
use eframe::egui;
use serde::Serialize;
use std::{
    fs,
    io::Write,
    os::unix::fs::{DirBuilderExt, OpenOptionsExt},
    path::{Path, PathBuf},
    sync::mpsc,
};
use vaultbox::catalog::Profile;

#[derive(Serialize)]
struct Record {
    format: u32,
    created: u64,
    provider: String,
    repository: String,
    access: String,
    drive_uuid: Option<String>,
    instructions: Vec<String>,
}
fn escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&#39;")
}
fn record(profile: &Profile) -> Record {
    let c = &profile.config;
    // URL user-info, query tokens and inline rclone connection strings are not safe to export.
    let repository = if c.repository.contains("://")
        || c.repository.starts_with(":")
        || c.repository.chars().any(char::is_control)
        || c.repository.contains(['?', '#', '='])
    {
        "Not exported: this connection may contain credentials. Keep a credential-free repository location separately.".into()
    } else {
        c.repository.clone()
    };
    Record {
        format: 1, created: crate::history::now(), provider: c.name.clone(), repository,
        access: if c.destination_drive.is_some() { "Reconnect the original local drive. Do not format it." }
        else if c.repository.starts_with("sftp:") { "Recreate the SSH connection with your original host, port, account and trusted host key. Keep the SSH private key and its passphrase separately." }
        else { "Reconnect the original storage account in Add storage. Cloud sign-in may require your provider and two-factor authentication." }.into(),
        drive_uuid: c.destination_drive.as_ref().map(|d| d.uuid.clone()),
        instructions: [
            "Install Vaultbox on a compatible Linux system: https://davidkodar.github.io/vaultbox/",
            "Reconnect the original storage, then connect the EXISTING backup repository. Do not initialize, format or prune it.",
            "Unlock backups with the ORIGINAL restic repository password. This export contains no password, token, private key, wallet, rclone configuration or backup data. Keep your recovery credentials separately.",
            "Open Backups > Saved backups and load snapshots. Select the original computer and saved date. A snapshot tag alone does not prove a complete or successful backup.",
            "Restore a small file into a NEW staging folder and verify it. Then restore the required files and computer recovery kit. Never restore straight over your current home directory.",
            "Open the restored RECOVERY.md and inventory.json. Review compatible app installation and apply settings one component at a time, with affected apps closed. Retain the undo copies.",
            "This does not reinstall Linux, restore partitions or boot settings, recover hardware-held keys, bypass old browser/keyring passwords, or guarantee application-version compatibility. Package lists are reinstallation checklists, not copies of the apps.",
        ].into_iter().map(String::from).collect(),
    }
}
fn documents(profile: &Profile) -> Result<Vec<(String, Vec<u8>)>> {
    let record = record(profile);
    let mut text = format!(
        "VAULTBOX RECOVERY ESSENTIALS\n\nStorage: {}\nRepository: {}\n\n{}\n",
        record.provider, record.repository, record.access
    );
    if let Some(uuid) = &record.drive_uuid {
        text.push_str(&format!("Expected drive UUID: {uuid}\n"));
    }
    for (i, step) in record.instructions.iter().enumerate() {
        text.push_str(&format!("\n{}. {}\n", i + 1, step));
    }
    text.push_str("\nKeep this sheet outside the computer being protected. It contains storage locations; review before sharing. Verify a restore now, before you need recovery.\n");
    let html = format!(
        "<!doctype html><html lang=\"en\"><meta charset=\"utf-8\"><title>Vaultbox recovery essentials</title><style>body{{font:16px/1.6 system-ui,sans-serif;max-width:850px;margin:40px auto;padding:24px;color:#18212c}}h1{{font-size:30px;border-bottom:3px solid #407a70;padding-bottom:18px}}pre{{white-space:pre-wrap;font:inherit}}@media print{{body{{margin:0;padding:0;font-size:11pt}}h1{{font-size:22pt}}}}</style><h1>Vaultbox · Recovery essentials</h1><pre>{}</pre></html>",
        escape(&text)
    );
    Ok(vec![
        ("RECOVERY.txt".into(), text.into_bytes()),
        ("PRINT.html".into(), html.into_bytes()),
        ("recovery.json".into(), serde_json::to_vec_pretty(&record)?),
    ])
}
fn export(parent: &Path, files: &[(String, Vec<u8>)]) -> Result<PathBuf> {
    ensure!(
        parent.is_absolute() && parent.is_dir(),
        "Choose an existing local destination folder"
    );
    let target = parent.join(format!("vaultbox-recovery-{}", crate::jobs::id()));
    fs::DirBuilder::new().mode(0o700).create(&target)?;
    let result = (|| -> Result<()> {
        for (name, content) in files {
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
pub struct Dialog {
    files: Vec<(String, Vec<u8>)>,
    destination: String,
    picker: crate::file_picker::Picker,
    pending: Option<mpsc::Receiver<Result<PathBuf, String>>>,
    exported: Option<PathBuf>,
    error: Option<String>,
    reviewed: bool,
}
impl Dialog {
    pub fn new(profile: &Profile) -> Self {
        let result = documents(profile);
        let (files, error) = match result {
            Ok(files) => (files, None),
            Err(e) => (vec![], Some(e.to_string())),
        };
        Self {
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
        crate::dialog::window(ctx, "Recovery essentials").default_width(680.).show(ctx, |ui| {
            ui.heading("Be ready for a replacement computer");
            ui.label("A recovery sheet and connection checklist to keep outside this computer. Your actual files remain in your encrypted backup.");
            ui.label("No credentials or backup files are copied. The sheet includes storage locations: review the complete contents below.");
            egui::ScrollArea::vertical().max_height(300.).show(ui, |ui| { if let Some((_, text)) = self.files.first() { ui.label(String::from_utf8_lossy(text)); } });
            ui.separator();
            ui.checkbox(&mut self.reviewed, "I reviewed this sheet and will keep recovery credentials separately");
            ui.horizontal(|ui| { ui.label("Save inside"); ui.text_edit_singleline(&mut self.destination); if ui.add_enabled(!self.busy(), egui::Button::new("Choose folder…")).clicked() { self.picker.open_destination_folder(ctx); } });
            ui.small("Creates a new private folder; never replaces an existing bundle. Open PRINT.html in your browser to print or save a PDF.");
            if let Some(error) = &self.error { ui.colored_label(ui.visuals().error_fg_color, error); }
            if let Some(path) = &self.exported { ui.label(format!("Saved: {}", path.display())); if ui.button("Open exported folder").clicked() { open = Some(path.clone()); } }
            ui.horizontal(|ui| {
                if ui.add_enabled(self.reviewed && !self.busy() && !self.files.is_empty() && !self.destination.is_empty(), egui::Button::new("Export recovery essentials")).clicked() {
                    let files = self.files.clone(); let parent = PathBuf::from(&self.destination); let (tx,rx) = mpsc::channel(); self.pending = Some(rx); self.error = None;
                    std::thread::spawn(move || { let _ = tx.send(export(&parent, &files).map_err(|e| format!("{e:#}"))); });
                }
                if ui.add_enabled(!self.busy(), egui::Button::new("Close")).clicked() { close = true; }
            });
        });
        (close, open)
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;
    #[test]
    fn bundle_excludes_credentials_escapes_html_and_never_overwrites() {
        let root = tempfile::tempdir().unwrap();
        let mut profile = Profile {
            id: "test".into(),
            config: vaultbox::Config::defaults(root.path()),
        };
        profile.config.name = "<script>alert(1)</script>".into();
        profile.config.repository =
            "rest:https://user:SECRET@example.invalid/repo?token=OTHER".into();
        profile.config.password_file = Some(root.path().join("PASSWORD_SECRET"));
        let files = documents(&profile).unwrap();
        for (_, bytes) in &files {
            let text = String::from_utf8_lossy(bytes);
            assert!(!text.contains("SECRET"));
            assert!(!text.contains("OTHER"));
        }
        assert!(!String::from_utf8_lossy(&files[1].1).contains("<script>"));
        let first = export(root.path(), &files).unwrap();
        let second = export(root.path(), &files).unwrap();
        assert_ne!(first, second);
        assert_eq!(
            fs::metadata(&first).unwrap().permissions().mode() & 0o777,
            0o700
        );
        for (name, data) in files {
            assert_eq!(fs::read(first.join(&name)).unwrap(), data);
            assert_eq!(
                fs::metadata(first.join(name)).unwrap().permissions().mode() & 0o777,
                0o600
            );
        }
    }
}
