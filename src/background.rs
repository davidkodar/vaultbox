//! Resident control channel and desktop StatusNotifier integration.
use anyhow::{Context, Result, ensure};
use ksni::blocking::TrayMethods;
use std::{
    fs,
    io::{Read, Write},
    os::unix::{
        fs::PermissionsExt,
        net::{UnixListener, UnixStream},
    },
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    thread,
    time::{Duration, Instant},
};
#[derive(Clone, Debug)]
pub enum Control {
    Hide,
    Open(String),
    TogglePause,
    Pause(bool),
    Quit,
}
fn socket_path() -> Result<PathBuf> {
    let base = std::env::var_os("XDG_RUNTIME_DIR")
        .map(PathBuf::from)
        .context("XDG_RUNTIME_DIR is required for background control")?;
    ensure!(base.is_absolute(), "XDG_RUNTIME_DIR must be absolute");
    use std::os::unix::fs::MetadataExt;
    let meta = fs::metadata(&base)?;
    ensure!(
        meta.is_dir()
            && meta.uid() == unsafe { libc::geteuid() }
            && meta.permissions().mode() & 0o077 == 0,
        "XDG_RUNTIME_DIR must be a private directory owned by this user"
    );
    Ok(base.join("vaultbox-control.sock"))
}
pub fn forward(command: &str) -> Result<()> {
    ensure!(
        command.len() < 128 && !command.contains('\n'),
        "Invalid background command"
    );
    let mut stream = UnixStream::connect(socket_path()?)
        .context("The resident Vaultbox instance is not ready")?;
    stream.set_write_timeout(Some(Duration::from_secs(2)))?;
    stream.write_all(command.as_bytes())?;
    Ok(())
}
fn parse(s: &str) -> Option<Control> {
    match s {
        "quit" => Some(Control::Quit),
        "hide" => Some(Control::Hide),
        "pause" => Some(Control::Pause(true)),
        "resume" => Some(Control::Pause(false)),
        s if s.starts_with("open ") => Some(Control::Open(s[5..].to_string())),
        _ => None,
    }
}
struct Tray {
    tx: mpsc::Sender<Control>,
    status: String,
    paused: bool,
}
fn tray_pixmaps() -> Vec<ksni::Icon> {
    [
        (
            16,
            include_bytes!("../assets/tray/vaultbox-16.argb").as_slice(),
        ),
        (
            22,
            include_bytes!("../assets/tray/vaultbox-22.argb").as_slice(),
        ),
        (
            32,
            include_bytes!("../assets/tray/vaultbox-32.argb").as_slice(),
        ),
        (
            48,
            include_bytes!("../assets/tray/vaultbox-48.argb").as_slice(),
        ),
    ]
    .into_iter()
    .map(|(size, bytes)| ksni::Icon {
        width: size,
        height: size,
        data: bytes.to_vec(),
    })
    .collect()
}
impl Tray {
    fn description(&self) -> String {
        if self.paused && self.status != "Schedules paused" {
            format!("{} · Scheduled backups paused", self.status)
        } else {
            self.status.clone()
        }
    }
}
impl ksni::Tray for Tray {
    fn id(&self) -> String {
        "vaultbox".into()
    }
    fn title(&self) -> String {
        format!("Vaultbox · {}", self.description())
    }
    fn icon_name(&self) -> String {
        "vaultbox".into()
    }
    fn icon_pixmap(&self) -> Vec<ksni::Icon> {
        tray_pixmaps()
    }
    fn activate(&mut self, _x: i32, _y: i32) {
        let _ = self.tx.send(Control::Open(String::new()));
    }
    fn tool_tip(&self) -> ksni::ToolTip {
        ksni::ToolTip {
            icon_name: "vaultbox".into(),
            title: "Vaultbox".into(),
            description: self.description(),
            icon_pixmap: tray_pixmaps(),
        }
    }
    fn watcher_offline(&self, _reason: ksni::OfflineReason) -> bool {
        true
    }
    fn menu(&self) -> Vec<ksni::MenuItem<Self>> {
        use ksni::menu::*;
        vec![
            StandardItem {
                label: self.description(),
                enabled: false,
                ..Default::default()
            }
            .into(),
            StandardItem {
                label: "Open Vaultbox".into(),
                activate: Box::new(|t: &mut Self| {
                    let _ = t.tx.send(Control::Open(String::new()));
                }),
                ..Default::default()
            }
            .into(),
            StandardItem {
                label: "Activity".into(),
                activate: Box::new(|t: &mut Self| {
                    let _ = t.tx.send(Control::Open("jobs".into()));
                }),
                ..Default::default()
            }
            .into(),
            StandardItem {
                label: "Backups".into(),
                activate: Box::new(|t: &mut Self| {
                    let _ = t.tx.send(Control::Open("backups".into()));
                }),
                ..Default::default()
            }
            .into(),
            StandardItem {
                label: "Settings".into(),
                activate: Box::new(|t: &mut Self| {
                    let _ = t.tx.send(Control::Open("settings".into()));
                }),
                ..Default::default()
            }
            .into(),
            CheckmarkItem {
                label: "Pause scheduled backups".into(),
                checked: self.paused,
                activate: Box::new(|t: &mut Self| {
                    let _ = t.tx.send(Control::TogglePause);
                }),
                ..Default::default()
            }
            .into(),
            MenuItem::Separator,
            StandardItem {
                label: "Quit Vaultbox…".into(),
                activate: Box::new(|t: &mut Self| {
                    let _ = t.tx.send(Control::Quit);
                }),
                ..Default::default()
            }
            .into(),
        ]
    }
}
pub struct Host {
    rx: mpsc::Receiver<Control>,
    stop: Arc<AtomicBool>,
    path: PathBuf,
    tray: Option<ksni::blocking::Handle<Tray>>,
    last: Instant,
    pub tray_error: Option<String>,
}
impl Host {
    pub fn start() -> Result<Self> {
        let path = socket_path()?;
        // The caller holds the application instance lock before removing stale sockets.
        if let Ok(meta) = fs::symlink_metadata(&path) {
            use std::os::unix::fs::FileTypeExt;
            ensure!(
                meta.file_type().is_socket(),
                "Refusing to replace a non-socket control path"
            );
            fs::remove_file(&path)?;
        }
        let listener = UnixListener::bind(&path)?;
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600))?;
        listener.set_nonblocking(true)?;
        let (tx, rx) = mpsc::channel();
        let stop = Arc::new(AtomicBool::new(false));
        let stopped = stop.clone();
        let commands = tx.clone();
        thread::spawn(move || {
            while !stopped.load(Ordering::Relaxed) {
                match listener.accept() {
                    Ok((mut stream, _)) => {
                        let _ = stream.set_read_timeout(Some(Duration::from_millis(500)));
                        let mut bytes = Vec::new();
                        if Read::by_ref(&mut stream)
                            .take(128)
                            .read_to_end(&mut bytes)
                            .is_ok()
                            && let Ok(s) = std::str::from_utf8(&bytes)
                            && let Some(c) = parse(s)
                        {
                            let _ = commands.send(c);
                        }
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(80))
                    }
                    Err(_) => break,
                }
            }
        });
        let (tray, tray_error) = match (Tray {
            tx,
            status: "Ready".into(),
            paused: false,
        })
        .assume_sni_available(true)
        .spawn()
        {
            Ok(h) => (Some(h), None),
            Err(e) => (
                None,
                Some(format!(
                    "Tray unavailable: {e}. Reopen Vaultbox from the launcher."
                )),
            ),
        };
        Ok(Self {
            rx,
            stop,
            path,
            tray,
            last: Instant::now(),
            tray_error,
        })
    }
    pub fn commands(&self) -> Vec<Control> {
        self.rx.try_iter().take(64).collect()
    }
    pub fn update(&mut self, status: String, paused: bool) {
        if self.last.elapsed() < Duration::from_secs(1) {
            return;
        }
        self.last = Instant::now();
        if let Some(tray) = &self.tray {
            tray.update(|t| {
                t.status = status;
                t.paused = paused;
            });
        }
    }
}
impl Drop for Host {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(t) = &self.tray {
            t.shutdown();
        }
        let _ = fs::remove_file(&self.path);
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn tray_fallback_and_actions_work_without_an_icon_theme() {
        use ksni::Tray as _;
        let (tx, rx) = mpsc::channel();
        let mut tray = Tray {
            tx,
            status: "Backup running".into(),
            paused: true,
        };
        for icon in tray.icon_pixmap() {
            assert_eq!(icon.data.len(), (icon.width * icon.height * 4) as usize);
            assert_eq!(&icon.data[..4], &[0, 0, 0, 0]);
            let center = ((icon.height / 2 * icon.width + icon.width / 2) * 4) as usize;
            let [a, r, g, b] = icon.data[center..center + 4] else {
                unreachable!()
            };
            assert_eq!(a, 255);
            assert!(
                g > b && b > r,
                "Expected the teal icon, including antialiasing"
            );
        }
        assert!(
            tray.tool_tip()
                .description
                .contains("Scheduled backups paused")
        );
        tray.activate(0, 0);
        assert!(matches!(rx.recv().unwrap(), Control::Open(p) if p.is_empty()));
        let mut destinations = Vec::new();
        for item in tray.menu() {
            match item {
                ksni::MenuItem::Standard(item) if item.enabled => {
                    (item.activate)(&mut tray);
                    match rx.recv().unwrap() {
                        Control::Open(page) => destinations.push(page),
                        Control::Quit => {}
                        other => panic!("Unexpected tray command: {other:?}"),
                    }
                }
                ksni::MenuItem::Checkmark(item) => {
                    assert!(item.checked);
                    (item.activate)(&mut tray);
                    assert!(matches!(rx.recv().unwrap(), Control::TogglePause));
                }
                _ => {}
            }
        }
        assert_eq!(destinations, ["", "jobs", "backups", "settings"]);
    }

    #[test]
    fn only_known_control_messages_are_accepted() {
        assert!(matches!(parse("open jobs"), Some(Control::Open(_))));
        assert!(parse("rm -rf /").is_none());
        assert!(matches!(parse("pause"), Some(Control::Pause(true))));
    }
}
