//! Mount unit setup and reviewed edits of unchanged Vaultbox-generated units.
use anyhow::{Context, Result, ensure};
use eframe::egui;
use std::{
    fs,
    io::Write,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    process::Command,
    sync::atomic::AtomicBool,
    time::Duration,
};
use vaultbox::Config;
#[derive(Clone)]
pub struct Setup {
    pub unit: PathBuf,
    pub config: Config,
    pub rclone_config: PathBuf,
    pub executable: PathBuf,
    pub cache_gib: u32,
    original: Option<String>,
}
#[derive(Debug, PartialEq)]
pub enum ReviewAction {
    None,
    Save,
    Cancel,
}
pub fn review_ui(
    ctx: &egui::Context,
    setup: &mut Setup,
    busy: bool,
    error: Option<&str>,
) -> ReviewAction {
    let mut action = ReviewAction::None;
    crate::dialog::window(ctx, "Review mount service").id(egui::Id::new("mount-service-review")).resizable(false).show(ctx, |ui| {
        ui.set_width(560.0_f32.min((ctx.screen_rect().width() - 48.).max(240.)));
        ui.heading(if setup.editing() { "Mount cache settings" } else { "Set up a live-drive mount" });
        ui.label(if setup.editing() {
            "Change the cache limit of this stopped Vaultbox-managed service."
        } else {
            "Create a user service for this provider’s live drive."
        });
        ui.add_space(8.);
        egui::Grid::new("mount-review-summary").num_columns(2).spacing([16., 8.]).show(ui, |ui| {
            for (label, value) in [
                ("Provider", setup.config.name.clone()),
                ("Remote", setup.config.vault_remote.clone()),
                ("Mount folder", setup.config.vault_mount.display().to_string()),
                ("Service", setup.config.vault_service.clone()),
            ] {
                ui.weak(label);
                ui.add(egui::Label::new(value).wrap());
                ui.end_row();
            }
        });
        ui.separator();
        ui.add_enabled_ui(!busy, |ui| {
            ui.horizontal(|ui| {
                ui.label("Local cache limit");
                ui.add(egui::DragValue::new(&mut setup.cache_gib).range(1..=1024).suffix(" GiB"));
            });
        });
        ui.small("A soft limit: pending uploads can exceed it. The local cache can contain decrypted files.");
        ui.add_space(8.);
        let rendered = setup.render();
        match &rendered {
            Ok(text) => {
                ui.collapsing("Service file details", |ui| {
                    ui.label(setup.unit.display().to_string());
                    egui::ScrollArea::both().max_height(180.).show(ui, |ui| { ui.monospace(text); });
                });
            }
            Err(error) => { ui.colored_label(ui.visuals().error_fg_color, error.to_string()); }
        }
        ui.label("Saving leaves the drive stopped and preserves its startup setting. Custom service files and overrides are not replaced.");
        if let Some(error) = error {
            ui.colored_label(ui.visuals().error_fg_color, error);
        }
        ui.separator();
        ui.horizontal(|ui| {
            if ui.add_enabled(!busy && rendered.is_ok(), egui::Button::new(if setup.editing() { "Save cache settings" } else { "Install service" })).clicked() {
                action = ReviewAction::Save;
            }
            if ui.add_enabled(!busy, egui::Button::new("Cancel")).clicked() {
                action = ReviewAction::Cancel;
            }
            if busy { ui.spinner(); ui.label("Saving service…"); }
        });
    });
    action
}
fn quote(text: &str) -> Result<String> {
    ensure!(
        !text.chars().any(char::is_control),
        "Mount settings cannot contain control characters"
    );
    Ok(format!(
        "\"{}\"",
        text.replace('\\', "\\\\")
            .replace('"', "\\\"")
            .replace('%', "%%")
            .replace('$', "$$")
    ))
}
fn path_arg(path: &Path) -> Result<String> {
    quote(path.to_str().context("Mount paths must be valid UTF-8")?)
}
impl Setup {
    pub fn prepare(config: &Config, cancel: &AtomicBool) -> Result<Self> {
        vaultbox::sandbox::require_native(vaultbox::sandbox::MOUNTS)?;
        Self::prepare_mode(config, cancel, false)
    }
    pub fn prepare_edit(config: &Config, cancel: &AtomicBool) -> Result<Self> {
        vaultbox::sandbox::require_native(vaultbox::sandbox::MOUNTS)?;
        Self::prepare_mode(config, cancel, true)
    }
    pub fn editing(&self) -> bool {
        self.original.is_some()
    }
    fn prepare_mode(config: &Config, cancel: &AtomicBool, editing: bool) -> Result<Self> {
        config.validate()?;
        ensure!(
            config.vault_enabled,
            "Enable a live drive before configuring a mount"
        );
        let home = PathBuf::from(std::env::var_os("HOME").context("HOME is unset")?);
        let base = std::env::var_os("XDG_CONFIG_HOME")
            .map(PathBuf::from)
            .unwrap_or_else(|| home.join(".config"));
        ensure!(base.is_absolute(), "XDG_CONFIG_HOME must be absolute");
        let executable = std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default())
            .map(|p| p.join("rclone"))
            .find(|p| {
                p.is_absolute()
                    && fs::metadata(p)
                        .is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
            })
            .context("Install rclone before configuring a mount")?;
        let mut setup = Self {
            unit: base.join("systemd/user").join(&config.vault_service),
            config: config.clone(),
            rclone_config: crate::provision::config_path(cancel)?,
            executable,
            cache_gib: 10,
            original: None,
        };
        setup.check_transport(cancel)?;
        setup.render()?;
        if editing {
            setup.load_original()?;
            setup.check_edit(cancel)?;
        } else {
            setup.check_absent(cancel)?;
        }
        Ok(setup)
    }
    fn load_original(&mut self) -> Result<()> {
        ensure!(
            fs::symlink_metadata(&self.unit)?.is_file(),
            "Mount unit must be a regular file, not a symlink"
        );
        let original = fs::read_to_string(&self.unit)?;
        let cache = original
            .split("--vfs-cache-max-size ")
            .nth(1)
            .and_then(|s| s.split_once("Gi ").map(|(n, _)| n))
            .context("This unit was not generated by Vaultbox; manage its settings externally")?;
        self.cache_gib = cache.parse().context("Unrecognized mount cache setting")?;
        ensure!(
            self.render()? == original || self.render()?.replace("LimitCORE=0\n", "") == original,
            "This mount unit has custom settings or differs from Vaultbox's template. It will not be overwritten"
        );
        self.original = Some(original);
        Ok(())
    }
    fn check_edit(&self, cancel: &AtomicBool) -> Result<()> {
        ensure!(
            fs::symlink_metadata(&self.unit)?.is_file(),
            "Mount unit is no longer a regular file"
        );
        ensure!(
            self.original.as_deref() == Some(fs::read_to_string(&self.unit)?.as_str()),
            "Mount unit changed since review. Reopen its settings"
        );
        let text = crate::process::capture(
            Command::new("systemctl").args([
                "--user",
                "show",
                "--property=ActiveState,FragmentPath,DropInPaths",
                &self.config.vault_service,
            ]),
            Duration::from_secs(15),
            cancel,
        )?;
        self.validate_edit_state(&text)?;
        ensure!(
            !vaultbox::mounted(&self.config.vault_mount)?,
            "The live drive is still mounted"
        );
        Ok(())
    }
    fn validate_edit_state(&self, text: &str) -> Result<()> {
        let fields: std::collections::BTreeMap<_, _> = text
            .lines()
            .filter_map(|line| line.split_once('='))
            .collect();
        ensure!(
            matches!(fields.get("ActiveState"), Some(&"inactive" | &"failed")),
            "Stop the live drive and let it unmount before editing cache settings"
        );
        ensure!(
            fields.get("DropInPaths") == Some(&""),
            "This service has custom drop-ins; edit it externally"
        );
        ensure!(
            fields
                .get("FragmentPath")
                .is_some_and(|path| Path::new(path) == self.unit),
            "Systemd is loading a different mount unit; nothing was changed"
        );
        Ok(())
    }
    fn check_absent(&self, cancel: &AtomicBool) -> Result<()> {
        ensure!(
            !self.unit.try_exists()? && fs::symlink_metadata(&self.unit).is_err(),
            "A mount unit already exists; it has not been changed"
        );
        let state = crate::process::capture(
            Command::new("systemctl").args([
                "--user",
                "show",
                "--property=LoadState",
                "--value",
                &self.config.vault_service,
            ]),
            Duration::from_secs(15),
            cancel,
        )?;
        ensure!(
            state.trim() == "not-found",
            "This service already exists in systemd ({}) and will not be replaced",
            state.trim()
        );
        Ok(())
    }
    pub fn render(&self) -> Result<String> {
        let name = &self.config.vault_service;
        ensure!(
            name.ends_with(".service")
                && name
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b))
                && !name.starts_with(['-', '.']),
            "Use a simple service name ending in .service"
        );
        ensure!(
            self.config.vault_mount.is_absolute()
                && self.rclone_config.is_absolute()
                && self.executable.is_absolute(),
            "Mount paths must be absolute"
        );
        ensure!(
            (1..=1024).contains(&self.cache_gib),
            "Cache limit must be between 1 and 1024 GiB"
        );
        let cloud_arg = crate::cloud_store::service_password_command(&self.rclone_config)?
            .map(|command| {
                quote(&command).map(|q| format!(" --password-command {q} --ask-password=false"))
            })
            .transpose()?
            .unwrap_or_default();
        Ok(format!(
            "# Created by Vaultbox; existing units are never overwritten.\n[Unit]\nDescription=Vaultbox encrypted drive\nWants=network-online.target\nAfter=network-online.target\n\n[Service]\nType=notify\nLimitCORE=0\nUMask=0077\nExecStart={} mount {} {} --config {}{cloud_arg} --vfs-cache-mode writes --vfs-cache-max-size {}Gi --dir-cache-time 5m --rc --rc-no-auth --rc-addr \"unix://%t/{}\"\nRestart=on-failure\nRestartSec=10\nTimeoutStopSec=120\n\n[Install]\nWantedBy=default.target\n",
            path_arg(&self.executable)?,
            quote(&self.config.vault_remote)?,
            path_arg(&self.config.vault_mount)?,
            path_arg(&self.rclone_config)?,
            self.cache_gib,
            crate::mount_monitor::socket_name(&self.config.vault_service)
        ))
    }
    fn check_transport(&self, cancel: &AtomicBool) -> Result<()> {
        let mut command = Command::new(&self.executable);
        command
            .args(["mount", &self.config.vault_remote, "--rc", "--config"])
            .arg(&self.rclone_config);
        crate::transport_security::prepare(&command, cancel)
    }
    pub fn install(&self, cancel: &AtomicBool) -> Result<()> {
        vaultbox::sandbox::require_native(vaultbox::sandbox::MOUNTS)?;
        self.check_transport(cancel)?;
        let content = self.render()?;
        if self.editing() {
            self.check_edit(cancel)?;
        } else {
            self.check_absent(cancel)?;
        }
        ensure!(
            !self.config.vault_mount.exists() || !vaultbox::mounted(&self.config.vault_mount)?,
            "Mount point is already in use"
        );
        if self.config.vault_mount.exists() {
            ensure!(
                fs::symlink_metadata(&self.config.vault_mount)?.is_dir(),
                "Mount point must be a directory, not a symlink"
            );
            ensure!(
                fs::read_dir(&self.config.vault_mount)?.next().is_none(),
                "Mount point is not empty; no files were hidden or changed"
            );
        } else {
            fs::create_dir_all(&self.config.vault_mount)?;
        }
        let parent = self.unit.parent().context("Unit has no parent")?;
        fs::create_dir_all(parent)?;
        let mut temp = tempfile::NamedTempFile::new_in(parent)?;
        temp.as_file()
            .set_permissions(fs::Permissions::from_mode(0o600))?;
        temp.write_all(content.as_bytes())?;
        temp.as_file().sync_all()?;
        if self.editing() {
            self.check_edit(cancel)?;
            temp.persist(&self.unit)
                .context("Could not update mount settings")?;
        } else {
            temp.persist_noclobber(&self.unit)
                .context("Mount unit already exists or could not be installed")?;
        }
        fs::File::open(parent)?.sync_all()?;
        crate::process::capture(Command::new("systemctl").args(["--user", "daemon-reload"]), Duration::from_secs(20), cancel)
            .context("Unit was saved, but systemd reload failed. Reload user units before starting this mount")?;
        Ok(())
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    fn installed_rclone() -> PathBuf {
        // CI installs its checksum-pinned backend ahead of the distro copy.
        std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default())
            .map(|p| p.join("rclone"))
            .find(|p| {
                p.is_absolute()
                    && fs::metadata(p)
                        .is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
            })
            .expect("rclone must be available on PATH for mount integration tests")
    }

    fn review_frame(
        setup: &mut Setup,
        ctx: &egui::Context,
        busy: bool,
        events: Vec<egui::Event>,
    ) -> (egui::FullOutput, ReviewAction) {
        let mut action = ReviewAction::None;
        let output = ctx.run(
            egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(1000., 800.),
                )),
                events,
                ..Default::default()
            },
            |ctx| {
                action = review_ui(ctx, setup, busy, None);
            },
        );
        (output, action)
    }
    fn click_review(setup: &mut Setup, busy: bool, label: &str) -> ReviewAction {
        let ctx = egui::Context::default();
        review_frame(setup, &ctx, busy, vec![]);
        let (output, _) = review_frame(setup, &ctx, busy, vec![]);
        let pos = output
            .shapes
            .iter()
            .find_map(|shape| match &shape.shape {
                egui::epaint::Shape::Text(text) if text.galley.text() == label => {
                    Some(text.pos + text.galley.size() * 0.5)
                }
                _ => None,
            })
            .unwrap_or_else(|| panic!("Missing control: {label}"));
        review_frame(
            setup,
            &ctx,
            busy,
            vec![
                egui::Event::PointerMoved(pos),
                egui::Event::PointerButton {
                    pos,
                    button: egui::PointerButton::Primary,
                    pressed: true,
                    modifiers: egui::Modifiers::NONE,
                },
            ],
        );
        review_frame(
            setup,
            &ctx,
            busy,
            vec![egui::Event::PointerButton {
                pos,
                button: egui::PointerButton::Primary,
                pressed: false,
                modifiers: egui::Modifiers::NONE,
            }],
        )
        .1
    }
    #[test]
    fn mount_review_requires_valid_idle_settings_and_cancel_has_no_side_effects() {
        let d = tempfile::tempdir().unwrap();
        let mut setup = Setup {
            unit: d.path().join("fixture.service"),
            config: Config::defaults(d.path()),
            rclone_config: d.path().join("rclone.conf"),
            executable: "/usr/bin/rclone".into(),
            cache_gib: 10,
            original: None,
        };
        assert_eq!(
            click_review(&mut setup, false, "Install service"),
            ReviewAction::Save
        );
        assert_eq!(
            click_review(&mut setup, false, "Cancel"),
            ReviewAction::Cancel
        );
        assert_eq!(
            click_review(&mut setup, true, "Install service"),
            ReviewAction::None
        );
        assert_eq!(click_review(&mut setup, true, "Cancel"), ReviewAction::None);
        setup.original = Some(setup.render().unwrap());
        assert_eq!(
            click_review(&mut setup, false, "Save cache settings"),
            ReviewAction::Save
        );
        setup.config.vault_service = "../invalid.service".into();
        assert_eq!(
            click_review(&mut setup, false, "Save cache settings"),
            ReviewAction::None
        );
        assert!(!setup.unit.exists(), "Review must never write a service");
        assert!(
            !setup.config.vault_mount.exists(),
            "Review must not create a mount folder"
        );
    }
    #[test]
    #[ignore = "Requires a running user systemd manager; creates a temporary runtime unit only"]
    fn managed_cache_edit_roundtrips_through_systemd_without_starting_mount() {
        let d = tempfile::tempdir().unwrap();
        let mut config = Config::defaults(d.path());
        config.vault_service = format!("vaultbox-edit-fixture-{}.service", crate::jobs::id());
        config.vault_mount = d.path().join("mount");
        let mut setup = Setup {
            unit: PathBuf::from(std::env::var_os("XDG_RUNTIME_DIR").unwrap())
                .join("systemd/user")
                .join(&config.vault_service),
            config,
            rclone_config: d.path().join("rclone.conf"),
            executable: installed_rclone(),
            cache_gib: 10,
            original: None,
        };
        let cancel = AtomicBool::new(false);
        // Use the real runtime unit search path; never enable or start the fixture.
        assert!(!setup.unit.exists());
        struct RuntimeUnit(PathBuf);
        impl Drop for RuntimeUnit {
            fn drop(&mut self) {
                let _ = fs::remove_file(&self.0);
                let _ = Command::new("systemctl")
                    .args(["--user", "daemon-reload"])
                    .output();
            }
        }
        let _cleanup = RuntimeUnit(setup.unit.clone());
        setup.install(&cancel).unwrap();
        setup.load_original().unwrap();
        setup.check_edit(&cancel).unwrap();
        setup.cache_gib = 64;
        setup.install(&cancel).unwrap();
        let saved = fs::read_to_string(&setup.unit).unwrap();
        assert!(saved.contains("--vfs-cache-max-size 64Gi"));
        assert_eq!(
            fs::metadata(&setup.unit).unwrap().permissions().mode() & 0o777,
            0o600
        );
        let state = crate::process::capture(
            Command::new("systemctl").args([
                "--user",
                "show",
                "--property=ActiveState,ExecStart,UnitFileState",
                &setup.config.vault_service,
            ]),
            Duration::from_secs(15),
            &cancel,
        )
        .unwrap();
        assert!(
            state.lines().any(|s| s == "ActiveState=inactive"),
            "{state}"
        );
        assert!(
            state.lines().any(|s| s == "UnitFileState=disabled"),
            "{state}"
        );
        assert!(state.contains("--vfs-cache-max-size 64Gi"), "{state}");
        assert!(!vaultbox::mounted(&setup.config.vault_mount).unwrap());
        // A stale editor must not overwrite the settings just installed.
        setup.cache_gib = 128;
        assert!(
            setup
                .install(&cancel)
                .unwrap_err()
                .to_string()
                .contains("changed since review")
        );
        assert_eq!(fs::read_to_string(&setup.unit).unwrap(), saved);
        setup.load_original().unwrap();
        setup.check_edit(&cancel).unwrap();
        assert_eq!(setup.cache_gib, 64);
    }
    #[test]
    fn managed_edits_reject_custom_units_and_active_or_overridden_services() {
        let d = tempfile::tempdir().unwrap();
        let mut setup = Setup {
            unit: d.path().join("fixture.service"),
            config: Config::defaults(d.path()),
            rclone_config: d.path().join("rclone.conf"),
            executable: "/usr/bin/rclone".into(),
            cache_gib: 37,
            original: None,
        };
        let original = setup.render().unwrap();
        assert!(original.contains("\nLimitCORE=0\n"));
        let legacy = original.replace("LimitCORE=0\n", "");
        fs::write(&setup.unit, &legacy).unwrap();
        setup.load_original().unwrap();
        assert!(setup.render().unwrap().contains("\nLimitCORE=0\n"));
        fs::write(&setup.unit, &original).unwrap();
        setup.cache_gib = 10;
        setup.load_original().unwrap();
        assert_eq!(setup.cache_gib, 37);
        assert!(setup.editing());
        let inactive = format!(
            "ActiveState=inactive\nDropInPaths=\nFragmentPath={}\n",
            setup.unit.display()
        );
        assert!(setup.validate_edit_state(&inactive).is_ok());
        assert!(
            setup
                .validate_edit_state(&inactive.replace("inactive", "active"))
                .is_err()
        );
        assert!(
            setup
                .validate_edit_state(
                    &inactive.replace("DropInPaths=", "DropInPaths=/tmp/custom.conf")
                )
                .is_err()
        );
        assert!(
            setup
                .validate_edit_state(
                    "ActiveState=inactive\nDropInPaths=\nFragmentPath=/other.service\n"
                )
                .is_err()
        );
        setup.cache_gib = 64;
        assert!(
            setup
                .render()
                .unwrap()
                .contains("--vfs-cache-max-size 64Gi")
        );
        fs::write(&setup.unit, format!("{original}\n# custom edit\n")).unwrap();
        assert!(setup.load_original().is_err());
        assert!(
            fs::read_to_string(&setup.unit)
                .unwrap()
                .contains("custom edit")
        );
    }

    #[test]
    fn install_preserves_existing_units_and_nonempty_mounts() {
        let d = tempfile::tempdir().unwrap();
        let mut config = Config::defaults(d.path());
        config.vault_service = format!("vaultbox-fixture-{}.service", crate::jobs::id());
        config.vault_mount = d.path().join("mount");
        let setup = Setup {
            unit: d.path().join(&config.vault_service),
            config,
            rclone_config: d.path().join("rclone.conf"),
            executable: installed_rclone(),
            cache_gib: 10,
            original: None,
        };
        fs::create_dir(&setup.config.vault_mount).unwrap();
        fs::write(setup.config.vault_mount.join("keep"), "original").unwrap();
        let cancel = AtomicBool::new(false);
        assert!(setup.install(&cancel).is_err());
        assert!(!setup.unit.exists());
        fs::remove_file(setup.config.vault_mount.join("keep")).unwrap();
        setup.install(&cancel).unwrap();
        let original = fs::read(&setup.unit).unwrap();
        assert!(setup.install(&cancel).is_err());
        assert_eq!(fs::read(&setup.unit).unwrap(), original);
    }
    #[test]
    fn unit_escapes_arguments_and_rejects_invalid_settings() {
        let d = tempfile::tempdir().unwrap();
        let mut s = Setup {
            unit: d.path().join("vaultbox-test.service"),
            config: Config::defaults(d.path()),
            rclone_config: d.path().join("rclone.conf"),
            executable: installed_rclone(),
            cache_gib: 10,
            original: None,
        };
        s.config.vault_remote = "crypt:space $HOME %h \"quote\"".into();
        let text = s.render().unwrap();
        assert!(text.contains("$$HOME %%h \\\"quote\\\""));
        fs::write(&s.unit, text).unwrap();
        let check = Command::new("systemd-analyze")
            .args(["--user", "verify"])
            .arg(&s.unit)
            .output()
            .unwrap();
        assert!(
            check.status.success(),
            "{}",
            String::from_utf8_lossy(&check.stderr)
        );
        s.cache_gib = 0;
        assert!(s.render().is_err());
        s.cache_gib = 10;
        s.config.vault_service = "../bad.service".into();
        assert!(s.render().is_err());
        s.config.vault_service = "good.service".into();
        s.config.vault_remote = "bad\nsetting".into();
        assert!(s.render().is_err());
    }
}
