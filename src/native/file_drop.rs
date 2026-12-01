//! Bounded, nonblocking reception of local file drops from the shared Wayland
//! clipboard device. winit 0.30 itself only forwards native file drops on X11.
use anyhow::{Context, Result};
use eframe::egui;
use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use smithay_clipboard::file_drop::{Subscription, Transfer};
use std::{
    io::Read,
    os::fd::AsRawFd,
    path::PathBuf,
    time::{Duration, Instant},
};
const MAX_BYTES: usize = 1024 * 1024;
pub(super) struct FileDrop {
    subscription: Subscription,
    pending: Option<(Transfer, FileListReader)>,
    hovering: bool,
}
impl FileDrop {
    pub(super) fn new(window: &winit::window::Window) -> Result<Option<Self>> {
        let RawWindowHandle::Wayland(surface) = window.window_handle()?.as_raw() else {
            return Ok(None);
        };
        Ok(Some(Self {
            subscription: Subscription::new(surface.surface.as_ptr() as usize),
            pending: None,
            hovering: false,
        }))
    }
    pub(super) fn poll(&mut self, input: &mut egui::RawInput, scale: f32) -> Result<bool> {
        let hover = self.subscription.hover();
        let changed = self.hovering != hover.is_some();
        self.hovering = hover.is_some();
        input.hovered_files.clear();
        if let Some((x, y)) = hover {
            input.hovered_files.push(egui::HoveredFile {
                path: None,
                mime: "text/uri-list".into(),
            });
            input.events.push(egui::Event::PointerMoved(egui::pos2(
                x as f32 * scale,
                y as f32 * scale,
            )));
        }
        if self.pending.is_none()
            && let Ok(transfer) = self.subscription.try_recv()
        {
            let transfer = transfer.context("Cannot receive dropped files")?;
            let fd = transfer.pipe.as_raw_fd();
            // SAFETY: fd is an owned, live pipe. Preserve all existing flags.
            let flags = unsafe { libc::fcntl(fd, libc::F_GETFL) };
            anyhow::ensure!(
                flags >= 0
                    && unsafe { libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK) } >= 0,
                "Cannot prepare dropped file list"
            );
            self.pending = Some((transfer, FileListReader::new()));
        }
        let Some((mut transfer, mut reader)) = self.pending.take() else {
            return Ok(changed || self.hovering);
        };
        let Some(paths) = reader.poll(&mut transfer.pipe)? else {
            self.pending = Some((transfer, reader));
            return Ok(changed || self.hovering);
        };
        transfer.finish();
        // Wayland coordinates use surface pixels; account for egui zoom.
        input.events.push(egui::Event::PointerMoved(egui::pos2(
            transfer.position.0 as f32 * scale,
            transfer.position.1 as f32 * scale,
        )));
        input
            .dropped_files
            .extend(paths.into_iter().map(|path| egui::DroppedFile {
                path: Some(path),
                ..Default::default()
            }));
        Ok(true)
    }
    pub(super) fn active(&self) -> bool {
        self.pending.is_some() || self.hovering
    }
}
struct FileListReader {
    bytes: Vec<u8>,
    started: Instant,
}
impl FileListReader {
    fn new() -> Self {
        Self {
            bytes: Vec::new(),
            started: Instant::now(),
        }
    }
    fn poll(&mut self, pipe: &mut impl Read) -> Result<Option<Vec<PathBuf>>> {
        anyhow::ensure!(
            self.started.elapsed() < Duration::from_secs(10),
            "File manager did not finish sending the dropped file list"
        );
        let mut chunk = [0; 8192];
        // Bound each poll as well as total memory: a large or slow drag source
        // must never monopolize the GUI event loop.
        for _ in 0..8 {
            match pipe.read(&mut chunk) {
                Ok(0) => return parse_paths(&self.bytes).map(Some),
                Ok(n) if self.bytes.len() + n <= MAX_BYTES => {
                    self.bytes.extend_from_slice(&chunk[..n])
                }
                Ok(_) => anyhow::bail!("Dropped file list is too large; use Upload files instead"),
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => return Ok(None),
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(e) => return Err(e).context("Cannot read dropped file list"),
            }
        }
        Ok(None)
    }
}
fn parse_paths(bytes: &[u8]) -> Result<Vec<PathBuf>> {
    let text = std::str::from_utf8(bytes).context("Dropped file list is not UTF-8")?;
    let mut paths = Vec::new();
    for line in text
        .lines()
        .filter(|line| !line.is_empty() && !line.starts_with('#'))
    {
        let uri = url::Url::parse(line).context("Invalid dropped file URL")?;
        anyhow::ensure!(
            uri.scheme() == "file" && matches!(uri.host_str(), None | Some("") | Some("localhost")),
            "Only local files and folders can be uploaded by dropping them"
        );
        let path = uri
            .to_file_path()
            .map_err(|_| anyhow::anyhow!("Invalid dropped local path"))?;
        anyhow::ensure!(
            !line.contains("%00")
                && path.is_absolute()
                && uri.query().is_none()
                && uri.fragment().is_none(),
            "Invalid dropped local path"
        );
        if !paths.contains(&path) {
            paths.push(path);
        }
    }
    anyhow::ensure!(
        !paths.is_empty(),
        "No local files were provided by the file manager"
    );
    Ok(paths)
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn local_uri_lists_preserve_names_and_reject_nonlocal_items() {
        assert_eq!(parse_paths(b"# comment\r\nfile:///tmp/hello%20world\r\nfile:///tmp/%C3%A5\r\nfile:///tmp/hello%20world\r\n").unwrap(), vec![PathBuf::from("/tmp/hello world"), PathBuf::from("/tmp/å")]);
        for invalid in [
            "https://example.com/file",
            "file://remote/tmp/file",
            "file:///tmp/%00",
            "",
            "# comment",
        ] {
            assert!(parse_paths(invalid.as_bytes()).is_err(), "{invalid}");
        }
    }
    #[test]
    fn slow_file_manager_never_blocks_and_has_a_deadline() {
        use std::{io::Write, os::unix::net::UnixStream};
        let (mut reader, mut writer) = UnixStream::pair().unwrap();
        reader.set_nonblocking(true).unwrap();
        let mut list = FileListReader::new();
        assert!(list.poll(&mut reader).unwrap().is_none());
        writer.write_all(b"file:///tmp/first\n").unwrap();
        assert!(list.poll(&mut reader).unwrap().is_none());
        writer.write_all(b"file:///tmp/second\n").unwrap();
        drop(writer);
        assert_eq!(list.poll(&mut reader).unwrap().unwrap().len(), 2);
        let mut timed_out = FileListReader::new();
        timed_out.started -= Duration::from_secs(11);
        assert!(
            timed_out
                .poll(&mut reader)
                .unwrap_err()
                .to_string()
                .contains("did not finish")
        );
    }
    #[test]
    fn oversized_payload_is_bounded_and_invalid_list_is_all_or_nothing() {
        let mut payload = std::io::Cursor::new(vec![b'x'; MAX_BYTES + 1]);
        let mut reader = FileListReader::new();
        assert!(reader.poll(&mut payload).unwrap().is_none());
        assert!(reader.bytes.len() <= 65536);
        let error = loop {
            match reader.poll(&mut payload) {
                Err(error) => break error,
                Ok(None) => {}
                Ok(Some(_)) => panic!("oversized payload accepted"),
            }
        };
        assert!(error.to_string().contains("too large"));
        assert!(parse_paths(b"file:///tmp/valid\nhttps://example.com/remote\n").is_err());
        assert!(parse_paths(b"file:///tmp/name#fragment").is_err());
        assert!(parse_paths(&[0xff]).is_err());
    }
}
