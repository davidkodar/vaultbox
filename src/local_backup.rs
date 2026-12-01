//! Local repositories are bound to a filesystem identity and an open directory.
use anyhow::{Context, Result, ensure};
use std::{
    fs::{self, File, OpenOptions},
    os::{
        fd::AsRawFd,
        unix::{
            fs::{MetadataExt, OpenOptionsExt},
            process::CommandExt,
        },
    },
    path::{Path, PathBuf},
    process::Command,
    sync::{atomic::AtomicBool, mpsc},
    time::Duration,
};
use vaultbox::{CapacitySource, Config, DriveIdentity, catalog::Profile};
use zeroize::{Zeroize, Zeroizing};

// A hard-mounted offline NAS may block inside a kernel filesystem call. Keep
// inspection single-flight even if its dialog is closed and opened again.
static INSPECTING: AtomicBool = AtomicBool::new(false);
struct InspectionPermit;
impl InspectionPermit {
    fn acquire() -> Option<Self> {
        INSPECTING
            .compare_exchange(
                false,
                true,
                std::sync::atomic::Ordering::AcqRel,
                std::sync::atomic::Ordering::Relaxed,
            )
            .ok()
            .map(|_| Self)
    }
}
impl Drop for InspectionPermit {
    fn drop(&mut self) {
        INSPECTING.store(false, std::sync::atomic::Ordering::Release);
    }
}

pub const WAITING_NETWORK: &str = "Waiting for NAS. Reconnect the expected network share at its original mount location. No local-folder fallback is allowed.";

pub const WAITING: &str = "Waiting for the local backup drive. Connect and mount the expected drive at its original location.";

pub fn inspect(folder: &Path) -> Result<DriveIdentity> {
    let folder = fs::canonicalize(folder).context("Choose an existing mounted folder")?;
    ensure!(folder.is_dir(), "Choose a folder on the mounted drive");
    Ok(crate::source_mounts::capture(&[folder])?.remove(0))
}

pub fn pin(drive: &DriveIdentity, cancel: &AtomicBool) -> Result<File> {
    ensure!(
        drive.valid(),
        "Incomplete storage identity; reconnect this destination"
    );
    let waiting = if drive.is_network() {
        WAITING_NETWORK
    } else {
        WAITING
    };
    crate::source_mounts::verify(std::slice::from_ref(drive), cancel).context(waiting)?;
    ensure!(
        fs::canonicalize(&drive.folder).context(waiting)? == drive.folder,
        "Storage path changed; reconnect this destination"
    );
    let directory = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW)
        .open(&drive.folder)
        .context(waiting)?;
    crate::source_mounts::verify(std::slice::from_ref(drive), cancel).context(waiting)?;
    let opened = directory.metadata()?;
    let current = fs::metadata(&drive.folder).context(waiting)?;
    ensure!(
        fs::canonicalize(&drive.folder).context(waiting)? == drive.folder,
        "Storage path changed; reconnect this destination"
    );
    ensure!(
        opened.dev() == current.dev() && opened.ino() == current.ino(),
        "{waiting}"
    );
    ensure!(
        !cancel.load(std::sync::atomic::Ordering::Relaxed),
        "Storage check cancelled"
    );
    Ok(directory)
}

// Keep the returned File alive through spawn. fchdir occurs before exec, while
// its descriptor is still open; cwd pins the mount even after CLOEXEC closes it.
// Relative repository access therefore cannot fall through to an empty mountpoint.
pub fn prepare(cmd: &mut Command, cancel: &AtomicBool) -> Result<Option<File>> {
    let Some(encoded) = cmd
        .get_envs()
        .find(|(key, _)| *key == "VAULTBOX_DESTINATION_GUARD")
        .and_then(|(_, value)| value)
        .map(|value| value.to_owned())
    else {
        return Ok(None);
    };
    ensure!(
        Path::new(cmd.get_program())
            .file_name()
            .is_some_and(|name| name == "restic"),
        "Unexpected guarded command"
    );
    let drive: DriveIdentity =
        serde_json::from_str(encoded.to_str().context("Invalid drive identity")?)?;
    let directory = pin(&drive, cancel)?;
    let fd = directory.as_raw_fd();
    cmd.env_remove("VAULTBOX_DESTINATION_GUARD")
        .env("RESTIC_REPOSITORY", ".");
    unsafe {
        cmd.pre_exec(move || {
            if libc::fchdir(fd) == 0 {
                Ok(())
            } else {
                Err(std::io::Error::last_os_error())
            }
        });
    }
    Ok(Some(directory))
}

pub fn capacity(config: &Config, cancel: &AtomicBool) -> Result<vaultbox::capacity::CapacityBytes> {
    let drive = config
        .destination_drive
        .as_ref()
        .context("Missing local destination identity")?;
    let directory = pin(drive, cancel)?;
    let mut stat: libc::statvfs = unsafe { std::mem::zeroed() };
    ensure!(
        unsafe { libc::fstatvfs(directory.as_raw_fd(), &mut stat) } == 0,
        "Cannot read mounted storage capacity"
    );
    let bytes = |blocks: u64| {
        blocks
            .checked_mul(stat.f_frsize)
            .context("Drive capacity overflow")
    };
    Ok(vaultbox::capacity::CapacityBytes {
        total: Some(bytes(stat.f_blocks)?),
        used: Some(bytes(stat.f_blocks.saturating_sub(stat.f_bfree))?),
        free: Some(bytes(stat.f_bavail)?),
    })
}

#[derive(Clone)]
pub struct Spec {
    pub name: String,
    pub drive: DriveIdentity,
    pub existing: bool,
    pub folder: String,
}

pub fn create(spec: &Spec, password: &str, home: &Path, cancel: &AtomicBool) -> Result<Profile> {
    ensure!(
        !spec.name.trim().is_empty(),
        "Give this backup destination a name"
    );
    ensure!(!password.is_empty(), "Enter the backup repository password");
    let parent = pin(&spec.drive, cancel)?;
    let mut drive = spec.drive.clone();
    if !spec.existing {
        crate::provision::validate_password(password)?;
        ensure!(
            !spec.folder.is_empty()
                && spec.folder != "."
                && spec.folder != ".."
                && !spec.folder.contains('/')
                && !spec.folder.chars().any(char::is_control),
            "Choose a new folder name without slashes"
        );
        let name = std::ffi::CString::new(spec.folder.as_str())?;
        ensure!(
            unsafe { libc::mkdirat(parent.as_raw_fd(), name.as_ptr(), 0o700) } == 0,
            "Cannot create a new repository folder: {}. Existing folders are never reused; connect an existing repository instead.",
            std::io::Error::last_os_error()
        );
        drive.folder = drive.folder.join(&spec.folder);
    }
    let id = format!(
        "{}-{}",
        if drive.is_network() { "nas" } else { "local" },
        crate::jobs::id()
    );
    let mut config = Config::defaults(home);
    config.name = spec.name.clone();
    config.vault_enabled = false;
    config.backup_enabled = true;
    config.capacity_source = CapacitySource::Local;
    config.quota_remote.clear();
    config.vault_remote.clear();
    config.ssh_alias.clear();
    config.repository = drive
        .folder
        .to_str()
        .context("Repository path must be UTF-8")?
        .into();
    config.destination_drive = Some(drive);
    config.password_file = None;
    config.folders.clear();
    config.backup_mount = home.join("mnt").join(&id).join("snapshots");
    config.excludes = home
        .join(".config/vaultbox/excludes")
        .join(format!("{id}.txt"));
    config.validate()?;
    let mut cmd = crate::repository_access::command(&config, password);
    if spec.existing {
        cmd.args(["snapshots", "--json"]);
    } else {
        cmd.args(["--no-cache", "init"]);
    }
    crate::process::capture(&mut cmd, Duration::from_secs(120), cancel)
        .context("Repository setup did not complete. Preserve the password and inspect the selected folder; a new repository may have been created. Use Connect existing backup if it is valid")?;
    crate::provision::prepare_excludes(&config.excludes)?;
    Ok(Profile { id, config })
}

pub struct Wizard {
    network: bool,
    step: usize,
    shares: Vec<DriveIdentity>,
    discovery: Option<mpsc::Receiver<Result<Vec<DriveIdentity>, String>>>,
    pub name: String,
    pub path: String,
    pub folder: String,
    pub existing: bool,
    pub password: String,
    confirm: String,
    recovery: bool,
    picker: crate::file_picker::Picker,
    drive: Option<DriveIdentity>,
    inspection: Option<mpsc::Receiver<Result<DriveIdentity, String>>>,
    error: Option<String>,
    pub created: Option<Profile>,
}
pub enum Choice {
    Create(Box<Spec>, Zeroizing<String>),
    Add(Box<Profile>),
    Close,
}
impl Default for Wizard {
    fn default() -> Self {
        Self::new(false)
    }
}
impl Wizard {
    fn new(network: bool) -> Self {
        Self {
            network,
            step: 0,
            shares: Vec::new(),
            discovery: None,
            name: if network {
                "NAS backup"
            } else {
                "Local backup drive"
            }
            .into(),
            path: String::new(),
            folder: "vaultbox-backups".into(),
            existing: false,
            password: String::new(),
            confirm: String::new(),
            recovery: false,
            picker: Default::default(),
            drive: None,
            inspection: None,
            error: None,
            created: None,
        }
    }
}
impl Drop for Wizard {
    fn drop(&mut self) {
        self.password.zeroize();
        self.confirm.zeroize();
    }
}
impl Wizard {
    pub fn network() -> Self {
        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || {
            let _ = tx.send(
                crate::source_mounts::network_shares(&AtomicBool::new(false))
                    .map_err(|e| format!("{e:#}")),
            );
        });
        let mut wizard = Self::new(true);
        wizard.discovery = Some(rx);
        wizard
    }
    pub fn failed(&mut self, error: String) {
        self.error = Some(error);
    }
    pub fn clear_password(&mut self) {
        self.password.zeroize();
        self.confirm.zeroize();
    }
    pub fn show(&mut self, ctx: &eframe::egui::Context, busy: bool) -> Option<Choice> {
        use eframe::egui;
        if let Some(rx) = &self.discovery {
            match rx.try_recv() {
                Ok(result) => {
                    self.discovery = None;
                    match result {
                        Ok(shares) => self.shares = shares,
                        Err(error) => self.error = Some(error),
                    }
                }
                Err(mpsc::TryRecvError::Disconnected) => {
                    self.discovery = None;
                    self.error = Some("Network share discovery stopped. You can choose a mounted folder manually.".into());
                }
                Err(mpsc::TryRecvError::Empty) => {
                    ctx.request_repaint_after(Duration::from_millis(100))
                }
            }
        }
        if self.inspection.is_some() {
            ctx.request_repaint_after(Duration::from_millis(100));
        }
        if let Some(result) = self.picker.poll() {
            match result {
                Ok(Some(path)) => {
                    self.path = path.display().to_string();
                    self.drive = None;
                }
                Ok(None) => {}
                Err(e) => self.error = Some(e),
            }
        }
        if let Some(rx) = &self.inspection {
            match rx.try_recv() {
                Ok(result) => {
                    self.inspection = None;
                    match result {
                        Ok(drive) => {
                            self.path = drive.folder.display().to_string();
                            self.drive = Some(drive);
                        }
                        Err(e) => self.error = Some(e),
                    }
                }
                Err(mpsc::TryRecvError::Disconnected) => {
                    self.inspection = None;
                    self.error = Some("Drive inspection stopped; try again.".into());
                }
                Err(mpsc::TryRecvError::Empty) => {}
            }
        }
        let mut choice = None;
        crate::dialog::window(ctx, if self.network { "NAS or network storage" } else { "Local or USB backup drive" }).default_width(620.).show(ctx, |ui| {
            if let Some(profile) = &self.created {
                ui.heading(if self.network { "Encrypted NAS backup ready" } else { "Encrypted local backup ready" });
                ui.label(&profile.config.repository);
                ui.label("Backups are encrypted with the repository password. Other files on this storage are not encrypted by this setup.");
                ui.label(if self.network { "Keep the share connected while jobs run. A missing or changed mount makes scheduled backups wait. After adding it, run a small backup and verify a restore." } else { "Keep this drive connected while jobs run." });
                if ui.add_enabled(!busy, egui::Button::new("Add backup destination")).clicked() { choice = Some(Choice::Add(Box::new(profile.clone()))); }
            } else {
                if self.network {
                    ui.heading(if self.step == 0 { "1. Choose your connected share" } else { "2. Protect your backups" });
                    ui.label("Linux manages the NAS connection and login. Vaultbox does not need your NAS account password.");
                }
                egui::ScrollArea::vertical().max_height((ctx.screen_rect().height()-290.).max(120.)).show(ui, |ui| {
                    ui.add_enabled_ui(!busy && self.inspection.is_none(), |ui| {
                        if !self.network || self.step == 0 {
                            ui.label(if self.network { "Choose an existing NFS or SMB mount. A network shortcut in a file manager is not always a filesystem mount. Vaultbox does not mount, format or change your Linux configuration." } else { "Mount your drive through your desktop first. Vaultbox never formats it. A filesystem UUID is required; if the drive returns at a different mount location, reconnect it here as an existing backup." });
                            ui.horizontal_wrapped(|ui| {
                                ui.selectable_value(&mut self.existing, false, "Create encrypted backup");
                                ui.selectable_value(&mut self.existing, true, "Connect existing backup");
                            });
                            if self.network && !self.shares.is_empty() {
                                ui.collapsing("Connected network shares", |ui| {
                                    for share in &self.shares {
                                        if ui.button(format!("{} · {}", share.label(), share.target.display())).clicked() {
                                            self.path = share.target.display().to_string(); self.drive = None; self.error = None;
                                        }
                                    }
                                });
                            }
                            ui.label("Destination name"); ui.text_edit_singleline(&mut self.name);
                            ui.label(if self.existing { "Existing restic repository folder" } else { "Mounted parent folder" });
                            if ui.text_edit_singleline(&mut self.path).changed() { self.drive = None; }
                            ui.horizontal_wrapped(|ui| {
                                if ui.button(if self.network { "Choose share folder…" } else { "Choose drive folder…" }).clicked() { self.picker.open_destination_folder(ctx); }
                                if ui.button(if self.network { "Check this share" } else { "Check this drive" }).clicked() {
                                    let Some(permit) = InspectionPermit::acquire() else {
                                        self.error = Some("A previous storage check is still waiting for Linux. Reconnect that share before trying again.".into());
                                        return;
                                    };
                                    let path = PathBuf::from(&self.path); let network = self.network;
                                    let (tx, rx) = mpsc::channel(); self.inspection = Some(rx); self.drive = None; self.error = None;
                                    let ctx = ctx.clone(); std::thread::spawn(move || {
                                        let _permit = permit;
                                        let result = (|| -> Result<DriveIdentity> {
                                            if network { crate::source_mounts::inspect_network(&path, &AtomicBool::new(false))?; }
                                            let path = fs::canonicalize(&path).context("Cannot access this folder. Connect it in Linux and check permissions; Flatpak may also need access to the mount location")?;
                                            let drive = if network { crate::source_mounts::inspect_network(&path, &AtomicBool::new(false))? } else { inspect(&path)? };
                                            ensure!(drive.is_network() == network, "Use NAS or network storage for an NFS/SMB share, or Local or USB drive for a disk");
                                            ensure!(path.is_dir(), "Choose a folder");
                                            Ok(drive)
                                        })();
                                        let _ = tx.send(result.map_err(|e| format!("{e:#}"))); ctx.request_repaint();
                                    });
                                }
                            });
                        }
                        if let Some(drive) = &self.drive {
                            egui::Frame::group(ui.style()).show(ui, |ui| {
                                ui.strong(if self.network { "Network share identified" } else { "Drive identified" });
                                ui.label(format!("{} · mounted at {}", drive.fstype, drive.target.display()));
                                ui.monospace(drive.label());
                                ui.small("The expected storage and mount location are checked before repository access. Missing storage never falls back to an empty local folder.");
                                if matches!(drive.fstype.as_str(), "cifs" | "smb3") { ui.small("Restic's SMB compatibility setting is applied automatically. Verify a small restore on your NAS before relying on scheduled backups."); }
                            });
                        }
                        if !self.network || self.step == 1 {
                            if !self.existing { ui.label("New repository folder name"); ui.text_edit_singleline(&mut self.folder); }
                            ui.separator(); ui.strong(if self.existing { "Unlock your existing backup" } else { "Choose a backup encryption password" });
                            if !self.existing { ui.small("Use a password or passphrase of at least 16 characters."); }
                            ui.label("Requested by restic to encrypt or unlock this repository. This is separate from your NAS or cloud login. Setup uses it once; configure remembering it in Backups afterward.");
                            crate::password_prompt::field(ui, "local-password", "Backup repository password", "Enter your backup password", &mut self.password, true);
                            if !self.existing { crate::password_prompt::field(ui, "local-confirm", "Confirm backup password", "Enter the same password again", &mut self.confirm, true); ui.checkbox(&mut self.recovery, "I saved this password somewhere outside this computer"); }
                        }
                    });
                });
                if self.discovery.is_some() { ui.label("Finding connected network shares…"); }
                if self.inspection.is_some() { ui.spinner(); ui.label("Checking mounted filesystem… Linux may take time to respond if the NAS is offline."); }
                if let Some(error) = &self.error { ui.colored_label(ui.visuals().error_fg_color, error); }
                if busy { ui.spinner(); ui.label("Checking or creating the encrypted repository…"); }
                if self.network && self.step == 0 {
                    if ui.add_enabled(!busy && self.drive.is_some(), egui::Button::new("Continue to backup protection")).clicked() { self.step = 1; }
                    ui.small("Files on the share stay where they are. This setup adds an encrypted backup destination; browse saved versions through Backups.");
                    if vaultbox::sandbox::flatpak() { ui.small("Flatpak needs access to this mount path. A share connected only for your desktop session may disappear after logout."); }
                } else {
                    if self.network && ui.add_enabled(!busy, egui::Button::new("Back to share selection")).clicked() { self.step = 0; }
                    if ui.add_enabled(!busy && self.drive.is_some() && !self.password.is_empty() && (self.existing || (self.password == self.confirm && self.recovery)), egui::Button::new(if self.existing { "Verify existing backup" } else { "Create encrypted repository" })).clicked() {
                        choice = Some(Choice::Create(Box::new(Spec { name: self.name.clone(), drive: self.drive.clone().unwrap(), existing: self.existing, folder: self.folder.clone() }), Zeroizing::new(std::mem::take(&mut self.password))));
                        self.confirm.zeroize();
                    }
                }
            }
            if ui.add_enabled(!busy, egui::Button::new("Close")).clicked() { choice = Some(Choice::Close); }
        });
        choice
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;
    #[test]
    fn local_repository_checks_identity_and_pins_directory_across_replacement() {
        if std::env::var_os("VAULTBOX_LOCAL_FIXTURE").is_none() {
            for kind in ["ext4", "nfs4", "cifs"] {
                let temp = tempfile::tempdir().unwrap();
                let root = temp.path();
                fs::create_dir(root.join("bin")).unwrap();
                let probe = root.join("bin/findmnt");
                fs::write(
                    &probe,
                    "#!/bin/sh\n/bin/cat \"$VAULTBOX_LOCAL_FIXTURE/mount.json\"\n",
                )
                .unwrap();
                fs::set_permissions(&probe, fs::Permissions::from_mode(0o700)).unwrap();
                let path = std::env::join_paths(
                    std::iter::once(root.join("bin"))
                        .chain(std::env::split_paths(&std::env::var_os("PATH").unwrap())),
                )
                .unwrap();
                let output = Command::new(std::env::current_exe().unwrap())
                .args(["--exact", "local_backup::tests::local_repository_checks_identity_and_pins_directory_across_replacement", "--nocapture"])
                .env_clear().env("HOME", root).env("XDG_CONFIG_HOME", root.join("config"))
                .env("PATH", path).env("VAULTBOX_LOCAL_FIXTURE", root).env("VAULTBOX_LOCAL_KIND", kind).output().unwrap();
                assert!(
                    output.status.success(),
                    "{}\n{}",
                    String::from_utf8_lossy(&output.stdout),
                    String::from_utf8_lossy(&output.stderr)
                );
            }
            return;
        }
        let root = PathBuf::from(std::env::var_os("VAULTBOX_LOCAL_FIXTURE").unwrap());
        let drive_root = root.join("drive");
        fs::create_dir(&drive_root).unwrap();
        let kind = std::env::var("VAULTBOX_LOCAL_KIND").unwrap();
        let network = kind != "ext4";
        let report = |identity: &str| {
            let source = if kind == "cifs" {
                format!("//nas-{identity}/backups")
            } else {
                format!("nas-{identity}:/backups")
            };
            serde_json::json!({"filesystems":[{"target":drive_root,"uuid":if network { None } else {Some(identity)},"source":source,"fstype":kind,"fsroot":"/"}]}).to_string()
        };
        fs::write(root.join("mount.json"), report("expected-drive")).unwrap();
        let cancel = AtomicBool::new(false);
        let drive = inspect(&drive_root).unwrap();
        let spec = Spec {
            name: "Fixture USB backup".into(),
            drive,
            existing: false,
            folder: "backup".into(),
        };
        let password = "local fixture password only";
        let profile = create(&spec, password, &root, &cancel).unwrap();
        assert!(profile.config.destination_drive.is_some());
        assert!(profile.config.password_file.is_none());
        let unprepared = profile
            .config
            .restic()
            .env("RESTIC_PASSWORD", password)
            .args(["snapshots", "--json"])
            .output()
            .unwrap();
        assert!(
            !unprepared.status.success(),
            "Bypassing the checked process adapter must fail closed"
        );

        assert!(create(&spec, password, &root, &cancel).is_err());
        let source = root.join("source");
        fs::create_dir(&source).unwrap();
        fs::write(source.join("sample.txt"), "recovered contents").unwrap();
        let mut backup = crate::repository_access::command(&profile.config, password);
        backup.arg("backup").arg(&source);
        crate::process::capture(&mut backup, Duration::from_secs(30), &cancel).unwrap();
        let restored = root.join("restored");
        let mut restore = crate::repository_access::command(&profile.config, password);
        restore
            .args(["restore", "latest", "--verify", "--target"])
            .arg(&restored);
        crate::process::capture(&mut restore, Duration::from_secs(30), &cancel).unwrap();
        assert_eq!(
            fs::read_to_string(
                restored
                    .join(source.strip_prefix("/").unwrap())
                    .join("sample.txt")
            )
            .unwrap(),
            "recovered contents"
        );
        assert!(
            profile
                .config
                .backup(std::slice::from_ref(&drive_root))
                .is_err()
        );
        assert!(capacity(&profile.config, &cancel).unwrap().total.unwrap() > 0);
        let existing = Spec {
            drive: inspect(Path::new(&profile.config.repository)).unwrap(),
            existing: true,
            ..spec.clone()
        };
        assert!(create(&existing, "wrong fixture password", &root, &cancel).is_err());
        assert!(create(&existing, password, &root, &cancel).is_ok());
        fs::write(root.join("mount.json"), report("wrong-drive")).unwrap();
        let mut runtime = crate::job_runtime::Runtime::new(root.join("jobs.json"));
        let guard = profile.config.destination_drive.clone().unwrap();
        runtime.watch_sources(vec![guard.clone()]);
        for _ in 0..200 {
            runtime.poll();
            if runtime
                .source_problem(std::slice::from_ref(&guard))
                .is_some_and(|s| !s.starts_with("Checking"))
            {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        let plan = crate::plans::Plan {
            computer: None,
            id: "daily-local".into(),
            name: "Daily local".into(),
            provider_id: profile.id.clone(),
            config: profile.config.clone(),
            folders: vec![source.clone()],
            source_mounts: None,
            wait_for_network: true,
            conditions: Default::default(),
            interval_hours: 24,
            enabled: true,
            next_due: 1,
            automatic_retention: None,
            hooks: Default::default(),
            retention: Default::default(),
        };
        let credentials = crate::credentials::Credentials::new(root.join("credentials.json"));
        assert_eq!(
            crate::scheduling::readiness(
                &plan,
                Some(&profile),
                &runtime,
                &credentials,
                false,
                false
            ),
            if network {
                crate::scheduling::Readiness::DestinationNetwork
            } else {
                crate::scheduling::Readiness::DestinationDrive
            }
        );
        let plans = crate::plans::Plans {
            version: 1,
            items: vec![plan],
            revision: None,
        };
        crate::scheduling::dispatch_due(
            &plans,
            &root.join("plans.json"),
            std::slice::from_ref(&profile),
            &mut runtime,
            &credentials,
            false,
            100,
        )
        .unwrap();
        assert_eq!(plans.items[0].next_due, 1);
        assert!(runtime.jobs().is_empty());
        assert!(runtime.enqueue_fixture(&profile, crate::jobs::Task::Snapshots, false));
        let id = runtime.jobs()[0].id.clone();
        runtime.launch(
            &id,
            password.into(),
            &credentials,
            crate::credentials::Retention::Once,
            || {},
        );
        assert!(!runtime.running());
        assert_eq!(runtime.jobs()[0].state, crate::jobs::State::Queued);
        drop(runtime);

        let mut command = crate::repository_access::command(&profile.config, password);
        command.args(["snapshots", "--json"]);
        assert!(
            crate::process::capture(&mut command, Duration::from_secs(10), &cancel)
                .unwrap_err()
                .to_string()
                .contains(if network { WAITING_NETWORK } else { WAITING })
        );
        fs::write(root.join("mount.json"), serde_json::json!({"filesystems":[{"target":"/","uuid":"system-disk","fstype":"ext4","fsroot":"/"}]}).to_string()).unwrap();
        assert!(
            capacity(&profile.config, &cancel).is_err(),
            "Disconnected shares must not report capacity from the local disk"
        );
        assert!(create(&existing, password, &root, &cancel).is_err());
        fs::write(root.join("mount.json"), report("expected-drive")).unwrap();
        let mut command = crate::repository_access::command(&profile.config, password);
        command.args(["snapshots", "--json"]);
        // Delay repository access until after the shared launcher has pinned cwd.
        // This exercises the same child owner used by jobs and long-lived mounts.
        let real_restic = std::env::split_paths(&std::env::var_os("PATH").unwrap())
            .map(|path| path.join("restic"))
            .find(|path| path.is_file())
            .unwrap();
        let helper_dir = root.join("delayed-tool");
        fs::create_dir(&helper_dir).unwrap();
        let helper = helper_dir.join("restic");
        fs::write(&helper, "#!/bin/sh\nwhile [ ! -f \"$RELEASE\" ]; do /bin/sleep 0.01; done\nexec \"$REAL_RESTIC\" \"$@\"\n").unwrap();
        fs::set_permissions(&helper, fs::Permissions::from_mode(0o700)).unwrap();
        let path = std::env::join_paths(
            std::iter::once(helper_dir)
                .chain(std::env::split_paths(&std::env::var_os("PATH").unwrap())),
        )
        .unwrap();
        command
            .env("PATH", path)
            .env("REAL_RESTIC", real_restic)
            .env("RELEASE", root.join("release-tool"))
            .stdout(std::process::Stdio::piped());
        let mut child = crate::storage_process::spawn(&mut command, &cancel).unwrap();
        let moved = drive_root.join("moved-original");
        fs::rename(&profile.config.repository, &moved).unwrap();
        fs::create_dir(&profile.config.repository).unwrap();
        fs::write(root.join("release-tool"), "").unwrap();
        let mut text = String::new();
        std::io::Read::read_to_string(&mut child.take_stdout().unwrap(), &mut text).unwrap();
        assert!(child.wait().unwrap().success());
        let snapshots: Vec<serde_json::Value> = serde_json::from_str(&text).unwrap();
        assert_eq!(
            snapshots.len(),
            1,
            "Must read the pinned repository, not the empty replacement directory"
        );
        assert_eq!(fs::read_dir(&profile.config.repository).unwrap().count(), 0);
    }
}
