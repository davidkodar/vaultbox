use crate::{
    history::{self, Entry},
    process,
    theme::Theme,
};
use anyhow::{Context, Result, bail, ensure};
use eframe::egui::{self, RichText};
use std::{
    collections::VecDeque,
    fs,
    io::{BufRead, BufReader},
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc::{self, Receiver, SyncSender},
    },
    thread,
    time::{Duration, Instant},
};
use vaultbox::{
    CapacitySource, Config,
    capacity::{CapacityBytes, format_bytes, parse_df_k, parse_rclone},
    catalog::{Appearance, Catalog, Profile, Settings},
    mounted, save_excludes,
};
use zeroize::{Zeroize, Zeroizing};

fn add_backup_folder(folders: &mut Vec<(PathBuf, bool)>, path: PathBuf) -> Result<()> {
    ensure!(
        path.is_absolute() && path.is_dir(),
        "Choose an existing absolute folder path."
    );
    if let Some((_, selected)) = folders.iter_mut().find(|(existing, _)| *existing == path) {
        *selected = true;
    } else {
        folders.push((path, true));
    }
    Ok(())
}

#[derive(Clone)]
enum Action {
    AccountTypes,
    Refresh,
    PrepareMount,
    EditMount,
    InstallMount(Box<crate::mount_setup::Setup>),
    Provision(Box<crate::provision::Spec>),
    Startup(Box<crate::startup::Setup>, bool, Option<String>),
    Mount,
    Unmount,
    Open(PathBuf),
    Service(&'static str),
    Snapshots,
    Cleanup,
    Save(String, String),
    Catalog(Box<Catalog>),
    Shutdown,
}
impl Action {
    fn needs_password(&self) -> bool {
        matches!(self, Self::Mount | Self::Snapshots | Self::Cleanup)
    }
    fn label(&self) -> &str {
        match self {
            Self::AccountTypes => "Inspect provider capabilities",
            Self::Startup(_, enabled, _) => {
                if *enabled {
                    "Enable login startup"
                } else {
                    "Disable login startup"
                }
            }
            Self::Provision(_) => "Create encrypted storage",
            Self::EditMount => "Review mount cache settings",
            Self::PrepareMount => "Review mount setup",
            Self::InstallMount(_) => "Install mount service",
            Self::Refresh => "Refresh connection",
            Self::Mount => "Mount snapshot browser",
            Self::Unmount => "Unmount snapshot browser",
            Self::Open(_) => "Open files",
            Self::Service(s) => s,
            Self::Snapshots => "List snapshots",
            Self::Cleanup => "Rewrite and prune history",
            Self::Save(..) => "Save exclusions",
            Self::Catalog(_) => "Save providers and settings",
            Self::Shutdown => "Close Vaultbox",
        }
    }
}
struct Request {
    retention: crate::credentials::Retention,
    action: Action,
    password: Zeroizing<String>,
    automatic: bool,
}
enum Event {
    AccountTypes(std::collections::BTreeMap<String, String>),
    Log(String),
    StartupChanged,
    MountPrepared(crate::mount_setup::Setup),
    MountInstalled,
    Provisioned(Profile),
    Status(Status),
    Catalog(Catalog),
    History(Entry),
    Warning(String),
    Done(Result<(), String>),
    Closed,
}
#[derive(Default)]
struct Status {
    capacity: Option<CapacityBytes>,
    vault: Option<bool>,
    backup: Option<bool>,
    service: Option<String>,
    service_details: Option<crate::service_status::ServiceStatus>,
    mount_cache: Option<crate::mount_monitor::Stats>,
    mount_cache_error: Option<String>,
    checked: u64,
    checks: Vec<(bool, String)>,
    tools_end: usize,
    identity_end: usize,
    vault_end: usize,
    errors: Vec<String>,
}
impl Status {
    fn healthy(&self) -> bool {
        self.checked != 0 && self.errors.is_empty() && self.checks.iter().all(|(ok, _)| *ok)
    }
    fn json_report(&self, provider: &str) -> serde_json::Value {
        serde_json::json!({
            "schema_version":1,"provider":provider,"healthy":self.healthy(),
            "capacity_bytes":self.capacity,"checked_at":self.checked,
            "vault_mounted":self.vault,"backup_mounted":self.backup,"vault_service":self.service,
            "service_details":self.service_details,"mount_cache":self.mount_cache,
            "mount_monitor_unavailable":self.mount_cache_error,
            "errors":self.errors,"checks":self.checks,
            "failed_checks":self.checks.iter().filter(|(ok,_)|!*ok).map(|(_,text)|text).collect::<Vec<_>>()
        })
    }
}
fn capture(cmd: &mut Command, cancel: &AtomicBool) -> Result<String> {
    ensure!(!cancel.load(Ordering::Relaxed), "Operation cancelled");
    process::run(cmd, Duration::from_secs(20), cancel, |_| {})
}
fn status(c: &Config, cancel: &AtomicBool) -> Status {
    let mut s = Status {
        checked: history::now(),
        ..Default::default()
    };
    s.checks.extend(crate::tool_checks::inspect(c, cancel));
    s.tools_end = s.checks.len();
    let capacity = match c.capacity_source {
        CapacitySource::Ssh => capture(
            Command::new("ssh").args([
                "-o",
                "BatchMode=yes",
                "-o",
                "StrictHostKeyChecking=yes",
                "-o",
                "ConnectTimeout=8",
                "-o",
                "ServerAliveInterval=5",
                "-o",
                "ServerAliveCountMax=2",
                &c.ssh_alias,
                "df",
                "-k",
            ]),
            cancel,
        )
        .and_then(|text| parse_df_k(&text)),
        CapacitySource::Rclone => capture(
            Command::new("rclone").args([
                "about",
                &c.quota_remote,
                "--json",
                "--contimeout",
                "8s",
                "--timeout",
                "12s",
            ]),
            cancel,
        )
        .and_then(|text| parse_rclone(&text)),
    };
    match capacity {
        Ok(c) => s.capacity = Some(c),
        Err(e) => s.errors.push(format!("Capacity: {e:#}")),
    }
    for (path, name, slot) in [
        (&c.vault_mount, "Live vault", &mut s.vault),
        (&c.backup_mount, "Snapshot browser", &mut s.backup),
    ] {
        if (name == "Live vault" && !c.vault_enabled)
            || (name == "Snapshot browser" && !c.backup_enabled)
        {
            continue;
        }
        match mounted(path) {
            Ok(v) => *slot = Some(v),
            Err(e) => s.errors.push(format!("{name} mount status: {e}")),
        }
    }
    if c.vault_enabled {
        match crate::mount_monitor::read(&c.vault_service, cancel) {
            Ok(stats) => s.mount_cache = Some(stats),
            Err(e) => s.mount_cache_error = Some(format!("{e:#}")),
        }
        match crate::service_status::ServiceStatus::read(&c.vault_service, cancel) {
            Ok(details) => {
                if !details.installed() || details.active == "failed" {
                    s.errors.push(format!(
                        "Mount service {}: {} ({})",
                        c.vault_service,
                        details.label(),
                        details.result
                    ));
                }
                s.service = Some(details.label().into());
                s.service_details = Some(details);
            }
            Err(e) => s.errors.push(format!("Mount service: {e:#}")),
        }
    }
    if c.capacity_source == CapacitySource::Ssh {
        match capture(Command::new("ssh").args(["-G", &c.ssh_alias]), cancel) {
            Ok(text) => {
                let values: Vec<_> = text
                    .lines()
                    .filter(|l| {
                        [
                            "hostname ",
                            "user ",
                            "port ",
                            "identityfile ",
                            "identitiesonly ",
                        ]
                        .iter()
                        .any(|k| l.starts_with(k))
                    })
                    .collect();
                s.checks
                    .push((true, format!("SSH configuration\n{}", values.join("\n"))));
                for value in text.lines().filter_map(|l| l.strip_prefix("identityfile ")) {
                    let path = if let Some(p) = value.strip_prefix("~/") {
                        PathBuf::from(std::env::var_os("HOME").unwrap_or_default()).join(p)
                    } else {
                        PathBuf::from(value)
                    };
                    if let Ok(m) = fs::metadata(&path) {
                        use std::os::unix::fs::PermissionsExt;
                        s.checks.push((
                            m.permissions().mode() & 0o077 == 0,
                            format!("Private permissions on SSH identity {}", path.display()),
                        ));
                    }
                }
            }
            Err(e) => s.checks.push((false, format!("SSH configuration: {e:#}"))),
        }
    }
    s.identity_end = s.checks.len();
    if c.vault_enabled {
        if let Ok(location) = capture(Command::new("rclone").args(["config", "file"]), cancel)
            && let Some(path) = location.lines().last()
        {
            s.checks.extend(crate::security::audit_rclone(
                Path::new(path),
                &c.vault_remote,
                &c.quota_remote,
            ));
        } else {
            s.checks.push((false,"Cannot inspect rclone configuration. Run the rclone configuration tool to set up your existing remote.".into()));
        }
    }
    s.vault_end = s.checks.len();
    if c.backup_enabled {
        s.checks.push((
            c.excludes.is_file(),
            format!("Backup exclusions: {}", c.excludes.display()),
        ));
        if let Some(path) = &c.password_file
            && path.exists()
        {
            use std::os::unix::fs::PermissionsExt;
            match fs::metadata(path) {
                Ok(m) => s.checks.push((
                    m.permissions().mode() & 0o077 == 0,
                    format!(
                        "Private permissions on repository password file {}",
                        path.display()
                    ),
                )),
                Err(e) => s
                    .checks
                    .push((false, format!("Password file metadata: {e}"))),
            }
        } else {
            s.checks.push((
            true,
            "Repository password is requested when needed (or read from your restic environment)."
                .into(),
        ));
        }
    }
    s
}
struct Worker {
    credentials: crate::credentials::Credentials,
    c: Config,
    catalog: Catalog,
    path: PathBuf,
    revision: Option<String>,
    history: PathBuf,
    mount: Option<Child>,
    tx: SyncSender<Event>,
    cancel: Arc<AtomicBool>,
}
impl Worker {
    fn restic(&self, p: &str) -> Command {
        crate::repository_access::command(&self.c, p)
    }

    fn run(&self, cmd: &mut Command) -> Result<()> {
        let tx = self.tx.clone();
        process::run(cmd, Duration::from_secs(86400), &self.cancel, move |s| {
            let _ = tx.send(Event::Log(s));
        })?;
        Ok(())
    }
    fn unmount(&mut self) -> Result<()> {
        if mounted(&self.c.backup_mount)? {
            self.run(
                Command::new("fusermount")
                    .arg("-u")
                    .arg(&self.c.backup_mount),
            )?;
        }
        ensure!(
            !mounted(&self.c.backup_mount)?,
            "Backup mount is still active. Cleanup is blocked."
        );
        if let Some(child) = self.mount.as_mut() {
            let until = Instant::now() + Duration::from_secs(15);
            while child.try_wait()?.is_none() {
                ensure!(
                    Instant::now() < until,
                    "Restic mount has not released its lock; retry unmount before cleanup"
                );
                thread::sleep(Duration::from_millis(100));
            }
        }
        self.mount = None;
        Ok(())
    }
    fn mount(&mut self, p: &str) -> Result<()> {
        if mounted(&self.c.backup_mount)? {
            return Ok(());
        }
        if let Some(mut child) = self.mount.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
        fs::create_dir_all(&self.c.backup_mount)?;
        ensure!(
            fs::read_dir(&self.c.backup_mount)?.next().is_none(),
            "Snapshot mount folder is not empty; choose an empty directory"
        );
        let mut cmd = self.restic(p);
        let mut child = cmd
            .arg("mount")
            .arg(&self.c.backup_mount)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()?;
        for reader in [
            Box::new(child.stdout.take().unwrap()) as Box<dyn std::io::Read + Send>,
            Box::new(child.stderr.take().unwrap()),
        ] {
            let tx = self.tx.clone();
            let secret = Zeroizing::new(p.to_owned());
            thread::spawn(move || {
                for line in BufReader::new(reader).lines().map_while(Result::ok) {
                    let safe = if secret.is_empty() {
                        line
                    } else {
                        line.replace(secret.as_str(), "[redacted]")
                    };
                    if tx.send(Event::Log(safe)).is_err() {
                        break;
                    }
                }
            });
        }
        let until = Instant::now() + Duration::from_secs(60);
        loop {
            if let Some(exit) = child.try_wait()? {
                bail!(
                    "Snapshot mount exited: {exit}. See live output for the password or FUSE error."
                );
            }
            match mounted(&self.c.backup_mount) {
                Ok(true) => {
                    self.mount = Some(child);
                    return Ok(());
                }
                Ok(false) if Instant::now() < until && !self.cancel.load(Ordering::Relaxed) => {
                    thread::sleep(Duration::from_millis(100))
                }
                _ => {
                    let _ = child.kill();
                    let _ = child.wait();
                    bail!(
                        "Snapshot mount timed out, failed, or was cancelled. Check the password and fuse2 installation."
                    );
                }
            }
        }
    }
    fn action(&mut self, mut r: Request) -> Result<()> {
        if !r.action.needs_password() {
            return self.perform(r);
        }
        let access = crate::repository_access::Access::prepare(
            &self.credentials,
            &self.c.repository,
            std::mem::take(&mut *r.password),
            r.retention,
        );
        let cancel = self.cancel.clone();
        let completed = access.run(&cancel, |password| {
            r.password = Zeroizing::new(password.into());
            self.perform(r)
        })?;
        if let Some(warning) = completed.warning {
            let _ = self.tx.send(Event::Warning(warning));
        }
        Ok(())
    }
    fn perform(&mut self, r: Request) -> Result<()> {
        let p = r.password.as_str();
        if r.action.needs_password() || matches!(r.action, Action::Unmount | Action::Save(..)) {
            ensure!(
                self.c.backup_enabled,
                "Backups are not configured for this provider"
            );
        }
        if matches!(r.action, Action::Service(_)) {
            ensure!(
                self.c.vault_enabled,
                "A live vault is not configured for this provider"
            );
        }
        match r.action {
            Action::AccountTypes => {
                let path = crate::provision::config_path(&self.cancel)?;
                let types = crate::account::backend_types(&path)?;
                let _ = self.tx.send(Event::AccountTypes(types));
                Ok(())
            }
            Action::Provision(spec) => {
                let home = PathBuf::from(std::env::var_os("HOME").context("HOME is unset")?);
                let config = crate::provision::config_path(&self.cancel)?;
                let profile =
                    crate::provision::create(&spec, p, &home, &config, self.cancel.clone())?;
                let _ = self.tx.send(Event::Provisioned(profile));
                Ok(())
            }
            Action::Startup(setup, enabled, revision) => {
                setup.apply(enabled, revision.as_deref())?;
                let _ = self.tx.send(Event::StartupChanged);
                Ok(())
            }
            Action::EditMount => {
                let setup = crate::mount_setup::Setup::prepare_edit(&self.c, &self.cancel)?;
                let _ = self.tx.send(Event::MountPrepared(setup));
                Ok(())
            }
            Action::PrepareMount => {
                let setup = crate::mount_setup::Setup::prepare(&self.c, &self.cancel)?;
                let _ = self.tx.send(Event::MountPrepared(setup));
                Ok(())
            }
            Action::InstallMount(setup) => {
                ensure!(
                    setup.config == self.c,
                    "Provider changed; review mount setup again"
                );
                setup.install(&self.cancel)?;
                let _ = self.tx.send(Event::MountInstalled);
                Ok(())
            }
            Action::Refresh => {
                let _ = self.tx.send(Event::Status(status(&self.c, &self.cancel)));
                Ok(())
            }
            Action::Mount => self.mount(p),
            Action::Unmount => self.unmount(),
            Action::Snapshots => self.run(self.restic(p).arg("snapshots")),
            Action::Service(action) => {
                if matches!(action, "stop" | "restart") {
                    let socket = crate::mount_monitor::endpoint(&self.c.vault_service)?;
                    if socket.try_exists()? {
                        crate::mount_monitor::read_at(&socket, &self.cancel)?.ensure_idle()?;
                    }
                }
                self.run(Command::new("systemctl").args(["--user", action, &self.c.vault_service]))
            }
            Action::Open(path) => {
                let root = if path.starts_with(&self.c.backup_mount) {
                    &self.c.backup_mount
                } else {
                    &self.c.vault_mount
                };
                ensure!(
                    mounted(root)?,
                    "Storage is not mounted. Start the live-vault service or mount the snapshot browser first."
                );
                ensure!(path.exists(), "Folder does not exist: {}", path.display());
                let mut cmd =
                    vaultbox::file_manager::command(&self.catalog.settings.file_manager, &path)?;
                let mut child = cmd
                    .stdin(Stdio::null())
                    .stdout(Stdio::null())
                    .stderr(Stdio::piped())
                    .spawn()?;
                let tx = self.tx.clone();
                thread::spawn(move || {
                    let stderr = child.stderr.take().unwrap();
                    let text = BufReader::new(stderr)
                        .lines()
                        .map_while(Result::ok)
                        .take(50)
                        .collect::<Vec<_>>()
                        .join("\n");
                    if let Ok(exit) = child.wait()
                        && !exit.success()
                    {
                        let _ = tx.send(Event::Warning(format!(
                            "File manager exited: {exit}\n{text}"
                        )));
                    }
                });
                Ok(())
            }
            Action::Save(old, new) => save_excludes(&self.c.excludes, &old, &new),
            Action::Cleanup => {
                ensure!(self.c.excludes.is_file(), "Exclude file is missing");
                self.unmount()?;
                self.run(
                    self.restic(p)
                        .arg("rewrite")
                        .arg("--exclude-file")
                        .arg(&self.c.excludes)
                        .arg("--forget"),
                )?;
                ensure!(
                    !self.cancel.load(Ordering::Relaxed),
                    "Cleanup cancelled before prune"
                );
                self.run(self.restic(p).arg("prune"))
            }
            Action::Catalog(catalog) => {
                catalog.validate()?;
                if *catalog.active_config() != self.c && self.c.backup_enabled {
                    if self.mount.is_some() {
                        self.unmount()?;
                    }
                    ensure!(
                        !mounted(&self.c.backup_mount)?,
                        "Unmount the existing backup browser before changing providers"
                    );
                }
                let revision = catalog.save(&self.path, self.revision.as_deref())?;
                self.revision = Some(revision);
                self.c = catalog.active_config().clone();
                self.catalog = *catalog;
                let _ = self.tx.send(Event::Catalog(self.catalog.clone()));
                Ok(())
            }
            Action::Shutdown => {
                if self.mount.is_some() {
                    self.unmount()?;
                }
                Ok(())
            }
        }
    }
}

pub fn launch(
    initial: Config,
    path: PathBuf,
    legacy_path: PathBuf,
    page_name: Option<&str>,
) -> Result<()> {
    let add_provider = page_name == Some("add-provider");
    let page = match page_name {
        Some("settings") => 6,
        Some("providers" | "edit-provider") => 7,
        Some("activity") => 4,
        Some("backups" | "plans" | "restore" | "maintenance") => 2,
        Some("security") => 5,
        Some("files") => 1,
        Some("jobs") => 8,
        _ => 0,
    };
    let (catalog, revision) = match Catalog::load(&path, initial) {
        Ok(v) => v,
        Err(e) => return startup_error(format!("{}: {e:#}", path.display())),
    };
    let host = crate::background::Host::start()?;
    let headless_ctx = egui::Context::default();
    let mut app = Gui::new(catalog, path, revision, &headless_ctx);
    app.startup = Some(crate::startup::Setup::for_user(legacy_path)?);
    app.refresh_startup();
    app.page = page;
    app.backup_section = match page_name {
        Some("plans") => 1,
        Some("restore") => 2,
        Some("maintenance") => 3,
        _ => 2,
    };
    app.host = Some(host);
    app.hidden = page_name == Some("background");
    if page_name == Some("edit-provider")
        && let Some(profile) = app
            .catalog
            .profiles
            .iter()
            .find(|p| p.id == app.catalog.active)
            .cloned()
    {
        app.edit(profile, false);
    }
    if add_provider {
        app.new_provider();
    }
    crate::native::run(app)
}

struct Editor {
    section: usize,
    profile: Profile,
    password_file: String,
    folders: String,
    new: bool,
}
pub(crate) struct Gui {
    provision: Option<crate::provision::Wizard>,
    mount_setup: Option<crate::mount_setup::Setup>,
    startup: Option<crate::startup::Setup>,
    startup_enabled: bool,
    startup_revision: Option<String>,
    startup_error: Option<String>,
    host: Option<crate::background::Host>,
    pub(crate) hidden: bool,
    pub(crate) transparency_supported: bool,
    schedules_paused: bool,
    workbench: crate::workbench::Workbench,
    catalog: Catalog,
    c: Config,
    path: PathBuf,
    settings: Settings,
    theme: Theme,
    tx: mpsc::Sender<Request>,
    rx: Receiver<Event>,
    cancel: Arc<AtomicBool>,
    status: Status,
    status_refresh: Option<Receiver<(String, Config, Status)>>,
    status_cancel: Arc<AtomicBool>,
    page: usize,
    backup_section: usize,
    settings_section: usize,
    activity_section: usize,
    show_output: bool,
    security_detail: Option<SecuritySection>,
    legacy_permit: Option<crate::execution::Permit>,
    execution: crate::execution::Execution,
    notice: String,
    error: Option<String>,
    logs: VecDeque<String>,
    entries: Vec<Entry>,
    history_path: PathBuf,
    history_all: bool,
    history_filter: usize,
    history_source: usize,
    file_managers: Vec<vaultbox::file_manager::DesktopApp>,
    wizard: Option<crate::onboarding::Wizard>,
    account_types: Option<std::collections::BTreeMap<String, String>>,
    folders: Vec<(PathBuf, bool)>,
    new_folder: String,
    folder_picker: crate::file_picker::Picker,
    folder_picker_target: Option<Profile>,
    excludes: String,
    original: String,
    save_pending: Option<String>,
    pending: Option<Action>,
    password: String,
    password_prompt: crate::password_prompt::Prompt,
    cleanup: bool,
    confirmation: String,
    pub(crate) quit: bool,
    pub(crate) closed: bool,
    editor: Option<Editor>,
    remove: Option<String>,
    refresh_after: bool,
    last_refresh: Instant,
}
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
enum SecuritySection {
    Issues,
    Connection,
    Vault,
    Backups,
    Tools,
}
impl SecuritySection {
    fn title(self) -> &'static str {
        match self {
            Self::Issues => "Issues to review",
            Self::Connection => "Connection & identity",
            Self::Vault => "Encrypted files",
            Self::Backups => "Backup protection",
            Self::Tools => "Local requirements",
        }
    }
}
fn security_icon(ui: &mut egui::Ui, section: SecuritySection, color: egui::Color32) {
    let (rect, _) = ui.allocate_exact_size(egui::vec2(28., 28.), egui::Sense::hover());
    let p = ui.painter();
    let stroke = egui::Stroke::new(1.6_f32, color);
    let point = |x: f32, y: f32| rect.min + egui::vec2(x, y);
    match section {
        SecuritySection::Issues | SecuritySection::Vault => {
            p.add(egui::Shape::closed_line(
                vec![
                    point(14., 3.),
                    point(24., 7.),
                    point(23., 17.),
                    point(14., 25.),
                    point(5., 17.),
                    point(4., 7.),
                ],
                stroke,
            ));
        }
        SecuritySection::Connection => {
            p.circle_stroke(point(7., 14.), 4., stroke);
            p.circle_stroke(point(21., 14.), 4., stroke);
            p.line_segment([point(11., 14.), point(17., 14.)], stroke);
        }
        SecuritySection::Backups => {
            for y in [5., 15.] {
                p.rect_stroke(
                    egui::Rect::from_min_size(point(4., y), egui::vec2(20., 8.)),
                    2.,
                    stroke,
                );
                p.circle_filled(point(8., y + 4.), 1.3, color);
            }
        }
        SecuritySection::Tools => {
            p.rect_stroke(
                egui::Rect::from_min_size(point(3., 4.), egui::vec2(22., 15.)),
                2.,
                stroke,
            );
            p.line_segment([point(14., 19.), point(14., 24.)], stroke);
            p.line_segment([point(8., 24.), point(20., 24.)], stroke);
        }
    }
}
fn security_summary(
    ui: &mut egui::Ui,
    section: SecuritySection,
    state: &str,
    rows: &[(&str, String)],
    warning: bool,
    selected: bool,
) -> bool {
    let mut clicked = false;
    let stroke = if selected {
        egui::Stroke::new(1.3_f32, ui.visuals().hyperlink_color)
    } else {
        ui.visuals().widgets.noninteractive.bg_stroke
    };
    egui::Frame::group(ui.style())
        .fill(ui.visuals().faint_bg_color)
        .stroke(stroke)
        .inner_margin(16.)
        .rounding(8.)
        .show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            ui.set_min_height(152.);
            ui.horizontal(|ui| {
                security_icon(ui, section, ui.visuals().hyperlink_color);
                ui.label(RichText::new(section.title()).size(18.).strong());
            });
            ui.label(RichText::new(state).small().strong().color(if warning {
                ui.visuals().warn_fg_color
            } else {
                ui.visuals().weak_text_color()
            }));
            ui.add_space(3.);
            egui::Grid::new(("security-summary", section))
                .num_columns(2)
                .spacing([16., 7.])
                .show(ui, |ui| {
                    for (name, value) in rows {
                        ui.label(RichText::new(*name).color(ui.visuals().weak_text_color()));
                        ui.add(egui::Label::new(value).wrap());
                        ui.end_row();
                    }
                });
            ui.add_space(5.);
            ui.horizontal(|ui| {
                clicked = ui
                    .add_sized(
                        [140., 30.],
                        egui::Button::new(if selected {
                            "Hide details"
                        } else {
                            "Inspect details"
                        }),
                    )
                    .clicked();
            });
        });
    clicked
}

impl Gui {
    fn refresh_startup(&mut self) {
        if let Some(setup) = &self.startup {
            match setup.inspect() {
                Ok((enabled, revision)) => {
                    self.startup_enabled = enabled;
                    self.startup_revision = revision;
                    self.startup_error = None;
                }
                Err(e) => self.startup_error = Some(format!("{e:#}")),
            }
        }
    }
    fn new(catalog: Catalog, path: PathBuf, revision: Option<String>, ctx: &egui::Context) -> Self {
        let c = catalog.active_config().clone();
        let home = PathBuf::from(std::env::var_os("HOME").unwrap_or_default());
        let history_path = std::env::var_os("XDG_STATE_HOME")
            .map(PathBuf::from)
            .unwrap_or_else(|| home.join(".local/state"))
            .join("vaultbox/history.jsonl");
        let (entries, error) = match history::load(&history_path) {
            Ok(e) => (e, None),
            Err(e) => (Vec::new(), Some(format!("Activity history: {e:#}"))),
        };
        let (tx, requests) = mpsc::channel::<Request>();
        let (events, rx) = mpsc::sync_channel(512);
        let cancel = Arc::new(AtomicBool::new(false));
        let repaint = ctx.clone();
        let workbench = crate::workbench::Workbench::new(history_path.with_file_name("jobs.json"));
        let execution = workbench.execution();
        let mut worker = Worker {
            credentials: workbench.credentials.clone(),
            c: c.clone(),
            catalog: catalog.clone(),
            path: path.clone(),
            revision,
            history: history_path.clone(),
            mount: None,
            tx: events.clone(),
            cancel: cancel.clone(),
        };
        thread::spawn(move || {
            for req in requests {
                let closing = matches!(req.action, Action::Shutdown);
                let record = !matches!(
                    req.action,
                    Action::Refresh | Action::Shutdown | Action::AccountTypes
                );
                let entry = Entry {
                    time: history::now(),
                    provider_id: worker.catalog.active.clone(),
                    provider_name: worker.c.name.clone(),
                    action: req.action.label().into(),
                    source: if req.automatic { "Automatic" } else { "Manual" }.into(),
                    outcome: String::new(),
                    seconds: 0.,
                    detail: String::new(),
                };
                let start = Instant::now();
                let result = worker
                    .action(req)
                    .map_err(|e| format!("{} / {}: {e:#}", entry.provider_name, entry.action));
                if record {
                    let mut entry = entry;
                    entry.seconds = start.elapsed().as_secs_f64();
                    entry.outcome = if result.is_ok() {
                        "Succeeded"
                    } else if worker.cancel.load(Ordering::Relaxed) {
                        "Cancelled"
                    } else {
                        "Failed"
                    }
                    .into();
                    entry.detail = result
                        .as_ref()
                        .err()
                        .map(|e| e.chars().take(4000).collect())
                        .unwrap_or_default();
                    if let Err(e) = history::append(&worker.history, &entry) {
                        let _ = events.send(Event::Warning(format!(
                            "The operation finished, but its history could not be saved: {e:#}"
                        )));
                    }
                    let _ = events.send(Event::History(entry));
                }
                if closing && result.is_ok() {
                    let _ = events.send(Event::Closed);
                    repaint.request_repaint();
                    break;
                }
                let _ = events.send(Event::Done(result));
                repaint.request_repaint();
            }
            if worker.mount.is_some() {
                worker.cancel.store(false, Ordering::Relaxed);
                let _ = worker.unmount();
            }
        });
        let (original, exclude_error) = match if c.backup_enabled {
            fs::read_to_string(&c.excludes)
        } else {
            Ok(String::new())
        } {
            Ok(s) => (s, None),
            Err(e) => (
                String::new(),
                Some(format!(
                    "Cannot load exclude file {}: {e}",
                    c.excludes.display()
                )),
            ),
        };
        let folders = c.folders.iter().map(|p| (p.clone(), p.is_dir())).collect();
        let settings = catalog.settings.clone();
        let mut app = Self {
            provision: None,
            mount_setup: None,
            startup: None,
            startup_enabled: false,
            startup_revision: None,
            startup_error: None,
            host: None,
            hidden: false,
            transparency_supported: false,
            schedules_paused: false,
            workbench,
            catalog,
            c,
            path,
            settings,
            theme: Theme::new(),
            tx,
            rx,
            cancel,
            status: Status::default(),
            status_refresh: None,
            status_cancel: Arc::new(AtomicBool::new(false)),
            page: 0,
            backup_section: 2,
            settings_section: 0,
            activity_section: 0,
            show_output: false,
            security_detail: None,
            legacy_permit: None,
            execution,
            notice: "Ready".into(),
            error: error.or(exclude_error),
            logs: VecDeque::new(),
            entries,
            history_path,
            history_all: false,
            history_filter: 0,
            history_source: 0,
            file_managers: vaultbox::file_manager::installed(),
            wizard: None,
            account_types: None,
            folders,
            new_folder: String::new(),
            folder_picker: Default::default(),
            folder_picker_target: None,
            excludes: original.clone(),
            original,
            save_pending: None,
            pending: None,
            password: String::new(),
            password_prompt: Default::default(),
            cleanup: false,
            confirmation: String::new(),
            quit: false,
            closed: false,
            editor: None,
            remove: None,
            refresh_after: false,
            last_refresh: Instant::now(),
        };
        app.send(Action::Refresh, String::new(), true);
        app
    }
    fn refresh_status(&mut self) {
        if self.status_refresh.is_some() {
            return;
        }
        let (tx, rx) = mpsc::channel();
        let config = self.c.clone();
        let provider = self.catalog.active.clone();
        self.status_cancel = Arc::new(AtomicBool::new(false));
        let cancel = self.status_cancel.clone();
        self.status_refresh = Some(rx);
        self.last_refresh = Instant::now();
        thread::spawn(move || {
            let result = status(&config, &cancel);
            let _ = tx.send((provider, config, result));
        });
    }

    fn send(&mut self, action: Action, password: String, automatic: bool) {
        if matches!(action, Action::Refresh) {
            self.refresh_status();
            return;
        }
        if self.legacy_permit.is_some() || self.workbench.active() {
            return;
        }
        let Some(permit) = self
            .execution
            .acquire(self.cancel.clone(), matches!(action, Action::Shutdown))
        else {
            return;
        };
        self.notice = action.label().into();
        self.refresh_after = matches!(
            action,
            Action::Mount
                | Action::Unmount
                | Action::Service(_)
                | Action::InstallMount(_)
                | Action::Cleanup
                | Action::Catalog(_)
        );
        if matches!(action, Action::Refresh) {
            self.last_refresh = Instant::now();
        }
        let retention = if password.is_empty() {
            crate::credentials::Retention::Session
        } else {
            self.password_prompt.retention
        };
        let shutdown = matches!(action, Action::Shutdown);
        match self.tx.send(Request {
            action,
            password: Zeroizing::new(password),
            automatic,
            retention,
        }) {
            Ok(()) => self.legacy_permit = Some(permit),
            Err(_) => {
                if shutdown {
                    self.execution.keep_open();
                    self.quit = false;
                }
                self.error = Some("Background worker stopped. Restart Vaultbox; inspect existing mounts before retrying.".into());
            }
        }
    }
    fn start(&mut self, action: Action) {
        if matches!(action, Action::Refresh) {
            self.refresh_status();
            return;
        }
        if self.legacy_permit.is_some() || self.pending.is_some() || self.workbench.active() {
            return;
        }
        if action.needs_password()
            && crate::repository_access::needs_prompt(&self.c, &self.workbench.credentials)
        {
            self.pending = Some(action);
        } else {
            self.send(action, String::new(), false);
        }
    }
    fn save_catalog(&mut self, catalog: Catalog) {
        if self.excludes != self.original {
            self.error = Some(
                "Save or discard your exclude edits before changing settings or providers.".into(),
            );
            return;
        }
        for removed in self
            .catalog
            .profiles
            .iter()
            .filter(|old| !catalog.profiles.iter().any(|new| new.id == old.id))
        {
            if let Err(error) = self.workbench.check_provider_removal(&removed.id) {
                self.error = Some(format!("Cannot remove {}: {error:#}", removed.config.name));
                return;
            }
        }
        match catalog.validate() {
            Ok(()) => self.start(Action::Catalog(Box::new(catalog))),
            Err(e) => self.error = Some(format!("Cannot save: {e:#}")),
        }
    }
    fn heading(ui: &mut egui::Ui, title: &str, subtitle: &str) {
        use crate::design::Icon;
        let icon = match title {
            "Files" => Icon::Folder,
            "Backups" => Icon::Backup,
            "Settings" => Icon::Settings,
            "Activity" => Icon::Activity,
            "Connection & security" => Icon::Shield,
            _ => Icon::Storage,
        };
        ui.horizontal(|ui| {
            let (rect, _) = ui.allocate_exact_size(egui::vec2(38., 44.), egui::Sense::hover());
            crate::design::icon(ui, rect.shrink(3.), icon, ui.visuals().text_color());
            ui.add_space(8.);
            ui.vertical(|ui| {
                ui.label(RichText::new(title).size(28.).strong());
                ui.label(RichText::new(subtitle).color(ui.visuals().weak_text_color()));
            });
        });
        ui.add_space(20.);
    }
    fn card(ui: &mut egui::Ui, body: impl FnOnce(&mut egui::Ui)) {
        egui::Frame::group(ui.style())
            .fill(ui.visuals().faint_bg_color)
            .inner_margin(16.)
            .rounding(8.)
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                body(ui);
            });
    }
    fn overview(&mut self, ui: &mut egui::Ui) {
        Self::heading(ui, &self.c.name, "Storage overview");
        ui.horizontal_wrapped(|ui| {
            if ui
                .add_enabled(
                    self.status_refresh.is_none(),
                    egui::Button::new("Refresh now"),
                )
                .clicked()
            {
                self.start(Action::Refresh);
            }
            if self.status_refresh.is_some() {
                ui.spinner();
                ui.label("Checking storage in the background…");
            }
            ui.label(if self.status.checked == 0 {
                "Not checked yet".into()
            } else {
                format!(
                    "Last checked {}",
                    history::local_timestamp(self.status.checked)
                )
            });
        });
        ui.add_space(8.);
        Self::card(ui, |ui| {
            ui.set_min_width(ui.available_width());
            ui.label(RichText::new("Storage capacity").strong());
            let values = self.status.capacity.as_ref();
            ui.columns(3, |cols| {
                for (col, (label, value)) in cols.iter_mut().zip([
                    ("TOTAL", values.and_then(|c| c.total)),
                    ("USED", values.and_then(|c| c.used)),
                    ("AVAILABLE", values.and_then(|c| c.free)),
                ]) {
                    col.label(
                        RichText::new(label)
                            .small()
                            .color(col.visuals().weak_text_color()),
                    );
                    col.label(
                        RichText::new(format_bytes(value, self.catalog.settings.binary_units))
                            .size(26.)
                            .strong(),
                    )
                    .on_hover_text(
                        value.map(|n| format!("{n} bytes")).unwrap_or_else(|| {
                            "The provider did not return this value. It is not assumed to be zero."
                                .into()
                        }),
                    );
                }
            });
            if let Some(fraction) = values.and_then(|c| c.fraction()) {
                ui.add_space(8.);
                ui.add(egui::ProgressBar::new(fraction).desired_height(8.));
                ui.label(format!("{:.2}% used", fraction * 100.));
            }
            if let Some(capacity) = values {
                use vaultbox::capacity::SpacePressure;
                match capacity.pressure() {
                    SpacePressure::Full => {
                        ui.colored_label(ui.visuals().error_fg_color,
                            "No available space reported at the last check. Uploads and backups may fail until space is available.");
                    }
                    SpacePressure::Critical => {
                        ui.colored_label(ui.visuals().error_fg_color,
                            "Very low space: 5% or less of reported capacity is available. Review usage before starting large uploads or backups.");
                    }
                    SpacePressure::Low => {
                        ui.colored_label(ui.visuals().warn_fg_color,
                            "Low space: 10% or less of reported capacity is available. Review storage usage or increase your provider quota.");
                    }
                    SpacePressure::Unknown => {
                        ui.small("Low-space status is unavailable: comparable total and available capacity were not reported. Missing values are never treated as zero.");
                    }
                    SpacePressure::Normal => {}
                }
            }
            ui.collapsing("How capacity is measured", |ui| { ui.label(
                RichText::new(if self.catalog.settings.binary_units {
                    "Binary units: 1 GiB = 1,073,741,824 bytes. 1 TiB = 1,024 GiB."
                } else {
                    "Decimal units: 1 GB = 1,000,000,000 bytes. 1 TB = 1,000 GB. Capacity is shared by files, backups and other apps."
                })
                .small()
                .color(ui.visuals().weak_text_color()),
            ); });
        });
        if !self.status.errors.is_empty() {
            Self::card(ui, |ui| {
                ui.horizontal_wrapped(|ui| {
                    ui.colored_label(
                        ui.visuals().warn_fg_color,
                        format!("{} status checks need attention", self.status.errors.len()),
                    );
                    if ui.button("Review connection").clicked() {
                        self.page = 5;
                    }
                });
                ui.collapsing("Show check errors", |ui| {
                    for error in &self.status.errors {
                        ui.label(error);
                    }
                });
            });
        }
        ui.add_space(8.);
        ui.columns(2, |cols| {
            Self::card(&mut cols[0], |ui| {
                ui.set_min_height(154.);
                ui.heading("Live files");
                ui.label(if self.c.vault_enabled {
                    mount_label(self.status.vault)
                } else {
                    "Not configured"
                });
                ui.label(format!(
                    "Mount service: {}",
                    self.status.service.as_deref().unwrap_or("Unavailable")
                ));
                if crate::design::primary(ui, "Browse files").clicked() {
                    self.page = 1;
                }
            });
            Self::card(&mut cols[1], |ui| {
                ui.set_min_height(154.);
                ui.heading("Backups");
                ui.label(if self.c.backup_enabled {
                    "Encrypted recovery points"
                } else {
                    "Not configured"
                });
                let profile = self
                    .catalog
                    .profiles
                    .iter()
                    .find(|p| p.id == self.catalog.active)
                    .unwrap();
                self.workbench
                    .backup_overview(ui, profile, self.schedules_paused);
                if ui.button("Manage backups").clicked() {
                    self.page = 2;
                }
            });
        });
        ui.add_space(16.);
        ui.heading("Recent activity");
        let recent: Vec<_> = self
            .entries
            .iter()
            .rev()
            .filter(|e| e.provider_id == self.catalog.active)
            .take(3)
            .cloned()
            .collect();
        if recent.is_empty() {
            ui.label("No recorded actions yet. Your first operation will appear here.");
        }
        if !recent.is_empty() {
            Self::card(ui, |ui| {
                for e in recent {
                    ui.horizontal_wrapped(|ui| {
                        ui.strong(&e.action);
                        ui.weak(&e.source);
                        ui.label(&e.outcome);
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            ui.small(history::local_timestamp(e.time));
                        });
                    });
                    ui.separator();
                }
            });
        }
        if ui.button("View all activity").clicked() {
            self.page = 4;
        }
    }
    fn not_configured(&mut self, ui: &mut egui::Ui, name: &str) {
        Self::heading(
            ui,
            name,
            "This workflow is not configured for the selected provider.",
        );
        ui.label("You can manage capacity without enabling a live drive or backups. Connect an existing encrypted setup in the provider settings when you are ready.");
        if ui.button("Configure provider").clicked() {
            let p = self
                .catalog
                .profiles
                .iter()
                .find(|p| p.id == self.catalog.active)
                .unwrap()
                .clone();
            self.edit(p, false);
        }
    }
    fn files(&mut self, ui: &mut egui::Ui) {
        let profile = self
            .catalog
            .profiles
            .iter()
            .find(|p| p.id == self.catalog.active)
            .unwrap()
            .clone();
        Self::heading(
            ui,
            "Files",
            &format!("Browse and manage files on {}", self.c.name),
        );
        Self::card(ui, |ui| self.workbench.files(ui, &profile));
        ui.add_space(12.);
        ui.horizontal_wrapped(|ui| {
            if self.c.vault_enabled {
                ui.label(if self.status.vault == Some(true) {
                    "Drive connected"
                } else {
                    "Drive not mounted"
                });
                if ui
                    .add_enabled(
                        self.status.vault == Some(true),
                        egui::Button::new("Open in file manager"),
                    )
                    .clicked()
                {
                    self.start(Action::Open(self.c.vault_mount.clone()));
                }
            }
            if self.c.backup_enabled && ui.button("Browse saved backups").clicked() {
                self.page = 2;
                self.backup_section = 2;
            }
        });
        ui.add_space(16.);
        if !self.c.vault_enabled {
            return;
        }
        ui.collapsing("Drive settings and diagnostics", |ui| {
        ui.label("Manage the optional drive used by your file manager.");
        Self::card(ui, |ui| {
            ui.label(RichText::new(&self.c.vault_remote).strong());
            ui.label(self.c.vault_mount.display().to_string());
            ui.label(format!(
                "{} / {}",
                mount_label(self.status.vault),
                self.status
                    .service
                    .as_deref()
                    .unwrap_or("Status unavailable")
            ));
            let installed = self
                .status
                .service_details
                .as_ref()
                .is_some_and(|s| s.installed());
            let missing = self
                .status
                .service_details
                .as_ref()
                .is_some_and(|s| s.load == "not-found");
            if missing && ui.button("Set up mount service…").clicked() {
                self.start(Action::PrepareMount);
            }
            if installed && ui.button("Edit managed cache settings…").on_hover_text("Requires a stopped, unmodified Vaultbox-generated service. Custom services are never overwritten.").clicked() {
                self.start(Action::EditMount);
            }
            ui.horizontal_wrapped(|ui| {
                if ui
                    .add_enabled(
                        self.status.vault == Some(true),
                        egui::Button::new("Open files"),
                    )
                    .clicked()
                {
                    self.start(Action::Open(self.c.vault_mount.clone()));
                }
                for (action, label) in
                    [("start", "Start"), ("stop", "Stop"), ("restart", "Restart")]
                {
                    if ui
                        .add_enabled(installed, egui::Button::new(label))
                        .clicked()
                    {
                        self.start(Action::Service(action));
                    }
                }
                if ui.button("Refresh status").clicked() {
                    self.start(Action::Refresh);
                }
            });
            ui.collapsing("Upload and cache status",|ui| {
                if let Some(stats)=&self.status.mount_cache {
                    ui.label(format!("Queued: {} · Uploading: {}",stats.disk_cache.uploads_queued,stats.disk_cache.uploads_in_progress));
                    ui.label(format!("Local cache: {} · Errored files: {}",format_bytes(Some(stats.disk_cache.bytes_used),self.settings.binary_units),stats.disk_cache.errored_files));
                    if stats.disk_cache.out_of_space {ui.colored_label(ui.visuals().error_fg_color,"The local cache is out of space.");}
                    ui.small(format!("Checked {}. Stop and restart recheck queued uploads. Close applications writing to the drive first; open writers are not reported by this API.",history::local_timestamp(self.status.checked)));
                } else {
                    ui.label("Pending uploads: unavailable");
                    if let Some(error)=&self.status.mount_cache_error{ui.small(error);}
                    ui.small("Legacy services without a private monitoring socket cannot be checked automatically. Ensure uploads have finished before stopping them.");
                }
            });
            if let Some(details) = self.status.service_details.clone() {
                ui.label(format!("Login startup: {}", details.startup));
                ui.horizontal_wrapped(|ui| {
                    for (action, label) in [
                        ("enable", "Enable at login"),
                        ("disable", "Disable at login"),
                    ] {
                        if ui
                            .add_enabled(installed, egui::Button::new(label))
                            .clicked()
                        {
                            self.start(Action::Service(action));
                        }
                    }
                });
                ui.collapsing("Service diagnostics",|ui|{
                    ui.monospace(details.report());
                    if ui.button("Copy service diagnostics").clicked(){ui.output_mut(|o|o.copied_text=details.report());}
                    ui.small("Exit status describes the last process termination. A running service can still show a previous result. Login startup follows the user systemd session.");
                });
            }
        });
        ui.label("Let cached uploads finish before stopping or restarting the drive. The mount's VFS cache may contain plaintext on this computer.");
        ui.label("File manager choice is in Settings. Vaultbox uses your existing service and does not rewrite its mount options.");
        });
    }
    fn backups(&mut self, ui: &mut egui::Ui) {
        if !self.c.backup_enabled {
            self.not_configured(ui, "Backups");
            return;
        }
        let profile = self
            .catalog
            .profiles
            .iter()
            .find(|p| p.id == self.catalog.active)
            .unwrap()
            .clone();
        Self::heading(
            ui,
            "Backups",
            "Select folders to protect, inspect snapshots, and recover files.",
        );
        ui.horizontal_wrapped(|ui| {
            for (index, label) in [
                (2, "Saved backups"),
                (1, "Plans"),
                (3, "Maintenance"),
                (0, "Backup settings"),
            ] {
                ui.selectable_value(&mut self.backup_section, index, label);
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if crate::design::primary(ui, "Back up now…")
                    .on_hover_text("Review your source folders before starting a backup")
                    .clicked()
                {
                    self.backup_section = 0;
                }
            });
        });
        ui.separator();
        Self::card(ui, |ui| self.workbench.backup_access(ui, &profile));
        ui.add_space(8.);
        self.workbench.backup_progress(ui, &profile);
        if self.backup_section == 2 {
            Self::card(ui, |ui| self.workbench.restores(ui, &profile));
            return;
        }
        if self.backup_section == 1 {
            let selected: Vec<_> = self
                .folders
                .iter()
                .filter(|(_, s)| *s)
                .map(|(p, _)| p.clone())
                .collect();
            ui.horizontal_wrapped(|ui| {
                ui.label(format!(
                    "{} source folders selected for a new plan",
                    selected.len()
                ));
                if ui.button("Choose folders").clicked() {
                    self.backup_section = 0;
                }
            });
            ui.horizontal_wrapped(|ui| {
                ui.label(if self.startup_enabled {
                    "Vaultbox starts at login."
                } else {
                    "Vaultbox login startup is disabled."
                });
                if ui.button("Configure background startup").clicked() {
                    self.page = 6;
                }
            });
            self.workbench.plans(ui, &profile, &selected);
            return;
        }
        if self.backup_section == 0 {
            Self::card(ui, |ui| {
                ui.heading("Folders to protect");
                for (path, selected) in &mut self.folders {
                    ui.checkbox(selected, path.display().to_string());
                }
                if ui
                    .add_enabled(
                        !self.folder_picker.busy(),
                        egui::Button::new("Choose folder…"),
                    )
                    .clicked()
                {
                    self.folder_picker_target = Some(profile.clone());
                    self.folder_picker.open_folder(ui.ctx());
                }
                if self.folder_picker.busy() {
                    ui.label("Choose or cancel in the desktop folder picker.");
                }
                ui.horizontal_wrapped(|ui| {
                    ui.add(
                        egui::TextEdit::singleline(&mut self.new_folder)
                            .desired_width(300.)
                            .hint_text("/absolute/folder/path"),
                    );
                    if ui.button("Add folder").clicked() {
                        let p = PathBuf::from(self.new_folder.trim());
                        match add_backup_folder(&mut self.folders, p) {
                            Ok(()) => self.new_folder.clear(),
                            Err(error) => self.error = Some(error.to_string()),
                        }
                    }
                });
                ui.horizontal_wrapped(|ui| {
                    if ui.button("Back up selected folders").clicked() {
                        self.workbench.enqueue(
                            &profile,
                            crate::jobs::Task::Backup {
                                folders: self
                                    .folders
                                    .iter()
                                    .filter(|(_, s)| *s)
                                    .map(|(p, _)| p.clone())
                                    .collect(),
                                tag: None,
                            },
                        );
                    }
                    if ui.button("Save folder selection").clicked() {
                        let mut c = self.catalog.clone();
                        let p = c.profiles.iter_mut().find(|p| p.id == c.active).unwrap();
                        p.config.folders = self
                            .folders
                            .iter()
                            .filter(|(_, s)| *s)
                            .map(|(p, _)| p.clone())
                            .collect();
                        self.save_catalog(c);
                    }
                });
            });
            ui.add_space(10.);
            ui.collapsing("Excluded files and folders", |ui| self.exclusions(ui));
            ui.horizontal_wrapped(|ui| {
                if ui.button("Create or manage backup plans").clicked() {
                    self.backup_section = 1;
                }
                if ui.button("Browse saved backups").clicked() {
                    self.backup_section = 2;
                }
                if ui.button("View backup jobs").clicked() {
                    self.page = 8;
                }
            });
            return;
        }
        Self::card(ui, |ui| {
            ui.heading("Browse in your file manager");
            ui.label("For browsing inside Vaultbox, use Saved backups. No mount is needed.");
            ui.label("An optional read-only mount lets your file manager browse backups. It allows new backups, but must be unmounted before exclusive maintenance such as pruning.");
            ui.horizontal_wrapped(|ui| {
                if ui.button("List snapshots").clicked() {
                    self.start(Action::Snapshots);
                }
                if ui.button("Mount browser").clicked() {
                    self.start(Action::Mount);
                }
                if ui.button("Open latest").clicked() {
                    self.start(Action::Open(self.c.backup_mount.join("snapshots/latest")));
                }
                if ui.button("Unmount").clicked() {
                    self.start(Action::Unmount);
                }
            });
        });
        ui.add_space(12.);
        Self::card(ui, |ui| self.workbench.integrity_checks(ui, &profile));
        ui.add_space(12.);
        Self::card(ui, |ui| self.workbench.repository_stats(ui, &profile));
    }
    fn exclusions(&mut self, ui: &mut egui::Ui) {
        if !self.c.backup_enabled {
            self.not_configured(ui, "Backup exclusions");
            return;
        }
        Self::heading(
            ui,
            "Exclusions",
            "Keep unnecessary files out of future backups.",
        );
        ui.label(self.c.excludes.display().to_string());
        ui.add(
            egui::TextEdit::multiline(&mut self.excludes)
                .code_editor()
                .desired_width(f32::INFINITY)
                .desired_rows(12),
        );
        ui.horizontal_wrapped(|ui| {
            if ui.button("Save patterns").clicked() {
                self.save_pending = Some(self.excludes.clone());
                self.start(Action::Save(self.original.clone(), self.excludes.clone()));
            }
            if ui.button("Discard edits").clicked() {
                self.excludes.clone_from(&self.original);
            }
        });
        ui.separator();
        ui.heading("Change existing backup history");
        ui.label("Rewrite removes excluded files from snapshots. Prune permanently removes data that is no longer referenced. This cannot be undone.");
        if ui
            .add_enabled(
                self.original == self.excludes,
                egui::Button::new("Review rewrite and prune"),
            )
            .clicked()
        {
            self.cleanup = true;
            self.confirmation.clear();
        }
    }
    fn entry(&self, ui: &mut egui::Ui, e: &Entry) {
        crate::activity_ui::row(
            ui,
            ui.make_persistent_id(("action-entry", &e.provider_id, e.time, &e.action, &e.detail)),
            crate::activity_ui::Row {
                operation: &e.action,
                provider: &e.provider_name,
                status: &e.outcome,
                source: &e.source,
                time: e.time,
                seconds: Some(e.seconds),
            },
            |_, _| {},
            |ui| {
                if e.detail.is_empty() {
                    ui.label("No additional details were recorded for this action.");
                } else {
                    ui.add(egui::Label::new(&e.detail).wrap());
                    if ui.button("Copy details").clicked() {
                        ui.output_mut(|o| o.copied_text = e.detail.clone());
                    }
                }
            },
        );
    }
    fn activity_hub(&mut self, ui: &mut egui::Ui) {
        if self.activity_section < 3 {
            self.activity_section = match self.workbench.job_state_filter() {
                1 => 1,
                2 => 2,
                _ => 0,
            };
        }
        Self::heading(
            ui,
            "Activity",
            "Transfers, backups and actions across your storage.",
        );
        ui.horizontal_wrapped(|ui| {
            for (index, label) in ["All jobs", "Running", "Needs attention", "Action history"]
                .iter()
                .enumerate()
            {
                if ui
                    .selectable_value(&mut self.activity_section, index, *label)
                    .clicked()
                    && index < 3
                {
                    self.workbench.filter_jobs(index as u8);
                }
            }
        });
        ui.separator();
        if self.activity_section < 3 {
            let p = self
                .catalog
                .profiles
                .iter()
                .find(|p| p.id == self.catalog.active)
                .unwrap()
                .clone();
            self.workbench.jobs(ui, &p);
        } else {
            self.activity(ui);
        }
    }
    fn activity(&mut self, ui: &mut egui::Ui) {
        ui.horizontal_wrapped(|ui| {
            if ui.button("Reload history").clicked() {
                match history::load(&self.history_path) {
                    Ok(entries) => self.entries = entries,
                    Err(e) => self.error = Some(format!("Activity history: {e:#}")),
                }
            }
            ui.checkbox(&mut self.history_all, "All providers");
            egui::ComboBox::from_id_salt("result_filter")
                .selected_text(
                    ["All results", "Failed", "Succeeded", "Cancelled"][self.history_filter],
                )
                .show_ui(ui, |ui| {
                    for (i, label) in ["All results", "Failed", "Succeeded", "Cancelled"]
                        .iter()
                        .enumerate()
                    {
                        ui.selectable_value(&mut self.history_filter, i, *label);
                    }
                });
            egui::ComboBox::from_id_salt("source_filter")
                .selected_text(["All sources", "Manual", "Automatic"][self.history_source])
                .show_ui(ui, |ui| {
                    for (i, label) in ["All sources", "Manual", "Automatic"].iter().enumerate() {
                        ui.selectable_value(&mut self.history_source, i, *label);
                    }
                });
        });
        ui.label("The latest 500 actions are kept locally. Filter manual and automatic work separately. Routine status refreshes are not recorded.");
        let rows: Vec<_> = self
            .entries
            .iter()
            .rev()
            .filter(|e| {
                (self.history_all || e.provider_id == self.catalog.active)
                    && (self.history_filter == 0
                        || e.outcome
                            == ["", "Failed", "Succeeded", "Cancelled"][self.history_filter])
                    && (self.history_source == 0
                        || e.source == ["", "Manual", "Automatic"][self.history_source])
            })
            .cloned()
            .collect();
        if rows.is_empty() {
            ui.label("No actions match these filters.");
        }
        crate::activity_ui::table_header(ui);
        for (index, e) in rows.into_iter().enumerate() {
            ui.push_id(index, |ui| self.entry(ui, &e));
        }
    }
    fn security(&mut self, ui: &mut egui::Ui) {
        Self::heading(
            ui,
            "Connection & security",
            &format!("Protection and connection health for {}", self.c.name),
        );
        ui.horizontal(|ui| {
            if ui.button("Manage storage accounts").clicked() {
                self.page = 7;
            }
        });
        ui.add_space(8.);
        if self.c.backup_enabled {
            let profile = self
                .catalog
                .profiles
                .iter()
                .find(|p| p.id == self.catalog.active)
                .unwrap()
                .clone();
            self.workbench.backup_access(ui, &profile);
            ui.add_space(12.);
        }
        let checked = self.status.checked != 0;
        let failures =
            self.status.checks.iter().filter(|(ok, _)| !ok).count() + self.status.errors.len();
        let passed = self.status.checks.iter().filter(|(ok, _)| *ok).count();
        let accent = ui.visuals().hyperlink_color;
        egui::Frame::group(ui.style())
            .inner_margin(16.)
            .rounding(8.)
            .show(ui, |ui| {
                ui.set_min_width(ui.available_width());
                ui.horizontal_wrapped(|ui| {
                    security_icon(ui, SecuritySection::Issues, accent);
                    ui.vertical(|ui| {
                        ui.label(
                            RichText::new(if !checked {
                                "Ready to check your setup"
                            } else if failures > 0 {
                                "Your setup needs attention"
                            } else {
                                "Configuration checks passed"
                            })
                            .size(19.)
                            .strong(),
                        );
                        ui.label(
                            RichText::new(if checked {
                                format!("{passed} checks passed · {failures} issues to review")
                            } else {
                                "Run a check to inspect this connection and its configuration."
                                    .into()
                            })
                            .color(ui.visuals().weak_text_color()),
                        );
                    });
                });
                ui.add_space(6.);
                ui.horizontal_wrapped(|ui| {
                    if ui.button("Recheck connection").clicked() {
                        self.start(Action::Refresh);
                    }
                    if failures > 0 && ui.button(format!("Review {failures} issues")).clicked() {
                        self.security_detail = Some(SecuritySection::Issues);
                    }
                    if ui.button("Edit provider").clicked() {
                        let profile = self
                            .catalog
                            .profiles
                            .iter()
                            .find(|p| p.id == self.catalog.active)
                            .unwrap()
                            .clone();
                        self.edit(profile, false);
                    }
                    if ui
                        .add_enabled(checked, egui::Button::new("Copy diagnostics"))
                        .clicked()
                    {
                        let mut report = format!(
                            "Vaultbox connection report — {}\nChecked: {}\n",
                            self.c.name,
                            history::local_timestamp(self.status.checked)
                        );
                        if let Some(details) = &self.status.service_details {
                            report.push_str(&details.report());
                            report.push('\n');
                        }
                        for error in &self.status.errors {
                            report.push_str(&format!("ATTENTION: {error}\n"));
                        }
                        for (ok, text) in &self.status.checks {
                            report.push_str(&format!(
                                "{}: {text}\n",
                                if *ok { "PASS" } else { "ATTENTION" }
                            ));
                        }
                        ui.output_mut(|o| o.copied_text = report);
                    }
                    if checked {
                        ui.label(
                            RichText::new(format!(
                                "Checked {}",
                                history::local_timestamp(self.status.checked)
                            ))
                            .small()
                            .color(ui.visuals().weak_text_color()),
                        );
                    }
                });
            });
        ui.add_space(8.);
        let sections = [
            SecuritySection::Connection,
            SecuritySection::Vault,
            SecuritySection::Backups,
            SecuritySection::Tools,
        ];
        let columns = if ui.available_width() >= 620. { 2 } else { 1 };
        for row in sections.chunks(columns) {
            ui.columns(row.len(), |cols| {
                for (col, section) in cols.iter_mut().zip(row) {
                    let rows = self.security_rows(*section);
                    let enabled = match section {
                        SecuritySection::Vault => self.c.vault_enabled,
                        SecuritySection::Backups => self.c.backup_enabled,
                        _ => true,
                    };
                    let failed = rows.iter().filter(|(ok, _)| !ok).count();
                    let state = if !enabled {
                        "Not configured"
                    } else if !checked {
                        "Not checked"
                    } else if rows.is_empty() {
                        "Not available"
                    } else if failed > 0 {
                        "Needs attention"
                    } else {
                        "Checks passed"
                    };
                    let summary = match section {
                        SecuritySection::Connection => vec![
                            (
                                "Connection",
                                if self.c.capacity_source == CapacitySource::Ssh {
                                    "SSH / SFTP".into()
                                } else {
                                    "Cloud provider".into()
                                },
                            ),
                            (
                                "Account",
                                if self.c.capacity_source == CapacitySource::Ssh {
                                    self.c.ssh_alias.clone()
                                } else {
                                    self.c.quota_remote.clone()
                                },
                            ),
                        ],
                        SecuritySection::Vault => vec![
                            (
                                "Protection",
                                if enabled {
                                    "Rclone crypt configuration"
                                } else {
                                    "No encrypted drive connected"
                                }
                                .into(),
                            ),
                            (
                                "Drive",
                                if enabled {
                                    mount_label(self.status.vault)
                                } else {
                                    "Optional workflow"
                                }
                                .into(),
                            ),
                        ],
                        SecuritySection::Backups => vec![
                            (
                                "Protection",
                                if enabled {
                                    "Restic · AES-256-CTR + Poly1305-AES"
                                } else {
                                    "No backup repository connected"
                                }
                                .into(),
                            ),
                            (
                                "Password",
                                if !enabled {
                                    "Not configured"
                                } else if self.workbench.credentials.unlocked(&self.c.repository) {
                                    "Session unlocked · 15-minute idle timeout"
                                } else if self.workbench.credentials.remembered(&self.c.repository)
                                {
                                    "Desktop keyring configured"
                                } else if self.c.password_file.as_ref().is_some_and(|p| p.is_file())
                                {
                                    "Password file configured"
                                } else {
                                    "Prompt or existing environment"
                                }
                                .into(),
                            ),
                        ],
                        SecuritySection::Tools => vec![
                            (
                                "Required tools",
                                if checked {
                                    format!(
                                        "{} of {} found",
                                        rows.iter().filter(|(ok, _)| *ok).count(),
                                        rows.len()
                                    )
                                } else {
                                    "Waiting for a check".into()
                                },
                            ),
                            ("Scope", "This computer".into()),
                        ],
                        SecuritySection::Issues => Vec::new(),
                    };
                    if security_summary(
                        col,
                        *section,
                        state,
                        &summary,
                        failed > 0,
                        self.security_detail == Some(*section),
                    ) {
                        self.security_detail = if self.security_detail == Some(*section) {
                            None
                        } else {
                            Some(*section)
                        };
                    }
                }
            });
            ui.add_space(8.);
        }
        if let Some(section) = self.security_detail {
            ui.add_space(4.);
            egui::Frame::group(ui.style())
                .inner_margin(16.)
                .rounding(8.)
                .show(ui, |ui| {
                    ui.set_min_width(ui.available_width());
                    ui.horizontal(|ui| {
                        ui.strong(format!("{} · details", section.title()));
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if ui.small_button("Hide details").clicked() {
                                self.security_detail = None;
                            }
                        });
                    });
                    let rows = self.security_rows(section);
                    if rows.is_empty() {
                        ui.label("No checks to display for this section.");
                    }
                    egui::ScrollArea::vertical()
                        .id_salt(("security-details", section))
                        .max_height(220.)
                        .show(ui, |ui| {
                            for (i, (ok, text)) in rows.iter().enumerate() {
                                if i > 0 {
                                    ui.separator();
                                }
                                ui.horizontal_top(|ui| {
                                    let color = if *ok {
                                        ui.visuals().weak_text_color()
                                    } else {
                                        ui.visuals().warn_fg_color
                                    };
                                    ui.allocate_ui_with_layout(
                                        egui::vec2(88., 20.),
                                        egui::Layout::top_down(egui::Align::LEFT),
                                        |ui| {
                                            ui.colored_label(
                                                color,
                                                RichText::new(if *ok {
                                                    "PASSED"
                                                } else {
                                                    "ATTENTION"
                                                })
                                                .small()
                                                .strong(),
                                            );
                                        },
                                    );
                                    ui.add(egui::Label::new(text).wrap());
                                });
                            }
                        });
                });
        }
        ui.add_space(10.);
        ui.label(RichText::new("These checks inspect connection and configuration—not recoverability. Keep encryption secrets in a separate password manager and test your restores.").small().color(ui.visuals().weak_text_color()));
    }
    fn security_rows(&self, section: SecuritySection) -> Vec<(bool, String)> {
        match section {
            SecuritySection::Issues => self
                .status
                .errors
                .iter()
                .map(|s| (false, s.clone()))
                .chain(self.status.checks.iter().filter(|(ok, _)| !ok).cloned())
                .collect(),
            SecuritySection::Connection => {
                let mut rows =
                    self.status.checks[self.status.tools_end..self.status.identity_end].to_vec();
                if self.status.capacity.is_some() {
                    rows.insert(
                        0,
                        (
                            true,
                            "The provider responded successfully to the capacity request.".into(),
                        ),
                    );
                }
                rows.extend(self.status.errors.iter().map(|s| (false, s.clone())));
                rows
            }
            SecuritySection::Vault => {
                self.status.checks[self.status.identity_end..self.status.vault_end].to_vec()
            }
            SecuritySection::Backups => self.status.checks[self.status.vault_end..].to_vec(),
            SecuritySection::Tools => self.status.checks[..self.status.tools_end].to_vec(),
        }
    }
    fn about(&self, ui: &mut egui::Ui) {
        const REPOSITORY: &str = "https://github.com/davidkodar/vaultbox";
        Self::card(ui, |ui| {
            ui.heading("Vaultbox");
            ui.label("Private storage, in one place.");
            ui.weak(format!(
                "Version {} · Linux · {}",
                env!("CARGO_PKG_VERSION"),
                std::env::consts::ARCH
            ));
            ui.label("A native desktop app for managing storage providers, encrypted drives and versioned backups.");
            ui.horizontal_wrapped(|ui| {
                ui.label("Created and maintained by");
                ui.hyperlink_to("David Bolin", "https://github.com/davidkodar");
            });
            if ui.button("Copy app information").clicked() {
                ui.output_mut(|o| {
                    o.copied_text = format!(
                        "Vaultbox {}\nPlatform: Linux ({})\nProject: {}\nLicense: MIT",
                        env!("CARGO_PKG_VERSION"),
                        std::env::consts::ARCH,
                        REPOSITORY
                    )
                });
            }
        });
        ui.add_space(8.);
        Self::card(ui, |ui| {
            ui.heading("Project & updates");
            ui.label("Get the source, installation instructions and project updates on GitHub.");
            ui.horizontal_wrapped(|ui| {
                ui.hyperlink_to("GitHub repository", REPOSITORY);
                ui.hyperlink_to("Development updates", format!("{REPOSITORY}/commits/main"));
                ui.hyperlink_to("Releases & release notes", format!("{REPOSITORY}/releases"));
                ui.hyperlink_to(
                    "Installation guide",
                    format!("{REPOSITORY}/blob/main/docs/INSTALLATION.md"),
                );
                ui.hyperlink_to("Report an issue", format!("{REPOSITORY}/issues"));
            });
            ui.small("The repository is currently private. These project links require a GitHub account with access. Updates are installed manually.");
        });
        ui.add_space(8.);
        Self::card(ui, |ui| {
            ui.heading("Credits & license");
            ui.label("Vaultbox builds on the work of these open-source communities:");
            for (role, projects) in [
                (
                    "Application",
                    vec![
                        ("Rust", "https://www.rust-lang.org/"),
                        ("egui / eframe", "https://github.com/emilk/egui"),
                        ("winit", "https://github.com/rust-windowing/winit"),
                        ("glutin", "https://github.com/rust-windowing/glutin"),
                    ],
                ),
                (
                    "Storage & backups",
                    vec![
                        ("rclone", "https://rclone.org/"),
                        ("restic", "https://restic.net/"),
                        ("OpenSSH", "https://www.openssh.com/"),
                        ("FUSE", "https://github.com/libfuse/libfuse"),
                    ],
                ),
                (
                    "Desktop integration",
                    vec![
                        ("ashpd", "https://github.com/bilelmoussaoui/ashpd"),
                        ("ksni", "https://github.com/iovxw/ksni"),
                    ],
                ),
            ] {
                ui.horizontal_wrapped(|ui| {
                    ui.strong(role);
                    for (name, url) in projects {
                        ui.hyperlink_to(name, url);
                    }
                });
            }
            ui.separator();
            ui.label("Vaultbox is licensed under the MIT License. Copyright © 2026 David Bolin.");
            ui.small("Third-party projects retain their own copyrights and licenses.");
            ui.collapsing("Read the Vaultbox license", |ui| {
                ui.add(egui::Label::new(include_str!("../LICENSE")).wrap());
            });
        });
    }
    fn settings_page(&mut self, ui: &mut egui::Ui) {
        Self::heading(
            ui,
            "Settings",
            "Preferences for this installation of Vaultbox.",
        );
        ui.horizontal_wrapped(|ui| {
            for (index, label) in [
                "General",
                "Appearance",
                "Background",
                "Notifications",
                "About",
            ]
            .iter()
            .enumerate()
            {
                ui.selectable_value(&mut self.settings_section, index, *label);
            }
        });
        ui.separator();
        ui.add_space(12.);
        if self.settings_section == 4 {
            self.about(ui);
            return;
        }
        if self.settings_section == 1 {
            Self::card(ui, |ui| {
                ui.heading("Appearance");
                egui::ComboBox::from_id_salt("appearance")
                    .selected_text(appearance_name(self.settings.appearance))
                    .show_ui(ui, |ui| {
                        for a in [
                            Appearance::Automatic,
                            Appearance::System,
                            Appearance::Light,
                            Appearance::Dark,
                        ] {
                            ui.selectable_value(
                                &mut self.settings.appearance,
                                a,
                                appearance_name(a),
                            );
                        }
                    });
                ui.label(format!("Currently using: {}", self.theme.source));
                ui.add_space(12.);
                ui.strong("Interface size");
                ui.label("Scale text, icons and controls together. This is in addition to your desktop's display scaling.");
                let mut percent = (self.settings.text_scale * 100.).round();
                if ui
                    .add(
                        egui::Slider::new(&mut percent, 50.0..=400.0)
                            .step_by(5.)
                            .suffix("%")
                            .text("UI scale"),
                    )
                    .changed()
                {
                    self.settings.text_scale = percent / 100.;
                }
                ui.horizontal_wrapped(|ui| {
                    for (label, value) in [
                        ("0.5×", 0.5),
                        ("0.8×", 0.8),
                        ("1×", 1.0),
                        ("1.25×", 1.25),
                        ("1.6×", 1.6),
                        ("2×", 2.0),
                        ("3×", 3.0),
                        ("4×", 4.0),
                    ] {
                        if ui.button(label).clicked() {
                            self.settings.text_scale = value;
                        }
                    }
                });
                ui.small("Preview changes immediately. Ctrl+0 resets to 1×. Save settings remembers the size; Discard changes restores the saved size.");
                ui.add_space(12.);
                ui.strong("Background transparency");
                ui.add_enabled_ui(self.transparency_supported, |ui| {
                    let mut opacity = self.settings.background_opacity * 100.;
                    if ui
                        .add(
                            egui::Slider::new(&mut opacity, 70.0..=100.0)
                                .step_by(1.)
                                .suffix("%")
                                .text("Background opacity"),
                        )
                        .changed()
                    {
                        self.settings.background_opacity = opacity / 100.;
                    }
                    if ui.button("Opaque background").clicked() {
                        self.settings.background_opacity = 1.;
                    }
                });
                if !self.transparency_supported {
                    ui.small(
                        "This display configuration does not support a transparent window surface.",
                    );
                }
                ui.small("100% is opaque. Text, cards and dialogs stay solid. Wallpaper visibility and blur depend on your desktop compositor; desktop window-opacity rules also apply.");
                ui.label("Automatic follows the active Omarchy palette. Other desktops use the appearance portal or window-system light/dark preference; arbitrary GTK/Qt widget themes are not reproduced.");
            });
        }
        if self.settings_section == 2 {
            Self::card(ui, |ui| {
                ui.heading("Background");
                ui.horizontal_wrapped(|ui| {
                    ui.strong(if self.startup_enabled {
                        "Login startup: enabled"
                    } else {
                        "Login startup: disabled"
                    });
                    if ui
                        .add_enabled(
                            self.startup_error.is_none(),
                            egui::Button::new(if self.startup_enabled {
                                "Disable login startup"
                            } else {
                                "Enable login startup"
                            }),
                        )
                        .clicked()
                        && let Some(setup) = self.startup.clone()
                    {
                        self.start(Action::Startup(
                            Box::new(setup),
                            !self.startup_enabled,
                            self.startup_revision.clone(),
                        ));
                    }
                    if ui.button("Refresh startup status").clicked() {
                        self.refresh_startup();
                    }
                });
                ui.small("Starts Vaultbox without a window after you sign in. Takes effect immediately; other preferences use Save settings.");
                if let Some(error) = &self.startup_error {
                    ui.colored_label(ui.visuals().error_fg_color, error);
                }

                ui.label(
                    "Closing the window asks whether to quit or keep running in the background.",
                );
                ui.checkbox(
                    &mut self.schedules_paused,
                    "Pause scheduled backups for this session",
                );
                ui.label("Reopen using the tray icon or launcher. Quit Vaultbox explicitly to stop the resident app. Existing transfers continue while schedules are paused.");
                if let Some(error) = self.host.as_ref().and_then(|h| h.tray_error.as_ref()) {
                    ui.colored_label(ui.visuals().warn_fg_color, error);
                }
                if ui.button("Quit Vaultbox…").clicked() {
                    self.quit = true;
                }
            });
        }
        if self.settings_section == 3 {
            Self::card(ui, |ui| {
                ui.heading("Notifications");
                ui.checkbox(
                    &mut self.settings.notifications,
                    "Desktop notifications when storage jobs finish",
                );
                ui.small("Notifications show the provider and operation, without paths or error details. Requires notify-send and a desktop notification service.");
            });
        }
        if self.settings_section == 0 {
            Self::card(ui, |ui| {
                ui.heading("Storage display");
                ui.radio_value(
                    &mut self.settings.binary_units,
                    false,
                    "Decimal · GB / TB (1 GB = 1,000,000,000 bytes)",
                );
                ui.radio_value(
                    &mut self.settings.binary_units,
                    true,
                    "Binary · GiB / TiB (1 GiB = 1,073,741,824 bytes)",
                );
                ui.add(
                    egui::Slider::new(&mut self.settings.refresh_seconds, 15..=3600)
                        .text("Refresh interval in seconds")
                        .logarithmic(true),
                );
            });
            Self::card(ui, |ui| {
                ui.heading("Opening files");
                let selected = match self.settings.file_manager.as_str() {
                    "system" => "System default file manager".to_owned(),
                    "yazi" => "Yazi in a terminal".to_owned(),
                    value => self
                        .file_managers
                        .iter()
                        .find(|app| format!("desktop:{}", app.id) == value)
                        .map(|app| app.name.clone())
                        .unwrap_or_else(|| value.to_owned()),
                };
                egui::ComboBox::from_id_salt("preferred-file-manager")
                    .selected_text(selected)
                    .width(280.)
                    .show_ui(ui, |ui| {
                        ui.selectable_value(
                            &mut self.settings.file_manager,
                            "system".into(),
                            "System default file manager",
                        );
                        for app in &self.file_managers {
                            ui.selectable_value(
                                &mut self.settings.file_manager,
                                format!("desktop:{}", app.id),
                                &app.name,
                            );
                        }
                        ui.selectable_value(
                            &mut self.settings.file_manager,
                            "yazi".into(),
                            "Yazi in a terminal",
                        );
                    });
                if self.settings.file_manager == "nautilus" {
                    ui.label("Saved legacy preference: Nautilus. Select System default or an installed app above to change it.");
                }
                ui.label("System default follows your desktop's folder association. An explicit selection applies only to Vaultbox.");
                if ui.button("Refresh installed file managers").clicked() {
                    self.file_managers = vaultbox::file_manager::installed();
                }
            });
        }
        ui.add_space(18.);
        ui.horizontal_wrapped(|ui| {
            if ui
                .add_enabled_ui(
                    !self.legacy_permit.is_some() && !self.workbench.active(),
                    |ui| crate::design::primary(ui, "Save settings"),
                )
                .inner
                .clicked()
            {
                let mut catalog = self.catalog.clone();
                catalog.settings = self.settings.clone();
                self.save_catalog(catalog);
            }
            if ui.button("Discard changes").clicked() {
                self.settings = self.catalog.settings.clone();
            }
        });
        ui.weak("Save settings to keep your preferences. Appearance previews immediately.");
        if self.workbench.active() {
            ui.small("You can adjust appearance now. Save becomes available when the current storage jobs finish.");
        }
        ui.collapsing("Local configuration and privacy", |ui| {
            ui.label(format!("Settings: {}", self.path.display()));
            ui.label(format!(
                "Private local activity: {}",
                self.history_path.display()
            ));
        });
    }
    fn providers(&mut self, ui: &mut egui::Ui) {
        Self::heading(
            ui,
            "Storage providers",
            "Manage connections to existing encrypted drives and backup repositories.",
        );
        ui.label("Use guided setup to connect a new account, or import an existing setup. Encryption and restic backup provisioning are separate from connecting a storage account.");
        ui.horizontal_wrapped(|ui| {
            if ui.button("Add storage provider").clicked() {
                self.new_provider();
            }
            if ui.button("Import existing setup").clicked() {
                self.import_provider();
            }
        });
        ui.horizontal_wrapped(|ui| {
            if ui.button("Check account capabilities").clicked() {
                self.account_types = None;
                self.start(Action::AccountTypes);
            }
            ui.small("Inspects local rclone provider types without exposing credentials. Recheck after changing accounts.");
        });
        for p in self.catalog.profiles.clone() {
            Self::card(ui, |ui| {
                ui.heading(&p.config.name);
                ui.label(format!(
                    "{} · {}",
                    if p.id == self.catalog.active {
                        "Selected"
                    } else {
                        "Available profile"
                    },
                    if p.config.vault_enabled {
                        &p.config.vault_remote
                    } else {
                        &p.config.quota_remote
                    }
                ));
                ui.horizontal_wrapped(|ui| {
                    if ui.button("Set up encryption…").clicked() {
                        match crate::provision::Wizard::new(p.clone()) {
                            Ok(w) => self.provision = Some(w),
                            Err(e) => self.error = Some(e.to_string()),
                        }
                    }
                    if ui.button("Edit connection").clicked() {
                        self.edit(p.clone(), false);
                    }
                    if p.id != self.catalog.active && ui.button("Use this provider").clicked() {
                        let mut catalog = self.catalog.clone();
                        catalog.active = p.id.clone();
                        self.save_catalog(catalog);
                    }
                    let remote = p.config.quota_remote.split(':').next().unwrap_or("");
                    let kind = self.account_types.as_ref().and_then(|types| types.get(remote));
                    let supported = kind.is_some_and(|kind| crate::account::renewal_supported(kind));
                    let explanation = match kind {
                        Some(kind) if supported => format!("Renew the configured {kind} account in private staging."),
                        Some(kind) => format!("Guided renewal is not available for {kind}. Manage credentials with that provider's rclone configuration."),
                        None => "Check account capabilities first. This requires a named account in an unencrypted rclone configuration.".into(),
                    };
                    if ui.add_enabled(supported, egui::Button::new("Renew cloud sign-in…"))
                        .on_disabled_hover_text(explanation.clone())
                        .on_hover_text(explanation).clicked() {
                        let mut wizard = crate::onboarding::Wizard::new(
                            p.config.quota_remote.split(':').next().unwrap_or("").into(),
                        );
                        wizard.audit = Some(crate::onboarding::Audit {
                            path: self.history_path.clone(),
                            provider_id: p.id.clone(),
                        });
                        wizard.name = p.config.name.clone();
                        wizard.renewal = true;
                        self.wizard = Some(wizard);
                    }
                    if p.id != self.catalog.active && ui.button("Remove profile").clicked() {
                        self.remove = Some(p.id.clone());
                    }
                });
            });
        }
    }
    fn edit_selected(&mut self) {
        if self.legacy_permit.is_some()
            || self.workbench.active()
            || self.editor.is_some()
            || self.wizard.is_some()
            || self.provision.is_some()
            || self.mount_setup.is_some()
        {
            return;
        }
        if let Some(profile) = self
            .catalog
            .profiles
            .iter()
            .find(|p| p.id == self.catalog.active)
            .cloned()
        {
            self.edit(profile, false);
            self.page = 7;
        }
    }
    fn edit(&mut self, p: Profile, new: bool) {
        self.editor = Some(Editor {
            section: 0,
            password_file: p
                .config
                .password_file
                .as_ref()
                .map(|p| p.display().to_string())
                .unwrap_or_default(),
            folders: p
                .config
                .folders
                .iter()
                .map(|p| p.display().to_string())
                .collect::<Vec<_>>()
                .join("\n"),
            profile: p,
            new,
        });
    }
    fn new_provider(&mut self) {
        if self.excludes != self.original {
            self.error =
                Some("Save or discard your exclusion edits before adding a provider.".into());
            return;
        }
        let id = format!("provider-{}", crate::jobs::id());
        let mut wizard = crate::onboarding::Wizard::new(format!("vaultbox-{id}"));
        wizard.audit = Some(crate::onboarding::Audit {
            path: self.history_path.clone(),
            provider_id: id,
        });
        self.wizard = Some(wizard);
    }
    fn import_provider(&mut self) {
        let id = self.catalog.next_id();
        let home = PathBuf::from(std::env::var_os("HOME").unwrap_or_default());
        let mut c = Config::defaults(&home);
        c.name = "New storage provider".into();
        c.vault_enabled = false;
        c.backup_enabled = false;
        c.ssh_alias = String::new();
        c.vault_remote = String::new();
        c.quota_remote = String::new();
        c.repository = String::new();
        c.vault_mount = home.join("mnt").join(&id).join("vault");
        c.backup_mount = home.join("mnt").join(&id).join("snapshots");
        c.vault_service = format!("vaultbox-{id}.service");
        c.password_file = None;
        self.edit(Profile { id, config: c }, true);
    }
    fn modals(&mut self, ctx: &egui::Context) {
        if let Some(mut editor) = self.editor.take() {
            let mut keep = true;
            crate::dialog::window(if editor.new {"Connect existing storage"}else{"Connection settings"})
                .collapsible(false).default_width(680.).anchor(egui::Align2::CENTER_CENTER,[0.,0.]).show(ctx,|ui| {
                ui.strong(&editor.profile.config.name);
                ui.label("Connection details stay separate from live-drive and backup settings.");
                ui.add_space(8.);
                ui.horizontal_wrapped(|ui| {
                    for (i,label) in ["Connection","Live drive","Backups"].iter().enumerate() {
                        ui.selectable_value(&mut editor.section,i,*label);
                    }
                });
                ui.separator();
                egui::ScrollArea::vertical().id_salt(("connection-editor",editor.section)).max_height(430.).show(ui,|ui| {
                    let c=&mut editor.profile.config;
                    match editor.section {
                        0=>{
                            ui.heading("Account connection");
                            field(ui,"Display name",&mut c.name);
                            ui.add_space(8.);
                            field(ui,"Provider remote",&mut c.quota_remote);
                            ui.small("Existing rclone account, for example my-drive:. This is also the underlying account for an encrypted drive.");
                            ui.add_space(12.);
                            ui.strong("Storage capacity");
                            ui.horizontal_wrapped(|ui| {
                                ui.selectable_value(&mut c.capacity_source,CapacitySource::Rclone,"Provider API");
                                ui.selectable_value(&mut c.capacity_source,CapacitySource::Ssh,"SSH quota");
                            });
                            if c.capacity_source==CapacitySource::Ssh {
                                field(ui,"SSH configuration alias",&mut c.ssh_alias);
                                ui.small("An existing ~/.ssh/config host, such as hetzner-box. SSH keys and host verification remain managed by your SSH configuration.");
                            }else{ui.small("Uses the provider's quota API. Providers without quota support report capacity as unavailable.");}
                            ui.add_space(12.);
                            ui.label("Passwords and OAuth tokens are not stored in this form. Use guided account setup or Renew cloud sign-in to manage authorization.");
                        }
                        1=>{
                            ui.heading("Encrypted live drive");
                            ui.checkbox(&mut c.vault_enabled,"Enable this workflow");
                            ui.add_enabled_ui(c.vault_enabled,|ui| {
                                field(ui,"Encrypted rclone remote",&mut c.vault_remote);
                                ui.small("An existing crypt remote, for example my-vault:. Enabling this setting does not encrypt existing files.");
                                ui.add_space(10.);
                                path_field(ui,"Local mount folder",&mut c.vault_mount);
                                field(ui,"User mount service",&mut c.vault_service);
                                ui.small("Use an existing systemd user service or choose a new name ending in .service. After saving, create a missing service from Files.");
                            });
                        }
                        _=>{
                            ui.heading("Versioned backups");
                            ui.checkbox(&mut c.backup_enabled,"Enable this workflow");
                            ui.add_enabled_ui(c.backup_enabled,|ui| {
                                field(ui,"Existing restic repository",&mut c.repository);
                                ui.small("For Hetzner, use a relative path such as sftp:hetzner-box:backups/restic-repo.");
                                field(ui,"Password file (optional)",&mut editor.password_file);
                                ui.small("Leave blank to prompt when needed. Scheduled backups require an available password file.");
                                ui.add_space(10.);
                                ui.strong("Default folders");
                                ui.label("One absolute local path per line");
                                ui.add(egui::TextEdit::multiline(&mut editor.folders).desired_rows(3).desired_width(f32::INFINITY));
                                ui.collapsing("Exclusions and snapshot browsing",|ui| {
                                    path_field(ui,"Exclusions file",&mut c.excludes);
                                    path_field(ui,"Read-only snapshot mount folder",&mut c.backup_mount);
                                });
                            });
                        }
                    }
                });
                ui.separator();
                if let Some(error)=&self.error {ui.colored_label(ui.visuals().error_fg_color,error);}
                ui.horizontal_wrapped(|ui| {
                    if ui.add_enabled(!self.legacy_permit.is_some(),egui::Button::new(if editor.new{"Save and select provider"}else{"Save changes"})).clicked(){
                        let mut p=editor.profile.clone();
                        p.config.password_file=if editor.password_file.trim().is_empty(){None}else{Some(PathBuf::from(editor.password_file.trim()))};
                        p.config.folders=editor.folders.lines().filter(|s|!s.trim().is_empty()).map(|s|PathBuf::from(s.trim())).collect();
                        let mut catalog=self.catalog.clone();
                        if editor.new{catalog.active=p.id.clone();catalog.profiles.push(p);}else{let id=p.id.clone();*catalog.profiles.iter_mut().find(|v|v.id==id).unwrap()=p;}
                        match catalog.validate(){Ok(())=>self.save_catalog(catalog),Err(e)=>self.error=Some(format!("Provider configuration: {e:#}"))}
                    }
                    if ui.add_enabled(!self.legacy_permit.is_some(),egui::Button::new("Cancel")).clicked(){keep=false;}
                    ui.small("All sections are saved together.");
                });
            });
            if keep {
                self.editor = Some(editor);
            }
        }
        if let Some(id) = self.remove.clone() {
            let plans = self.workbench.provider_plan_names(&id);
            crate::dialog::window("Remove provider profile?").collapsible(false)
                .anchor(egui::Align2::CENTER_CENTER, [0., 0.]).show(ctx, |ui| {
                    if let Some(profile) = self.catalog.profiles.iter().find(|p| p.id == id) {
                        ui.heading(&profile.config.name);
                    }
                    ui.label("Only Vaultbox's profile is removed. Remote files, snapshots, encryption credentials, mount services, and action history are kept.");
                    if !plans.is_empty() {
                        ui.label("Remove these backup plans from Backups > Plans first. Removing a plan keeps its stored snapshots.");
                        for name in &plans { ui.label(name); }
                        if ui.button("Review backup plans").clicked() {
                            let mut catalog = self.catalog.clone();
                            catalog.active = id.clone();
                            self.save_catalog(catalog);
                            self.page = 2;
                            self.backup_section = 1;
                            self.remove = None;
                        }
                    }
                    ui.horizontal(|ui| {
                        if ui.add_enabled(plans.is_empty() && !self.legacy_permit.is_some() && !self.workbench.active(),
                            egui::Button::new("Remove profile")).clicked() {
                            match self.workbench.check_provider_removal(&id) {
                                Ok(()) => {
                                    let mut catalog = self.catalog.clone();
                                    catalog.profiles.retain(|p| p.id != id);
                                    self.save_catalog(catalog);
                                    self.remove = None;
                                }
                                Err(error) => self.error = Some(format!("Cannot remove provider: {error:#}")),
                            }
                        }
                        if ui.button("Cancel").clicked() { self.remove = None; }
                    });
                });
        }
        if !self.quit
            && let Some(action) = self.pending.as_ref()
        {
            let request = format!("{}:{}", self.c.repository, action.label());
            match self.password_prompt.show(
                ctx,
                &request,
                &self.c.name,
                &self.c.repository,
                action.label(),
                &mut self.password,
            ) {
                crate::password_prompt::Decision::Submit => {
                    let action = self.pending.take().unwrap();
                    self.workbench.credentials.allow_unlock(&self.c.repository);
                    let password = std::mem::take(&mut self.password);
                    self.send(action, password, false);
                }
                crate::password_prompt::Decision::Cancel => {
                    self.pending = None;
                }
                crate::password_prompt::Decision::Pending => {}
            }
        }
        if self.cleanup {
            crate::dialog::window("Permanently change backup history").collapsible(false).anchor(egui::Align2::CENTER_CENTER,[0.,0.]).show(ctx,|ui|{ui.strong(&self.c.name);ui.label(&self.c.repository);ui.label("These saved patterns will be removed from existing snapshots. Originals are forgotten; unreferenced data is pruned.");egui::ScrollArea::vertical().max_height(140.).show(ui,|ui|{ui.monospace(&self.original);});ui.label("Type REWRITE AND PRUNE to confirm");ui.text_edit_singleline(&mut self.confirmation);ui.horizontal(|ui|{if ui.add_enabled(self.confirmation=="REWRITE AND PRUNE",egui::Button::new("Rewrite and prune")).clicked(){self.cleanup=false;self.start(Action::Cleanup);}
if ui.button("Cancel").clicked(){self.cleanup=false;}});});
        }
        if self.quit {
            crate::dialog::window("Close Vaultbox?")
                .collapsible(false)
                .resizable(false)
                .default_width(520.)
                .show(ctx, |ui| {
                    let running = self.legacy_permit.is_some() || self.workbench.running() || self.setup_running();
                    if self.execution.stopping() {
                        ui.heading("Stopping safely…");
                        ui.spinner();
                        ui.label("Waiting for the operation to stop and its result to be saved before closing Vaultbox.");
                        if ui.button("Keep Vaultbox open").clicked() {
                            self.execution.keep_open();
                            self.quit = false;
                        }
                        ui.small("Cancellation already requested will still finish.");
                        return;
                    }
                    let backup = self.workbench.running_backup();
                    ui.heading(if backup { "A backup is running" } else if running { "Work is still running" } else { "Quit or keep running?" });
                    if running { ui.label(self.workbench.status()); }
                    ui.label("Keep running in background to continue jobs and schedules. Reopen Vaultbox from the launcher or tray. The computer must remain on and your session active.");
                    ui.label("Quitting stops Vaultbox schedules and cancels queued jobs and password requests. Unsaved edits are discarded. Existing saved backups are kept.");
                    if running {
                        ui.label("Cancelling the current backup may leave it without a completed snapshot. You can run a new backup later; this is not a pause/resume operation.");
                    }
                    ui.horizontal_wrapped(|ui| {
                        if ui.add_enabled(self.host.is_some(), egui::Button::new("Keep running in background")).clicked() {
                            self.quit = false;
                            self.hidden = true;
                        }
                        let label = if backup { "Cancel backup and quit" } else if running { "Cancel jobs and quit" } else { "Quit Vaultbox" };
                        if ui.add_enabled(!self.setup_running(), egui::Button::new(label)).clicked() {
                            self.execution.stop();

                        }
                        if ui.button("Keep Vaultbox open").clicked() { self.quit = false; }
                    });
                    if self.setup_running() { ui.small("Finish or cancel account setup before quitting."); }
                });
        }
    }
}
fn field(ui: &mut egui::Ui, label: &str, value: &mut String) {
    ui.label(label);
    ui.add(egui::TextEdit::singleline(value).desired_width(f32::INFINITY));
}
// Keep account identity, authentication and server trust visually distinct.
fn provider_connection_fields(ui: &mut egui::Ui, wizard: &mut crate::onboarding::Wizard) {
    ui.add_space(8.);
    egui::Frame::group(ui.style()).show(ui, |ui| {
        ui.strong("Account");
        ui.columns(2, |columns| {
            field(&mut columns[0], "Display name", &mut wizard.name);
            field(&mut columns[1], "Connection ID", &mut wizard.remote);
        });
        ui.small("The name appears in your sidebar. The connection ID must be unique.");
    });
    if crate::onboarding::PROVIDERS[wizard.provider].backend != "sftp" {
        return;
    }
    ui.add_space(6.);
    egui::Frame::group(ui.style()).show(ui, |ui| {
        ui.strong("Server");
        ui.columns(2, |columns| {
            field(&mut columns[0], "Server hostname", &mut wizard.host);
            field(&mut columns[1], "SSH port", &mut wizard.port);
        });
        ui.columns(2, |columns| {
            field(&mut columns[0], "Username", &mut wizard.user);
            field(
                &mut columns[1],
                "Existing private key path",
                &mut wizard.key_file,
            );
        });
        ui.small("Your private key stays on this computer. Use an existing SSH key.");
    });
    ui.add_space(6.);
    egui::Frame::group(ui.style()).show(ui, |ui| {
        ui.strong("Server identity");
        ui.label("Verified server public key");
        ui.add(egui::TextEdit::singleline(&mut wizard.host_key)
            .hint_text("ssh-ed25519 AAAA…")
            .desired_width(f32::INFINITY));
        ui.small("Paste the full public key from a trusted provider source. A fingerprint or an unverified scan is not enough.");
    });
}

fn path_field(ui: &mut egui::Ui, label: &str, path: &mut PathBuf) {
    let mut text = path.display().to_string();
    ui.label(label);
    if ui
        .add(egui::TextEdit::singleline(&mut text).desired_width(f32::INFINITY))
        .changed()
    {
        *path = PathBuf::from(text);
    }
}
fn appearance_name(a: Appearance) -> &'static str {
    match a {
        Appearance::Automatic => "Automatic · Omarchy or system",
        Appearance::System => "System light / dark",
        Appearance::Light => "Light",
        Appearance::Dark => "Dark",
    }
}
fn mount_label(m: Option<bool>) -> &'static str {
    match m {
        Some(true) => "Mounted",
        Some(false) => "Not mounted",
        None => "Mount status unavailable",
    }
}
impl Gui {
    fn has_open_setup(&self) -> bool {
        self.workbench.has_drafts()
            || self.editor.is_some()
            || self.wizard.is_some()
            || self.provision.is_some()
            || self.mount_setup.is_some()
    }
    fn setup_running(&self) -> bool {
        self.wizard.as_ref().is_some_and(|wizard| wizard.busy)
    }
    pub(crate) fn poll(&mut self, ctx: &egui::Context) {
        if let Some(rx) = &self.status_refresh {
            match rx.try_recv() {
                Ok((provider, config, result)) => {
                    self.status_refresh = None;
                    if provider == self.catalog.active
                        && config == self.c
                        && !self.status_cancel.load(Ordering::Relaxed)
                    {
                        self.status = result;
                    } else {
                        // A response belongs to the configuration that requested it.
                        self.refresh_status();
                    }
                }
                Err(mpsc::TryRecvError::Disconnected) => {
                    self.status_refresh = None;
                    self.error =
                        Some("The status worker stopped. Select Refresh now to retry.".into());
                }
                Err(mpsc::TryRecvError::Empty) => {}
            }
        }
        if let Some(result) = self.folder_picker.poll() {
            let target = self.folder_picker_target.take();
            match result {
                Ok(Some(path)) => {
                    if target
                        .as_ref()
                        .is_some_and(|p| p.id == self.catalog.active && p.config == self.c)
                    {
                        if let Err(error) = add_backup_folder(&mut self.folders, path) {
                            self.error = Some(error.to_string());
                        }
                    } else {
                        self.error = Some("The provider changed while the folder picker was open. Choose the folder again for the intended provider.".into());
                    }
                }
                Ok(None) => {}
                Err(error) => self.error = Some(error),
            }
        }

        // Setup workers must complete and deliver audit events even without a window.
        if let Some(wizard) = &mut self.wizard {
            wizard.poll();
            self.entries.append(&mut wizard.completed);
            if let Some(error) = wizard.history_error.take() {
                self.error = Some(error);
            }
        }
        let commands = self.host.as_ref().map(|h| h.commands()).unwrap_or_default();
        for command in commands {
            match command {
                crate::background::Control::Hide => {
                    self.hidden = true;
                    ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                }
                crate::background::Control::Open(page) => {
                    self.hidden = false;
                    self.page = match page.as_str() {
                        "jobs" => 8,
                        "settings" => 6,
                        "providers" => 7,
                        "backups" | "plans" | "restore" | "maintenance" => 2,
                        "files" => 1,
                        "security" => 5,
                        "activity" => 4,
                        _ => self.page,
                    };
                    match page.as_str() {
                        "backups" => self.backup_section = 2,
                        "plans" => self.backup_section = 1,
                        "restore" => self.backup_section = 2,
                        "maintenance" => self.backup_section = 3,
                        _ => {}
                    }
                    if page == "edit-provider" {
                        self.edit_selected();
                    }
                    if page == "add-provider" {
                        self.new_provider();
                    }
                    ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
                }
                crate::background::Control::TogglePause => {
                    self.schedules_paused = !self.schedules_paused
                }
                crate::background::Control::Pause(value) => self.schedules_paused = value,
                crate::background::Control::Quit => {
                    self.quit = true;
                    if !self.legacy_permit.is_some()
                        && !self.workbench.active()
                        && self.excludes == self.original
                        && self.settings == self.catalog.settings
                        && !self.has_open_setup()
                        && self.pending.is_none()
                    {
                        self.send(Action::Shutdown, String::new(), false);
                    } else {
                        self.hidden = false;
                        ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
                    }
                }
            }
        }
        self.workbench.schedule(
            &self.catalog.profiles,
            self.schedules_paused
                || self.legacy_permit.is_some()
                || self.pending.is_some()
                || self.quit
                || self.editor.is_some()
                || self.wizard.is_some()
                || self.provision.is_some()
                || self.mount_setup.is_some(),
        );
        self.workbench
            .set_notifications(self.catalog.settings.notifications);
        self.workbench.set_units(self.catalog.settings.binary_units);
        self.workbench.tick(
            ctx,
            self.legacy_permit.is_some() || self.pending.is_some() || self.quit,
        );
        self.entries.extend(self.workbench.completed());
        if self.entries.len() > 500 {
            self.entries.drain(..self.entries.len() - 500);
        }

        for _ in 0..100 {
            let event = match self.rx.try_recv() {
                Ok(event) => event,
                Err(mpsc::TryRecvError::Empty) => break,
                Err(mpsc::TryRecvError::Disconnected) => {
                    self.legacy_permit = None;
                    if !self.closed {
                        self.error=Some("The background worker stopped unexpectedly. Restart Vaultbox and check existing mounts before retrying.".into());
                    }
                    break;
                }
            };
            match event {
                Event::Provisioned(profile) => {
                    if let Some(wizard) = &mut self.provision {
                        wizard.created = Some(profile);
                        wizard.password.zeroize();
                        wizard.confirm.zeroize();
                        wizard.salt.zeroize();
                    }
                }
                Event::MountPrepared(setup) => self.mount_setup = Some(setup),
                Event::MountInstalled => self.mount_setup = None,
                Event::StartupChanged => self.refresh_startup(),
                Event::Log(line) => {
                    self.logs.push_back(line);
                    while self.logs.len() > 400 {
                        self.logs.pop_front();
                    }
                }
                Event::Warning(e) => self.error = Some(e),
                Event::History(e) => {
                    self.entries.push(e);
                    if self.entries.len() > 500 {
                        self.entries.remove(0);
                    }
                }
                Event::AccountTypes(types) => self.account_types = Some(types),
                Event::Status(s) => self.status = s,
                Event::Catalog(catalog) => {
                    if self
                        .provision
                        .as_ref()
                        .and_then(|w| w.created.as_ref())
                        .is_some_and(|p| catalog.profiles.iter().any(|v| v.id == p.id))
                    {
                        self.provision = None;
                    }
                    self.editor = None;
                    self.wizard = None;
                    self.status_cancel.store(true, Ordering::Relaxed);
                    self.c = catalog.active_config().clone();
                    self.settings = catalog.settings.clone();
                    self.catalog = catalog;
                    self.status = Status::default();
                    self.logs.clear();
                    match if self.c.backup_enabled {
                        fs::read_to_string(&self.c.excludes)
                    } else {
                        Ok(String::new())
                    } {
                        Ok(s) => {
                            self.original = s.clone();
                            self.excludes = s;
                        }
                        Err(e) => {
                            self.original.clear();
                            self.excludes.clear();
                            self.error = Some(format!("Cannot read exclude file: {e}"));
                        }
                    }
                    self.folders = self.c.folders.iter().map(|p| (p.clone(), true)).collect();
                }
                Event::Done(result) => {
                    self.legacy_permit = None;
                    match result {
                        Ok(()) => {
                            self.notice = "Ready".into();
                            if let Some(saved) = self.save_pending.take() {
                                self.original = saved;
                            }
                            if self.refresh_after {
                                self.refresh_after = false;
                                self.send(Action::Refresh, String::new(), true);
                            }
                        }
                        Err(e) => {
                            self.save_pending = None;
                            self.refresh_after = false;
                            self.error = Some(e);
                            self.notice = "Operation failed".into();
                            if self.quit {
                                self.hidden = false;
                            }
                            if self.execution.ready_to_close()
                                && !self.cancel.load(Ordering::Relaxed)
                            {
                                self.execution.keep_open();
                            }
                            if !self.execution.stopping() {
                                self.quit = false;
                            }
                        }
                    }
                }
                Event::Closed => {
                    self.status_cancel.store(true, Ordering::Relaxed);
                    self.closed = true;
                    ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                }
            }
        }
        if self.execution.ready_to_close()
            && !self.legacy_permit.is_some()
            && !self.workbench.running()
            && !self.setup_running()
        {
            if self.workbench.cancel_queued_for_quit() {
                self.pending = None;
                self.password.zeroize();
                self.send(Action::Shutdown, String::new(), false);
            } else {
                self.execution.keep_open();
                self.quit = false;
                self.error = Some("Vaultbox could not save the cancelled queue. It remains open so you can review the journal error in Activity.".into());
            }
        }
        if !self.legacy_permit.is_some()
            && self.pending.is_none()
            && self.editor.is_none()
            && self.wizard.is_none()
            && !self.cleanup
            && !self.quit
            && self.last_refresh.elapsed()
                > Duration::from_secs(self.catalog.settings.refresh_seconds as u64)
        {
            self.send(Action::Refresh, String::new(), true);
        }

        let status = if self.workbench.active() {
            self.workbench.status()
        } else if self.legacy_permit.is_some() {
            self.notice.clone()
        } else if self.schedules_paused {
            "Schedules paused".into()
        } else {
            "Ready".into()
        };
        if let Some(host) = &mut self.host {
            host.update(status, self.schedules_paused);
        }
    }
}
impl Gui {
    pub(crate) fn active_work(&self) -> bool {
        self.legacy_permit.is_some()
            || self.workbench.active()
            || self.status_refresh.is_some()
            || self.wizard.is_some()
    }
    pub(crate) fn reset_theme(&mut self) {
        self.theme = Theme::new();
    }
    pub(crate) fn draw(&mut self, ctx: &egui::Context) {
        if ctx.input_mut(|i| i.consume_key(egui::Modifiers::CTRL, egui::Key::Num0)) {
            self.settings.text_scale = 1.;
        }
        self.theme.apply(
            ctx,
            self.settings.appearance,
            self.settings.text_scale,
            if self.transparency_supported {
                self.settings.background_opacity
            } else {
                1.
            },
        );
        self.poll(ctx);
        if self.hidden {
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            return;
        }
        if ctx.input(|i| i.viewport().close_requested()) && !self.closed {
            ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
            self.quit = true;
        }
        if ctx.screen_rect().width() < 560. || ctx.screen_rect().height() < 380. {
            egui::CentralPanel::default().show(ctx, |ui| {
                ui.heading("More space needed");
                ui.label("Enlarge this window or reduce UI scale to show the full interface.");
                if ui.button("Reset to 1× (Ctrl+0)").clicked() {
                    self.settings.text_scale = 1.;
                }
                if self.workbench.active() {
                    ui.label(self.workbench.status());
                }
            });
            if self.quit {
                self.modals(ctx);
            }
            ctx.request_repaint_after(Duration::from_millis(100));
            return;
        }
        let modal = self.workbench.has_drafts()
            || self.mount_setup.is_some()
            || self.provision.is_some()
            || self.pending.is_some()
            || self.cleanup
            || self.quit
            || self.editor.is_some()
            || self.remove.is_some()
            || self.wizard.is_some();
        egui::SidePanel::left("navigation")
            .exact_width(236.)
            .frame(
                egui::Frame::none()
                    .fill({
                        let color = ctx.style().visuals.extreme_bg_color;
                        egui::Color32::from_rgba_unmultiplied(
                            color.r(),
                            color.g(),
                            color.b(),
                            ctx.style().visuals.panel_fill.a(),
                        )
                    })
                    .inner_margin(16.),
            )
            .show(ctx, |ui| {
                use crate::design::{Icon, nav};
                egui::ScrollArea::vertical()
                    .id_salt("storage-navigation")
                    .max_height((ui.available_height() - 190.).max(100.))
                    .show(ui, |ui| {
                        ui.add_space(8.);
                        ui.heading(RichText::new("Vaultbox").size(25.).strong());
                        ui.label(RichText::new("Your storage, together").small().weak());
                        ui.add_space(26.);
                        ui.label(RichText::new("STORAGE").small().weak());
                        ui.add_enabled_ui(
                            !self.legacy_permit.is_some() && !modal && !self.workbench.active(),
                            |ui| {
                                egui::ScrollArea::vertical()
                                    .id_salt("providers-sidebar")
                                    .max_height(180.)
                                    .show(ui, |ui| {
                                        for p in self.catalog.profiles.clone() {
                                            let selected = p.id == self.catalog.active;
                                            if nav(ui, &p.config.name, Icon::Storage, selected)
                                                .clicked()
                                                && !selected
                                            {
                                                let mut c = self.catalog.clone();
                                                c.active = p.id;
                                                self.save_catalog(c);
                                                self.page = 0;
                                            }
                                        }
                                    });
                                if nav(ui, "Add storage", Icon::Add, false).clicked() {
                                    self.new_provider();
                                }
                            },
                        );
                        ui.add_space(18.);
                        ui.separator();
                        ui.add_space(8.);
                        ui.add_enabled_ui(!modal, |ui| {
                            for (page, label, icon) in [
                                (0, "Overview", Icon::Overview),
                                (1, "Files", Icon::Folder),
                                (2, "Backups", Icon::Backup),
                                (5, "Connection & security", Icon::Shield),
                            ] {
                                if nav(
                                    ui,
                                    label,
                                    icon,
                                    self.page == page
                                        || (page == 2 && self.page == 3)
                                        || (page == 5 && self.page == 7),
                                )
                                .clicked()
                                {
                                    self.page = page;
                                }
                            }
                        });
                    });
                ui.with_layout(egui::Layout::bottom_up(egui::Align::LEFT), |ui| {
                    if ui
                        .add_enabled(
                            !modal,
                            egui::Button::new(RichText::new("About Vaultbox").small().weak())
                                .frame(false),
                        )
                        .on_hover_text("Version, credits and project links")
                        .clicked()
                    {
                        self.page = 6;
                        self.settings_section = 4;
                    }
                    if nav(ui, "Quit Vaultbox", Icon::Quit, false).clicked() {
                        self.quit = true;
                    }
                    ui.add_enabled_ui(!modal, |ui| {
                        if nav(ui, "Settings", Icon::Settings, self.page == 6).clicked() {
                            self.page = 6;
                        }
                        if nav(ui, "Activity", Icon::Activity, matches!(self.page, 4 | 8)).clicked()
                        {
                            self.page = 8;
                        }
                    });
                    ui.separator();
                });
            });
        egui::TopBottomPanel::bottom("operation-status")
            .frame(
                egui::Frame::none()
                    .fill(ctx.style().visuals.panel_fill)
                    .inner_margin(egui::Margin::symmetric(24., 8.)),
            )
            .show(ctx, |ui| {
                ui.horizontal_wrapped(|ui| {
                    if self.legacy_permit.is_some() || self.workbench.active() {
                        ui.spinner();
                    }
                    ui.label(if self.workbench.active() {
                        self.workbench.status()
                    } else {
                        self.notice.clone()
                    });
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui
                            .small_button(if self.show_output {
                                "Hide details"
                            } else {
                                "Details"
                            })
                            .clicked()
                        {
                            self.show_output = !self.show_output;
                        }
                        if self.workbench.active() && ui.small_button("View activity").clicked() {
                            self.page = 8;
                        }
                        if self.legacy_permit.is_some()
                            && ui.small_button("Cancel operation").clicked()
                        {
                            self.cancel.store(true, Ordering::Relaxed);
                            self.notice = "Cancelling safely...".into();
                        }
                    });
                });
                if self.show_output {
                    ui.separator();
                    egui::ScrollArea::vertical()
                        .id_salt("live-output-details")
                        .max_height(160.)
                        .stick_to_bottom(true)
                        .show(ui, |ui| {
                            if self.logs.is_empty() {
                                ui.weak("No diagnostic output for this session.");
                            }
                            for line in &self.logs {
                                ui.monospace(line);
                            }
                        });
                    if ui.small_button("Clear output").clicked() {
                        self.logs.clear();
                    }
                }
            });
        egui::CentralPanel::default()
            .frame(
                egui::Frame::none()
                    .fill(ctx.style().visuals.panel_fill)
                    .inner_margin(28.),
            )
            .show(ctx, |ui| {
                let content_width = ui.available_width();
                egui::ScrollArea::vertical()
                    .id_salt(("main-scroll", self.page, &self.catalog.active))
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        ui.set_width(content_width);
                        ui.add_space(10.);
                        let interrupted = self.workbench.recovery_count();
                        if interrupted > 0 {
                            egui::Frame::group(ui.style()).inner_margin(12.).show(ui, |ui| {
                                ui.colored_label(ui.visuals().warn_fg_color, RichText::new(if interrupted == 1 { "1 interrupted storage job needs review".to_owned() } else { format!("{interrupted} interrupted storage jobs need review") }).strong());
                                ui.label("Completion could not be confirmed. Automatic backups for affected storage are held; interrupted operations are never replayed automatically.");
                                if ui.button("Review interrupted jobs").clicked() {
                                    self.page = 8;
                                    self.activity_section = 2;
                                    self.workbench.show_recovery();
                                }
                            });
                            ui.add_space(12.);
                        }
                        if let Some(error) = self.error.clone() {
                            egui::Frame::group(ui.style())
                                .inner_margin(12.)
                                .show(ui, |ui| {
                                    ui.colored_label(
                                        ui.visuals().error_fg_color,
                                        RichText::new("Attention needed").strong(),
                                    );
                                    ui.label(&error);
                                    ui.horizontal(|ui| {
                                        if ui.button("Copy error details").clicked() {
                                            ui.output_mut(|o| o.copied_text = error.clone());
                                        }
                                        if ui.button("Dismiss").clicked() {
                                            self.error = None;
                                        }
                                    });
                                });
                            ui.add_space(8.);
                        }
                        ui.add_enabled_ui(
                            !self.legacy_permit.is_some()
                                && !modal
                                && (!self.workbench.active()
                                    || matches!(self.page, 0 | 1 | 2 | 4 | 6 | 8)),
                            |ui| match self.page {
                                0 => self.overview(ui),
                                1 => self.files(ui),
                                2 => self.backups(ui),
                                3 => self.exclusions(ui),
                                4 => self.activity_hub(ui),
                                5 => self.security(ui),
                                6 => self.settings_page(ui),
                                8 => self.activity_hub(ui),
                                _ => self.providers(ui),
                            },
                        );
                    });
            });
        let p = self
            .catalog
            .profiles
            .iter()
            .find(|p| p.id == self.catalog.active)
            .unwrap()
            .clone();
        if !self.quit {
            self.workbench.dialogs(ctx, &p);
        }
        self.provision_ui(ctx);
        if let Some(mut setup) = self.mount_setup.take() {
            let action = crate::mount_setup::review_ui(
                ctx,
                &mut setup,
                self.legacy_permit.is_some(),
                self.error.as_deref(),
            );
            if action == crate::mount_setup::ReviewAction::Save {
                self.start(Action::InstallMount(Box::new(setup.clone())));
            }
            if action != crate::mount_setup::ReviewAction::Cancel {
                self.mount_setup = Some(setup);
            }
        }
        self.modals(ctx);
        self.wizard_ui(ctx);
        ctx.request_repaint_after(Duration::from_millis(if self.legacy_permit.is_some() {
            80
        } else {
            500
        }));
    }
}

pub fn startup_error(message: String) -> Result<()> {
    struct ErrorWindow(String);
    impl eframe::App for ErrorWindow {
        fn update(&mut self, ctx: &egui::Context, _: &mut eframe::Frame) {
            egui::CentralPanel::default().show(ctx, |ui| {
                ui.heading("Vaultbox could not start");
                ui.label(&self.0);
                ui.label("Your configuration has not been overwritten. Correct the problem and reopen Vaultbox.");
                if ui.button("Copy error").clicked() { ui.output_mut(|o| o.copied_text = self.0.clone()); }
                if ui.button("Close").clicked() { ctx.send_viewport_cmd(egui::ViewportCommand::Close); }
            });
        }
    }
    eframe::run_native(
        "Vaultbox",
        eframe::NativeOptions {
            viewport: egui::ViewportBuilder::default()
                .with_inner_size([640., 300.])
                .with_app_id("vaultbox"),
            ..Default::default()
        },
        Box::new(move |_| Ok(Box::new(ErrorWindow(message)))),
    )
    .map_err(|e| anyhow::anyhow!("Cannot show startup error: {e}"))
}

pub fn print_status(c: &Config, json: bool) -> Result<()> {
    let s = status(c, &AtomicBool::new(false));
    if json {
        println!("{}", serde_json::to_string_pretty(&s.json_report(&c.name))?);
    } else {
        println!("{}", c.name);
        if let Some(capacity) = &s.capacity {
            println!(
                "{} total / {} used / {} available (decimal units)",
                format_bytes(capacity.total, false),
                format_bytes(capacity.used, false),
                format_bytes(capacity.free, false)
            );
        }
        println!(
            "Vault: {} | Backup browser: {} | Service: {}",
            mount_label(s.vault),
            mount_label(s.backup),
            s.service.as_deref().unwrap_or("Unavailable")
        );
        for error in &s.errors {
            eprintln!("{error}");
        }
        for (_, detail) in s.checks.iter().filter(|(ok, _)| !*ok) {
            eprintln!("Check failed: {detail}");
        }
    }
    ensure!(
        s.healthy(),
        "One or more connection, security or tool checks failed; see the status report"
    );
    Ok(())
}

impl Gui {
    fn wizard_ui(&mut self, ctx: &egui::Context) {
        let Some(mut wizard) = self.wizard.take() else {
            return;
        };
        let mut keep = true;
        crate::dialog::window(if wizard.renewal {"Renew provider sign-in"}else{"Add storage provider"}).collapsible(false).default_width(650.).anchor(egui::Align2::CENTER_CENTER,[0.,0.]).show(ctx, |ui| {
            let provider = crate::onboarding::PROVIDERS[wizard.provider];
            let step_label = if !wizard.started { "1 / Choose provider" } else if wizard.step.as_ref().is_none_or(|s|!s.state.is_empty()) { "2 / Sign in and configure" } else if !wizard.verified { "3 / Check connection" } else { "4 / Connect account" };
            ui.heading(step_label);
            egui::ScrollArea::vertical().max_height(500.).show(ui, |ui| {
                if !wizard.started && wizard.renewal {
                    ui.strong(&wizard.name);
                    ui.label(format!("Connection: {}",wizard.remote));
                    ui.label("Renew Google Drive, OneDrive or Dropbox authorization in a private staging configuration. Sign in to the same account and drive. Only the OAuth token may change; provider settings and encrypted-drive references are preserved.");
                    ui.label("Other providers currently require renewal through rclone. Running mounts may retain their old login until restarted after pending uploads finish.");
                    if ui.button("Begin sign-in renewal").clicked() && let Err(e)=wizard.begin(){wizard.error=Some(format!("{e:#}"));}
                } else if !wizard.started {
                    let previous=wizard.provider;
                    egui::ComboBox::from_id_salt("provider-kind").selected_text(provider.name).show_ui(ui, |ui| {
                        for (i,p) in crate::onboarding::PROVIDERS.iter().enumerate() { ui.selectable_value(&mut wizard.provider,i,p.name); }
                    });
                    if previous!=wizard.provider { wizard.name=crate::onboarding::PROVIDERS[wizard.provider].name.into(); wizard.port=if wizard.name=="Hetzner Storage Box"{"23"}else{"22"}.into(); }
                    let provider=crate::onboarding::PROVIDERS[wizard.provider];
                    ui.label(provider.guide); ui.hyperlink_to("Provider setup guide",provider.url);
                    provider_connection_fields(ui, &mut wizard);
                    ui.label("The next steps use rclone's provider-specific questions. Account setup is staged privately and saved only after a successful connection check. Existing accounts are not overwritten.");
                    if ui.button("Begin guided setup").clicked() && let Err(e)=wizard.begin() { wizard.error=Some(format!("{e:#}")); }
                    if ui.button("Import an existing setup instead").clicked() { keep=false; self.import_provider(); }
                } else {
                    ui.strong(&wizard.name); if !wizard.renewal {ui.label(provider.guide);}
                    if let Some(step)=&wizard.step {
                        if !step.error.is_empty() { ui.colored_label(ui.visuals().error_fg_color,&step.error); }
                        if !step.state.is_empty() {
                            if let Some(question)=&step.option {
                                ui.heading(question.name.replace('_'," ")); ui.label(&question.help);
                                if question.exclusive && !question.examples.is_empty() {
                                    for example in &question.examples { ui.radio_value(&mut wizard.answer,example.value.clone(),&example.help); }
                                } else {
                                    ui.add(egui::TextEdit::singleline(&mut wizard.answer).password(question.is_password||question.sensitive).desired_width(f32::INFINITY));
                                    if !question.examples.is_empty() { ui.collapsing("Suggested values",|ui| { for example in &question.examples { if ui.button(format!("{} — {}",example.value,example.help)).clicked(){wizard.answer=example.value.clone();} } }); }
                                }
                                let can_continue=!wizard.busy&&(!question.required||!wizard.answer.trim().is_empty());
                                if ui.add_enabled(can_continue,egui::Button::new("Continue")).clicked(){wizard.submit();}
                            } else { ui.label("The provider returned no question. Cancel and retry if setup does not proceed."); }
                        } else if !wizard.verified {
                            ui.label("Account configuration is complete. Test read access before saving this connection.");
                            if ui.add_enabled(!wizard.busy,egui::Button::new("Test connection")).clicked(){wizard.verify();}
                        } else if !wizard.saved {
                            ui.label(if wizard.renewal {"Connection verified. Save the renewed token to the existing account. Any concurrent configuration change will stop the save."}else{"Connection verified. This will save a new account in your rclone configuration and add a capacity-monitoring profile to Vaultbox."});
                            ui.label("It will not move or encrypt files. Live file mounts and versioned backups are configured separately in the provider settings.");
                            if wizard.renewal {
                                ui.label("A successful connection test does not prove account identity. Choosing a different account can point existing encrypted-drive references at different storage.");
                                ui.checkbox(&mut wizard.same_account,"I signed in to the original account and selected the original drive");
                            }
                            if let Some(path)=wizard.config_path.clone() {
                                ui.label(format!("Account configuration: {}",path.display()));
                                if ui.add_enabled(!wizard.busy && (!wizard.renewal || wizard.same_account),egui::Button::new(if wizard.renewal {"Save renewed sign-in"}else{"Save connected account"})).clicked(){wizard.save(path);}
                            }
                        } else if wizard.renewal {
                            ui.label("Sign-in renewed. Your existing profiles and storage paths are unchanged. Close this window and recheck the connection.");
                        } else {
                            ui.label("The account has been saved. Add it to your provider sidebar.");
                            if ui.add_enabled(!self.legacy_permit.is_some(),egui::Button::new("Add to sidebar")).clicked(){
                                let id=wizard.audit.as_ref().map(|a|a.provider_id.clone()).unwrap_or_else(||self.catalog.next_id());let home=PathBuf::from(std::env::var_os("HOME").unwrap_or_default());let mut c=Config::defaults(&home);
                                c.name=wizard.name.clone();c.capacity_source=CapacitySource::Rclone;c.quota_remote=format!("{}:",wizard.remote);c.vault_remote=c.quota_remote.clone();c.vault_enabled=false;c.backup_enabled=false;c.password_file=None;c.ssh_alias.clear();c.repository.clear();c.vault_mount=home.join("mnt").join(&id).join("files");c.backup_mount=home.join("mnt").join(&id).join("snapshots");
                                let mut catalog=self.catalog.clone();catalog.active=id.clone();catalog.profiles.push(Profile{id,config:c});self.save_catalog(catalog);self.page=0;
                            }
                            ui.label("If you close now, the rclone account remains available for Import existing setup.");
                        }
                    }
                    if wizard.busy {ui.horizontal(|ui|{ui.spinner();ui.label("Waiting for rclone or provider authorization. Complete any browser or trusted-device prompts.");});}
                }
                if let Some(error)=&wizard.error { ui.colored_label(ui.visuals().error_fg_color,error); }
                if let Some(error)=&self.error {ui.colored_label(ui.visuals().error_fg_color,error);}
            });
            ui.separator();
            if ui.add_enabled(!wizard.saving, egui::Button::new(if wizard.saved {"Close"}else{"Cancel setup"})).clicked(){keep=false;}
            if wizard.saving { ui.small("Saving account configuration. Wait for the result before closing setup."); }
        });
        if keep {
            self.wizard = Some(wizard);
        }
    }
}

impl Gui {
    fn provision_ui(&mut self, ctx: &egui::Context) {
        let Some(mut wizard) = self.provision.take() else {
            return;
        };
        let mut keep = true;
        crate::dialog::window("Set up encrypted storage").collapsible(false).default_width(620.).anchor(egui::Align2::CENTER_CENTER,[0.,0.]).show(ctx,|ui|{
            ui.style_mut().wrap_mode = Some(egui::TextWrapMode::Wrap);
            ui.strong(&wizard.source.config.name);
            let body_width = ui.available_width().min(600.);
            egui::ScrollArea::vertical().id_salt("encryption-setup-body").max_height((ctx.screen_rect().height()-200.).clamp(100.,500.)).show(ui, |ui| {
            ui.set_max_width(body_width);
            if let Some(profile)=&wizard.created {
                ui.heading("Encrypted storage created");
                ui.label(if wizard.kind==crate::provision::Kind::Live {"The encrypted remote is ready for file browsing. Mount setup is a separate step."}else{"The encrypted backup repository is ready. Add it to Vaultbox, then create a backup plan."});
                ui.label(if wizard.kind==crate::provision::Kind::Live {profile.config.vault_remote.clone()}else{profile.config.repository.clone()});
                if ui.add_enabled(!self.legacy_permit.is_some(),egui::Button::new("Add workflow to Vaultbox")).clicked(){let mut catalog=self.catalog.clone();catalog.profiles.push(profile.clone());catalog.active=profile.id.clone();self.save_catalog(catalog);}
                ui.small("If adding the workflow fails, retry or close this window and import it later using the identifier above. Closing does not delete the created storage.");
            } else {
                ui.label(format!("Step {} of 3",wizard.step+1));
                match wizard.step {
                    0=>{ui.heading("Choose the workflow");ui.radio_value(&mut wizard.kind,crate::provision::Kind::Live,"Encrypted live files");ui.radio_value(&mut wizard.kind,crate::provision::Kind::Backups,"Versioned encrypted backups");ui.label("A new workflow is created alongside your existing storage. Existing credentials, vaults, and repositories are preserved.");field(ui,"Workflow name",&mut wizard.name);field(ui,"New folder inside the provider",&mut wizard.folder);if ui.button("Continue").clicked(){wizard.step=1;}},
                    1=>{ui.heading("Save your recovery secrets");ui.label("Use a unique password or passphrase of at least 16 characters. Save it in a separate password manager; your provider login cannot recover encrypted data.");ui.label("Password");if ui.add(egui::TextEdit::singleline(&mut wizard.password).password(true)).changed(){wizard.recovery=false;}ui.label("Confirm password");ui.add(egui::TextEdit::singleline(&mut wizard.confirm).password(true));
                        if wizard.kind==crate::provision::Kind::Live {ui.label("Recovery salt — save this together with the password");if ui.add(egui::TextEdit::singleline(&mut wizard.salt).password(true)).changed(){wizard.recovery=false;}
                        if ui.button("Copy recovery salt").clicked(){ui.output_mut(|o|o.copied_text=wizard.salt.clone());}ui.small("The salt is part of your recovery material. Clipboard managers may retain copied values. Rclone stores encryption secrets in its private configuration using reversible obscuring; protect this computer.");}
                        else{ui.checkbox(&mut wizard.remember,"Remember the backup password on this computer for scheduling");ui.small("When selected, the password is stored in a private local file, not a system keyring. Protect your user account and disk.");}
                        if !wizard.password.is_empty() && let Err(error) = crate::provision::validate_password(&wizard.password) { ui.colored_label(ui.visuals().error_fg_color, error.to_string()); }
                        ui.checkbox(&mut wizard.recovery,"I have saved all recovery secrets separately");
                        if ui.add_enabled(crate::provision::validate_password(&wizard.password).is_ok() && wizard.password==wizard.confirm && wizard.recovery,egui::Button::new("Review destination")).clicked(){wizard.step=2;}
                    },
                    _=>{ui.heading("Review creation");ui.label(&wizard.name);ui.label(format!("Provider: {}",wizard.source.config.quota_remote));ui.label(format!("New folder: {}",wizard.folder));ui.label("The destination must not already exist. Vaultbox will reject an existing folder rather than initialize over it.");
                        if ui.add_enabled(!self.legacy_permit.is_some(),egui::Button::new("Create encrypted storage")).clicked(){match wizard.spec(){Ok(spec)=>self.send(Action::Provision(Box::new(spec)),wizard.password.clone(),false),Err(e)=>self.error=Some(e.to_string())}}
                    }
                }
            }
            if let Some(error)=&self.error {ui.colored_label(ui.visuals().error_fg_color,error);}
            });
            ui.separator();
            ui.horizontal(|ui| {
                if wizard.created.is_none() && wizard.step>0 && ui.add_enabled(!self.legacy_permit.is_some(),egui::Button::new("Back")).clicked(){wizard.step-=1;}
                if ui.add_enabled(!self.legacy_permit.is_some(),egui::Button::new(if wizard.created.is_some() {"Close"} else {"Cancel setup"})).clicked(){keep=false;}
                if self.legacy_permit.is_some() {ui.spinner();ui.label("Working…");}
            });
        });
        if keep {
            self.provision = Some(wizard);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn worker(dir: &Path) -> Worker {
        let config = Config::defaults(dir);
        fs::create_dir_all(&config.backup_mount).unwrap();
        let (tx, _) = mpsc::sync_channel(32);
        Worker {
            credentials: crate::credentials::Credentials::new(dir.join("credentials.json")),
            c: config.clone(),
            catalog: Catalog::initial(config),
            path: dir.join("app.toml"),
            revision: None,
            history: dir.join("history"),
            mount: None,
            tx,
            cancel: Arc::new(AtomicBool::new(false)),
        }
    }
    #[test]
    fn backup_folder_selection_reselects_without_duplicates_and_rejects_files() {
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().join("Folder with spaces");
        fs::create_dir(&folder).unwrap();
        let mut folders = vec![(folder.clone(), false)];
        add_backup_folder(&mut folders, folder.clone()).unwrap();
        assert_eq!(folders, vec![(folder, true)]);
        let file = dir.path().join("file");
        fs::write(&file, "fixture").unwrap();
        assert!(add_backup_folder(&mut folders, file).is_err());
        assert!(add_backup_folder(&mut folders, PathBuf::from("relative")).is_err());
        assert_eq!(folders.len(), 1);
    }

    #[test]
    fn provider_switch_persists_only_validated_config() {
        let dir = tempfile::tempdir().unwrap();
        let mut w = worker(dir.path());
        let mut catalog = w.catalog.clone();
        let mut p = catalog.profiles[0].clone();
        p.id = "second".into();
        p.config.name = "Second provider".into();
        p.config.vault_mount = dir.path().join("second-vault");
        p.config.backup_mount = dir.path().join("second-backup");
        catalog.profiles.push(p);
        catalog.active = "second".into();
        w.action(Request {
            retention: Default::default(),
            action: Action::Catalog(Box::new(catalog)),
            password: Zeroizing::new(String::new()),
            automatic: false,
        })
        .unwrap();
        assert_eq!(w.c.name, "Second provider");
        let saved = Catalog::load(&w.path, Config::defaults(dir.path()))
            .unwrap()
            .0;
        assert_eq!(saved.active, "second");
    }
    #[test]
    fn failed_settings_save_preserves_live_config() {
        let dir = tempfile::tempdir().unwrap();
        let mut w = worker(dir.path());
        fs::write(&w.path, "external update").unwrap();
        let before = w.c.clone();
        let mut next = w.catalog.clone();
        next.settings.binary_units = true;
        assert!(
            w.action(Request {
                retention: Default::default(),
                action: Action::Catalog(Box::new(next)),
                password: Zeroizing::new(String::new()),
                automatic: false
            })
            .is_err()
        );
        assert_eq!(w.c, before);
        assert!(!w.catalog.settings.binary_units);
    }
    #[test]
    fn status_health_includes_failed_checks_without_quota_errors() {
        let mut status = Status {
            checked: 1,
            checks: vec![(true, "Tool works".into())],
            ..Default::default()
        };
        assert!(status.healthy());
        status
            .checks
            .push((false, "Host verification missing".into()));
        assert!(!status.healthy());
        let report = status.json_report("Fixture");
        assert_eq!(report["healthy"], false);
        assert_eq!(report["failed_checks"][0], "Host verification missing");
        assert!(report["vault_mounted"].is_null());
        assert!(report["mount_cache"].is_null());
        status.checks.pop();
        status.mount_cache_error = Some("Legacy service has no monitoring socket".into());
        assert!(status.healthy());
        status.errors.push("Quota request failed".into());
        assert!(!status.healthy());
        assert!(!Status::default().healthy());
    }
    #[test]
    fn unknown_mount_is_not_reported_as_unmounted() {
        assert_ne!(mount_label(None), mount_label(Some(false)));
    }
}
