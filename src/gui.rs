use crate::navigation::{Backup, Focus, Navigation, Page, Settings as Preferences};
use crate::status::{Status, status};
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
    path::PathBuf,
    process::{Command, Stdio},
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
    capacity::format_bytes,
    catalog::{Appearance, Catalog, Profile, Settings},
    mounted, save_excludes,
};
use zeroize::{Zeroize, Zeroizing};

fn file_manager_mount_root<'a>(
    config: &'a Config,
    path: &std::path::Path,
) -> Option<&'a std::path::Path> {
    [&config.backup_mount, &config.vault_mount]
        .into_iter()
        .find(|root| path.starts_with(root))
        .map(PathBuf::as_path)
}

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
    LocalBackup(Box<crate::local_backup::Spec>),
    ReloadExclusions,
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
    Save(String, String),
    Catalog(Box<Catalog>),
    Register(Box<crate::registration::Completed>),
    Shutdown,
}
impl Action {
    fn needs_password(&self) -> bool {
        matches!(self, Self::Mount | Self::Snapshots)
    }
    fn label(&self) -> &str {
        match self {
            Self::AccountTypes => "Inspect provider capabilities",
            Self::LocalBackup(_) => "Set up local backup drive",
            Self::ReloadExclusions => "Reload saved exclusions",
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
            Self::Save(..) => "Save exclusions",
            Self::Register(_) => "Add completed storage",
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
    Exclusions(String),
    LocalCreated(Profile),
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
struct Worker {
    credentials: crate::credentials::Credentials,
    c: Config,
    catalog: Catalog,
    path: PathBuf,
    revision: Option<String>,
    history: PathBuf,
    mount: Option<crate::storage_process::Child>,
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
        cmd.arg("mount")
            .arg(&self.c.backup_mount)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let mut child = crate::storage_process::spawn(&mut cmd, &self.cancel)?;
        for reader in [
            Box::new(child.take_stdout().unwrap()) as Box<dyn std::io::Read + Send>,
            Box::new(child.take_stderr().unwrap()),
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
            Action::LocalBackup(spec) => {
                let home = PathBuf::from(std::env::var_os("HOME").context("HOME is unset")?);
                let profile = crate::local_backup::create(&spec, p, &home, &self.cancel)?;
                let _ = self.tx.send(Event::LocalCreated(profile));
                Ok(())
            }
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
                crate::mount_monitor::ensure_safe_action(
                    &self.c.vault_service,
                    action,
                    &self.cancel,
                )?;
                self.run(Command::new("systemctl").args(["--user", action, &self.c.vault_service]))
            }
            Action::Open(path) => {
                if let Some(root) = file_manager_mount_root(&self.c, &path) {
                    ensure!(
                        mounted(root)?,
                        "Storage is not mounted. Start the live-vault service or mount the snapshot browser first."
                    );
                }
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
            Action::ReloadExclusions => {
                let text = fs::read_to_string(&self.c.excludes)?;
                let _ = self.tx.send(Event::Exclusions(text));
                Ok(())
            }
            Action::Register(completed) => {
                let registration = completed.prepare(&self.catalog)?;
                if *registration.active_config() != self.c && self.c.backup_enabled {
                    if self.mount.is_some() {
                        self.unmount()?;
                    }
                    ensure!(
                        !mounted(&self.c.backup_mount)?,
                        "Unmount the existing backup browser before changing providers"
                    );
                }
                let (catalog, revision) =
                    registration.persist(&self.path, self.revision.as_deref())?;
                self.revision = Some(revision);
                self.c = catalog.active_config().clone();
                self.catalog = catalog;
                let _ = self.tx.send(Event::Catalog(self.catalog.clone()));
                Ok(())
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
    let (catalog, revision) = match Catalog::load(&path, initial) {
        Ok(v) => v,
        Err(e) => return startup_error(format!("{}: {e:#}", path.display())),
    };
    let host = crate::background::Host::start()?;
    let headless_ctx = egui::Context::default();
    let mut app = Gui::new(catalog, path, revision, &headless_ctx);
    app.startup = Some(crate::startup::Setup::for_user(legacy_path)?);
    app.refresh_startup();
    app.navigation
        .startup(page_name, app.catalog.settings.guide_dismissed);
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

/// Prepare every fallible desktop dependency before taking ownership of a live
/// runtime. Failure leaves the headless owner and its active backup untouched.
pub(crate) struct DesktopAttachment {
    catalog: Catalog,
    path: PathBuf,
    revision: Option<String>,
    host: crate::background::Host,
    startup: crate::startup::Setup,
    event_loop: winit::event_loop::EventLoop<()>,
}
impl DesktopAttachment {
    pub fn prepare(config_path: &std::path::Path, home: &std::path::Path) -> Result<Self> {
        anyhow::ensure!(
            std::env::var_os("WAYLAND_DISPLAY").is_some() || std::env::var_os("DISPLAY").is_some(),
            "This worker was started without a desktop display. Backups continue; use the monitor or stop it before opening the full app"
        );
        let initial = Config::load(config_path, home)?;
        let path = config_path.with_extension("app.toml");
        let (catalog, revision) = Catalog::load(&path, initial)?;
        let startup = crate::startup::Setup::for_user(config_path.into())?;
        let host = crate::background::Host::start()?;
        let event_loop = winit::event_loop::EventLoop::new()?;
        Ok(Self {
            catalog,
            path,
            revision,
            host,
            startup,
            event_loop,
        })
    }
    pub fn run(self, runtime: crate::job_runtime::Runtime, paused: bool) -> Result<()> {
        let ctx = egui::Context::default();
        let mut app =
            Gui::with_runtime(self.catalog, self.path, self.revision, &ctx, Some(runtime));
        app.host = Some(self.host);
        app.startup = Some(self.startup);
        app.refresh_startup();
        app.schedules_paused = paused;
        app.navigation.backups(Backup::Settings);
        crate::native::run_prepared(app, self.event_loop)
    }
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
    update_status: crate::update_status::Monitor,
    project_updates: crate::project_updates::Panel,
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
    last_capacity: Option<(Config, vaultbox::capacity::CapacityBytes, u64)>,
    status_refresh: Option<Receiver<(String, Config, Status)>>,
    status_cancel: Arc<AtomicBool>,
    navigation: Navigation,
    guide_goal: crate::getting_started::Goal,
    backup_review: Option<(Profile, Vec<PathBuf>)>,
    computer_recovery: Option<crate::computer_recovery::Wizard>,
    recovery_bundle: Option<crate::review_export::Dialog>,
    support_report: Option<crate::review_export::Dialog>,
    support_pending: Option<mpsc::Receiver<String>>,
    cloud_credentials: crate::cloud_store_ui::Panel,
    credential_guide: bool,
    activity_section: usize,
    show_output: bool,
    preference_exit: Option<PreferenceExit>,
    preference_exit_saving: bool,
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
    local_backup: Option<crate::local_backup::Wizard>,
    account_types: Option<std::collections::BTreeMap<String, String>>,
    reconnect_pending: Option<Profile>,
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
enum PreferenceExit {
    Page(Page),
    Provider(String),
    AddStorage,
    Quit,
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
            let color = if state == "Passed" {
                crate::activity_ui::status_style(ui, "Succeeded").0
            } else if warning {
                ui.visuals().warn_fg_color
            } else {
                ui.visuals().weak_text_color()
            };
            egui::Frame::none()
                .fill(color.gamma_multiply(0.10))
                .rounding(5.)
                .inner_margin(egui::Margin::symmetric(8., 4.))
                .show(ui, |ui| {
                    ui.label(RichText::new(state).small().strong().color(color))
                        .on_hover_text("Status applies only to the checks listed in this card's details; it does not verify recovery or every stored file.");
                });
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
                            match section {
                                SecuritySection::Connection => "Connection details",
                                SecuritySection::Vault => "Encryption details",
                                SecuritySection::Backups => "Backup protection details",
                                SecuritySection::Tools => "Check requirements",
                                SecuritySection::Issues => "Review issues",
                            }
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
        Self::with_runtime(catalog, path, revision, ctx, None)
    }
    fn with_runtime(
        catalog: Catalog,
        path: PathBuf,
        revision: Option<String>,
        ctx: &egui::Context,
        runtime: Option<crate::job_runtime::Runtime>,
    ) -> Self {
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
        let workbench = match runtime {
            Some(runtime) => crate::workbench::Workbench::with_runtime(
                history_path.with_file_name("jobs.json"),
                runtime,
            ),
            None => crate::workbench::Workbench::new(history_path.with_file_name("jobs.json")),
        };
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
                    Action::Refresh
                        | Action::Shutdown
                        | Action::AccountTypes
                        | Action::ReloadExclusions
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
            update_status: crate::update_status::Monitor::new(),
            project_updates: Default::default(),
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
            last_capacity: None,
            status_refresh: None,
            status_cancel: Arc::new(AtomicBool::new(false)),
            navigation: Navigation::default(),
            guide_goal: Default::default(),
            backup_review: None,
            computer_recovery: None,
            recovery_bundle: None,
            support_report: None,
            support_pending: None,
            cloud_credentials: Default::default(),
            credential_guide: false,
            activity_section: 0,
            show_output: false,
            preference_exit: None,
            preference_exit_saving: false,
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
            local_backup: None,
            account_types: None,
            reconnect_pending: None,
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
                | Action::Catalog(_)
                | Action::Register(_)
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
    fn register_completed(&mut self, completed: crate::registration::Completed) {
        if self.excludes != self.original {
            self.error = Some("Save or discard your exclude edits before adding storage. Your completed setup remains available to retry.".into());
            return;
        }
        match completed.prepare(&self.catalog) {
            Ok(_) => self.start(Action::Register(Box::new(completed))),
            Err(error) => self.error = Some(format!("Cannot add storage: {error:#}")),
        }
    }
    fn save_catalog(&mut self, mut catalog: Catalog) {
        for profile in &catalog.profiles {
            if !catalog.settings.provider_logos.contains_key(&profile.id)
                && let Some(previous) = self.catalog.profiles.iter().find(|p| p.id == profile.id)
                && previous.config.name != profile.config.name
                && let Some(brand) = self.provider_brand(previous)
            {
                catalog
                    .settings
                    .provider_logos
                    .insert(profile.id.clone(), brand.key().into());
            }
        }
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
    fn accept_status(&mut self, status: Status) {
        if let Some(capacity) = &status.capacity {
            self.last_capacity = Some((self.c.clone(), capacity.clone(), status.checked));
        }
        self.status = status;
    }

    fn overview_action(ui: &mut egui::Ui, label: &str) -> egui::Response {
        ui.add_space(8.);
        // A horizontal child keeps the button content-sized even in a justified card.
        ui.horizontal(|ui| {
            ui.spacing_mut().button_padding = egui::vec2(14., 8.);
            crate::design::primary(ui, label)
        })
        .inner
    }

    fn overview_workflow_body(&self, ui: &mut egui::Ui, backups: bool) {
        if backups {
            ui.heading("Saved backups");
            if self.c.backup_enabled {
                ui.label("Encrypted recovery points · Restore earlier versions of your files");
                let profile = self
                    .catalog
                    .profiles
                    .iter()
                    .find(|p| p.id == self.catalog.active)
                    .unwrap();
                self.workbench
                    .backup_overview(ui, profile, self.schedules_paused);
            } else {
                ui.label("Backups are not set up for this storage.");
                ui.small("Connecting an account does not create a backup plan or repository.");
            }
        } else {
            ui.heading("Live files");
            ui.label("Browse and manage the files currently stored with this provider.");
            if self.c.vault_enabled {
                ui.label(format!("Local drive: {}", mount_label(self.status.vault)));
                ui.small(format!(
                    "Mount service: {}",
                    self.status.service.as_deref().unwrap_or("Not checked")
                ));
                ui.small("Uses your configured rclone remote. Encryption details are in Connection & security.");
            } else {
                ui.label("Provider files · Optional encrypted vault not enabled");
                ui.small("Browse your account directly; a local drive mount is not required.");
            }
        }
    }

    fn overview_workflow_action(&mut self, ui: &mut egui::Ui, backups: bool) {
        let label = if !backups {
            "Browse files"
        } else if self.c.backup_enabled {
            "Browse saved backups"
        } else {
            "Set up backups"
        };
        if !Self::overview_action(ui, label).clicked() {
            return;
        }
        if !backups {
            self.navigation.go(Page::Files);
        } else if self.c.backup_enabled {
            self.navigation.backups(Backup::Snapshots);
        } else {
            let profile = self
                .catalog
                .profiles
                .iter()
                .find(|p| p.id == self.catalog.active)
                .unwrap()
                .clone();
            match crate::provision::Wizard::new(profile) {
                Ok(mut wizard) => {
                    wizard.kind = crate::provision::Kind::Backups;
                    self.provision = Some(wizard);
                }
                Err(error) => self.error = Some(error.to_string()),
            }
        }
    }

    fn overview_workflow(&mut self, ui: &mut egui::Ui, backups: bool) {
        Self::card(ui, |ui| {
            self.overview_workflow_body(ui, backups);
            self.overview_workflow_action(ui, backups);
        });
    }

    fn overview_workflow_pair(&mut self, cols: &mut [egui::Ui]) -> [egui::Rect; 2] {
        let mut frames: Vec<_> = cols
            .iter_mut()
            .map(|ui| {
                egui::Frame::group(ui.style())
                    .fill(ui.visuals().faint_bg_color)
                    .inner_margin(16.)
                    .rounding(8.)
                    .begin(ui)
            })
            .collect();
        for (index, frame) in frames.iter_mut().enumerate() {
            let ui = &mut frame.content_ui;
            ui.set_width(ui.available_width());
            self.overview_workflow_body(ui, index == 1);
        }
        // Measure both bodies in this frame, then place their actions on one baseline.
        // No fixed height, clipping, or previous-frame measurements at different scales.
        let footer_y = frames
            .iter()
            .map(|f| f.content_ui.cursor().top())
            .fold(f32::NEG_INFINITY, f32::max);
        let mut rects = [egui::Rect::NOTHING; 2];
        for (index, (mut frame, col)) in frames.into_iter().zip(cols.iter_mut()).enumerate() {
            let ui = &mut frame.content_ui;
            ui.add_space((footer_y - ui.cursor().top()).max(0.));
            self.overview_workflow_action(ui, index == 1);
            rects[index] = frame.end(col).rect;
        }
        rects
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
            let cached = self
                .last_capacity
                .as_ref()
                .filter(|(config, _, _)| config == &self.c);
            let values = self
                .status
                .capacity
                .as_ref()
                .or_else(|| cached.map(|(_, capacity, _)| capacity));
            let stale = self.status.capacity.is_none() && values.is_some();
            let capacity_error = self
                .status
                .errors
                .iter()
                .find(|error| error.starts_with("Capacity:"));
            if stale {
                ui.colored_label(
                    ui.visuals().warn_fg_color,
                    format!(
                        "Last known capacity · {} · Not current",
                        history::local_timestamp(cached.unwrap().2)
                    ),
                );
                ui.small(
                    "The latest check did not return capacity. These figures may have changed.",
                );
            }
            if values.is_some() {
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
                        .on_hover_text(value.map(|n| format!("{n} bytes")).unwrap_or_else(|| {
                            "The provider did not return this value. It is not assumed to be zero."
                                .into()
                        }));
                    }
                });
                if let Some(fraction) = values.and_then(|c| c.fraction()) {
                    ui.add_space(8.);
                    ui.add(egui::ProgressBar::new(fraction).desired_height(8.));
                    ui.label(format!("{:.2}% used", fraction * 100.));
                }
                if let Some(capacity) = self.status.capacity.as_ref() {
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
                ui.small(match self.c.capacity_source {
                CapacitySource::Ssh => "Reported by the storage server · Shared space for files, backups and other data",
                CapacitySource::Rclone => "Reported by the provider · Account quota may include data outside Vaultbox",
                CapacitySource::Local => "Reported by the mounted filesystem · Space shared with other files on this drive",
            });
            } else {
                let (title, explanation) = capacity_empty_message(
                    capacity_error.map(String::as_str),
                    self.status.checked == 0,
                    self.status_refresh.is_some(),
                );
                ui.label(RichText::new(title).strong());
                ui.label(explanation);
            }
            if capacity_error.is_some() || (values.is_none() && self.status_refresh.is_none()) {
                let mut retry = false;
                ui.horizontal_wrapped(|ui| {
                    retry = ui
                        .add_enabled(
                            self.status_refresh.is_none(),
                            egui::Button::new("Retry capacity check"),
                        )
                        .clicked();
                    if capacity_error.is_some() && ui.button("Review connection").clicked() {
                        self.navigation.go(Page::Security);
                    }
                });
                if let Some(error) = capacity_error {
                    ui.collapsing("Capacity check details", |ui| {
                        ui.label(error);
                    });
                }
                if retry {
                    self.start(Action::Refresh);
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
        let other_errors: Vec<_> = self
            .status
            .errors
            .iter()
            .filter(|error| !error.starts_with("Capacity:"))
            .collect();
        if !other_errors.is_empty() {
            Self::card(ui, |ui| {
                ui.horizontal_wrapped(|ui| {
                    ui.colored_label(
                        ui.visuals().warn_fg_color,
                        status_attention_message(other_errors.len()),
                    );
                    if ui.button("Review connection").clicked() {
                        self.navigation.go(Page::Security);
                    }
                });
                ui.collapsing("Show check errors", |ui| {
                    for error in &other_errors {
                        ui.label(error.as_str());
                    }
                });
            });
        }
        ui.add_space(8.);
        if ui.available_width() >= 760. {
            ui.columns(2, |cols| {
                self.overview_workflow_pair(cols);
            });
        } else {
            self.overview_workflow(ui, false);
            ui.add_space(8.);
            self.overview_workflow(ui, true);
        }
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
            self.navigation.go(Page::History);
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
        if self.c.destination_drive.is_some() {
            Self::heading(
                ui,
                "Encrypted local backups",
                "Browse saved files through Backups. The repository on disk contains encrypted restic data, not ordinary copies of your files.",
            );
            if ui.button("Browse saved backups").clicked() {
                self.navigation.backups(Backup::Snapshots);
            }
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
            "Files",
            &format!("Browse and manage files on {}", self.c.name),
        );
        Self::card(ui, |ui| self.workbench.files(ui, &profile));
        ui.add_space(12.);
        ui.horizontal_wrapped(|ui| {
            if self.c.vault_enabled {
                ui.label(match self.status.vault {
                    Some(true) => "Drive connected",
                    Some(false) => "Drive not mounted",
                    None => "Drive status unavailable",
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
                self.navigation.backups(Backup::Snapshots);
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
                (Backup::Snapshots, "Saved backups"),
                (Backup::Plans, "Plans"),
                (Backup::Settings, "Backup settings"),
            ] {
                if ui
                    .selectable_label(self.navigation.backup() == index as usize, label)
                    .clicked()
                {
                    self.navigation.backups(index);
                }
            }
        });
        ui.separator();
        ui.horizontal_wrapped(|ui| {
            if crate::design::primary(ui, "Back up now…")
                .on_hover_text("Review your source folders before starting a backup")
                .clicked()
            {
                self.review_backup(&profile);
            }
            if ui.button("Check my backup…").on_hover_text("Restore one small file into a private test folder and verify its saved contents").clicked() {
                self.navigation.backups(Backup::Snapshots);
                self.workbench.start_rehearsal(&profile);
            }
            ui.menu_button("More", |ui| {
                if ui.button("Manage recovery copies").clicked() {
                    self.navigation.backups(Backup::RecoveryCopies);
                    ui.close_menu();
                }
                if ui.button("Protect this computer…").clicked() {
                    self.computer_recovery = Some(crate::computer_recovery::Wizard::new(
                        profile.clone(),
                        PathBuf::from(std::env::var_os("HOME").unwrap_or_default()),
                        false,
                    ));
                    ui.close_menu();
                }
                if ui.button("Recover computer setup…").clicked() {
                    self.computer_recovery = Some(crate::computer_recovery::Wizard::new(
                        profile.clone(),
                        PathBuf::from(std::env::var_os("HOME").unwrap_or_default()),
                        true,
                    ));
                    ui.close_menu();
                }

                if ui.button("Repository maintenance").clicked() {
                    self.navigation.backups(Backup::Maintenance);
                    ui.close_menu();
                }
            });
            if ui.button("Recovery essentials…")
                .on_hover_text("Review and export a printable recovery sheet to keep separately")
                .clicked()
            {
                self.recovery_bundle = Some(crate::recovery_bundle::dialog(&profile));
            }
        });
        ui.separator();
        if self.navigation.backup() == 4 {
            Self::card(ui, |ui| self.workbench.recovery_copies(ui, &profile));
            return;
        }

        if self.navigation.backup() == 2 && self.workbench.rehearsal_active() {
            if ui.button("Back to backup summary").clicked() {
                self.workbench.finish_rehearsal_guide();
            }
            Self::card(ui, |ui| self.workbench.restores(ui, &profile));
            if let Some(path) = self.workbench.take_restore_folder() {
                self.start(Action::Open(path));
            }
            return;
        }
        if self.navigation.take_focus(Focus::Progress) {
            ui.scroll_to_cursor(Some(egui::Align::Min));
        }
        self.workbench.backup_progress(ui, &profile);
        Self::card(ui, |ui| {
            self.workbench.backup_health(ui, &profile);
            ui.horizontal_wrapped(|ui| {
                if ui.button("Browse and restore files").clicked() {
                    self.navigation.backups(Backup::Snapshots);
                }
                if ui.button("Manage backup plans").clicked() {
                    self.navigation.backups(Backup::Plans);
                }
            });
        });
        ui.add_space(8.);
        ui.collapsing("Encrypted backups · Password and access", |ui| {
            self.workbench.backup_access(ui, &profile)
        });
        ui.add_space(8.);
        if self.navigation.backup() == 2 {
            Self::card(ui, |ui| self.workbench.restores(ui, &profile));
            if let Some(path) = self.workbench.take_restore_folder() {
                self.start(Action::Open(path));
            }
            return;
        }
        if self.navigation.backup() == 1 {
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
                    self.navigation.backups(Backup::Settings);
                }
            });
            ui.horizontal_wrapped(|ui| {
                ui.label(if self.startup_enabled {
                    "Vaultbox starts at login."
                } else {
                    "Vaultbox login startup is disabled."
                });
                if ui.button("Configure background startup").clicked() {
                    self.navigation.preferences(Preferences::Background);
                }
            });
            self.workbench.plans(ui, &profile, &selected);
            return;
        }
        if self.navigation.backup() == 0 {
            if self.navigation.take_focus(Focus::Sources) {
                ui.scroll_to_cursor(Some(egui::Align::Min));
            }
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
                    if ui.button("Back up selected folders…").clicked() {
                        self.review_backup(&profile);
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
                    self.navigation.backups(Backup::Plans);
                }
                if ui.button("Browse saved backups").clicked() {
                    self.navigation.backups(Backup::Snapshots);
                }
                if ui.button("View backup jobs").clicked() {
                    self.navigation.go(Page::Activity);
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
            if ui
                .add_enabled(
                    self.excludes == self.original,
                    egui::Button::new("Reload saved patterns"),
                )
                .on_disabled_hover_text(
                    "Save or discard your edits before loading external changes.",
                )
                .clicked()
            {
                self.start(Action::ReloadExclusions);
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
            if ui
                .add_enabled(
                    !self.history_all || self.history_filter != 0 || self.history_source != 0,
                    egui::Button::new("Clear history filters"),
                )
                .clicked()
            {
                self.history_all = true;
                self.history_filter = 0;
                self.history_source = 0;
            }
        });
        if !self.history_all {
            ui.small(format!("Showing actions for {}", self.c.name));
        }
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
        ui.small(format!(
            "{} of {} retained actions",
            rows.len(),
            self.entries.len()
        ));
        if rows.is_empty() {
            let (title, description) = if self.entries.is_empty() {
                (
                    "Your activity will appear here",
                    "Completed operations and configuration changes are recorded locally. Current work is shown in All jobs.",
                )
            } else {
                (
                    "No matching actions",
                    "Try another result or source, or clear history filters to show actions across all providers.",
                )
            };
            crate::activity_ui::empty_state(ui, title, description);
        } else {
            crate::activity_ui::table_header(ui);
        }
        for (index, e) in rows.into_iter().enumerate() {
            ui.push_id(index, |ui| self.entry(ui, &e));
        }
    }
    fn security(&mut self, ui: &mut egui::Ui) {
        let subtitle = format!("Protection and connection health for {}", self.c.name);
        if ui.available_width() >= 800. {
            ui.horizontal_top(|ui| {
                let heading_width = (ui.available_width() - 220.).max(0.);
                ui.allocate_ui_with_layout(
                    egui::vec2(heading_width, 0.),
                    egui::Layout::top_down(egui::Align::Min),
                    |ui| Self::heading(ui, "Connection & security", &subtitle),
                );
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Min), |ui| {
                    if ui.button("Manage storage accounts").clicked() {
                        self.navigation.go(Page::Providers);
                    }
                });
            });
        } else {
            Self::heading(ui, "Connection & security", &subtitle);
            if ui.button("Manage storage accounts").clicked() {
                self.navigation.go(Page::Providers);
            }
            ui.add_space(8.);
        }
        for error in self.status.errors.clone() {
            Self::card(ui, |ui| {
                crate::error_help::show(ui, &error, false);
                match crate::error_help::explain(&error).destination {
                    crate::error_help::Destination::Reconnect => {
                        if ui.button(format!("Reconnect {}…", self.c.name)).clicked()
                            && let Some(profile) = self
                                .catalog
                                .profiles
                                .iter()
                                .find(|p| p.id == self.catalog.active)
                                .cloned()
                        {
                            self.reconnect_account(profile);
                        }
                    }
                    crate::error_help::Destination::Credentials
                        if ui.button("Unlock connection credentials").clicked() =>
                    {
                        self.navigation.preferences(Preferences::Credentials);
                    }
                    _ => {}
                }
            });
        }
        let checked = self.status.checked != 0;
        let failures =
            self.status.checks.iter().filter(|(ok, _)| !ok).count() + self.status.errors.len();
        let passed = self.status.checks.iter().filter(|(ok, _)| *ok).count();
        let accent = if self.status_refresh.is_some() || !checked {
            ui.visuals().weak_text_color()
        } else if failures > 0 {
            ui.visuals().warn_fg_color
        } else if passed > 0 {
            crate::activity_ui::status_style(ui, "Succeeded").0
        } else {
            ui.visuals().weak_text_color()
        };
        egui::Frame::group(ui.style())
            .inner_margin(16.)
            .rounding(8.)
            .show(ui, |ui| {
                ui.set_min_width(ui.available_width());
                ui.horizontal_wrapped(|ui| {
                    security_icon(ui, SecuritySection::Issues, accent);
                    ui.vertical(|ui| {
                        ui.label(
                            RichText::new(if self.status_refresh.is_some() {
                                "Checking your connection…"
                            } else if !checked {
                                "Ready to check your setup"
                            } else if failures > 0 {
                                "Your setup needs attention"
                            } else if passed > 0 {
                                "Configuration checks passed"
                            } else {
                                "No configuration check results"
                            })
                            .size(19.)
                            .strong(),
                        );
                        ui.label(
                            RichText::new(if checked {
                                format!(
                                    "{}: {passed} checks passed · {failures} {} to review",
                                    if self.status_refresh.is_some() {
                                        "Previous results"
                                    } else {
                                        "Latest results"
                                    },
                                    if failures == 1 { "issue" } else { "issues" }
                                )
                            } else if self.status_refresh.is_some() {
                                "Connection results will appear after the checks finish.".into()
                            } else {
                                "Choose Check connection to inspect your setup.".into()
                            })
                            .color(ui.visuals().weak_text_color()),
                        );
                    });
                });
                ui.small("Configuration checks do not verify backup recovery or the encryption of every stored file.");
                if checked {
                    ui.small(if self.status.capacity.is_some() {
                        if self.c.capacity_source == CapacitySource::Local {
                            "Local access: the drive identity and capacity request succeeded."
                        } else {
                            "Provider access: the capacity request succeeded. Backup repository access is tested separately when you load or check backups."
                        }
                    } else {
                        "Provider access was not confirmed by the capacity check. Review the connection details."
                    });
                }
                ui.add_space(6.);
                ui.horizontal_wrapped(|ui| {
                    if ui
                        .add_enabled(
                            self.status_refresh.is_none(),
                            egui::Button::new(if checked {
                                "Recheck connection"
                            } else {
                                "Check connection"
                            }),
                        )
                        .clicked()
                    {
                        self.start(Action::Refresh);
                    }
                    if self.status_refresh.is_some() {
                        ui.spinner();
                        ui.label("Checks run in the background; you can use other pages.");
                    }
                    if failures > 0
                        && ui
                            .button(format!(
                                "Review {failures} {}",
                                if failures == 1 { "issue" } else { "issues" }
                            ))
                            .clicked()
                    {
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
        if self.c.backup_enabled {
            let profile = self
                .catalog
                .profiles
                .iter()
                .find(|p| p.id == self.catalog.active)
                .unwrap()
                .clone();
            ui.collapsing("Backup password and access", |ui| {
                self.workbench.backup_access(ui, &profile);
            });
            ui.add_space(12.);
        }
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
                    } else if self.status_refresh.is_some() {
                        "Checking…"
                    } else if !checked {
                        "Not checked"
                    } else if rows.is_empty() {
                        "Not available"
                    } else if failed > 0 {
                        "Needs attention"
                    } else {
                        "Passed"
                    };
                    let summary = match section {
                        SecuritySection::Connection => vec![
                            (
                                "Connection",
                                if self.c.capacity_source == CapacitySource::Local {
                                    "Local filesystem · drive identity protected".into()
                                } else if self.c.capacity_source == CapacitySource::Ssh {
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
                        state == "Needs attention",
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
                        ui.label(match section {
                            SecuritySection::Vault if !self.c.vault_enabled => "The encrypted live-drive workflow is optional. You can browse provider files without setting it up.",
                            SecuritySection::Backups if !self.c.backup_enabled => "No backup repository is connected. Use Manage storage accounts to set up encrypted backups or import an existing repository.",
                            SecuritySection::Issues if checked => "No issues were reported by the last configuration check.",
                            _ if self.status_refresh.is_some() => "Checks are still running. Results will appear here when they finish.",
                            _ if !checked => "Choose Check connection to inspect this part of your setup.",
                            _ => "This check did not return details. Recheck the connection or review the provider configuration.",
                        });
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
                let mut rows = self.status.identity_checks.clone();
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
            SecuritySection::Vault => self.status.vault_checks.clone(),
            SecuritySection::Backups => self.status.backup_checks.clone(),
            SecuritySection::Tools => self.status.tool_checks.clone(),
        }
    }
    fn about(&mut self, ui: &mut egui::Ui) {
        const REPOSITORY: &str = "https://github.com/davidkodar/vaultbox";
        Self::card(ui, |ui| {
            ui.heading("Vaultbox");
            ui.label("Private storage, in one place.");
            ui.weak(format!(
                "Version {} · Linux · {}",
                crate::build_info::version(),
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
                        "Vaultbox {}\nPlatform: Linux ({})\nProject: {}\nLicense: GPL-3.0-only",
                        crate::build_info::version(),
                        std::env::consts::ARCH,
                        REPOSITORY
                    )
                });
            }
        });
        ui.add_space(8.);
        Self::card(ui, |ui| {
            ui.heading("Project & updates");
            ui.label(self.update_status.description());
            if let Some(path) = self.project_updates.ui(ui) {
                self.start(Action::Open(path));
            }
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
            ui.small("Vaultbox is open source. Updates are reviewed and installed explicitly; active jobs are not stopped by update checks or downloads.");
        });
        ui.add_space(8.);
        Self::card(ui, |ui| {
            ui.heading("Privacy & recovery");
            if ui
                .add_enabled(
                    self.support_pending.is_none(),
                    egui::Button::new("Prepare private support report…"),
                )
                .clicked()
            {
                let summary = crate::support_report::Summary::new(
                    &self.catalog,
                    self.workbench.support_job_counts(),
                );
                let (tx, rx) = mpsc::channel();
                self.support_pending = Some(rx);
                std::thread::spawn(move || {
                    let _ = tx.send(summary.prepare());
                });
            }
            if self.support_pending.is_some() {
                ui.label("Preparing local diagnostics…");
            }
            ui.label("Your storage connects through tools on this computer. Vaultbox has no telemetry or automatic crash-report upload.");
            for (title, detail) in [
                (
                    "Who receives my data?",
                    "rclone, restic and SSH communicate with your configured providers. Browser authorization contacts the provider. Opening a project link contacts GitHub. Vaultbox does not operate a relay for your files.",
                ),
                (
                    "Where are my passwords?",
                    "Managed cloud credentials are encrypted locally using your recovery passphrase; optional remembered access uses your desktop wallet. Backup passwords are separate. Original external configurations and password files keep their existing protection. iCloud credentials are handled by local rclone and retained in the encrypted managed store.",
                ),
                (
                    "What stays on this computer?",
                    "Settings, plans and activity can contain account names, server addresses and file paths. They are not encrypted by the cloud credential store. Mounted-drive caches, downloads and restored files can contain plaintext. Review diagnostic text before sharing it.",
                ),
                (
                    "What do I need for recovery?",
                    "Keep the cloud store's rclone.conf and store.json together, and its recovery passphrase separately. Also preserve your restic repository password, SSH access and encrypted-drive secrets. A cloud login cannot replace a lost backup password. Test a small restore before relying on a backup.",
                ),
                (
                    "What happens when I lock or disconnect?",
                    "Locking Vaultbox does not stop existing mounts or revoke cloud access. Removing a storage profile does not revoke provider tokens. Review connected apps with the provider to revoke access. No desktop app can guarantee secret protection after the computer or user session is compromised.",
                ),
            ] {
                ui.collapsing(title, |ui| {
                    ui.label(detail);
                });
            }
            ui.horizontal_wrapped(|ui| {
                ui.hyperlink_to(
                    "Privacy guide",
                    format!("{REPOSITORY}/blob/main/docs/PRIVACY.md"),
                );
                ui.hyperlink_to(
                    "Recovery guide",
                    format!("{REPOSITORY}/blob/main/docs/RECOVERY.md"),
                );
                ui.hyperlink_to(
                    "Security details",
                    format!("{REPOSITORY}/blob/main/SECURITY.md"),
                );
            });
            ui.small("These summaries work offline. Linked guides are public. No independent security audit is claimed.");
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
                    "Provider artwork",
                    vec![(
                        "Simple Icons · CC0-1.0",
                        "https://github.com/simple-icons/simple-icons",
                    )],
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
            ui.label("Vaultbox is licensed under the GNU GPL version 3 only. Copyright © 2026 David Bolin.");
            ui.small("Third-party projects retain their own copyrights and licenses.");
            ui.collapsing("Read the Vaultbox license", |ui| {
                ui.add(egui::Label::new(include_str!("../LICENSE")).wrap());
            });
        });
    }
    fn getting_started(&mut self, ui: &mut egui::Ui) {
        Self::heading(ui, "Getting started", "Your storage, at your own pace.");
        use crate::getting_started::Action as GuideAction;
        let profile = self
            .catalog
            .profiles
            .iter()
            .find(|p| p.id == self.catalog.active)
            .unwrap()
            .clone();
        let evidence = self.workbench.setup_evidence(&profile);
        match crate::getting_started::show(
            ui,
            &mut self.guide_goal,
            crate::cloud_store::enabled(),
            &evidence,
        ) {
            Some(action @ (GuideAction::Computer | GuideAction::RecoverComputer)) => {
                if profile.config.backup_enabled {
                    self.computer_recovery = Some(crate::computer_recovery::Wizard::new(
                        profile,
                        PathBuf::from(std::env::var_os("HOME").unwrap_or_default()),
                        matches!(action, GuideAction::RecoverComputer),
                    ));
                } else {
                    self.navigation.go(Page::Providers);
                }
            }
            Some(GuideAction::ReconnectBackup) => self.import_recovery_provider(),
            Some(GuideAction::FindComputer) => {
                if profile.config.backup_enabled {
                    self.workbench.find_computer_backups(&profile);
                    self.navigation.backups(Backup::Snapshots);
                } else {
                    self.import_recovery_provider();
                }
            }
            Some(GuideAction::Credentials) => {
                self.cloud_credentials.prepare_guided(ui.ctx());
                self.credential_guide = true;
            }
            Some(GuideAction::Connect) => self.new_provider(),
            Some(GuideAction::Import) => self.import_provider(),
            Some(GuideAction::Security) => self.navigation.go(Page::Security),
            Some(GuideAction::Encryption) => self.navigation.go(Page::Providers),
            Some(GuideAction::ReviewBackup) => {
                if profile.config.backup_enabled {
                    self.navigation.backups(Backup::Settings);
                    self.review_backup(&profile);
                } else {
                    self.navigation.go(Page::Providers);
                }
            }
            Some(GuideAction::CheckBackup) => {
                if profile.config.backup_enabled {
                    self.navigation.backups(Backup::Snapshots);
                    self.workbench.start_rehearsal(&profile);
                } else {
                    self.navigation.go(Page::Providers);
                }
            }
            Some(GuideAction::Restore) => {
                self.navigation.backups(Backup::Snapshots);
            }
            Some(GuideAction::Dismiss) => {
                let mut catalog = self.catalog.clone();
                catalog.settings.guide_dismissed = true;
                self.save_catalog(catalog);
                self.navigation.go(Page::Overview);
            }
            None => {}
        }
    }

    fn request_preference_exit(&mut self, action: PreferenceExit) {
        if self.navigation.page() == Page::Settings as usize
            && self.settings != self.catalog.settings
            && !matches!(action, PreferenceExit::Page(Page::Settings))
        {
            self.preference_exit = Some(action);
        } else {
            self.finish_preference_exit(action);
        }
    }

    fn finish_preference_exit(&mut self, action: PreferenceExit) {
        match action {
            PreferenceExit::Page(page) => self.navigation.go(page),
            PreferenceExit::Provider(id) => {
                let mut catalog = self.catalog.clone();
                catalog.active = id;
                self.save_catalog(catalog);
                self.navigation.go(Page::Overview);
            }
            PreferenceExit::AddStorage => self.new_provider(),
            PreferenceExit::Quit => self.quit = true,
        }
    }

    fn preference_exit_dialog(&mut self, ctx: &egui::Context) {
        if self.preference_exit.is_none() {
            return;
        }
        let mut choice = 0;
        crate::dialog::window(ctx, "Save your preference changes?")
            .id(egui::Id::new("unsaved-preferences"))
            .show(ctx, |ui| {
                ui.label("You have unsaved preferences. Save them before leaving, discard them, or keep editing.");
                ui.small("Immediate actions, such as locking credentials or changing login startup, are not undone by Discard changes.");
                let idle = self.legacy_permit.is_none() && !self.preference_exit_saving;
                if self.preference_exit_saving { ui.spinner(); ui.label("Saving preferences…"); }
                if let Some(error) = &self.error { ui.colored_label(ui.visuals().error_fg_color, error); }
                if self.workbench.active() { ui.label("Wait for current storage jobs to finish before saving."); }
                if self.excludes != self.original { ui.label("Save or discard exclusion edits before saving preferences."); }
                ui.horizontal_wrapped(|ui| {
                    if ui.add_enabled_ui(idle && !self.workbench.active() && self.excludes == self.original, |ui| crate::design::primary(ui, "Save changes")).inner.clicked() { choice = 1; }
                    if ui.add_enabled(idle, egui::Button::new("Discard changes")).clicked() { choice = 2; }
                    if ui.add_enabled(idle, egui::Button::new("Keep editing")).clicked()
                        || (idle && ui.input(|i| i.key_pressed(egui::Key::Escape))) { choice = 3; }
                });
            });
        match choice {
            1 => {
                self.error = None;
                let mut catalog = self.catalog.clone();
                catalog.settings = self.settings.clone();
                self.save_catalog(catalog);
                self.preference_exit_saving = self.legacy_permit.is_some();
            }
            2 => {
                self.settings = self.catalog.settings.clone();
                if let Some(action) = self.preference_exit.take() {
                    self.finish_preference_exit(action);
                }
            }
            3 => {
                self.preference_exit = None;
            }
            _ => {}
        }
    }

    fn settings_actions(&mut self, ui: &mut egui::Ui) {
        let changed = self.settings != self.catalog.settings;
        if !changed {
            return;
        }
        let blocked = if self.legacy_permit.is_some() {
            Some("Wait for the current operation to finish before saving.")
        } else if self.workbench.active() {
            Some("Save becomes available when the current storage jobs finish.")
        } else if self.excludes != self.original {
            Some("Save or discard your exclusion edits before saving preferences.")
        } else {
            None
        };
        egui::Frame::group(ui.style())
            .inner_margin(12.)
            .show(ui, |ui| {
                ui.horizontal_wrapped(|ui| {
                    ui.strong(if changed {
                        "Unsaved preferences"
                    } else {
                        "Preferences saved"
                    });
                    if ui
                        .add_enabled_ui(changed && blocked.is_none(), |ui| {
                            if changed {
                                crate::design::primary(ui, "Save settings")
                            } else {
                                ui.button("Save settings")
                            }
                        })
                        .inner
                        .clicked()
                    {
                        let mut catalog = self.catalog.clone();
                        catalog.settings = self.settings.clone();
                        self.save_catalog(catalog);
                    }
                    if ui
                        .add_enabled(
                            changed && self.legacy_permit.is_none(),
                            egui::Button::new("Discard changes"),
                        )
                        .clicked()
                    {
                        self.settings = self.catalog.settings.clone();
                    }
                });
                if changed {
                    let saved = &self.catalog.settings;
                    let draft = &self.settings;
                    let mut groups = Vec::new();
                    if draft.binary_units != saved.binary_units
                        || draft.file_manager != saved.file_manager
                        || draft.refresh_seconds != saved.refresh_seconds
                    {
                        groups.push("General");
                    }
                    if draft.appearance != saved.appearance
                        || draft.text_scale != saved.text_scale
                        || draft.background_opacity != saved.background_opacity
                    {
                        groups.push("Appearance");
                    }
                    if draft.notifications != saved.notifications {
                        groups.push("Notifications");
                    }
                    if !groups.is_empty() {
                        ui.label(format!("Changed: {}", groups.join(", ")));
                    }

                    ui.small(
                        "Changes stay in this window until saved. Appearance previews immediately.",
                    );
                    if let Some(reason) = blocked {
                        ui.label(reason);
                    }
                }
            });
        ui.add_space(12.);
    }

    fn settings_header(&mut self, ui: &mut egui::Ui) {
        Self::heading(
            ui,
            "Settings",
            "Preferences for this installation of Vaultbox.",
        );
        ui.horizontal_wrapped(|ui| {
            for (index, label) in [
                (Preferences::General, "General"),
                (Preferences::Appearance, "Appearance"),
                (Preferences::Background, "Background"),
                (Preferences::Notifications, "Notifications"),
                (Preferences::Credentials, "Credentials"),
                (Preferences::About, "About"),
            ] {
                if ui
                    .selectable_label(self.navigation.settings() == index as usize, label)
                    .clicked()
                {
                    self.navigation.preferences(index);
                }
            }
        });
        ui.separator();
        ui.add_space(12.);
    }

    fn settings_page(&mut self, ui: &mut egui::Ui) {
        if self.navigation.settings() == 5 {
            let idle =
                !self.workbench.running() && self.legacy_permit.is_none() && self.wizard.is_none();
            self.cloud_credentials.show(ui, idle);
            return;
        }
        if self.navigation.settings() == 4 {
            self.about(ui);
            return;
        }
        if self.navigation.settings() == 1 {
            Self::card(ui, |ui| {
                ui.heading("Appearance");
                egui::ComboBox::from_id_salt("appearance")
                    .width(ui.available_width().min(280.))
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
                        if ui
                            .selectable_label(
                                (self.settings.text_scale - value).abs() < 0.001,
                                label,
                            )
                            .clicked()
                        {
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
        if self.navigation.settings() == 2 {
            Self::card(ui, |ui| {
                ui.heading("Start at login");
                ui.weak("Applies immediately");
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
            });
            Self::card(ui, |ui| {
                ui.heading("Scheduled backups");
                ui.weak("Applies immediately · this session");
                ui.checkbox(
                    &mut self.schedules_paused,
                    "Pause scheduled backups for this session",
                );
                ui.label("Pausing prevents new scheduled backups. Existing transfers continue. This control takes effect immediately for this session.");
            });
            Self::card(ui, |ui| {
                ui.heading("Window and tray");
                ui.label(
                    "Closing the window asks whether to quit or keep running in the background.",
                );
                ui.label("The Vaultbox icon appears in your desktop's tray area, including the Omarchy top bar. Click it to reopen Vaultbox; its menu offers Activity, Backups, Settings and schedule controls.");
                ui.small("Requires a desktop with StatusNotifier tray support. If your desktop does not show a tray, reopen Vaultbox from the launcher. Background jobs require your computer to stay on and your session active.");
                if let Some(error) = self.host.as_ref().and_then(|h| h.tray_error.as_ref()) {
                    ui.colored_label(ui.visuals().warn_fg_color, error);
                }
                if ui.button("Quit Vaultbox…").clicked() {
                    self.quit = true;
                }
            });
        }
        if self.navigation.settings() == 3 {
            Self::card(ui, |ui| {
                ui.heading("Notifications");
                ui.checkbox(
                    &mut self.settings.notifications,
                    "Desktop notifications when storage jobs finish",
                );
                ui.small("Notifications show the provider and operation, without paths or error details. Requires notify-send and a desktop notification service.");
            });
        }
        if self.navigation.settings() == 0 {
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
                        .text("Refresh interval")
                        .suffix(" s")
                        .logarithmic(true),
                );
                ui.horizontal_wrapped(|ui| {
                    ui.label("Presets");
                    for (label, seconds) in [
                        ("30 seconds", 30),
                        ("1 minute", 60),
                        ("5 minutes", 300),
                        ("15 minutes", 900),
                    ] {
                        ui.selectable_value(&mut self.settings.refresh_seconds, seconds, label);
                    }
                });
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
                    .width(ui.available_width().min(280.))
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
        Self::card(ui, |ui| {
            ui.collapsing("Local configuration and privacy", |ui| {
                crate::design::path_field(ui, "Settings file", &self.path);
                crate::design::path_field(ui, "Private local activity", &self.history_path);
                ui.small("These local files can contain storage names and paths. Review them before sharing.");
            });
        });
    }
    fn provider_brand(&self, profile: &Profile) -> Option<crate::provider_logo::Brand> {
        if profile.config.destination_drive.is_some() {
            return None;
        }
        let remote = profile.config.quota_remote.split(':').next().unwrap_or("");
        crate::provider_logo::resolve(
            self.catalog
                .settings
                .provider_logos
                .get(&profile.id)
                .map(String::as_str),
            self.account_types
                .as_ref()
                .and_then(|types| types.get(remote))
                .map(String::as_str),
            &profile.config.name,
        )
    }

    fn recheck_after_reconnection(&mut self) {
        self.status_cancel.store(true, Ordering::Relaxed);
        self.status_refresh = None;
        self.status = Status::default();
        self.last_capacity = None;
        self.refresh_status();
    }

    fn reconnect_account(&mut self, profile: Profile) {
        if !self
            .catalog
            .profiles
            .iter()
            .any(|p| p.id == profile.id && p.config == profile.config)
        {
            self.error = Some(
                "The provider settings changed. Reopen reconnection for the current setup.".into(),
            );
            return;
        }
        if self.legacy_permit.is_some()
            || self.pending.is_some()
            || self.workbench.active()
            || self.wizard.is_some()
            || self.local_backup.is_some()
        {
            self.error = Some(
                "Wait for the current operation to finish before reconnecting this account.".into(),
            );
            return;
        }
        let Some(types) = &self.account_types else {
            self.reconnect_pending = Some(profile);
            self.start(Action::AccountTypes);
            return;
        };
        let remote = profile.config.quota_remote.split(':').next().unwrap_or("");
        let provider = types.get(remote).and_then(|kind| {
            crate::onboarding::PROVIDERS
                .iter()
                .position(|provider| provider.backend == kind && provider.oauth())
        });
        let Some(provider) = provider else {
            self.error = Some("Guided reconnection is available for named Google Drive, OneDrive and Dropbox accounts. Review this provider in Manage storage accounts.".into());
            return;
        };
        let mut wizard = crate::onboarding::Wizard::new(remote.into());
        wizard.audit = Some(crate::onboarding::Audit {
            path: self.history_path.clone(),
            provider_id: profile.id,
        });
        wizard.name = profile.config.name;
        wizard.provider = provider;
        wizard.renewal = true;
        self.wizard = Some(wizard);
    }

    fn providers(&mut self, ui: &mut egui::Ui) {
        Self::heading(
            ui,
            "Storage providers",
            "Your storage accounts and the workflows configured for each one.",
        );
        if ui.button("Local or USB backup drive…").clicked() {
            self.local_backup = Some(Default::default());
        }
        ui.label("Use guided setup to connect a new account, or import an existing setup. Encryption and restic backup provisioning are separate from connecting a storage account.");
        ui.horizontal_wrapped(|ui| {
            if ui.button("Add storage provider").clicked() {
                self.new_provider();
            }
            if ui.button("Import existing setup").clicked() {
                self.import_provider();
            }
        });
        ui.collapsing("Account connection tools", |ui| {
            if ui.button("Check account capabilities").clicked() {
                self.account_types = None;
                self.start(Action::AccountTypes);
            }
            ui.small("Inspects local rclone provider types without exposing credentials. Recheck after changing accounts.");
        });
        ui.small(format!(
            "{} configured storage profiles",
            self.catalog.profiles.len()
        ));
        for p in self.catalog.profiles.clone() {
            ui.push_id(&p.id, |ui| Self::card(ui, |ui| {
                ui.horizontal(|ui| {
                    if let Some(brand) = self.provider_brand(&p) { brand.show(ui, 28.); }
                    else {
                        let (rect, _) = ui.allocate_exact_size(egui::vec2(28.,28.), egui::Sense::hover());
                        crate::design::icon(ui, rect, crate::design::Icon::Storage, ui.visuals().text_color());
                    }
                    ui.heading(&p.config.name);
                });
                ui.weak(if p.id == self.catalog.active { "Selected storage" } else { "Configured storage · Select to view status and files" });
                ui.horizontal_wrapped(|ui| {
                    ui.label(if p.config.vault_enabled { "Live drive configured" } else { "Provider files" });
                    ui.separator();
                    ui.label(if p.config.backup_enabled { "Backup repository configured" } else { "Backups not set up" });
                });
                ui.horizontal_wrapped(|ui| {
                    if p.id != self.catalog.active && ui.button("Use this provider").clicked() {
                        let mut catalog = self.catalog.clone();
                        catalog.active = p.id.clone();
                        self.save_catalog(catalog);
                    }
                    if p.id == self.catalog.active && ui.button("Open overview").clicked() { self.navigation.go(Page::Overview); }
                    if ui.button("Add encrypted workflow…").clicked() {
                        match crate::provision::Wizard::new(p.clone()) {
                            Ok(w) => self.provision = Some(w),
                            Err(e) => self.error = Some(e.to_string()),
                        }
                    }
                    if ui.button("Edit connection").clicked() {
                        self.edit(p.clone(), false);
                    }
                });
                ui.collapsing("Account access and connection tools", |ui| {
                    let mut logo = self.catalog.settings.provider_logos.get(&p.id).cloned().unwrap_or_default();
                    let original_logo = logo.clone();
                    egui::ComboBox::from_id_salt("provider-logo-choice")
                        .selected_text(if logo.is_empty() { "Logo: automatic" } else { crate::provider_logo::Brand::from_key(&logo).map(|b| b.name()).unwrap_or("Generic storage") })
                        .show_ui(ui, |ui| {
                            ui.selectable_value(&mut logo, String::new(), "Automatic");
                            ui.selectable_value(&mut logo, "generic".into(), "Generic storage");
                            for brand in crate::provider_logo::Brand::ALL { ui.selectable_value(&mut logo, brand.key().into(), brand.name()); }
                        });
                    if logo != original_logo {
                        let mut catalog = self.catalog.clone();
                        if logo.is_empty() { catalog.settings.provider_logos.remove(&p.id); }
                        else { catalog.settings.provider_logos.insert(p.id.clone(), logo); }
                        self.save_catalog(catalog);
                    }
                    ui.small("The logo identifies the service visually; it does not verify the connection. Select a logo for custom-named or imported storage.");
                    if let Some(drive) = &p.config.destination_drive {
                        ui.label("No cloud account is required. Manage the repository password in Backups.");
                        ui.label(format!("Expected filesystem: {} · {}", drive.uuid, drive.target.display()));
                    } else {
                    ui.small("Reconnect an existing account or manage its access permissions.");
                    if self.account_types.is_none() && ui.button("Check account capabilities").clicked() {
                        self.start(Action::AccountTypes);
                    }
                    let remote = p.config.quota_remote.split(':').next().unwrap_or("");
                    let kind = self.account_types.as_ref().and_then(|types| types.get(remote));
                    let supported = kind.is_some_and(|kind| crate::account::renewal_supported(kind));
                    let explanation = match kind {
                        Some(kind) if supported => format!("Renew the configured {kind} account in private staging."),
                        Some(kind) => format!("Guided renewal is not available for {kind}. Manage credentials with that provider's rclone configuration."),
                        None => "Check account capabilities first. This requires a named account in an unencrypted rclone configuration.".into(),
                    };
                    if ui.add_enabled(supported, egui::Button::new("Reconnect account…"))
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
                        wizard.provider = crate::onboarding::PROVIDERS.iter().position(|provider| Some(provider.backend) == kind.map(String::as_str)).unwrap_or(0);
                        wizard.renewal = true;
                        self.wizard = Some(wizard);
                    }
                    if let Some(provider) = crate::onboarding::PROVIDERS.iter().find(|provider| Some(provider.backend)==kind.map(String::as_str))
                        && let Some(url)=provider.revoke_url() {ui.hyperlink_to("Manage / revoke provider access",url);}
                    }
                    ui.separator();
                    if p.id != self.catalog.active {
                        ui.small("Disconnecting removes this profile from Vaultbox; it does not delete remote files.");
                        if ui.button("Disconnect from Vaultbox…").clicked() { self.remove = Some(p.id.clone()); }
                    } else {
                        ui.small("Select another storage profile before disconnecting this one.");
                    }
                });
                ui.collapsing("Configured locations", |ui| {
                    if p.config.destination_drive.is_none() { ui.label(format!("Provider remote: {}", p.config.quota_remote)); }
                    if p.config.vault_enabled {
                        ui.label(format!("Live files: {}", p.config.vault_remote));
                        ui.label(format!("Local mount: {}", p.config.vault_mount.display()));
                    }
                    if p.config.backup_enabled { ui.label(format!("Backup repository: {}", p.config.repository)); }
                    ui.small("These are configuration values. Select the provider and check Connection & security to verify access.");
                });
            }));
            ui.add_space(8.);
        }
    }
    fn edit_selected(&mut self) {
        if self.legacy_permit.is_some()
            || self.workbench.active()
            || self.editor.is_some()
            || self.wizard.is_some()
            || self.local_backup.is_some()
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
            self.navigation.go(Page::Providers);
        }
    }
    fn edit(&mut self, p: Profile, new: bool) {
        let folders = match crate::path_edit::folders_text(&p.config.folders) {
            Ok(text) => text,
            Err(error) => {
                self.error = Some(error.to_string());
                return;
            }
        };
        if let Some(path) = &p.config.password_file
            && let Err(error) = crate::path_edit::path_text(path)
        {
            self.error = Some(error.to_string());
            return;
        }
        self.editor = Some(Editor {
            section: 0,
            password_file: p
                .config
                .password_file
                .as_ref()
                .map(|p| p.display().to_string())
                .unwrap_or_default(),
            folders,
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
        let id = match self.catalog.next_id() {
            Ok(id) => id,
            Err(error) => {
                self.error = Some(error.to_string());
                return;
            }
        };
        let mut wizard = crate::onboarding::Wizard::new(format!("vaultbox-{id}"));
        wizard.audit = Some(crate::onboarding::Audit {
            path: self.history_path.clone(),
            provider_id: id,
        });
        self.wizard = Some(wizard);
    }
    fn import_recovery_provider(&mut self) {
        self.import_provider();
        if let Some(editor) = &mut self.editor {
            editor.section = 2;
            editor.profile.config.name = "Recovered backup storage".into();
            editor.profile.config.backup_enabled = true;
        }
    }
    fn import_provider(&mut self) {
        let id = match self.catalog.next_id() {
            Ok(id) => id,
            Err(error) => {
                self.error = Some(error.to_string());
                return;
            }
        };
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
    fn review_backup(&mut self, profile: &Profile) {
        self.backup_review = Some((
            profile.clone(),
            self.folders
                .iter()
                .filter(|(_, selected)| *selected)
                .map(|(path, _)| path.clone())
                .collect(),
        ));
    }
    fn modals(&mut self, ctx: &egui::Context) {
        if !self.quit
            && let Some(mut report) = self.support_report.take()
        {
            let (close, open) = report.show(ctx);
            if !close {
                self.support_report = Some(report);
            }
            if let Some(path) = open {
                self.start(Action::Open(path));
            }
        }
        if !self.quit
            && let Some(mut bundle) = self.recovery_bundle.take()
        {
            let (close, open) = bundle.show(ctx);
            if !close {
                self.recovery_bundle = Some(bundle);
            }
            if let Some(path) = open {
                self.start(Action::Open(path));
            }
        }
        if self.quit {
            self.backup_review = None;
            self.computer_recovery = None;
        }
        if !self.quit
            && let Some(mut wizard) = self.local_backup.take()
        {
            let mut keep = true;
            match wizard.show(ctx, self.legacy_permit.is_some() || self.workbench.active()) {
                Some(crate::local_backup::Choice::Create(spec, password)) => {
                    if self.workbench.active() {
                        wizard.failed("Wait for the current storage job to finish, then enter the password and retry.".into());
                    } else {
                        self.send(
                            Action::LocalBackup(Box::new(spec)),
                            password.to_string(),
                            false,
                        );
                    }
                }
                Some(crate::local_backup::Choice::Add(profile)) => {
                    self.register_completed(crate::registration::Completed::profile(
                        *profile, None,
                    ));
                    self.navigation.backups(Backup::Settings);
                }
                Some(crate::local_backup::Choice::Close) => keep = false,
                None => {}
            }
            if keep {
                self.local_backup = Some(wizard);
            }
        }
        if let Some(mut wizard) = self.computer_recovery.take() {
            match wizard.show(ctx) {
                Some(crate::computer_recovery::Outcome::Backup(
                    folders,
                    extra_excludes,
                    expected_excludes,
                    source_mounts,
                )) => {
                    if self.workbench.enqueue(
                        &wizard.profile,
                        crate::jobs::Task::Backup {
                            computer: None,
                            extra_excludes,
                            expected_excludes: Some(expected_excludes),
                            folders,
                            tag: Some(crate::computer_recovery::SNAPSHOT_TAG.into()),
                            source_mounts,
                            wait_for_network: true,
                            conditions: Default::default(),
                        },
                    ) {
                        self.navigation.focus(Focus::Progress);
                    }
                }
                Some(crate::computer_recovery::Outcome::Schedule(plan)) => {
                    self.workbench.review_computer_plan(*plan);
                    self.navigation.backups(Backup::Plans);
                }
                Some(crate::computer_recovery::Outcome::Browse) => {
                    self.workbench.browse_computer_backups(&wizard.profile);
                    self.navigation.backups(Backup::Snapshots);
                }
                Some(crate::computer_recovery::Outcome::Cancel) => {}
                None => self.computer_recovery = Some(wizard),
            }
        }
        if let Some((profile, folders)) = self.backup_review.take() {
            match crate::backup_review::show(ctx, &profile, &folders, &self.original) {
                Some(crate::backup_review::Choice::Start) => {
                    if self.workbench.enqueue(
                        &profile,
                        crate::jobs::Task::Backup {
                            computer: None,
                            extra_excludes: Vec::new(),
                            expected_excludes: Some(self.original.clone()),
                            folders,
                            tag: None,
                            wait_for_network: true,
                            conditions: Default::default(),
                            source_mounts: None,
                        },
                    ) {
                        self.navigation.focus(Focus::Progress);
                    }
                }
                Some(crate::backup_review::Choice::Edit) => {
                    self.navigation.focus(Focus::Sources);
                }
                Some(crate::backup_review::Choice::Exclusions) => {
                    self.navigation.go(Page::Exclusions);
                }
                Some(crate::backup_review::Choice::Cancel) => {}
                None => self.backup_review = Some((profile, folders)),
            }
        }

        if let Some(mut editor) = self.editor.take() {
            let mut keep = true;
            crate::dialog::window(ctx, if editor.new {"Connect existing storage"}else{"Connection settings"})
                .default_width(680.).show(ctx,|ui| {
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
                            if let Some(drive) = &c.destination_drive {
                                ui.strong("Protected local backup drive");
                                ui.label(&c.repository);
                                ui.label(format!("{} · {}", drive.fstype, drive.target.display()));
                                ui.small("The repository and filesystem identity are kept together. To use a new location, connect it through Local or USB drive → Connect existing backup.");
                            } else {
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
                        }
                        1=>{
                            ui.heading("Encrypted live drive");
                            ui.add_enabled_ui(c.destination_drive.is_none(), |ui| { ui.checkbox(&mut c.vault_enabled,"Enable this workflow"); });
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
                            ui.label("Connect the original backup repository. Saving these settings does not create, replace or erase a repository. Re-establish cloud or SSH access in Connection first if needed.");
                            ui.add_enabled_ui(c.destination_drive.is_none(), |ui| { ui.checkbox(&mut c.backup_enabled,"Enable this workflow"); });
                            ui.add_enabled_ui(c.backup_enabled,|ui| {
                                if c.destination_drive.is_some() { ui.label(&c.repository); }
                                else { field(ui,"Existing restic repository",&mut c.repository); ui.small("For Hetzner, use a relative path such as sftp:hetzner-box:backups/restic-repo."); }
                                field(ui,"Password file (optional)",&mut editor.password_file);
                                ui.small("Leave blank to prompt when needed. Scheduled backups can use a saved desktop-keyring password or a private password file.");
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
                        p.config.password_file=if editor.password_file.is_empty(){None}else{Some(PathBuf::from(&editor.password_file))};
                        p.config.folders=crate::path_edit::parse_folders(&editor.folders);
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
            crate::dialog::window(ctx, "Disconnect from Vaultbox?")
                .show(ctx, |ui| {
                    if let Some(profile) = self.catalog.profiles.iter().find(|p| p.id == id) {
                        ui.heading(&profile.config.name);
                    }
                    ui.label("This removes the profile from Vaultbox. Remote files and snapshots are kept. It does not revoke provider access or erase the shared rclone connection.");
                    ui.label("For a full disconnect, first stop related mounts and jobs, then revoke access in the provider account settings. Other apps may use the same rclone connection.");
                    if !plans.is_empty() {
                        ui.label("Remove these backup plans from Backups > Plans first. Removing a plan keeps its stored snapshots.");
                        for name in &plans { ui.label(name); }
                        if ui.button("Review backup plans").clicked() {
                            let mut catalog = self.catalog.clone();
                            catalog.active = id.clone();
                            self.save_catalog(catalog);
                            self.navigation.backups(Backup::Plans);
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
            crate::dialog::window(ctx, "Permanently change backup history").show(ctx,|ui|{ui.strong(&self.c.name);ui.label(&self.c.repository);ui.label("These saved patterns will be removed from existing snapshots. Originals are forgotten; unreferenced data is pruned.");egui::ScrollArea::vertical().max_height(140.).show(ui,|ui|{ui.monospace(&self.original);});ui.label("Type REWRITE AND PRUNE to confirm");ui.text_edit_singleline(&mut self.confirmation);ui.horizontal(|ui|{if ui.add_enabled(self.confirmation=="REWRITE AND PRUNE",egui::Button::new("Rewrite and prune")).clicked(){self.cleanup=false;self.workbench.enqueue(&Profile { id: self.catalog.active.clone(), config: self.c.clone() }, crate::jobs::Task::RewritePrune { exclusions: self.original.clone() });}
if ui.button("Cancel").clicked(){self.cleanup=false;}});});
        }
        if self.quit {
            crate::dialog::window(ctx, "Close Vaultbox?")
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
                    let active = running || self.workbench.active();
                    ui.heading(if backup { "A backup is running" } else if running { "Work is still running" } else if active { "Jobs are waiting" } else { "Quit or keep running?" });
                    if self.workbench.active() { ui.label(self.workbench.status()); }
                    ui.label("Keep running in background to continue jobs and schedules. Reopen Vaultbox from the launcher or tray. The computer must remain on and your session active.");
                    ui.label("Quitting stops Vaultbox schedules and cancels queued jobs and password requests. Unsaved edits are discarded. Existing saved backups are kept.");
                    if backup {
                        ui.label("Cancelling the current backup may leave it without a completed snapshot. You can run a new backup later; this is not a pause/resume operation.");
                    }
                    ui.horizontal_wrapped(|ui| {
                        if ui.add_enabled(self.host.is_some(), egui::Button::new("Keep running in background")).clicked() {
                            self.quit = false;
                            self.hidden = true;
                        }
                        let label = if backup { "Cancel backup and quit" } else if active { "Cancel jobs and quit" } else { "Quit Vaultbox" };
                        if ui.add_enabled(!self.setup_running(), egui::Button::new(label)).clicked() {
                            self.execution.stop();

                        }
                        if ui.button("Keep Vaultbox open").clicked() || ui.input(|i| i.key_pressed(egui::Key::Escape)) { self.quit = false; }
                    });
                    if self.setup_running() { ui.small("Finish or cancel setup and update tasks before quitting."); }
                });
        }
    }
}
fn field(ui: &mut egui::Ui, label: &str, value: &mut String) {
    ui.label(label);
    ui.add(egui::TextEdit::singleline(value).desired_width(f32::INFINITY));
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
fn status_attention_message(count: usize) -> String {
    if count == 1 {
        "1 status check needs attention".into()
    } else {
        format!("{count} status checks need attention")
    }
}

fn capacity_empty_message(
    error: Option<&str>,
    unchecked: bool,
    refreshing: bool,
) -> (&'static str, &'static str) {
    if unchecked && refreshing {
        return (
            "Checking storage capacity…",
            "You can browse files or manage backups while this check runs.",
        );
    }
    if let Some(error) = error {
        let text = error.to_ascii_lowercase();
        if text.contains("doesn't support about") || text.contains("does not support about") {
            return (
                "Capacity reporting isn't supported",
                "This provider cannot report its quota through this connection. This alone does not mean file access is unavailable.",
            );
        }
        if text.contains("provider did not report quota counters") {
            return (
                "No capacity figures reported",
                "The provider returned no storage totals. Missing figures are not treated as zero.",
            );
        }
        return (
            "Storage capacity couldn't be checked",
            "Retry the check, or review the connection and details below. Missing figures are not treated as zero.",
        );
    }
    (
        "Storage capacity hasn't been checked",
        "Refresh to request storage figures from this connection.",
    )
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
        self.credential_guide
            || (self.backup_review.is_some() || self.computer_recovery.is_some())
            || self.recovery_bundle.is_some()
            || self.support_report.is_some()
            || self.support_pending.is_some()
            || self.workbench.has_drafts()
            || self.editor.is_some()
            || self.wizard.is_some()
            || self.local_backup.is_some()
            || self.provision.is_some()
            || self.mount_setup.is_some()
    }
    fn setup_running(&self) -> bool {
        self.cloud_credentials.busy()
            || self.support_pending.is_some()
            || self
                .support_report
                .as_ref()
                .is_some_and(|report| report.busy())
            || self.project_updates.busy()
            || self
                .recovery_bundle
                .as_ref()
                .is_some_and(|bundle| bundle.busy())
            || self.wizard.as_ref().is_some_and(|wizard| wizard.busy())
            || (self.local_backup.is_some() && self.legacy_permit.is_some())
    }
    pub(crate) fn window_unavailable(&mut self, error: &str) {
        self.hidden = true;
        self.quit = false;
        self.error = Some(format!(
            "The window could not be displayed: {error}. Backups are still running. Reopen Vaultbox to try again."
        ));
    }
    pub(crate) fn poll(&mut self, ctx: &egui::Context) {
        if let Some(report) = &mut self.support_report {
            report.poll();
        }
        if let Some(rx) = &self.support_pending {
            match rx.try_recv() {
                Ok(text) => {
                    self.support_pending = None;
                    self.support_report = Some(crate::support_report::dialog(text));
                }
                Err(mpsc::TryRecvError::Disconnected) => {
                    self.support_pending = None;
                    self.error = Some("Support report worker stopped. Retry when ready.".into());
                }
                Err(mpsc::TryRecvError::Empty) => {}
            }
        }
        if let Some(bundle) = &mut self.recovery_bundle {
            bundle.poll();
        }
        if crate::worker::termination_requested() {
            self.execution.stop();
        }
        self.update_status.poll();
        self.project_updates.poll();
        if self.execution.stopping() {
            self.project_updates.cancel();
        }
        self.cloud_credentials.poll(ctx);
        if let Some(rx) = &self.status_refresh {
            match rx.try_recv() {
                Ok((provider, config, result)) => {
                    self.status_refresh = None;
                    if provider == self.catalog.active
                        && config == self.c
                        && !self.status_cancel.load(Ordering::Relaxed)
                    {
                        self.accept_status(result);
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
                    self.navigation.open(&page);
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
        self.workbench
            .set_notifications(self.catalog.settings.notifications);
        self.workbench.set_units(self.catalog.settings.binary_units);
        self.workbench.advance(
            ctx,
            &self.catalog.profiles,
            self.schedules_paused
                || self.legacy_permit.is_some()
                || self.pending.is_some()
                || self.quit
                || self.editor.is_some()
                || self.wizard.is_some()
                || self.local_backup.is_some()
                || self.provision.is_some()
                || self.mount_setup.is_some()
                || self.credential_guide
                || self.cloud_credentials.busy(),
            self.legacy_permit.is_some()
                || self.pending.is_some()
                || (self.backup_review.is_some() || self.computer_recovery.is_some())
                || self.quit
                || self.credential_guide
                || self.cloud_credentials.busy(),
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
                Event::LocalCreated(profile) => {
                    if let Some(wizard) = &mut self.local_backup {
                        wizard.clear_password();
                        wizard.created = Some(profile);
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
                Event::Warning(e) => {
                    self.reconnect_pending = None;
                    self.error = Some(e);
                }
                Event::History(e) => {
                    self.entries.push(e);
                    if self.entries.len() > 500 {
                        self.entries.remove(0);
                    }
                }
                Event::AccountTypes(types) => {
                    self.account_types = Some(types);
                }
                Event::Status(s) => self.accept_status(s),
                Event::Exclusions(text) => {
                    self.original = text.clone();
                    self.excludes = text;
                }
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
                    self.local_backup = None;
                    self.status_cancel.store(true, Ordering::Relaxed);
                    self.c = catalog.active_config().clone();
                    self.settings = catalog.settings.clone();
                    self.catalog = catalog;
                    self.status = Status::default();
                    self.last_capacity = None;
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
                            self.reconnect_pending = None;
                            self.save_pending = None;
                            self.refresh_after = false;
                            if let Some(wizard) = &mut self.local_backup {
                                wizard.failed(e.clone());
                            }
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
        let adapter_busy = self.legacy_permit.is_some() || self.setup_running();
        match self.workbench.stop_outcome(adapter_busy) {
            crate::job_runtime::StopOutcome::Ready => {
                self.pending = None;
                self.password.zeroize();
                self.send(Action::Shutdown, String::new(), false);
            }
            crate::job_runtime::StopOutcome::Blocked => {
                self.execution.keep_open();
                self.quit = false;
                self.error = Some("Vaultbox could not save the cancelled queue. It remains open so you can review the journal error in Activity.".into());
            }
            _ => {}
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
            || self.local_backup.is_some()
    }
    pub(crate) fn reset_theme(&mut self) {
        self.theme = Theme::new();
    }
    pub(crate) fn draw(&mut self, ctx: &egui::Context) {
        if self.preference_exit_saving && self.legacy_permit.is_none() {
            self.preference_exit_saving = false;
            if self.settings == self.catalog.settings
                && let Some(action) = self.preference_exit.take()
            {
                self.finish_preference_exit(action);
            }
        }
        if self.quit
            && self.navigation.page() == Page::Settings as usize
            && self.settings != self.catalog.settings
        {
            self.quit = false;
            self.request_preference_exit(PreferenceExit::Quit);
        }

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
        let modal = self.preference_exit.is_some()
            || self.support_report.is_some()
            || self.recovery_bundle.is_some()
            || (self.backup_review.is_some() || self.computer_recovery.is_some())
            || self.support_pending.is_some()
            || self.workbench.has_drafts()
            || self.mount_setup.is_some()
            || self.provision.is_some()
            || self.pending.is_some()
            || self.cleanup
            || self.quit
            || self.editor.is_some()
            || self.remove.is_some()
            || self.wizard.is_some()
            || self.local_backup.is_some();
        egui::SidePanel::left("navigation")
            .exact_width(if ctx.screen_rect().width() < 900. {
                200.
            } else {
                236.
            })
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
                let navigation_height = ui.available_height();
                let compact_navigation = navigation_height < 750.;
                egui::ScrollArea::vertical()
                    .id_salt("all-navigation")
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        ui.vertical(|ui| {
                            ui.add_space(8.);
                            ui.heading(RichText::new("Vaultbox").size(25.).strong());
                            if !compact_navigation {
                                ui.label(RichText::new("Your storage, together").small().weak());
                            }
                            ui.add_space(if compact_navigation { 8. } else { 26. });
                            ui.label(RichText::new("STORAGE").small().weak());
                            ui.add_enabled_ui(
                                !self.legacy_permit.is_some() && !modal && !self.workbench.active(),
                                |ui| {
                                    egui::ScrollArea::vertical()
                                        .id_salt("providers-sidebar")
                                        .max_height(if compact_navigation { 84. } else { 180. })
                                        .show(ui, |ui| {
                                            for p in self.catalog.profiles.clone() {
                                                let selected = p.id == self.catalog.active;
                                                if crate::design::nav_status(
                                                    ui,
                                                    &p.config.name,
                                                    self.provider_brand(&p)
                                                        .map(Icon::Provider)
                                                        .unwrap_or(Icon::Storage),
                                                    selected,
                                                    self.workbench.provider_status(&p),
                                                )
                                                .clicked()
                                                    && !selected
                                                {
                                                    self.request_preference_exit(
                                                        PreferenceExit::Provider(p.id),
                                                    );
                                                }
                                            }
                                        });
                                    if nav(ui, "Add storage", Icon::Add, false).clicked() {
                                        self.request_preference_exit(PreferenceExit::AddStorage);
                                    }
                                },
                            );
                            ui.add_space(18.);
                            ui.separator();
                            ui.add_space(8.);
                            ui.label(RichText::new("SELECTED STORAGE").small().weak());
                            ui.add_enabled_ui(!modal, |ui| {
                                for (page, label, icon) in [
                                    (Page::Overview, "Overview", Icon::Overview),
                                    (Page::Files, "Files", Icon::Folder),
                                    (Page::Backups, "Backups", Icon::Backup),
                                    (Page::Security, "Connection & security", Icon::Shield),
                                ] {
                                    if nav(
                                        ui,
                                        label,
                                        icon,
                                        self.navigation.page() == page as usize
                                            || (page == Page::Backups
                                                && self.navigation.page() == 3)
                                            || (page == Page::Security
                                                && self.navigation.page() == 7),
                                    )
                                    .clicked()
                                    {
                                        self.request_preference_exit(PreferenceExit::Page(page));
                                    }
                                }
                            });
                        });
                        ui.add_space((navigation_height - ui.min_size().y - 265.).max(16.));
                        ui.separator();
                        ui.label(RichText::new("VAULTBOX").small().weak());
                        ui.add_enabled_ui(!modal, |ui| {
                            if nav(
                                ui,
                                "Activity",
                                Icon::Activity,
                                matches!(self.navigation.page(), 4 | 8),
                            )
                            .clicked()
                            {
                                self.request_preference_exit(PreferenceExit::Page(Page::Activity));
                            }
                            if nav(ui, "Settings", Icon::Settings, self.navigation.page() == 6)
                                .clicked()
                            {
                                self.navigation.go(Page::Settings);
                            }
                            if nav(
                                ui,
                                "Getting started",
                                Icon::Overview,
                                self.navigation.page() == 9,
                            )
                            .clicked()
                            {
                                self.request_preference_exit(PreferenceExit::Page(Page::Guide));
                            }
                        });
                        if ui
                            .add_enabled_ui(!modal, |ui| {
                                nav(ui, "Quit Vaultbox", Icon::Quit, false)
                            })
                            .inner
                            .clicked()
                        {
                            self.request_preference_exit(PreferenceExit::Quit);
                        }
                        if ui
                            .add_enabled(
                                !modal,
                                egui::Button::new(RichText::new("About Vaultbox").small().weak())
                                    .frame(false),
                            )
                            .on_hover_text("Version, credits and project links")
                            .clicked()
                        {
                            self.navigation.preferences(Preferences::About);
                        }
                    });
            });
        egui::TopBottomPanel::bottom("operation-status")
            .frame(
                egui::Frame::none()
                    .fill(ctx.style().visuals.panel_fill)
                    .inner_margin(egui::Margin::symmetric(24., 8.)),
            )
            .show(ctx, |ui| {
                let status = if self.workbench.active() {
                    self.workbench.status()
                } else if self.schedules_paused
                    && self.legacy_permit.is_none()
                    && self.notice == "Ready"
                {
                    "Scheduled backups paused".into()
                } else {
                    self.notice.clone()
                };
                crate::design::status_header(
                    ui,
                    &status,
                    self.legacy_permit.is_some() || self.workbench.running(),
                    |ui| {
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
                            self.request_preference_exit(PreferenceExit::Page(Page::Activity));
                        }
                        if self.workbench.waiting_for_cloud_unlock()
                            && ui.small_button("Unlock cloud credentials")
                                .on_hover_text("Open the encrypted cloud credential store in Settings. Waiting jobs continue when their requirements are met.")
                                .clicked()
                        {
                            self.navigation.preferences(Preferences::Credentials);
                        }
                        if self.schedules_paused
                            && ui.small_button("Resume schedules")
                                .on_hover_text("Allow due automatic backups to run again. Network, source-drive and credential checks still apply.")
                                .clicked()
                        {
                            self.schedules_paused = false;
                        }
                        if self.legacy_permit.is_some()
                            && ui.small_button("Cancel operation").clicked()
                        {
                            self.cancel.store(true, Ordering::Relaxed);
                            self.notice = "Cancelling safely...".into();
                        }
                    },
                );
                self.workbench.compact_progress_ui(ui);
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
                    .inner_margin(if ctx.screen_rect().width() < 900. { 16. } else { 28. }),
            )
            .show(ctx, |ui| {
                if self.navigation.page() == 6 {
                    ui.add_enabled_ui(!modal, |ui| {
                        self.settings_actions(ui);
                        self.settings_header(ui);
                    });
                }
                let content_width = ui.available_width();
                egui::ScrollArea::vertical()
                    .id_salt(("main-scroll", self.navigation.page(), if self.navigation.page() == Page::Settings as usize { self.navigation.settings() } else { 0 }, &self.catalog.active))
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        ui.set_width(content_width);
                        ui.add_space(10.);
                        if self.update_status.state == crate::update_status::State::Changed {
                            egui::Frame::group(ui.style()).inner_margin(12.).show(ui, |ui| {
                                ui.strong("Update installed — restart when ready");
                                ui.label(self.update_status.description());
                                if ui.add_enabled(!modal, egui::Button::new("Review quit options…")).clicked() {
                                    self.quit = true;
                                }
                                ui.small("Let active jobs finish first. Keeping Vaultbox in the background continues using this running build.");
                            });
                            ui.add_space(12.);
                        }
                        if crate::cloud_store::waiting() {
                            ui.group(|ui|{ui.strong("Cloud credentials are locked");ui.label("Cloud jobs wait until you unlock credentials. Existing mount processes must be stopped separately.");if ui.button("Unlock cloud credentials").clicked(){self.navigation.preferences(Preferences::Credentials);}});
                            ui.add_space(12.);
                        }
                        let interrupted = self.workbench.recovery_count();
                        if interrupted > 0 {
                            egui::Frame::group(ui.style()).inner_margin(12.).show(ui, |ui| {
                                ui.colored_label(ui.visuals().warn_fg_color, RichText::new(if interrupted == 1 { "1 interrupted storage job needs review".to_owned() } else { format!("{interrupted} interrupted storage jobs need review") }).strong());
                                ui.label("Completion could not be confirmed. Automatic backups for affected storage are held; interrupted operations are never replayed automatically.");
                                if ui.button("Review interrupted jobs").clicked() {
                                    self.navigation.go(Page::Activity);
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
                                    crate::error_help::show(ui, &error, false);
                                    ui.horizontal(|ui| {
                                        if ui.add_enabled(!modal, egui::Button::new("Review activity")).clicked() {
                                            self.navigation.go(Page::Activity);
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
                                    || matches!(self.navigation.page(), 0 | 1 | 2 | 4 | 6 | 8 | 9)),
                            |ui| match self.navigation.page() {
                                0 => self.overview(ui),
                                1 => self.files(ui),
                                2 => self.backups(ui),
                                3 => self.exclusions(ui),
                                4 => self.activity_hub(ui),
                                5 => self.security(ui),
                                6 => self.settings_page(ui),
                                8 => self.activity_hub(ui),
                                9 => self.getting_started(ui),
                                _ => self.providers(ui),
                            },
                        );
                    });
            });
        if self.legacy_permit.is_none()
            && self.account_types.is_some()
            && let Some(profile) = self.reconnect_pending.take()
        {
            self.reconnect_account(profile);
        }
        if let Some(destination) = self.workbench.take_error_destination() {
            match destination {
                crate::error_help::Destination::Connection => self.navigation.go(Page::Security),
                crate::error_help::Destination::Reconnect => {
                    self.navigation.go(Page::Security);
                    if let Some(profile) = self
                        .catalog
                        .profiles
                        .iter()
                        .find(|p| p.id == self.catalog.active)
                        .cloned()
                    {
                        self.reconnect_account(profile);
                    }
                }
                crate::error_help::Destination::Backups => {
                    self.navigation.backups(Backup::Snapshots);
                }
                crate::error_help::Destination::Credentials => {
                    self.navigation.preferences(Preferences::Credentials);
                }
                crate::error_help::Destination::Activity => self.navigation.go(Page::Activity),
            }
        }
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
        self.preference_exit_dialog(ctx);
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

impl Gui {
    fn credential_guide_ui(&mut self, ctx: &egui::Context) {
        let idle = !self.workbench.running()
            && self.legacy_permit.is_none()
            && !self.wizard.as_ref().is_some_and(|w| w.busy());
        crate::dialog::window(ctx, "Protect your cloud connections")
            .default_width(640.)
            .show(ctx, |ui| {
                if let Some(wizard) = &self.wizard {
                    ui.strong(format!("Connecting {}", wizard.name));
                    ui.label(
                        "Your provider and account details are kept while you complete this step.",
                    );
                    ui.add_space(8.);
                }
                self.cloud_credentials.show_guided(ui, idle);
                ui.separator();
                let ready = crate::cloud_store::unlocked() && !self.cloud_credentials.busy();
                ui.horizontal_wrapped(|ui| {
                    if ui
                        .add_enabled(
                            ready,
                            egui::Button::new(if self.wizard.is_some() {
                                "Continue to connection"
                            } else {
                                "Connect storage"
                            }),
                        )
                        .clicked()
                    {
                        self.credential_guide = false;
                        if self.wizard.is_none() {
                            self.new_provider();
                        }
                    }
                    if ui
                        .add_enabled(
                            !self.cloud_credentials.busy(),
                            egui::Button::new(if self.wizard.is_some() {
                                "Back to connection"
                            } else {
                                "Back to getting started"
                            }),
                        )
                        .clicked()
                    {
                        self.credential_guide = false;
                        self.cloud_credentials.clear_input();
                    }
                });
            });
    }

    fn wizard_ui(&mut self, ctx: &egui::Context) {
        if self.credential_guide {
            self.credential_guide_ui(ctx);
            return;
        }
        let Some(mut wizard) = self.wizard.take() else {
            return;
        };
        let outcome = crate::connection_ui::show(ctx, &mut wizard, self.legacy_permit.is_none());
        if outcome.protection {
            self.cloud_credentials.prepare_guided(ctx);
            self.credential_guide = true;
            self.wizard = Some(wizard);
            return;
        }
        if outcome.local {
            wizard.cancel();
            self.local_backup = Some(Default::default());
            return;
        }
        if outcome.import {
            self.import_provider();
            return;
        }
        if outcome.add {
            let id = match wizard
                .audit
                .as_ref()
                .map(|a| Ok(a.provider_id.clone()))
                .unwrap_or_else(|| self.catalog.next_id())
            {
                Ok(id) => id,
                Err(error) => {
                    wizard.error = Some(error.to_string());
                    self.wizard = Some(wizard);
                    return;
                }
            };
            let home = PathBuf::from(std::env::var_os("HOME").unwrap_or_default());
            let provider = crate::onboarding::PROVIDERS[wizard.provider];
            let brand = crate::provider_logo::Brand::from_backend(provider.backend)
                .or_else(|| crate::provider_logo::Brand::from_name(provider.name))
                .map(|brand| brand.key().to_string());
            self.register_completed(crate::registration::Completed::cloud(
                &home,
                id,
                wizard.name.clone(),
                &wizard.remote,
                brand,
            ));
            self.navigation.go(Page::Overview);
        }
        if !outcome.close {
            self.wizard = Some(wizard);
        } else {
            if wizard.renewal && wizard.phase() == crate::onboarding::Phase::Saved {
                self.recheck_after_reconnection();
            }
            wizard.cancel();
        }
    }
}

impl Gui {
    fn provision_ui(&mut self, ctx: &egui::Context) {
        let Some(mut wizard) = self.provision.take() else {
            return;
        };
        let mut keep = true;
        crate::dialog::window(ctx, "Set up encrypted storage").default_width(620.).show(ctx,|ui|{
            ui.style_mut().wrap_mode = Some(egui::TextWrapMode::Wrap);
            ui.strong(&wizard.source.config.name);
            let body_width = ui.available_width().min(600.);
            egui::ScrollArea::vertical().id_salt("encryption-setup-body").max_height((ctx.screen_rect().height()-200.).clamp(100.,500.)).show(ui, |ui| {
            ui.set_max_width(body_width);
            if let Some(profile)=&wizard.created {
                ui.heading("Encrypted storage created");
                ui.label(if wizard.kind==crate::provision::Kind::Live {"The encrypted remote is ready for file browsing. Mount setup is a separate step."}else{"The encrypted backup repository is ready. Add it to Vaultbox, then create a backup plan."});
                ui.label(if wizard.kind==crate::provision::Kind::Live {profile.config.vault_remote.clone()}else{profile.config.repository.clone()});
                if ui.add_enabled(!self.legacy_permit.is_some(),egui::Button::new("Add workflow to Vaultbox")).clicked(){let brand = self.provider_brand(&wizard.source).map(|brand| brand.key().to_string());self.register_completed(crate::registration::Completed::profile(profile.clone(), brand));}
                ui.small("If adding the workflow fails, retry or close this window and import it later using the identifier above. Closing does not delete the created storage.");
            } else {
                ui.label(format!("Step {} of 3",wizard.step+1));
                match wizard.step {
                    0=>{ui.heading("Choose the workflow");ui.radio_value(&mut wizard.kind,crate::provision::Kind::Live,"Encrypted live files");ui.radio_value(&mut wizard.kind,crate::provision::Kind::Backups,"Versioned encrypted backups");ui.label("A new workflow is created alongside your existing storage. Existing credentials, vaults, and repositories are preserved.");field(ui,"Workflow name",&mut wizard.name);field(ui,"New folder inside the provider",&mut wizard.folder);if ui.button("Continue").clicked(){wizard.step=1;}},
                    1=>{ui.heading("Save your recovery secrets");ui.label("Use a unique password or passphrase of at least 16 characters. Save it in a separate password manager; your provider login cannot recover encrypted data.");if crate::password_prompt::field(ui,"encryption-password","Encryption password","Enter a new encryption password",&mut wizard.password,true).changed(){wizard.recovery=false;}crate::password_prompt::field(ui,"encryption-confirm","Confirm encryption password","Enter the same password again",&mut wizard.confirm,true);
                        if wizard.kind==crate::provision::Kind::Live {if crate::password_prompt::field(ui,"encryption-salt","Recovery salt — save with your password","Enter your recovery salt",&mut wizard.salt,true).changed(){wizard.recovery=false;}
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
    #[test]
    fn restored_local_folders_do_not_require_a_remote_mount() {
        let config = vaultbox::Config::defaults(std::path::Path::new("/home/fixture"));
        assert_eq!(
            super::file_manager_mount_root(&config, &config.backup_mount.join("snapshots/latest")),
            Some(config.backup_mount.as_path())
        );
        assert_eq!(
            super::file_manager_mount_root(&config, &config.vault_mount.join("Documents")),
            Some(config.vault_mount.as_path())
        );
        assert!(
            super::file_manager_mount_root(&config, std::path::Path::new("/tmp/restored-file"))
                .is_none()
        );
    }

    use super::*;
    use std::path::Path;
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

#[cfg(test)]
#[path = "gui_workflow_tests.rs"]
mod workflow_tests;
