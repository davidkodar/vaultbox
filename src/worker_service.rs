//! Opt-in supervision of the existing single execution owner. No credential export.
use anyhow::{Context, Result, ensure};
use std::{
    fs,
    io::Write,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    process::Command,
    sync::atomic::AtomicBool,
    time::Duration,
};

pub const UNIT: &str = "vaultbox-worker.service";
const MARKER: &str = "# Vaultbox managed worker service v1\n";

fn capture(command: &mut Command) -> Result<String> {
    crate::process::capture(command, Duration::from_secs(10), &AtomicBool::new(false))
}
fn quote(path: &Path) -> Result<String> {
    let value = path.to_str().context("Service paths must be UTF-8")?;
    ensure!(
        path.is_absolute() && !value.chars().any(char::is_control),
        "Service paths must be absolute without control characters"
    );
    Ok(format!(
        "\"{}\"",
        value
            .replace('\\', "\\\\")
            .replace('"', "\\\"")
            .replace('%', "%%")
            .replace('$', "$$")
    ))
}
pub fn render(executable: &Path, config: &Path) -> Result<String> {
    Ok(format!(
        "{MARKER}[Unit]\nDescription=Vaultbox scheduled backup worker\n\n[Service]\nType=exec\nExecStart={} --config {} worker run --supervised\nRestart=no\nUMask=0077\nLimitCORE=0\nKillMode=mixed\nTimeoutStopSec=120\n\n[Install]\nWantedBy=default.target\n",
        quote(executable)?,
        quote(config)?
    ))
}
fn render_for_user(executable: &Path, config: &Path, home: &Path) -> Result<String> {
    let mut environment = String::new();
    let mut paths = vec![("HOME", home.to_path_buf())];
    for (key, default) in [
        ("XDG_CONFIG_HOME", ".config"),
        ("XDG_STATE_HOME", ".local/state"),
        ("XDG_DATA_HOME", ".local/share"),
        ("XDG_CACHE_HOME", ".cache"),
    ] {
        paths.push((
            key,
            std::env::var_os(key)
                .map(PathBuf::from)
                .unwrap_or_else(|| home.join(default)),
        ));
    }
    if let Some(runtime) = std::env::var_os("XDG_RUNTIME_DIR") {
        paths.push(("XDG_RUNTIME_DIR", runtime.into()));
    }
    for (key, path) in paths {
        // Environment= uses specifiers and C quoting, but no dollar expansion.
        let quoted = quote(&path)?.replace("$$", "$");
        environment.push_str(&format!(
            "Environment=\"{key}={}\"\n",
            &quoted[1..quoted.len() - 1]
        ));
    }
    Ok(render(executable, config)?.replace("[Service]\n", &format!("[Service]\n{environment}")))
}

fn unit_path(home: &Path) -> Result<PathBuf> {
    let config = std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| home.join(".config"));
    ensure!(config.is_absolute(), "XDG_CONFIG_HOME must be absolute");
    Ok(config.join("systemd/user").join(UNIT))
}

#[derive(Clone)]
pub struct Report {
    pub service: String,
    pub persistence: String,
    pub plans: Vec<(String, String)>,
    pub install_blockers: Vec<String>,
}
impl Report {
    pub fn service_summary(&self) -> &'static str {
        let has = |value: &str| self.service.lines().any(|line| line == value);
        if has("ActiveState=active") {
            "Background worker service is running."
        } else if has("ActiveState=failed") {
            "Background worker service failed; inspect service details before restarting."
        } else if has("UnitFileState=enabled") || has("UnitFileState=enabled-runtime") {
            "Background worker startup is enabled; the service is not running."
        } else if has("LoadState=not-found") {
            "Background worker service is not installed."
        } else if has("LoadState=loaded") {
            "Background worker service is installed; inspect its startup state below."
        } else {
            "Background service status is unavailable; inspect details below."
        }
    }
}

fn plan_check(plan: &crate::plans::Plan) -> Result<()> {
    crate::worker::eligibility(plan)?;
    match &plan.computer {
        Some(recipe) => recipe.review(&plan.folders, &plan.config.excludes)?,
        None => vaultbox::backup_sources::validate(&plan.folders, &plan.config.excludes)?,
    }
    crate::source_mounts::verify(&plan.guarded_sources(), &AtomicBool::new(false))?;
    if let Some(guard) = &plan.config.destination_drive {
        crate::source_mounts::verify(std::slice::from_ref(guard), &AtomicBool::new(false))?;
    }
    Ok(())
}
pub fn inspect(home: &Path, config: &Path) -> Result<Report> {
    vaultbox::sandbox::require_native(
        "Background services require a native installation; use the desktop background mode in Flatpak",
    )?;
    let service = capture(Command::new("systemctl").args([
        "--user",
        "show",
        UNIT,
        "--property=LoadState,ActiveState,UnitFileState",
    ]))
    .unwrap_or_else(|e| format!("User service manager unavailable: {e:#}"));
    let lingering = capture(Command::new("loginctl").args([
        "show-user",
        &unsafe { libc::geteuid() }.to_string(),
        "--property=Linger",
        "--value",
    ]));
    let persistence = match lingering.as_deref().map(str::trim) {
        Ok("yes") => "Background user sessions are enabled. Logout readiness is NOT verified: credentials, SSH agents, home directories, source and destination mounts, and networking must remain available.",
        Ok("no") => "Background user sessions are not enabled. Plan for use while logged in; closing the monitor does not stop the worker. After-logout execution is not configured.",
        _ => "Could not determine background session persistence. After-logout execution is unverified.",
    }.into();
    let initial = vaultbox::Config::load(config, home)?;
    let (catalog, _) =
        vaultbox::catalog::Catalog::load(&config.with_extension("app.toml"), initial)?;
    let plans =
        crate::plans::Plans::load(&crate::terminal::jobs_path(home).with_file_name("plans.json"))?;
    let mut report = Report {
        service,
        persistence,
        plans: vec![],
        install_blockers: vec![],
    };
    if crate::startup::Setup::for_user(config.into())?.inspect()?.0 {
        report.install_blockers.push(
            "Disable desktop Login startup first so only the worker starts automatically.".into(),
        );
    }
    for plan in plans.items {
        let result = if !plan.enabled {
            "Schedule off; this plan will not run.".into()
        } else {
            let check = (|| -> Result<()> {
                ensure!(
                    catalog
                        .profiles
                        .iter()
                        .any(|p| p.id == plan.provider_id && p.config == plan.config),
                    "Provider is missing or changed; review this plan"
                );
                plan_check(&plan)
            })();
            match check {
                Ok(()) => "Current local preflight passed. Repository/network access and SSH authentication are checked when the job runs. Availability after logout is unverified.".into(),
                Err(error) => { let reason = format!("Needs attention: {error:#}"); report.install_blockers.push(format!("{}: {reason}", plan.name)); reason }
            }
        };
        let detail = format!(
            "{result} Source identity checks: {}. Network wait: {}.{}",
            plan.guarded_sources().len(),
            if plan.wait_for_network { "on" } else { "off" },
            if plan.config.repository.starts_with("sftp:") {
                " SSH keys/agents must be usable without an interactive prompt; agent survival after logout is unverified."
            } else {
                ""
            }
        );
        report.plans.push((plan.name, detail));
    }
    Ok(report)
}

/// Never replace customized units, symlinks, or a unit for another configuration.
fn write_unit(path: &Path, text: &str) -> Result<()> {
    if let Ok(meta) = fs::symlink_metadata(path) {
        ensure!(
            meta.is_file() && !meta.file_type().is_symlink() && meta.len() < 16384,
            "Existing service file is not a small regular file; it was not changed"
        );
        ensure!(
            fs::read_to_string(path)? == text,
            "Existing service differs. Review it manually; it was not overwritten"
        );
        return Ok(());
    }
    fs::create_dir_all(path.parent().context("Service directory missing")?)?;
    let mut temp = tempfile::NamedTempFile::new_in(path.parent().unwrap())?;
    temp.as_file()
        .set_permissions(fs::Permissions::from_mode(0o600))?;
    temp.write_all(text.as_bytes())?;
    temp.as_file().sync_all()?;
    temp.persist_noclobber(path)
        .context("Service appeared while saving; nothing was overwritten")?;
    fs::File::open(path.parent().unwrap())?.sync_all()?;
    Ok(())
}
/// Avoid configuring two competing login owners from Vaultbox's own controls.
pub fn check_desktop_startup(config_home: &Path) -> Result<()> {
    if config_home.join("systemd/user").join(UNIT).try_exists()? {
        let state = capture(Command::new("systemctl").args([
            "--user",
            "show",
            UNIT,
            "--property=UnitFileState",
            "--value",
        ]))?;
        ensure!(
            !matches!(state.trim(), "enabled" | "enabled-runtime"),
            "Disable vaultbox-worker.service startup before enabling desktop Login startup; keep one automatic execution owner"
        );
    }
    Ok(())
}

pub fn install(home: &Path, config: &Path) -> Result<()> {
    let report = inspect(home, config)?;
    ensure!(
        report.install_blockers.is_empty(),
        "Resolve readiness checks before installing:\n{}",
        report.install_blockers.join("\n")
    );
    capture(Command::new("systemctl").args(["--user", "show", "--property=Version"]))?;
    let executable = std::env::current_exe()?;
    let path = unit_path(home)?;
    write_unit(&path, &render_for_user(&executable, config, home)?)?;
    capture(Command::new("systemctl").args(["--user", "daemon-reload"])).context(
        "Service file saved, but reload failed. Inspect Settings → Background before retrying",
    )?;
    capture(
        Command::new("systemctl")
            .args(["--user", "enable"])
            .arg(&path),
    )
    .context("Service file saved, but enable failed. Inspect its status before retrying")?;
    println!(
        "Worker enabled for future user sessions, not started now. Fully quit Vaultbox, then run: systemctl --user start {UNIT}\nReopening Vaultbox opens its monitor. To return to the full desktop, finish and stop the worker, then disable its startup: systemctl --user disable {UNIT}\nNo passwords were exported and lingering was not changed."
    );
    Ok(())
}
pub fn command(home: &Path, config: &Path, action: &str) -> Result<()> {
    match action {
        "install" => install(home, config),
        "status" => {
            let report = inspect(home, config)?;
            println!("{}\n{}", report.service, report.persistence);
            for (name, state) in report.plans {
                println!("{name}: {state}");
            }
            for blocker in report.install_blockers {
                println!("Needs attention: {blocker}");
            }
            Ok(())
        }
        "unit" => {
            print!(
                "{}",
                render_for_user(&std::env::current_exe()?, config, home)?
            );
            Ok(())
        }
        _ => anyhow::bail!("Usage: worker service install | status | unit"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn service_quotes_paths_and_keeps_supervised_owner_headless() {
        let unit = render(
            Path::new("/opt/my app/$vault%box"),
            Path::new("/tmp/config \"quoted\".toml"),
        )
        .unwrap();
        assert!(unit.contains("\"/opt/my app/$$vault%%box\""));
        assert!(unit.contains("worker run --supervised"));
        assert!(unit.contains("Restart=no"));
        assert!(!unit.contains("RESTIC_PASSWORD"));
        assert!(render(Path::new("/tmp/bad\nExecStart=evil"), Path::new("/tmp/c")).is_err());
        assert!(render(Path::new("relative"), Path::new("/tmp/c")).is_err());
    }
    #[test]
    fn existing_or_racing_service_files_are_preserved() {
        let d = tempfile::tempdir().unwrap();
        let path = d.path().join(UNIT);
        write_unit(&path, "original").unwrap();
        write_unit(&path, "original").unwrap();
        assert!(write_unit(&path, "replacement").is_err());
        assert_eq!(fs::read_to_string(&path).unwrap(), "original");
        fs::remove_file(&path).unwrap();
        std::os::unix::fs::symlink(d.path().join("missing"), &path).unwrap();
        assert!(write_unit(&path, "replacement").is_err());
        assert!(!d.path().join("missing").exists());
    }
}
