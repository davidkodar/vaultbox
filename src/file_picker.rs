//! Desktop portal selection runs off the UI thread; cancellation is not an error.
use std::{path::PathBuf, sync::mpsc};

#[derive(Default)]
pub struct Picker {
    receiver: Option<mpsc::Receiver<Result<Option<PathBuf>, String>>>,
}

impl Picker {
    #[cfg(test)]
    pub(crate) fn completed_for_test(result: Result<Option<PathBuf>, String>) -> Self {
        let (tx, rx) = mpsc::channel();
        tx.send(result).unwrap();
        Self { receiver: Some(rx) }
    }
    pub fn busy(&self) -> bool {
        self.receiver.is_some()
    }
    pub fn open_file(&mut self, ctx: &eframe::egui::Context) {
        self.open(ctx, false, "Choose a file to upload");
    }
    pub fn open_folder(&mut self, ctx: &eframe::egui::Context) {
        self.open(ctx, true, "Choose a backup folder");
    }
    pub fn open_destination_folder(&mut self, ctx: &eframe::egui::Context) {
        self.open(ctx, true, "Choose a destination parent folder");
    }
    fn open(&mut self, ctx: &eframe::egui::Context, directory: bool, title: &'static str) {
        if self.busy() {
            return;
        }
        let (tx, rx) = mpsc::channel();
        self.receiver = Some(rx);
        let ctx = ctx.clone();
        std::thread::spawn(move || {
            let result = async_io::block_on(async {
                let response = ashpd::desktop::file_chooser::SelectedFiles::open_file()
                    .title(title)
                    .accept_label(if directory {
                        "Select folder"
                    } else {
                        "Select file"
                    })
                    .multiple(false)
                    .directory(directory)
                    .modal(true)
                    .send()
                    .await
                    .and_then(|request| request.response());
                match response {
                    Ok(files) => {
                        if files.uris().len() != 1 {
                            return Err("The desktop picker did not return exactly one path".into());
                        }
                        let path = files.uris()[0].to_file_path()
                            .map_err(|_| "The desktop picker returned a non-local file. Choose a local file or enter its mounted path".to_string())?;
                        if !path.is_absolute() {
                            return Err("The desktop picker returned a relative path".into());
                        }
                        Ok(Some(path))
                    }
                    Err(ashpd::Error::Response(ashpd::desktop::ResponseError::Cancelled)) => {
                        Ok(None)
                    }
                    Err(error) => Err(format!(
                        "Desktop file picker: {error}. Check the desktop portal service, or enter the path manually."
                    )),
                }
            });
            let _ = tx.send(result);
            ctx.request_repaint();
        });
    }
    pub fn poll(&mut self) -> Option<Result<Option<PathBuf>, String>> {
        let receiver = self.receiver.as_ref()?;
        match receiver.try_recv() {
            Ok(result) => {
                self.receiver = None;
                Some(result)
            }
            Err(mpsc::TryRecvError::Empty) => None,
            Err(mpsc::TryRecvError::Disconnected) => {
                self.receiver = None;
                Some(Err(
                    "Desktop file picker stopped unexpectedly. Retry or enter the path manually."
                        .into(),
                ))
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn pending_and_disconnected_picker_channels_release_ui_state_correctly() {
        let (tx, rx) = mpsc::channel();
        let mut picker = Picker { receiver: Some(rx) };
        assert!(picker.busy());
        assert!(picker.poll().is_none());
        assert!(picker.busy(), "No response is not cancellation");
        drop(tx);
        assert!(
            picker
                .poll()
                .unwrap()
                .unwrap_err()
                .contains("stopped unexpectedly")
        );
        assert!(!picker.busy());
        assert!(picker.poll().is_none(), "Report a failed worker only once");
        let mut cancelled = Picker::completed_for_test(Ok(None));
        assert_eq!(cancelled.poll().unwrap().unwrap(), None);
        assert!(!cancelled.busy());
        let path = PathBuf::from("/tmp/folder with spaces");
        let mut selected = Picker::completed_for_test(Ok(Some(path.clone())));
        assert_eq!(selected.poll().unwrap().unwrap(), Some(path));
        assert!(!selected.busy());
    }
}
