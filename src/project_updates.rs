//! Explicit project-release checks and verified downloads; never installs or restarts.
use anyhow::{Context, Result, ensure};
use eframe::egui;
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::{
    fs,
    io::Read,
    os::unix::fs::{DirBuilderExt, PermissionsExt},
    path::{Path, PathBuf},
    process::Command,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    time::{Duration, Instant},
};
const ROOT: &str = "https://github.com/davidkodar/vaultbox";
#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
struct Release {
    version: String,
    tag: String,
    architecture: String,
    package_revision: u32,
    sha256: String,
}
fn version(text: &str) -> Result<[u32; 3]> {
    let values = text
        .split('.')
        .map(str::parse::<u32>)
        .collect::<std::result::Result<Vec<_>, _>>()?;
    ensure!(values.len() == 3, "Invalid release version");
    Ok([values[0], values[1], values[2]])
}
impl Release {
    fn validate(&self) -> Result<()> {
        version(&self.version)?;
        ensure!(
            self.version.chars().all(|c| c.is_ascii_digit() || c == '.')
                && self.tag == format!("v{}", self.version),
            "Release tag differs from version"
        );
        ensure!(
            matches!(self.architecture.as_str(), "x86_64" | "aarch64") && self.package_revision > 0,
            "Unsupported release architecture or package revision"
        );
        ensure!(
            self.sha256.len() == 64
                && self
                    .sha256
                    .bytes()
                    .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)),
            "Invalid release checksum"
        );
        Ok(())
    }
    fn filename(&self) -> String {
        format!(
            "vaultbox-{}-{}-{}.pkg.tar.zst",
            self.version, self.package_revision, self.architecture
        )
    }
    fn url(&self) -> String {
        format!("{ROOT}/releases/download/{}/{}", self.tag, self.filename())
    }
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Installation {
    Arch,
    User,
    Other,
}
fn installation(exe: &Path, owner: Option<&str>, home: Option<&Path>) -> Installation {
    if owner.is_some_and(|s| s.trim() == "vaultbox") {
        Installation::Arch
    } else if home.is_some_and(|h| exe.starts_with(h.join(".local/bin"))) {
        Installation::User
    } else {
        Installation::Other
    }
}
fn inspect_install(cancel: &AtomicBool) -> Installation {
    let exe = std::env::current_exe().unwrap_or_default();
    let owner = crate::process::capture(
        Command::new("pacman").args(["-Qoq"]).arg(&exe),
        Duration::from_secs(3),
        cancel,
    )
    .ok();
    installation(
        &exe,
        owner.as_deref(),
        std::env::var_os("HOME").map(PathBuf::from).as_deref(),
    )
}
/// The published release for every architecture. Unlike the single-architecture
/// file Vaultbox 0.3.x reads (`published-release.json`, kept unchanged for
/// them), unknown fields are allowed so later additions never break this
/// version's update check.
#[derive(Deserialize)]
struct Releases {
    version: String,
    tag: String,
    package_revision: u32,
    packages: std::collections::BTreeMap<String, Package>,
}
#[derive(Deserialize)]
struct Package {
    sha256: String,
}
/// This computer's package from the shared release file. When there is none
/// yet, another architecture's package is returned: it is never offered as
/// an update or downloaded here (both compare the architecture).
fn parse_releases(text: &str, arch: &str) -> Result<Release> {
    let releases: Releases =
        serde_json::from_str(text).context("Invalid project release information")?;
    let (architecture, package) = releases
        .packages
        .get_key_value(arch)
        .or_else(|| releases.packages.iter().next())
        .context("The release lists no packages")?;
    let release = Release {
        version: releases.version,
        tag: releases.tag,
        architecture: architecture.clone(),
        package_revision: releases.package_revision,
        sha256: package.sha256.clone(),
    };
    release.validate()?;
    Ok(release)
}
fn check(cancel: &AtomicBool) -> Result<(Release, Installation)> {
    let text = crate::process::capture(
        Command::new("curl").args([
            "--fail",
            "--silent",
            "--show-error",
            "--proto",
            "=https",
            "--max-filesize",
            "65536",
            "https://raw.githubusercontent.com/davidkodar/vaultbox/main/packaging/published-releases.json",
        ]),
        Duration::from_secs(20),
        cancel,
    )?;
    let release = parse_releases(&text, std::env::consts::ARCH)?;
    Ok((release, inspect_install(cancel)))
}
fn verify(path: &Path, release: &Release) -> Result<()> {
    release.validate()?;
    ensure!(
        path.file_name().and_then(|s| s.to_str()) == Some(&release.filename()),
        "Downloaded filename differs from release"
    );
    let mut file = fs::File::open(path)?;
    let mut hash = Sha256::new();
    let mut buffer = [0u8; 65536];
    loop {
        let n = file.read(&mut buffer)?;
        if n == 0 {
            break;
        }
        hash.update(&buffer[..n]);
    }
    ensure!(
        format!("{:x}", hash.finalize()) == release.sha256,
        "Checksum mismatch. Do not install this download"
    );
    Ok(())
}
fn provenance_command(path: &Path, release: &Release) -> Result<Command> {
    release.validate()?;
    let mut command = Command::new("gh");
    command.args(["attestation", "verify"]).arg(path).args([
        "--repo",
        "davidkodar/vaultbox",
        "--signer-workflow",
        "davidkodar/vaultbox/.github/workflows/release.yml",
        "--source-ref",
        &format!("refs/tags/{}", release.tag),
        "--deny-self-hosted-runners",
        "--predicate-type",
        "https://slsa.dev/provenance/v1",
    ]);
    Ok(command)
}

fn download(parent: &Path, release: &Release, cancel: &AtomicBool) -> Result<PathBuf> {
    release.validate()?;
    ensure!(
        release.architecture == std::env::consts::ARCH,
        "This package does not match this computer's architecture"
    );
    ensure!(
        parent.is_absolute() && parent.is_dir(),
        "Choose an existing local download folder"
    );
    let directory = parent.join(format!("vaultbox-update-{}", crate::jobs::id()));
    fs::DirBuilder::new().mode(0o700).create(&directory)?;
    let path = directory.join(release.filename());
    let result = (|| -> Result<()> {
        crate::process::capture(
            Command::new("curl")
                .args([
                    "--fail",
                    "--silent",
                    "--show-error",
                    "--location",
                    "--proto",
                    "=https",
                    "--proto-redir",
                    "=https",
                    "--max-filesize",
                    "536870912",
                    "--output",
                ])
                .arg(&path)
                .arg(release.url()),
            Duration::from_secs(180),
            cancel,
        )?;
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600))?;
        verify(&path, release)?;
        crate::process::capture(&mut provenance_command(&path, release)?, Duration::from_secs(90), cancel)
            .context("Release provenance could not be verified. Install/update GitHub CLI (github-cli on Arch), ensure its GitHub access works, and retry. The download has not been approved for installation")?;
        fs::File::open(&path)?.sync_all()?;
        fs::File::open(&directory)?.sync_all()?;
        Ok(())
    })();
    if result.is_err() {
        let _ = fs::remove_dir_all(&directory);
    }
    result?;
    Ok(path)
}
enum Outcome {
    Checked(Release, Installation),
    Downloaded(PathBuf),
}
pub struct Panel {
    release: Option<Release>,
    installation: Installation,
    pending: Option<mpsc::Receiver<Result<Outcome, String>>>,
    cancel: Arc<AtomicBool>,
    error: Option<String>,
    directory: String,
    picker: crate::file_picker::Picker,
    downloaded: Option<PathBuf>,
    last_check: Option<Instant>,
    automatic_pending: bool,
}
impl Default for Panel {
    fn default() -> Self {
        Self {
            release: None,
            installation: Installation::Other,
            pending: None,
            cancel: Arc::new(AtomicBool::new(false)),
            error: None,
            directory: String::new(),
            picker: Default::default(),
            downloaded: None,
            last_check: None,
            automatic_pending: false,
        }
    }
}
impl Panel {
    pub fn available_version(&self) -> Option<&str> {
        self.release
            .as_ref()
            .filter(|release| {
                release.architecture == std::env::consts::ARCH
                    && version(&release.version).ok() > version(env!("CARGO_PKG_VERSION")).ok()
            })
            .map(|release| release.version.as_str())
    }
    fn automatic_due(&self, enabled: bool, now: Instant) -> bool {
        enabled
            && !self.busy()
            && self.last_check.is_none_or(|last| {
                now.saturating_duration_since(last) >= Duration::from_secs(24 * 60 * 60)
            })
    }
    pub fn automatic_tick(&mut self, enabled: bool) {
        let enabled = enabled && !vaultbox::sandbox::flatpak();
        if !enabled && self.automatic_pending {
            self.cancel();
            // Discard the result of a check whose consent was withdrawn. The
            // receiver stays owned until the bounded worker finishes.
        }
        if self.automatic_due(enabled, Instant::now()) {
            self.start_check(true);
        }
    }
    fn start_check(&mut self, automatic: bool) {
        self.last_check = Some(Instant::now()); // Failed checks are throttled too.
        self.automatic_pending = automatic;
        self.start(|cancel| check(cancel).map(|(r, i)| Outcome::Checked(r, i)));
    }
    pub fn busy(&self) -> bool {
        self.pending.is_some()
    }
    pub fn cancel(&self) {
        self.cancel.store(true, Ordering::Relaxed);
    }
    pub fn poll(&mut self) {
        if let Some(result) = self.picker.poll() {
            match result {
                Ok(Some(path)) => self.directory = path.display().to_string(),
                Ok(None) => {}
                Err(e) => self.error = Some(e),
            }
        }
        if let Some(rx) = &self.pending {
            match rx.try_recv() {
                Ok(result) => {
                    self.pending = None;
                    let discard = self.automatic_pending && self.cancel.load(Ordering::Relaxed);
                    self.automatic_pending = false;
                    if discard {
                        return;
                    }
                    match result {
                        Ok(Outcome::Checked(release, method)) => {
                            self.release = Some(release);
                            self.installation = method;
                            self.downloaded = None;
                        }
                        Ok(Outcome::Downloaded(path)) => self.downloaded = Some(path),
                        Err(e) => self.error = Some(e),
                    }
                }
                Err(mpsc::TryRecvError::Disconnected) => {
                    self.pending = None;
                    self.automatic_pending = false;
                    self.error = Some("Update worker stopped. Retry when ready.".into());
                }
                Err(mpsc::TryRecvError::Empty) => {}
            }
        }
    }
    fn start(&mut self, work: impl FnOnce(&AtomicBool) -> Result<Outcome> + Send + 'static) {
        let (tx, rx) = mpsc::channel();
        self.pending = Some(rx);
        self.error = None;
        self.cancel = Arc::new(AtomicBool::new(false));
        let cancel = self.cancel.clone();
        std::thread::spawn(move || {
            let _ = tx.send(work(&cancel).map_err(|e| format!("{e:#}")));
        });
    }
    pub fn ui(&mut self, ui: &mut egui::Ui) -> Option<PathBuf> {
        if vaultbox::sandbox::flatpak() {
            ui.heading("Flatpak updates");
            ui.label("Use your software manager or flatpak update to update this installation from the signed Vaultbox repository.");
            return None;
        }
        let mut open = None;
        ui.small("Verified native downloads require GitHub CLI (gh): both the checksum and signed release-workflow provenance must pass. Installation stays manual.");
        ui.label("Check published releases here. Optional automatic checks are in Settings → Notifications. Installation and restart always remain your choice.");
        if ui.add_enabled(!self.busy(),egui::Button::new("Check published updates")).on_hover_text("Contacts the Vaultbox project on GitHub; no storage configuration or credentials are sent").clicked(){self.start_check(false);}
        if self.busy() {
            ui.horizontal(|ui| {
                ui.spinner();
                ui.label("Checking or downloading in the background…");
                if ui.button("Cancel update request").clicked() {
                    self.cancel();
                }
            });
        }
        if let Some(release) = self.release.clone() {
            let newer = version(&release.version).ok() > version(env!("CARGO_PKG_VERSION")).ok();
            ui.strong(format!(
                "Published preview: {} · {}",
                release.version, release.architecture
            ));
            ui.label(if newer{"A newer numbered release is available."}else{"No newer numbered release. Development builds can contain changes newer than this preview."});
            ui.label(match self.installation{Installation::Arch=>"Installed with pacman. Use pacman for upgrades; do not replace its executable manually.",Installation::User=>"Installed for this user. Keep using the user installer or follow the documented migration before switching to an Arch package.",Installation::Other=>"Installation method is not recognized. Follow the installation guide before changing it."});
            ui.hyperlink_to(
                "Release notes",
                format!("{ROOT}/releases/tag/{}", release.tag),
            );
            if self.installation == Installation::Arch
                && newer
                && release.architecture == std::env::consts::ARCH
            {
                ui.horizontal(|ui| {
                    ui.label("Download folder");
                    ui.text_edit_singleline(&mut self.directory);
                    if ui
                        .add_enabled(
                            !self.picker.busy() && !self.busy(),
                            egui::Button::new("Choose folder…"),
                        )
                        .clicked()
                    {
                        self.picker.open_destination_folder(ui.ctx());
                    }
                });
                if ui
                    .add_enabled(
                        !self.busy() && !self.directory.is_empty(),
                        egui::Button::new("Download and verify package"),
                    )
                    .clicked()
                {
                    let parent = PathBuf::from(&self.directory);
                    self.downloaded = None;
                    self.start(move |cancel| {
                        download(&parent, &release, cancel).map(Outcome::Downloaded)
                    });
                }
            } else {
                ui.hyperlink_to(
                    "Installation-specific update instructions",
                    format!("{ROOT}/blob/main/docs/INSTALLATION.md"),
                );
            }
        }
        if let Some(path) = &self.downloaded {
            ui.strong("Download verified against the project's SHA256 release record");
            ui.small("Checksums detect mismatches; they do not replace trusting the project. Finish active jobs before a deliberate upgrade. Vaultbox has not installed anything.");
            let quoted = format!("'{}'", path.display().to_string().replace('\'', "'\\''"));
            let command = format!("sudo pacman -U -- {quoted}");
            ui.monospace(&command);
            if ui.button("Copy installation command").clicked() {
                ui.output_mut(|o| o.copied_text = command);
            }
            if ui.button("Open download folder").clicked() {
                open = path.parent().map(Path::to_path_buf);
            }
        }
        if let Some(error) = &self.error {
            ui.colored_label(ui.visuals().error_fg_color, error);
        }
        open
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    fn newer_release() -> Release {
        Release {
            version: "999.0.0".into(),
            tag: "v999.0.0".into(),
            architecture: std::env::consts::ARCH.into(),
            package_revision: 1,
            sha256: "a".repeat(64),
        }
    }
    #[test]
    fn each_computer_picks_its_own_package_from_the_shared_release_file() {
        let text = |packages: &str| {
            format!(
                r#"{{"version":"0.4.0","tag":"v0.4.0","package_revision":1,"packages":{{{packages}}},"notes":"later field"}}"#
            )
        };
        let x86 = format!(r#""x86_64":{{"sha256":"{}"}}"#, "a".repeat(64));
        let arm = format!(r#""aarch64":{{"sha256":"{}","size":1}}"#, "b".repeat(64));
        let both = text(&format!("{x86},{arm}"));
        for (arch, sha) in [("x86_64", "a"), ("aarch64", "b")] {
            let release = parse_releases(&both, arch).unwrap();
            assert_eq!(release.architecture, arch);
            assert_eq!(release.sha256, sha.repeat(64));
            assert!(
                release
                    .filename()
                    .ends_with(&format!("-{arch}.pkg.tar.zst"))
            );
        }
        // No package for this computer yet: no update is offered, no error.
        let only_x86 = parse_releases(&text(&x86), "aarch64").unwrap();
        assert_ne!(only_x86.architecture, "aarch64");
        assert!(parse_releases(&text(""), "x86_64").is_err());
        let bad = format!(r#""x86_64":{{"sha256":"{}"}}"#, "z".repeat(64));
        assert!(parse_releases(&text(&bad), "x86_64").is_err());
        // The file 0.3.x reads must stay exactly in its old shape.
        let legacy = std::fs::read_to_string(
            Path::new(env!("CARGO_MANIFEST_DIR")).join("packaging/published-release.json"),
        )
        .unwrap();
        let old: Release = serde_json::from_str(&legacy).unwrap();
        old.validate().unwrap();
        let shared = std::fs::read_to_string(
            Path::new(env!("CARGO_MANIFEST_DIR")).join("packaging/published-releases.json"),
        )
        .unwrap();
        let new = parse_releases(&shared, "x86_64").unwrap();
        assert_eq!(
            (new.version, new.sha256, new.package_revision),
            (old.version, old.sha256, old.package_revision),
            "both files describe the same published release"
        );
    }

    #[test]
    fn provenance_is_bound_to_repository_workflow_and_exact_tag() {
        let release: Release = serde_json::from_str(r#"{"version":"0.3.6","tag":"v0.3.6","architecture":"x86_64","package_revision":1,"sha256":"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"}"#).unwrap();
        let command = provenance_command(Path::new("/tmp/fixture.pkg.tar.zst"), &release).unwrap();
        let args: Vec<_> = command
            .get_args()
            .map(|a| a.to_string_lossy().to_string())
            .collect();
        assert!(
            args.windows(2)
                .any(|p| p == ["--source-ref", "refs/tags/v0.3.6"])
        );
        assert!(args.windows(2).any(|p| p
            == [
                "--signer-workflow",
                "davidkodar/vaultbox/.github/workflows/release.yml"
            ]));
        assert!(args.contains(&"--deny-self-hosted-runners".into()));
    }

    #[test]
    fn automatic_checks_require_consent_and_throttle_attempts_without_overlap() {
        let mut panel = Panel::default();
        let now = Instant::now();
        assert!(!panel.automatic_due(false, now));
        assert!(panel.automatic_due(true, now));
        panel.last_check = Some(now);
        assert!(!panel.automatic_due(true, now + Duration::from_secs(86399)));
        assert!(panel.automatic_due(true, now + Duration::from_secs(86400)));
        let (tx, rx) = mpsc::channel();
        panel.pending = Some(rx);
        assert!(!panel.automatic_due(true, now + Duration::from_secs(86400)));
        tx.send(Err("Offline".into())).unwrap();
        panel.poll();
        assert!(!panel.automatic_due(true, now));
        assert_eq!(panel.error.as_deref(), Some("Offline"));
    }
    #[test]
    fn disabling_checks_discards_inflight_result_but_does_not_cancel_manual_work() {
        let mut panel = Panel::default();
        let (tx, rx) = mpsc::channel();
        panel.pending = Some(rx);
        panel.automatic_pending = true;
        panel.automatic_tick(false);
        assert!(panel.cancel.load(Ordering::Relaxed));
        tx.send(Ok(Outcome::Checked(newer_release(), Installation::Arch)))
            .unwrap();
        panel.poll();
        assert!(panel.release.is_none());
        assert!(panel.error.is_none());
        let (tx, rx) = mpsc::channel();
        panel.pending = Some(rx);
        panel.cancel = Arc::new(AtomicBool::new(false));
        panel.automatic_tick(false);
        assert!(!panel.cancel.load(Ordering::Relaxed));
        tx.send(Ok(Outcome::Checked(newer_release(), Installation::Arch)))
            .unwrap();
        panel.poll();
        assert_eq!(panel.available_version(), Some("999.0.0"));
    }
    #[test]
    fn badge_requires_newer_release_for_this_architecture() {
        let mut panel = Panel {
            release: Some(newer_release()),
            ..Default::default()
        };
        assert!(panel.available_version().is_some());
        panel.release.as_mut().unwrap().version = env!("CARGO_PKG_VERSION").into();
        assert!(panel.available_version().is_none());
        panel.release = Some(newer_release());
        panel.release.as_mut().unwrap().architecture = "different".into();
        assert!(panel.available_version().is_none());
        let settings: vaultbox::catalog::Settings = serde_json::from_str("{}").unwrap();
        assert!(!settings.automatic_update_checks);
    }
    #[test]
    fn release_identity_hash_and_installation_are_checked() {
        let mut r = Release {
            version: "0.2.1".into(),
            tag: "v0.2.1".into(),
            architecture: "x86_64".into(),
            package_revision: 1,
            sha256: format!("{:x}", Sha256::digest(b"fixture")),
        };
        r.validate().unwrap();
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join(r.filename());
        fs::write(&path, b"fixture").unwrap();
        verify(&path, &r).unwrap();
        fs::write(&path, b"changed").unwrap();
        assert!(verify(&path, &r).is_err());
        r.tag = "../../bad".into();
        assert!(r.validate().is_err());
        assert_eq!(
            installation(Path::new("/usr/bin/vaultbox"), Some("vaultbox"), None),
            Installation::Arch
        );
        assert_eq!(
            installation(
                Path::new("/home/fixture/.local/bin/vaultbox"),
                None,
                Some(Path::new("/home/fixture"))
            ),
            Installation::User
        );
        assert_eq!(
            installation(Path::new("/tmp/vaultbox"), None, None),
            Installation::Other
        );
        assert!(version("0.10.0").unwrap() > version("0.9.9").unwrap());
        assert!(version("bad").is_err());
    }
}
