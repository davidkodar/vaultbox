//! Private downloaded copies; all filesystem and desktop work stays off the UI thread.
use super::*;
use anyhow::{Context, ensure};
use std::{
    fs,
    io::{Read, Seek},
    os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt},
    path::Path,
    process::Command,
    time::Duration,
};

type Prepared = Result<(Profile, String, tempfile::TempDir, PathBuf), String>;
#[derive(Default)]
pub(super) struct State {
    pub(super) visible: bool,
    pub(super) request: Option<(Profile, String)>,
    pub(super) pending: Option<Receiver<Prepared>>,
    action: Option<Receiver<Result<String, String>>>,
    message: String,
    delete: Option<PathBuf>,
}
fn root() -> PathBuf {
    std::env::temp_dir().join(format!("vaultbox-copies-{}", unsafe { libc::geteuid() }))
}
fn private_directory(path: &Path) -> anyhow::Result<()> {
    let meta = fs::symlink_metadata(path)?;
    ensure!(
        meta.is_dir()
            && !meta.file_type().is_symlink()
            && meta.uid() == unsafe { libc::geteuid() }
            && meta.permissions().mode() & 0o077 == 0,
        "Temporary-copy directory is not private or belongs to another user"
    );
    Ok(())
}
fn owned_path(path: &Path) -> bool {
    path.parent().is_some_and(|dir| {
        dir.parent() == Some(root().as_path())
            && dir
                .file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n.starts_with("copy-"))
    })
}
fn validate_path(path: &Path) -> anyhow::Result<()> {
    ensure!(owned_path(path), "Not a Vaultbox temporary-copy path");
    private_directory(&root())?;
    private_directory(path.parent().context("Missing parent")?)?;
    Ok(())
}
fn prepare(
    profile: Profile,
    remote: String,
) -> anyhow::Result<(Profile, String, tempfile::TempDir, PathBuf)> {
    operations::validate_path(&remote)?;
    let name = remote
        .rsplit('/')
        .next()
        .filter(|n| !n.is_empty())
        .context("Choose a file")?;
    let root = root();
    match fs::DirBuilder::new().mode(0o700).create(&root) {
        Ok(()) => {}
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
        Err(error) => return Err(error.into()),
    }
    private_directory(&root)?;
    let directory = copy_directory(&root)?;
    let path = directory.path().join(name);
    Ok((profile, remote, directory, path))
}
fn copy_directory(parent: &Path) -> anyhow::Result<tempfile::TempDir> {
    Ok(tempfile::Builder::new()
        .prefix("copy-")
        .permissions(fs::Permissions::from_mode(0o700))
        .tempdir_in(parent)?)
}
fn safe_type(path: &Path, mime: &str, header: &[u8]) -> bool {
    let extension = path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or_default()
        .to_ascii_lowercase();
    if header.starts_with(b"#!")
        || header.starts_with(b"\x7fELF")
        || header.starts_with(b"MZ")
        || header
            .windows(b"[Desktop Entry]".len())
            .any(|w| w == b"[Desktop Entry]")
    {
        return false;
    }
    match (extension.as_str(), mime.trim()) {
        ("pdf", "application/pdf") => header.starts_with(b"%PDF-"),
        ("png", "image/png") => header.starts_with(b"\x89PNG\r\n\x1a\n"),
        ("jpg" | "jpeg", "image/jpeg") => header.starts_with(&[0xff, 0xd8, 0xff]),
        ("gif", "image/gif") => header.starts_with(b"GIF87a") || header.starts_with(b"GIF89a"),
        ("webp", "image/webp") => header.starts_with(b"RIFF") && header.get(8..12) == Some(b"WEBP"),
        ("txt" | "md" | "csv" | "log", "text/plain" | "text/markdown" | "text/csv") => {
            !header.contains(&0)
        }
        _ => false,
    }
}
fn open_copy(path: &Path) -> anyhow::Result<String> {
    validate_path(path)?;
    let mut file = fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)?;
    let meta = file.metadata()?;
    ensure!(
        meta.is_file() && meta.uid() == unsafe { libc::geteuid() },
        "The copy is not an owned regular file"
    );
    file.set_permissions(fs::Permissions::from_mode(0o600))?;
    let mut header = vec![];
    (&mut file).take(8192).read_to_end(&mut header)?;
    let mime = crate::process::capture(
        Command::new("xdg-mime")
            .args(["query", "filetype"])
            .arg(path),
        Duration::from_secs(10),
        &AtomicBool::new(false),
    )?;
    ensure!(
        safe_type(path, &mime, &header),
        "Automatic opening is limited to PDF, common images and plain-text files. Scripts, applications and other formats are not launched. Use Download to inspect this file manually."
    );
    file.rewind()?;
    let response = async_io::block_on(async {
        ashpd::desktop::open_uri::OpenFileRequest::default()
            .writeable(true)
            .send_file(&file)
            .await?
            .response()
    });
    opening_result(response)
}
fn opening_result(response: Result<(), ashpd::Error>) -> anyhow::Result<String> {
    match response {
        Err(ashpd::Error::Response(ashpd::desktop::ResponseError::Cancelled)) => {
            Ok("Opening cancelled. Your temporary copy is still available.".into())
        }
        result => {
            result.context("The desktop portal could not open this copy. Check the portal service or use Download to save a normal copy")?;
            Ok("Asked your desktop to open the copy. Edits are local only; save important changes elsewhere before deleting it.".into())
        }
    }
}
fn delete_copy(path: &Path) -> anyhow::Result<String> {
    validate_path(path)?;
    fs::remove_dir_all(path.parent().context("Missing copy folder")?)?;
    Ok("Temporary copy deleted. The cloud file was not changed.".into())
}
impl Workbench {
    pub(super) fn poll_temporary_copy(&mut self, ctx: &egui::Context) {
        if let Some(rx) = &self.temporary_copies.pending {
            match rx.try_recv() {
                Ok(result) => {
                    self.temporary_copies.pending = None;
                    match result {
                        Ok((profile, remote, directory, path)) => {
                            if self.enqueue(
                                &profile,
                                Task::Download {
                                    path: remote,
                                    destination: path,
                                    is_dir: false,
                                },
                            ) {
                                let _ = directory.keep();
                                self.temporary_copies.message = "Download queued. Follow progress or cancel in Activity; opening is available after it succeeds.".into();
                            }
                        }
                        Err(error) => self.error = Some(error),
                    }
                }
                Err(mpsc::TryRecvError::Disconnected) => {
                    self.temporary_copies.pending = None;
                    self.error = Some("Temporary-copy preparation stopped. Try again.".into());
                }
                Err(mpsc::TryRecvError::Empty) => {
                    ctx.request_repaint_after(Duration::from_millis(100));
                }
            }
        }
        if let Some(rx) = &self.temporary_copies.action {
            match rx.try_recv() {
                Ok(result) => {
                    self.temporary_copies.action = None;
                    match result {
                        Ok(message) => self.temporary_copies.message = message,
                        Err(error) => self.error = Some(error),
                    }
                }
                Err(mpsc::TryRecvError::Disconnected) => {
                    self.temporary_copies.action = None;
                    self.error = Some("Temporary-copy action stopped. Try again.".into());
                }
                Err(mpsc::TryRecvError::Empty) => {
                    ctx.request_repaint_after(Duration::from_millis(100));
                }
            }
        }
    }
    pub(super) fn temporary_copy_dialog(&mut self, ctx: &egui::Context) {
        if !self.temporary_copies.visible {
            return;
        }
        let mut action = None;
        crate::dialog::window(ctx, "Temporary file copies").default_width(620.).max_height(ctx.available_rect().height() * 0.85).show(ctx, |ui| {
            ui.label("Download a private local copy, then open it with your desktop's associated app.");
            ui.strong("Edits are not uploaded automatically.");
            ui.small("Copies are decrypted local files. They remain until deleted here or cleared by the system's temporary-file cleanup. Save important edits elsewhere. Close the viewing app before deleting a copy.");
            ui.small(format!("Private directory: {}", root().display()));
            if let Some((profile, remote)) = self.temporary_copies.request.clone() {
                ui.separator(); ui.strong(&profile.config.name); ui.label(&remote);
                ui.small("Opening supports PDF, common image formats and plain text. Downloaded content is untrusted; your normal viewer handles it.");
                ui.horizontal(|ui| {
                    if ui.add_enabled(self.temporary_copies.pending.is_none(), egui::Button::new("Download temporary copy")).clicked() {
                        let (tx, rx) = mpsc::channel(); self.temporary_copies.pending = Some(rx);
                        self.temporary_copies.request = None;
                        let wake = ctx.clone();
                        thread::spawn(move || { let _ = tx.send(prepare(profile, remote).map_err(|e| format!("{e:#}"))); wake.request_repaint(); });
                    }
                    if ui.button("Cancel download request").clicked() { self.temporary_copies.request = None; }
                });
            }
            if self.temporary_copies.pending.is_some() || self.temporary_copies.action.is_some() { ui.spinner(); }
            ui.label(&self.temporary_copies.message);
            let mut seen = std::collections::HashSet::new();
            for job in self.runtime.jobs().iter().rev() {
                let Task::Download { destination, is_dir: false, .. } = &job.task else { continue; };
                if !owned_path(destination) || !seen.insert(destination.clone()) { continue; }
                ui.group(|ui| {
                    ui.label(destination.file_name().unwrap_or_default().to_string_lossy());
                    ui.small(format!("{} · {}", job.provider_name, job.state.label()));
                    ui.small(destination.display().to_string());
                    ui.horizontal(|ui| {
                        let idle = self.temporary_copies.action.is_none();
                        if ui.add_enabled(idle && job.state == jobs::State::Succeeded, egui::Button::new("Open copy")).clicked() { action = Some((destination.clone(), false)); }
                        if ui.add_enabled(idle && !job.state.unfinished() && !job.needs_recovery(), egui::Button::new("Delete copy…")).clicked() { self.temporary_copies.delete = Some(destination.clone()); }
                    });
                });
            }
            if let Some(path) = self.temporary_copies.delete.clone() {
                ui.separator(); ui.strong("Delete this local copy and any edits made to it?"); ui.label(path.display().to_string());
                ui.horizontal(|ui| {
                    if ui.add_enabled(self.temporary_copies.action.is_none(), egui::Button::new("Delete local copy")).clicked() { action = Some((path, true)); self.temporary_copies.delete = None; }
                    if ui.button("Keep copy").clicked() { self.temporary_copies.delete = None; }
                });
            }
            ui.small("This list follows retained download history. If a copy is no longer listed, its private directory can be removed manually after checking that no download or viewer is using it.");
            if ui.button("Close").clicked() { self.temporary_copies.visible = false; self.temporary_copies.request = None; }
        });
        if let Some((path, delete)) = action {
            if self.runtime.jobs().iter().any(|job| {
                matches!(&job.task, Task::Download { destination, .. } if destination == &path)
                    && (job.state.unfinished() || job.needs_recovery())
            }) {
                self.error = Some("This copy still has an active or interrupted download. Resolve it in Activity first.".into());
                return;
            }
            let (tx, rx) = mpsc::channel();
            self.temporary_copies.action = Some(rx);
            let wake = ctx.clone();
            thread::spawn(move || {
                let result = if delete {
                    delete_copy(&path)
                } else {
                    open_copy(&path)
                };
                let _ = tx.send(result.map_err(|e| format!("{e:#}")));
                wake.request_repaint();
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cancelling_the_desktop_chooser_is_not_a_storage_failure() {
        let cancelled = ashpd::Error::Response(ashpd::desktop::ResponseError::Cancelled);
        assert!(
            opening_result(Err(cancelled))
                .unwrap()
                .contains("cancelled")
        );
        let failed = ashpd::Error::Response(ashpd::desktop::ResponseError::Other);
        assert!(opening_result(Err(failed)).is_err());
        assert!(
            opening_result(Ok(()))
                .unwrap()
                .contains("Asked your desktop")
        );
    }

    #[test]
    fn opening_requires_matching_allowed_extension_mime_and_content() {
        assert!(safe_type(
            Path::new("photo.png"),
            "image/png",
            b"\x89PNG\r\n\x1a\nrest"
        ));
        assert!(safe_type(
            Path::new("document.PDF"),
            "application/pdf",
            b"%PDF-1.7"
        ));
        assert!(safe_type(Path::new("notes.txt"), "text/plain", b"hello"));
        for (name, mime, bytes) in [
            ("file.txt", "text/plain", b"#!/bin/sh".as_slice()),
            (
                "file.txt",
                "text/plain",
                b"[Desktop Entry]\nExec=bad".as_slice(),
            ),
            ("file.pdf", "application/pdf", b"\x7fELFbad".as_slice()),
            ("file.png", "image/png", b"not an image".as_slice()),
            ("file.sh", "text/plain", b"echo bad".as_slice()),
            ("file.desktop", "text/plain", b"hello".as_slice()),
            ("file.svg", "image/svg+xml", b"<svg/>".as_slice()),
            ("file.txt", "application/x-executable", b"hello".as_slice()),
        ] {
            assert!(!safe_type(Path::new(name), mime, bytes), "{name} / {mime}");
        }
    }

    #[test]
    fn cache_directories_must_be_private_and_not_links() {
        let d = tempfile::tempdir().unwrap();
        fs::set_permissions(d.path(), fs::Permissions::from_mode(0o700)).unwrap();
        private_directory(d.path()).unwrap();
        let copy = copy_directory(d.path()).unwrap();
        private_directory(copy.path()).unwrap();
        assert_eq!(
            fs::metadata(copy.path()).unwrap().permissions().mode() & 0o777,
            0o700
        );
        let link = d.path().join("link");
        std::os::unix::fs::symlink(d.path(), &link).unwrap();
        assert!(private_directory(&link).is_err());
        fs::set_permissions(d.path(), fs::Permissions::from_mode(0o755)).unwrap();
        assert!(private_directory(d.path()).is_err());
    }

    #[test]
    fn cleanup_rejects_unmanaged_paths_without_touching_them() {
        let d = tempfile::tempdir().unwrap();
        let important = d.path().join("important.txt");
        fs::write(&important, "keep").unwrap();
        assert!(!owned_path(&important));
        assert!(delete_copy(&important).is_err());
        assert_eq!(fs::read_to_string(&important).unwrap(), "keep");
        assert!(!owned_path(&root().join("file.txt")));
        assert!(!owned_path(&root().join("other-folder/file.txt")));
    }
}
