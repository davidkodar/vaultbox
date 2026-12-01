//! Reviewed user-environment recovery; never reinstalls packages or applies settings.
use anyhow::{Context, Result, ensure};
use eframe::egui;
use serde::{Deserialize, Serialize};
use std::{
    fs,
    io::Write,
    os::unix::fs::{DirBuilderExt, PermissionsExt},
    path::{Path, PathBuf},
    process::Command,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc::{self, Receiver},
    },
    time::Duration,
};
use vaultbox::catalog::Profile;

pub const SNAPSHOT_TAG: &str = "vaultbox-computer-recovery";

const GUIDE: &str = include_str!("../docs/COMPUTER_RECOVERY.md");
/// Shared plain-language scope for both fresh-install onboarding and recovery.
pub fn recovery_scope(ui: &mut egui::Ui, expanded: bool) {
    egui::CollapsingHeader::new("What can I recover — and what needs a separate step?")
        .default_open(expanded).show(ui, |ui| {
            ui.label("Each successful backup saves a restore point for the included files. Later backups reuse unchanged data, so you choose a saved date without managing full/incremental backup chains.");
            for (title, text) in [
                ("Files and settings you selected", "Personal files, desktop/app settings and selected browser profiles can be restored if they were included and readable. Exclusions, skipped folders and backup errors can leave gaps. Check the kit's inventory and notices; a setup tag alone is not proof of completeness."),
                ("Apps: a checklist for reinstallation", "The kit records package names, not package binaries. After restoring, review individual compatible packages and open the system installer in your terminal. It asks for confirmation; versions and availability can change. Other package lists remain a manual checklist."),
                ("Before applying recovered settings", "Restore into a new folder first: Vaultbox rejects an existing destination and verifies restored files. Compare OS, desktop and app versions, usernames, paths and hardware. Close the affected apps and preserve their current settings before applying one component. After a verified restore, Review and apply recovered setup compares files, lets you choose replacements and saves private undo copies before applying. It does not merge databases or migrate incompatible settings."),
                ("Keep these recovery keys separately", "You need access to the storage and the original backup password before reading the kit. Browser and desktop keyrings may still need their old passwords. Cloud accounts may need a fresh sign-in. Vaultbox cannot recover hardware-held private keys or bypass encryption."),
                ("Outside this computer-setup preset", "The operating system, partitions, boot setup, system-wide configuration and services are not included by this preset. Custom app locations and linked folders' external targets need separate selection. Downloads and private keys are optional. Vaultbox does not automatically overwrite your live desktop or run the package list as commands."),
            ] {
                egui::Frame::group(ui.style()).inner_margin(10.).rounding(8.).show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.strong(title);
                    ui.label(text);
                });
                ui.add_space(6.);
            }
        });
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Component {
    pub name: String,
    pub description: String,
    pub paths: Vec<PathBuf>,
    pub selected: bool,
}
fn existing(home: &Path, paths: &[&str]) -> Vec<PathBuf> {
    paths
        .iter()
        .map(|p| home.join(p))
        .filter(|p| p.is_dir())
        .collect()
}
pub fn components(home: &Path) -> Vec<Component> {
    [
        ("Desktop and app settings", "User configuration, including Omarchy/Hyprland, KDE or GNOME settings when present. May contain account secrets.", vec![".config"], true),
        ("App data and desktop keyrings", "Themes, app databases, local application data and keyring files. Can be large; a keyring may still need its original password.", vec![".local/share"], true),
        ("Firefox profiles", "Bookmarks, history, extensions and saved logins together. Close Firefox before backing up or restoring. Keep your Primary Password separately.", vec![".mozilla", ".var/app/org.mozilla.firefox/.mozilla", "snap/firefox/common/.mozilla"], true),
        ("Other Flatpak app data", "Sandboxed apps' settings and data. Downloaded cache files are excluded. May overlap Firefox; restic deduplicates repeated data.", vec![".var/app"], false),
        ("SSH and GPG keys", "Private identities, trust databases and agent configuration. Keep key passphrases separately; hardware-held private keys are not copied.", vec![".ssh", ".gnupg"], false),
        ("Personal files", "Documents, Pictures, Music, Videos and Desktop folders at their conventional home locations. Add custom locations in Backup settings.", vec!["Documents", "Pictures", "Music", "Videos", "Desktop"], true),
    ].into_iter().filter_map(|(name, description, paths, selected)| {
        let paths = existing(home, &paths);
        (!paths.is_empty()).then(|| Component { name: name.into(), description: description.into(), paths, selected })
    }).collect()
}
fn session_components(home: &Path) -> (Vec<Component>, Vec<String>) {
    let mut result = components(home);
    for (variable, name, description) in [
        (
            "XDG_CONFIG_HOME",
            "Desktop and app settings",
            "User configuration in the current XDG_CONFIG_HOME location; may contain account secrets.",
        ),
        (
            "XDG_DATA_HOME",
            "App data and desktop keyrings",
            "Application data in the current XDG_DATA_HOME location; may contain secrets and large databases.",
        ),
    ] {
        let Some(path) = std::env::var_os(variable)
            .map(PathBuf::from)
            .filter(|p| p.is_absolute() && p.is_dir())
        else {
            continue;
        };
        if let Some(component) = result.iter_mut().find(|c| c.name == name) {
            if !component.paths.contains(&path) {
                component.paths.push(path);
            }
        } else {
            result.push(Component {
                name: name.into(),
                description: description.into(),
                paths: vec![path],
                selected: true,
            });
        }
    }
    let config_home = std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .unwrap_or_else(|| home.join(".config"));
    let folders = crate::user_directories::discover(home, &config_home);
    result.retain(|component| component.name != "Personal files");
    if !folders.personal.is_empty() {
        result.push(Component {
            name: "Personal files".into(),
            description: "Documents, pictures, music, videos and desktop folders from your Linux desktop settings. Review the included locations before continuing.".into(),
            paths: folders.personal,
            selected: true,
        });
    }
    if !folders.downloads.is_empty() {
        result.push(Component {
            name: "Downloads".into(),
            description: "Optional: downloaded files may be replaceable or large. Select this if it contains anything you want to keep.".into(),
            paths: folders.downloads,
            selected: false,
        });
    }
    (result, folders.notes)
}

/// Target known disposable locations. Never exclude generic 'data' or 'backup' folders.
pub fn exclusions(home: &Path) -> Vec<String> {
    [
        ".cache",
        ".local/share/Trash",
        ".var/app/*/cache",
        ".config/google-chrome/*/Cache",
        ".config/google-chrome/*/Code Cache",
        ".config/chromium/*/Cache",
        ".config/chromium/*/Code Cache",
        ".config/BraveSoftware/Brave-Browser/*/Cache",
        ".config/Code/Cache",
        ".config/Code/CachedData",
        ".config/Code/GPUCache",
    ]
    .into_iter()
    .map(|p| home.join(p).display().to_string())
    .collect()
}
#[derive(Debug, Serialize, Deserialize)]
pub struct Inventory {
    pub format_version: u32,
    pub created: u64,
    pub original_home: PathBuf,
    pub os_release: String,
    pub desktop: String,
    pub omarchy_detected: bool,
    pub sources: Vec<PathBuf>,
    pub extra_excludes: Vec<String>,
    pub configured_excludes: String,
    pub shell_configuration: bool,
    #[serde(default)]
    pub source_mounts: Option<Vec<crate::source_mounts::Guard>>,
    pub packages: Vec<PackageList>,
    pub notes: Vec<String>,
}
#[derive(Debug, Serialize, Deserialize)]
pub struct PackageList {
    pub tool: String,
    pub output: String,
}
fn available(name: &str) -> bool {
    std::env::var_os("PATH").is_some_and(|v| {
        std::env::split_paths(&v).any(|p| {
            fs::metadata(p.join(name))
                .is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
        })
    })
}
fn private_file(path: &Path, bytes: &[u8]) -> Result<()> {
    use std::os::unix::fs::OpenOptionsExt;
    let mut file = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)?;
    file.write_all(bytes)?;
    file.sync_all()?;
    Ok(())
}
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct Recipe {
    pub home: PathBuf,
    pub kit_root: PathBuf,
    pub kit_guard: Option<crate::source_mounts::Guard>,
    pub extra_excludes: Vec<String>,
    pub expected_excludes: String,
    pub include_shell: bool,
}
impl Recipe {
    pub fn validate(&self) -> Result<()> {
        vaultbox::sandbox::require_native(vaultbox::sandbox::COMPUTER)?;
        ensure!(
            self.home.is_absolute() && self.kit_root.is_absolute(),
            "Recovery recipe paths must be absolute"
        );
        if let Some(guard) = &self.kit_guard {
            crate::source_mounts::coverage(
                std::slice::from_ref(guard),
                std::slice::from_ref(&self.kit_root),
            )?;
        }
        ensure!(
            self.extra_excludes
                .iter()
                .all(|p| !p.is_empty() && !p.chars().any(char::is_control)),
            "Invalid recovery exclusions"
        );
        Ok(())
    }
    pub fn review(&self, sources: &[PathBuf], configured: &Path) -> Result<()> {
        self.validate()?;
        ensure!(
            std::env::var_os("HOME").map(PathBuf::from).as_ref() == Some(&self.home),
            "This computer-backup plan belongs to a different home; prepare a new plan on this computer"
        );
        ensure!(
            fs::read_to_string(configured)? == self.expected_excludes,
            "Exclusions changed since this computer plan was reviewed. Review the plan's exclusions before running again"
        );
        vaultbox::backup_sources::validate(sources, configured)?;
        Ok(())
    }
    pub fn refresh(
        &self,
        sources: &[PathBuf],
        configured: &Path,
        guards: Option<&[crate::source_mounts::Guard]>,
        cancel: &AtomicBool,
    ) -> Result<PathBuf> {
        self.review(sources, configured)?;
        if let Some(guards) = guards {
            crate::source_mounts::coverage(guards, sources)?;
            crate::source_mounts::verify(guards, cancel)?;
        }
        if let Some(guard) = &self.kit_guard {
            crate::source_mounts::verify(std::slice::from_ref(guard), cancel)?;
        }
        prepare(&self.home, &self.kit_root, Selection { sources: sources.to_vec(), excludes: self.extra_excludes.clone(), include_shell: self.include_shell, protect_drives: guards.is_some(), discovery_notes: vec!["Generated freshly for a recurring computer-setup backup. Applications were not closed automatically; active databases may require an app-specific backup or a retry with the app closed.".into()] }, configured, cancel)
    }
}

struct Selection {
    sources: Vec<PathBuf>,
    excludes: Vec<String>,
    include_shell: bool,
    protect_drives: bool,
    discovery_notes: Vec<String>,
}
fn prepare(
    home: &Path,
    state: &Path,
    selection: Selection,
    configured_excludes: &Path,
    cancel: &AtomicBool,
) -> Result<PathBuf> {
    let Selection {
        sources,
        excludes,
        include_shell,
        protect_drives,
        discovery_notes,
    } = selection;
    ensure!(
        home.is_absolute() && !sources.is_empty(),
        "Select at least one component"
    );
    for source in &sources {
        ensure!(
            !fs::symlink_metadata(source)?.file_type().is_symlink(),
            "{} is a symbolic link. Select its actual folder in Backup settings so its contents are protected.",
            source.display()
        );
    }
    vaultbox::backup_sources::validate(&sources, configured_excludes)?;
    let mut inventory = Inventory {
        format_version: 1,
        created: crate::history::now(),
        original_home: home.into(),
        os_release: fs::read_to_string("/etc/os-release").unwrap_or_else(|_| "Unavailable".into()),
        desktop: std::env::var("XDG_CURRENT_DESKTOP").unwrap_or_default(),
        omarchy_detected: home.join(".config/omarchy").is_dir(),
        sources: sources.clone(),
        extra_excludes: excludes,
        configured_excludes: fs::read_to_string(configured_excludes)?,
        shell_configuration: include_shell,
        source_mounts: if protect_drives {
            Some(crate::source_mounts::capture_cancellable(&sources, cancel)
                .context("Cannot remember source drives. Reconnect the intended drives and retry. If this filesystem has no UUID, explicitly turn off drive checks to continue without them")?)
        } else {
            None
        },
        packages: vec![],
        notes: discovery_notes,
    };
    if !protect_drives {
        inventory.notes.push("Source-drive checks were explicitly turned off. Directory existence does not prove the expected drive is connected.".into());
    }
    for (tool, args) in [
        ("pacman", vec!["-Q"]),
        ("pacman", vec!["-Qqe"]),
        ("pacman", vec!["-Qqm"]),
        (
            "rpm",
            vec!["-qa", "--qf", "%{NAME} %{VERSION}-%{RELEASE}.%{ARCH}\n"],
        ),
        (
            "dpkg-query",
            vec!["-W", "-f=${binary:Package} ${Version}\n"],
        ),
        ("apt-mark", vec!["showmanual"]),
        (
            "flatpak",
            vec![
                "list",
                "--app",
                "--columns=application,branch,origin,installation",
            ],
        ),
    ] {
        ensure!(!cancel.load(Ordering::Relaxed), "Preparation cancelled");
        if available(tool) {
            match crate::process::capture(Command::new(tool).args(&args), Duration::from_secs(15), cancel) {
                Ok(output) => inventory.packages.push(PackageList { tool: format!("{tool} {}", args.join(" ")), output }),
                Err(_) => inventory.notes.push(format!("Could not collect {}. App inventory may be incomplete; settings backup can still proceed.", tool)),
            }
        }
    }
    if inventory.packages.is_empty() {
        inventory.notes.push(
            "No supported package inventory was collected. Record installed apps separately."
                .into(),
        );
    }
    ensure!(!cancel.load(Ordering::Relaxed), "Preparation cancelled");
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(state)?;
    ensure!(
        !fs::symlink_metadata(state)?.file_type().is_symlink(),
        "Recovery inventory folder must not be a symlink"
    );
    let kit = tempfile::Builder::new()
        .prefix("computer-")
        .tempdir_in(state)?;
    fs::set_permissions(kit.path(), fs::Permissions::from_mode(0o700))?;
    if let Some(guards) = &mut inventory.source_mounts {
        guards.extend(crate::source_mounts::capture_cancellable(&[kit.path().into()], cancel)
            .context("Cannot identify the recovery kit's filesystem. Choose UUID-backed storage or explicitly turn off drive checks")?);
    }
    // Shell files are copied into the kit because normal backup sources are folders.
    let shell = kit.path().join("shell-files");
    fs::DirBuilder::new().mode(0o700).create(&shell)?;
    for name in [
        ".bashrc",
        ".bash_profile",
        ".profile",
        ".zshrc",
        ".zprofile",
        ".gitconfig",
    ] {
        if !include_shell {
            break;
        }
        let path = home.join(name);
        if let Ok(meta) = fs::symlink_metadata(&path) {
            if meta.is_file() && meta.len() <= 1024 * 1024 {
                private_file(&shell.join(name), &fs::read(path)?)?;
            } else {
                inventory.notes.push(format!("{name} is a symlink, special file or larger than 1 MiB; include its real source separately."));
            }
        }
    }
    private_file(
        &kit.path().join("inventory.json"),
        &serde_json::to_vec_pretty(&inventory)?,
    )?;
    private_file(&kit.path().join("RECOVERY.md"), GUIDE.as_bytes())?;
    ensure!(!cancel.load(Ordering::Relaxed), "Preparation cancelled");
    Ok(kit.keep())
}

pub enum Outcome {
    Cancel,
    Schedule(Box<crate::plans::Plan>),
    Backup(
        Vec<PathBuf>,
        Vec<String>,
        String,
        Option<Vec<crate::source_mounts::Guard>>,
    ),
    Browse,
}
pub struct Wizard {
    pub profile: Profile,
    home: PathBuf,
    components: Vec<Component>,
    discovery_notes: Vec<String>,
    extra_excludes: Vec<String>,
    omit_disposable: bool,
    include_shell: bool,
    protect_drives: bool,
    acknowledged: bool,
    restore: bool,
    stage: usize,
    worker: Option<Receiver<Result<PathBuf, String>>>,
    cancel: Arc<AtomicBool>,
    kit: Option<PathBuf>,
    error: Option<String>,
}
impl Wizard {
    pub fn new(profile: Profile, home: PathBuf, restore: bool) -> Self {
        let (components, discovery_notes) = session_components(&home);
        Self {
            components,
            discovery_notes,
            extra_excludes: {
                let mut patterns = exclusions(&home);
                if let Some(data) = std::env::var_os("XDG_DATA_HOME")
                    .map(PathBuf::from)
                    .filter(|p| p.is_absolute())
                {
                    patterns.push(data.join("Trash").display().to_string());
                }
                if let Some(config) = std::env::var_os("XDG_CONFIG_HOME")
                    .map(PathBuf::from)
                    .filter(|p| p.is_absolute())
                {
                    let normal = home.join(".config");
                    let extra: Vec<_> = patterns
                        .iter()
                        .filter_map(|pattern| {
                            Path::new(pattern)
                                .strip_prefix(&normal)
                                .ok()
                                .map(|p| config.join(p).display().to_string())
                        })
                        .collect();
                    patterns.extend(extra);
                }
                patterns.sort();
                patterns.dedup();
                patterns
            },
            profile,
            home,
            omit_disposable: true,
            include_shell: true,
            protect_drives: true,
            acknowledged: false,
            restore,
            stage: 0,
            worker: None,
            cancel: Arc::new(AtomicBool::new(false)),
            kit: None,
            error: None,
        }
    }
    pub fn busy(&self) -> bool {
        self.worker.is_some()
    }
    pub fn show(&mut self, ctx: &egui::Context) -> Option<Outcome> {
        if vaultbox::sandbox::flatpak() {
            let mut close = false;
            crate::dialog::window(ctx, "Computer setup recovery").show(ctx, |ui| {
                ui.label(vaultbox::sandbox::COMPUTER);
                close = ui.button("Close").clicked();
            });
            return close.then_some(Outcome::Cancel);
        }
        if let Some(rx) = &self.worker {
            match rx.try_recv() {
                Ok(result) => {
                    self.worker = None;
                    match result {
                        Ok(path) => {
                            self.kit = Some(path);
                            self.stage = 1;
                        }
                        Err(error) => self.error = Some(error),
                    }
                }
                Err(mpsc::TryRecvError::Disconnected) => {
                    self.worker = None;
                    self.error = Some("Inventory worker stopped. No backup was started.".into());
                }
                Err(mpsc::TryRecvError::Empty) => {
                    ctx.request_repaint_after(Duration::from_millis(100));
                }
            }
        }
        let mut result = None;
        crate::dialog::window(ctx, if self.restore { "Recover this computer" } else { "Protect this computer" })
            .default_width(680.).show(ctx, |ui| {
                ui.horizontal(|ui| {
                    let (rect, _) = ui.allocate_exact_size(egui::vec2(36.,36.), egui::Sense::hover());
                    crate::design::icon(ui, rect, crate::design::Icon::Shield, ui.visuals().selection.bg_fill);
                    ui.vertical(|ui| { ui.heading(if self.restore { "Bring your setup back" } else { "Protect your setup" }); ui.label(&self.profile.config.name); });
                });
                ui.add_space(10.);
                if self.restore {
                    recovery_scope(ui, false);
                    ui.label("Recover into a separate folder first. Nothing here installs apps or overwrites your current desktop.");
                    for (index, title) in ["1. Reinstall a compatible Linux desktop", "2. Restore the recovery kit and selected folders", "3. Review and reinstall apps", "4. Apply settings with apps closed", "5. Verify files, browser data and access"].iter().enumerate() {
                        ui.selectable_value(&mut self.stage, index, *title);
                    }
                    ui.separator();
                    ui.label(match self.stage {
                        0 => "Prefer the same distribution, desktop and compatible app versions. Reinstall the OS normally, install Vaultbox and connect the existing backup repository. You need the backup password independently of this computer.",
                        1 => "Browse saved backups, select the recovery kit plus the folders you need, and restore into a NEW staging folder. Open RECOVERY.md and inventory.json there. A verified file restore does not prove every application will work.",
                        2 => "After a verified restore, open Review and apply recovered setup in Backups. Reinstall apps offers reviewed terminal installers for compatible system packages. Other inventories remain checklists; never run inventory text as a script.",
                        3 => "Close affected apps and pause sync. In Review and apply recovered setup, compare one component, check its destination and select replacements. Missing files are selected by default; conflicts are not. Undo copies are saved before applying. Firefox uses a separate profile; keyrings and Firefox may need their original passwords.",
                        _ => "Start each restored app, check sample files and bookmarks, and test password/key access. Cloud accounts, hardware-bound secrets, passkeys and licenses may need reauthentication. Test another small restore before relying on automatic backups.",
                    });
                    ui.horizontal_wrapped(|ui| {
                        if ui.add_enabled(self.stage > 0, egui::Button::new("Previous step")).clicked() { self.stage -= 1; }
                        if ui.add_enabled(self.stage < 4, egui::Button::new("Next step")).clicked() { self.stage += 1; }
                        if ui.button("Browse saved backups").clicked() { result = Some(Outcome::Browse); }
                    });
                } else if self.stage == 0 {
                    ui.label("Step 1 of 2 · Choose what to protect");
                    ui.small("Settings and app data, not an OS image. Packages are inventoried for reinstallation; executable packages are not copied. Custom locations can be added in Backup settings.");
                    ui.add_enabled_ui(!self.busy(), |ui| {
                    let columns = if ui.available_width() >= 560. { 2 } else { 1 };
                    egui::ScrollArea::vertical().id_salt("computer-components").max_height(320.).show(ui, |ui| {
                        for row in self.components.chunks_mut(columns) {
                            ui.columns(columns, |cells| {
                                for (component, cell) in row.iter_mut().zip(cells) {
                                    cell.push_id(&component.name, |ui| {
                                        egui::Frame::group(ui.style()).rounding(8.).inner_margin(12.).show(ui, |ui| {
                                            ui.set_width(ui.available_width());
                                            ui.spacing_mut().item_spacing.y = 6.;
                                            ui.checkbox(&mut component.selected, egui::RichText::new(&component.name).strong());
                                            ui.small(&component.description);
                                            ui.collapsing(format!("{} included folders", component.paths.len()), |ui| { for path in &component.paths { ui.add(egui::Label::new(path.display().to_string()).wrap()); } });
                                        });
                                    });
                                }
                            });
                            ui.add_space(8.);
                        }
                    });
                    ui.small(format!("{} components selected · Scroll to review all {} available components", self.components.iter().filter(|c| c.selected).count(), self.components.len()));
                    if !self.discovery_notes.is_empty() {
                        egui::CollapsingHeader::new(format!("Review folder locations ({})", self.discovery_notes.len()))
                            .default_open(true).show(ui, |ui| {
                                for note in &self.discovery_notes { ui.colored_label(ui.visuals().warn_fg_color, note); }
                            });
                    }
                    ui.checkbox(&mut self.protect_drives, "Check source drives before backup");
                    ui.small("Remember filesystem identities during preparation and recheck before backup. Connect your drives and inspect their files first. Requires local filesystems with UUIDs. Checks continue during backup, but cannot detect every brief disconnect or nested mount change.");
                    if !self.protect_drives { ui.colored_label(ui.visuals().warn_fg_color, "Drive checks are off. An empty mount folder can be mistaken for your files."); }
                    ui.checkbox(&mut self.include_shell, "Include shell startup and Git configuration files");
                    ui.checkbox(&mut self.omit_disposable, "Skip known caches and trash");
                    ui.collapsing("Review exclusion rules", |ui| {
                        ui.small("These rules apply only to this backup. Your provider's existing exclusions also apply and can exclude important files; review them before continuing.");
                        if self.omit_disposable { for pattern in &self.extra_excludes { ui.monospace(pattern); } }
                        ui.label(format!("Existing exclusions: {}", self.profile.config.excludes.display()));
                        match fs::read_to_string(&self.profile.config.excludes) { Ok(text) => { ui.monospace(text); }, Err(_) => { ui.colored_label(ui.visuals().error_fg_color, "Exclusions cannot be read. Fix them in Backup settings first."); } }
                    });
                    ui.checkbox(&mut self.acknowledged, "I have closed the apps being backed up and saved my recovery passwords separately");
                    ui.small("Selected settings may contain secrets. Shell configuration files are copied into a private local recovery kit. The restic backup encrypts their remote copy. After preparation, choose a one-time backup or review a recurring plan. An app left writing can make its files inconsistent.");
                    });
                    if self.busy() { ui.horizontal(|ui| { ui.spinner(); ui.label("Preparing app inventory and recovery guide…"); }); }
                    if ui.add_enabled(!self.busy() && self.acknowledged && self.components.iter().any(|c| c.selected), egui::Button::new("Prepare recovery kit")).clicked() {
                        self.error = None;
                        let home = self.home.clone();
                        let state = std::env::var_os("XDG_STATE_HOME").map(PathBuf::from).unwrap_or_else(|| home.join(".local/state")).join("vaultbox/recovery-kits");
                        let sources = self.components.iter().filter(|c| c.selected).flat_map(|c| c.paths.clone()).collect();
                        let excludes = if self.omit_disposable { self.extra_excludes.clone() } else { vec![] };
                        let configured = self.profile.config.excludes.clone();
                        let selection = Selection { sources, excludes, include_shell: self.include_shell, protect_drives: self.protect_drives, discovery_notes: self.discovery_notes.clone() };
                        let cancel = self.cancel.clone();
                        let (tx, rx) = mpsc::channel(); self.worker = Some(rx);
                        std::thread::spawn(move || { let _ = tx.send(prepare(&home, &state, selection, &configured, &cancel).map_err(|e| format!("{e:#}"))); });
                    }
                } else if let Some(kit) = &self.kit {
                    ui.label("Step 2 of 2 · Review and start encrypted backup");
                    ui.label("The kit contains the OS/app inventory, selected source paths, exclusions, shell configuration copies and a recovery guide. It does not contain the app packages themselves.");
                    ui.small(format!("Private local kit: {}", kit.display()));
                    if let Ok(text) = fs::read(kit.join("inventory.json")) && let Ok(inventory) = serde_json::from_slice::<Inventory>(&text) {
                        ui.label(format!("{} source folders · {} package inventories", inventory.sources.len(), inventory.packages.len()));
                        ui.label(if inventory.source_mounts.is_some() { "Drive checks enabled · expected filesystems will be verified before backup" } else { "Drive checks off · filesystem identities will not be verified" });
                        for note in inventory.notes { ui.colored_label(ui.visuals().warn_fg_color, note); }
                    }
                    ui.label("This queues one backup. The kit stays on this computer if the job fails or is cancelled. Verify the resulting snapshot and restore a small file afterwards.");
                    ui.separator();
                    ui.label("Or create a recurring setup plan: every run generates a fresh package inventory and recovery kit. Apps are not closed automatically; schedule a quiet time and test recovery.");
                    if ui.button("Create recurring computer backup plan…").clicked() {
                        let planned = (|| -> Result<crate::plans::Plan> {
                            let inventory: Inventory = serde_json::from_slice(&fs::read(kit.join("inventory.json"))?)?;
                            let kit_root = kit.parent().context("Missing recovery kit directory")?.to_path_buf();
                            let mut kit_guard = inventory.source_mounts.as_ref().and_then(|guards| guards.last()).cloned();
                            if let Some(guard) = &mut kit_guard { guard.folder = kit_root.clone(); }
                            let source_mounts = inventory.source_mounts.map(|mut guards| { guards.pop(); guards });
                            let plan = crate::plans::Plan { id: crate::jobs::id(), name: "Computer setup".into(), provider_id: self.profile.id.clone(), config: self.profile.config.clone(), folders: inventory.sources, source_mounts, computer: Some(Recipe { home: inventory.original_home, kit_root, kit_guard, extra_excludes: inventory.extra_excludes, expected_excludes: inventory.configured_excludes, include_shell: inventory.shell_configuration }), wait_for_network: true, conditions: Default::default(), interval_hours: 24, enabled: false, next_due: crate::history::now() + 86400, automatic_retention: None,
            hooks: Default::default(), retention: Default::default() };
                            plan.validate()?; Ok(plan)
                        })();
                        match planned { Ok(plan) => result = Some(Outcome::Schedule(Box::new(plan))), Err(e) => self.error = Some(format!("{e:#}")) }
                    }
                    if ui.button("Start encrypted computer backup").clicked() {
                        let mut paths: Vec<_> = self.components.iter().filter(|c| c.selected).flat_map(|c| c.paths.clone()).collect();
                        paths.push(kit.clone());
                        match fs::read(kit.join("inventory.json")).ok().and_then(|bytes| serde_json::from_slice::<Inventory>(&bytes).ok()) {
                            Some(inventory) => result = Some(Outcome::Backup(paths, inventory.extra_excludes, inventory.configured_excludes, inventory.source_mounts)),
                            None => self.error = Some("Recovery inventory could not be read. Close this guide and prepare a new kit before backing up.".into()),
                        }
                    }
                }
                if let Some(error) = &self.error { ui.colored_label(ui.visuals().error_fg_color, error); }
                ui.separator();
                if ui.button("Close guide").clicked() || ui.input(|i| i.key_pressed(egui::Key::Escape)) { result = Some(Outcome::Cancel); }
            });
        result
    }
}
impl Drop for Wizard {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Relaxed);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn recurring_recipe_refreshes_settings_and_refuses_selection_drift() {
        const CHILD: &str = "VAULTBOX_RECIPE_TEST_CHILD";
        if std::env::var_os(CHILD).is_none() {
            let temp = tempfile::tempdir().unwrap();
            let bin = temp.path().join("bin");
            fs::create_dir(&bin).unwrap();
            fs::write(
                bin.join("pacman"),
                "#!/bin/sh\n/bin/cat \"$HOME/package-state\"\n",
            )
            .unwrap();
            fs::set_permissions(bin.join("pacman"), fs::Permissions::from_mode(0o700)).unwrap();
            let mut paths = vec![bin];
            paths.extend(std::env::split_paths(
                &std::env::var_os("PATH").unwrap_or_default(),
            ));
            let output = std::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact", "computer_recovery::tests::recurring_recipe_refreshes_settings_and_refuses_selection_drift"])
                .env(CHILD, "1").env("PATH", std::env::join_paths(paths).unwrap()).env("HOME", temp.path()).output().unwrap();
            assert!(
                output.status.success(),
                "{}\n{}",
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            );
            return;
        }
        let home = PathBuf::from(std::env::var_os("HOME").unwrap());
        let sources = vec![home.join("settings")];
        fs::create_dir(&sources[0]).unwrap();
        let excludes = home.join("excludes");
        fs::write(&excludes, "cache\n").unwrap();
        let recipe = Recipe {
            home: home.clone(),
            kit_root: home.join("kits"),
            kit_guard: None,
            extra_excludes: vec!["scratch".into()],
            expected_excludes: "cache\n".into(),
            include_shell: true,
        };
        let cancel = AtomicBool::new(false);
        fs::write(home.join("package-state"), "first-app 1.0\n").unwrap();
        fs::write(home.join(".bashrc"), "first settings").unwrap();
        let first = recipe.refresh(&sources, &excludes, None, &cancel).unwrap();
        fs::write(home.join("package-state"), "new-app 2.0\n").unwrap();
        fs::write(home.join(".bashrc"), "updated settings").unwrap();
        let second = recipe.refresh(&sources, &excludes, None, &cancel).unwrap();
        assert_ne!(first, second);
        assert_eq!(
            fs::read_to_string(first.join("shell-files/.bashrc")).unwrap(),
            "first settings"
        );
        assert_eq!(
            fs::read_to_string(second.join("shell-files/.bashrc")).unwrap(),
            "updated settings"
        );
        let inventory: Inventory =
            serde_json::from_slice(&fs::read(second.join("inventory.json")).unwrap()).unwrap();
        assert_eq!(inventory.sources, sources);
        assert!(
            inventory
                .packages
                .iter()
                .any(|list| list.tool == "pacman -Q" && list.output == "new-app 2.0\n")
        );
        assert_eq!(inventory.extra_excludes, recipe.extra_excludes);
        assert_eq!(inventory.configured_excludes, recipe.expected_excludes);
        // Exercise the real backup path, including both discovery tags and a fresh kit.
        let mut config = vaultbox::Config::defaults(&home);
        config.repository = home.join("repository").display().to_string();
        config.excludes = excludes.clone();
        config.password_file = None;
        let runtime = crate::operations::Runtime {
            config: &config,
            password: "disposable-recipe-test",
            rclone_config: None,
        };
        crate::process::capture(
            runtime.restic().arg("init"),
            Duration::from_secs(30),
            &cancel,
        )
        .unwrap();
        let result = crate::operations::execute(
            &crate::jobs::Task::Backup {
                hooks: Default::default(),
                computer: Some(Box::new(recipe.clone())),
                folders: sources.clone(),
                tag: Some("vaultbox-plan-fixture".into()),
                source_mounts: None,
                wait_for_network: false,
                conditions: Default::default(),
                extra_excludes: vec![],
                expected_excludes: None,
            },
            &runtime,
            &cancel,
            |_| {},
        )
        .unwrap();
        assert!(
            matches!(result, crate::operations::Output::BackupCompleted { detail: ref message, .. } if message.contains("Fresh computer recovery kit"))
        );
        let snapshots = crate::process::capture(
            runtime.restic().args(["snapshots", "--json"]),
            Duration::from_secs(30),
            &cancel,
        )
        .unwrap();
        let snapshots: serde_json::Value = serde_json::from_str(&snapshots).unwrap();
        let snapshot = &snapshots[0];
        let tags = snapshot["tags"].as_array().unwrap();
        assert!(tags.contains(&serde_json::json!(SNAPSHOT_TAG)));
        assert!(tags.contains(&serde_json::json!("vaultbox-plan-fixture")));
        let paths = snapshot["paths"].as_array().unwrap();
        assert_eq!(paths.len(), 2);
        assert!(!paths.contains(&serde_json::json!(first)));
        assert!(!paths.contains(&serde_json::json!(second)));
        fs::write(&excludes, "changed\n").unwrap();
        assert!(
            recipe
                .refresh(&sources, &excludes, None, &cancel)
                .unwrap_err()
                .to_string()
                .contains("Exclusions changed")
        );
        fs::write(&excludes, &recipe.expected_excludes).unwrap();
        fs::remove_dir(&sources[0]).unwrap();
        assert!(recipe.refresh(&sources, &excludes, None, &cancel).is_err());
        assert_eq!(
            fs::read_dir(&recipe.kit_root).unwrap().count(),
            3,
            "Rejected runs must not create a partial kit"
        );
        assert_eq!(
            sources,
            vec![home.join("settings")],
            "Missing selections stay selected"
        );
    }

    #[test]
    fn kit_roundtrip_records_selection_without_exporting_keyring_contents() {
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path().join("home");
        let source = home.join(".config");
        fs::create_dir_all(&source).unwrap();
        fs::write(home.join(".bashrc"), "# fixture shell settings").unwrap();
        let excludes = temp.path().join("excludes");
        fs::write(&excludes, "target\n").unwrap();
        let path = prepare(
            &home,
            &temp.path().join("kits"),
            Selection {
                sources: vec![source.clone()],
                excludes: vec!["fixture-cache".into()],
                include_shell: true,
                protect_drives: false,
                discovery_notes: vec!["Fixture missing folder notice".into()],
            },
            &excludes,
            &AtomicBool::new(false),
        )
        .unwrap();
        let inventory: Inventory =
            serde_json::from_slice(&fs::read(path.join("inventory.json")).unwrap()).unwrap();
        assert_eq!(inventory.sources, vec![source]);
        assert_eq!(inventory.extra_excludes, vec!["fixture-cache"]);
        assert_eq!(inventory.configured_excludes, "target\n");
        assert!(
            inventory
                .notes
                .contains(&"Fixture missing folder notice".into())
        );
        assert_eq!(
            fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            0o700
        );
        assert_eq!(
            fs::metadata(path.join("inventory.json"))
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o600
        );
        assert!(path.join("RECOVERY.md").is_file());
        assert_eq!(
            fs::read_to_string(path.join("shell-files/.bashrc")).unwrap(),
            "# fixture shell settings"
        );
        assert!(!path.join("keyrings").exists());
        let without_shell = prepare(
            &home,
            &temp.path().join("kits"),
            Selection {
                sources: inventory.sources.clone(),
                excludes: vec![],
                include_shell: false,
                protect_drives: false,
                discovery_notes: vec![],
            },
            &excludes,
            &AtomicBool::new(false),
        )
        .unwrap();
        assert!(!without_shell.join("shell-files/.bashrc").exists());
        let linked = home.join("linked-settings");
        std::os::unix::fs::symlink(&inventory.sources[0], &linked).unwrap();
        let rejected = prepare(
            &home,
            &temp.path().join("linked-kit"),
            Selection {
                sources: vec![linked],
                excludes: vec![],
                include_shell: false,
                protect_drives: false,
                discovery_notes: vec![],
            },
            &excludes,
            &AtomicBool::new(false),
        )
        .unwrap_err();
        assert!(rejected.to_string().contains("symbolic link"));
        assert!(!temp.path().join("linked-kit").exists());
        let cancelled = prepare(
            &home,
            &temp.path().join("cancelled"),
            Selection {
                sources: inventory.sources,
                excludes: vec![],
                include_shell: false,
                protect_drives: false,
                discovery_notes: vec![],
            },
            &excludes,
            &AtomicBool::new(true),
        );
        assert!(cancelled.is_err());
        assert!(!temp.path().join("cancelled").exists());
    }

    #[test]
    fn discovery_exclusions_and_recovery_artifacts_are_scoped_and_private() {
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path().join("home");
        fs::create_dir_all(home.join(".config/omarchy")).unwrap();
        fs::create_dir_all(home.join(".mozilla/firefox")).unwrap();
        fs::create_dir_all(home.join(".ssh")).unwrap();
        let found = components(&home);
        assert!(
            found
                .iter()
                .any(|c| c.name == "Firefox profiles" && c.selected)
        );
        assert!(
            found
                .iter()
                .any(|c| c.name == "SSH and GPG keys" && !c.selected)
        );
        assert!(!found.iter().any(|c| c.name == "Other Flatpak app data"));
        assert!(
            exclusions(&home)
                .iter()
                .all(|p| p.starts_with(home.to_str().unwrap()))
        );
        assert!(
            !exclusions(&home)
                .iter()
                .any(|p| p.contains(".mozilla") || p.contains("keyring"))
        );
        let file = temp.path().join("private");
        private_file(&file, b"fixture").unwrap();
        assert_eq!(
            fs::metadata(&file).unwrap().permissions().mode() & 0o777,
            0o600
        );
        assert!(private_file(&file, b"overwrite").is_err());
    }
}
