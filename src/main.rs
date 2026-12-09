mod account;
mod activity_ui;
mod background;
mod background_checks;
mod backup_browser;
mod backup_conditions;
mod backup_health;
mod backup_hooks;
mod backup_review;
mod build_info;
mod capacity_ui;
mod cloud_store;
mod cloud_store_ui;
mod computer_recovery;
mod connection_ui;
mod credential_file;
mod credentials;
mod design;
mod desktop_notification;
mod dialog;
mod error_help;
mod execution;
mod file_picker;
mod file_time;
mod folder_history;
mod getting_started;
mod gui;
mod history;
mod inspection;
mod job_runtime;
mod jobs;
mod local_backup;
mod mount_monitor;
mod mount_setup;
mod native;
mod navigation;
mod network_status;
mod onboarding;
mod operations;
mod password_prompt;
mod path_edit;
mod plan_monitor;
mod plans;
mod process;
mod project_updates;
mod provider_logo;
#[cfg(test)]
mod provider_tests;
mod provision;
mod rclone_document;
mod recovery_apply;
mod recovery_bundle;
mod recovery_copies_ui;
mod recovery_ui;
mod registration;
mod rehearsal;
mod repository_access;
mod retention;
mod review_export;
mod revisioned_file;
mod scheduling;
mod security;
mod service_status;
mod snapshot_compare;
mod source_mounts;
mod startup;
mod status;
mod storage_process;
mod support_report;
mod sync_engine;
mod sync_pairs;
mod sync_runtime;
mod sync_watch;
mod terminal;
mod theme;
mod tool_checks;
mod transport_security;
mod update_status;
mod user_directories;
mod workbench;
mod worker;
mod worker_protocol;
mod worker_service;
mod worker_ui;
use anyhow::{Context, Result, bail, ensure};
use std::{
    env, fs,
    io::{self, Write},
    path::{Path, PathBuf},
    process::Command,
    thread,
    time::{Duration, Instant},
};
use vaultbox::{Config, mounted, run, save_excludes};

fn ask(prompt: &str) -> Result<String> {
    print!("{prompt}");
    io::stdout().flush()?;
    let mut s = String::new();
    ensure!(io::stdin().read_line(&mut s)? > 0, "Input closed");
    Ok(s.trim().into())
}
struct App {
    config: Config,
    mount: Option<storage_process::Child>,
    profile_id: String,
    jobs_path: PathBuf,
}
impl App {
    fn unmount(&mut self) -> Result<()> {
        vaultbox::sandbox::require_native(vaultbox::sandbox::MOUNTS)?;
        if mounted(&self.config.backup_mount)? {
            run(Command::new("fusermount")
                .arg("-u")
                .arg(&self.config.backup_mount))?;
        }
        let deadline = Instant::now() + Duration::from_secs(15);
        while mounted(&self.config.backup_mount)? {
            ensure!(
                Instant::now() < deadline,
                "Backup mount is still active; cleanup cancelled"
            );
            thread::sleep(Duration::from_millis(200));
        }
        if let Some(mut child) = self.mount.take() {
            while child.try_wait()?.is_none() {
                if Instant::now() >= deadline {
                    self.mount = Some(child);
                    bail!("Mount process has not released its lock; cleanup cancelled");
                }
                thread::sleep(Duration::from_millis(200));
            }
        }
        Ok(())
    }
    fn mount(&mut self) -> Result<()> {
        vaultbox::sandbox::require_native(vaultbox::sandbox::MOUNTS)?;
        if mounted(&self.config.backup_mount)? {
            return Ok(());
        }
        if let Some(mut old) = self.mount.take() {
            let _ = old.kill();
            let _ = old.wait();
        }
        fs::create_dir_all(&self.config.backup_mount)?;
        ensure!(
            fs::read_dir(&self.config.backup_mount)?.next().is_none(),
            "Backup mount directory must be empty"
        );
        println!("Enter the restic password if prompted. Waiting up to 120 seconds for FUSE...");
        let mut command = self.config.restic();
        command.arg("mount").arg(&self.config.backup_mount);
        let mut child =
            storage_process::spawn(&mut command, &std::sync::atomic::AtomicBool::new(false))?;
        let deadline = Instant::now() + Duration::from_secs(120);
        loop {
            if let Some(status) = child.try_wait()? {
                bail!("restic mount exited: {status}");
            }
            match mounted(&self.config.backup_mount) {
                Ok(true) => {
                    self.mount = Some(child);
                    return Ok(());
                }
                Ok(false) if Instant::now() < deadline => thread::sleep(Duration::from_millis(250)),
                result => {
                    let _ = child.kill();
                    let _ = child.wait();
                    result?;
                    bail!("Mount timed out; check credentials and fuse2 installation");
                }
            }
        }
    }
    fn open(&self, path: &Path) -> Result<()> {
        ensure!(path.exists(), "Path not available: {}", path.display());
        run(&mut vaultbox::file_manager::command(
            &self.config.file_manager,
            path,
        )?)
    }

    fn status(&self, json: bool) -> Result<()> {
        status::print_status(&self.config, json)
    }
    fn excludes(&self) -> Result<()> {
        let path = &self.config.excludes;
        let original =
            fs::read_to_string(path).with_context(|| format!("Cannot read {}", path.display()))?;
        let mut lines: Vec<String> = original.lines().map(String::from).collect();
        loop {
            println!("\nExcludes: {}", path.display());
            for (i, line) in lines.iter().enumerate() {
                println!("{}: {}", i + 1, line);
            }
            match ask("[a] Add  [r] Remove  [s] Save  [q] Discard: ")?.as_str() {
                "a" => {
                    let pattern = ask("Pattern: ")?;
                    if !pattern.is_empty() {
                        lines.push(pattern);
                    }
                }
                "r" => {
                    let n: usize = ask("Line number: ")?.parse()?;
                    ensure!(n > 0 && n <= lines.len(), "Invalid line");
                    lines.remove(n - 1);
                }
                "s" => {
                    let mut text = lines.join("\n");
                    if !lines.is_empty() {
                        text.push('\n');
                    }
                    save_excludes(path, &original, &text)?;
                    return Ok(());
                }
                "q" => return Ok(()),
                _ => {}
            }
        }
    }
    fn cleanup(&mut self) -> Result<()> {
        ensure!(self.config.excludes.is_file(), "Excludes file is missing");
        let exclusions = fs::read_to_string(&self.config.excludes)?;
        println!(
            "Repository: {}\nExcludes:\n{}",
            self.config.repository, exclusions
        );
        println!(
            "This rewrites ALL matching snapshots, removes their originals, then permanently prunes unreferenced data. Other backup browsers must also be closed."
        );
        if ask("Type REWRITE AND PRUNE to continue: ")? != "REWRITE AND PRUNE" {
            return Ok(());
        }
        self.unmount()?;
        self.task(jobs::Task::RewritePrune { exclusions })
    }
    fn menu(&mut self) -> Result<()> {
        println!("VAULTBOX / encrypted storage\nType a choice and press Enter. [?] shows help.");
        loop {
            println!(
                "\n[1] Status           [2] Backup folders    [3] Edit excludes\n[4] Browse snapshots [5] Unmount snapshots [6] Open vault\n[7] Vault service    [8] Rewrite + prune   [q] Quit"
            );
            let choice = ask("vaultbox> ")?;
            let result = match choice.as_str() {
                "1" => self.status(false),
                "2" => self.select_backup(),
                "3" => self.excludes(),
                "4" => self
                    .mount()
                    .and_then(|()| self.open(&self.config.backup_mount.join("snapshots/latest"))),
                "5" => self.unmount(),
                "6" => {
                    if mounted(&self.config.vault_mount)? {
                        self.open(&self.config.vault_mount)
                    } else {
                        Err(anyhow::anyhow!(
                            "Vault is not mounted; start its service first"
                        ))
                    }
                }
                "7" => self.service(),
                "8" => self.cleanup(),
                "?" => {
                    println!(
                        "Backups stream restic output and use its hidden password prompt. Exit 3 means some files were not backed up. Snapshot mounts created here are unmounted on normal exit. Excludes affect future backups; rewrite changes existing history."
                    );
                    Ok(())
                }
                "q" => return Ok(()),
                _ => {
                    println!("Choose 1-8, ?, or q.");
                    Ok(())
                }
            };
            if let Err(e) = result {
                eprintln!("Error: {e:#}");
            }
        }
    }
    fn select_backup(&self) -> Result<()> {
        for (i, path) in self.config.folders.iter().enumerate() {
            println!("{}: {}", i + 1, path.display());
        }
        let selection = ask("Folder numbers separated by spaces, or 'custom': ")?;
        let folders = if selection == "custom" {
            let mut paths = Vec::new();
            loop {
                let p = ask("Absolute folder path (blank finishes): ")?;
                if p.is_empty() {
                    break;
                }
                paths.push(PathBuf::from(p));
            }
            paths
        } else {
            selection
                .split_whitespace()
                .map(|s| {
                    let i: usize = s.parse()?;
                    self.config
                        .folders
                        .get(i.wrapping_sub(1))
                        .cloned()
                        .context("Invalid folder number")
                })
                .collect::<Result<Vec<_>>>()?
        };
        self.task(jobs::Task::Backup {
            hooks: Default::default(),
            computer: None,
            extra_excludes: Vec::new(),
            expected_excludes: None,
            folders,
            tag: None,
            wait_for_network: true,
            conditions: Default::default(),
            source_mounts: None,
        })
    }
    fn task(&self, task: jobs::Task) -> Result<()> {
        terminal::run(
            &vaultbox::catalog::Profile {
                id: self.profile_id.clone(),
                config: self.config.clone(),
            },
            &self.jobs_path,
            task,
        )
    }
    fn service(&self) -> Result<()> {
        vaultbox::sandbox::require_native(vaultbox::sandbox::MOUNTS)?;
        let action = ask("Service action (status/start/stop/restart): ")?;
        ensure!(
            ["status", "start", "stop", "restart"].contains(&action.as_str()),
            "Invalid service action"
        );
        mount_monitor::ensure_safe_action(
            &self.config.vault_service,
            &action,
            &std::sync::atomic::AtomicBool::new(false),
        )?;
        run(Command::new("systemctl").args([
            "--user",
            "--no-pager",
            &action,
            &self.config.vault_service,
        ]))
    }
}
impl Drop for App {
    fn drop(&mut self) {
        if self.mount.is_some()
            && let Err(e) = self.unmount()
        {
            eprintln!(
                "Could not unmount backup: {e:#}. Run fusermount -u {}",
                self.config.backup_mount.display()
            );
        }
    }
}
fn main() -> Result<()> {
    let home = PathBuf::from(env::var_os("HOME").context("HOME is unset")?);
    // Core dumps can contain decrypted credentials. This does not prevent same-user malware.
    unsafe {
        let limit = libc::rlimit {
            rlim_cur: 0,
            rlim_max: 0,
        };
        anyhow::ensure!(
            libc::setrlimit(libc::RLIMIT_CORE, &limit) == 0,
            "Cannot disable core dumps: {}",
            std::io::Error::last_os_error()
        );
    }
    cloud_store::configure(
        env::var_os("XDG_CONFIG_HOME")
            .map(PathBuf::from)
            .unwrap_or_else(|| home.join(".config"))
            .join("vaultbox/cloud"),
    );
    let mut args = env::args().skip(1).collect::<Vec<_>>();
    let mut config_path = env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| home.join(".config"))
        .join("vaultbox/config.toml");
    if args.first().is_some_and(|s| s == "cloud-key") {
        ensure!(
            args.len() == 2,
            "Internal credential helper requires its store path"
        );
        let store = PathBuf::from(&args[1]);
        ensure!(
            store.is_absolute(),
            "Credential store path must be absolute"
        );
        cloud_store::configure(store);
        use std::io::IsTerminal;
        ensure!(
            !io::stdout().is_terminal(),
            "This internal helper writes only to a private password-command pipe"
        );
        let key = cloud_store::key(&std::sync::atomic::AtomicBool::new(false))?;
        io::stdout().write_all(key.as_bytes())?;
        io::stdout().write_all(b"\n")?;
        return Ok(());
    }
    if args.first().is_some_and(|s| s == "--config") {
        ensure!(args.len() >= 2, "--config requires a path");
        config_path = PathBuf::from(args.remove(1));
        args.remove(0);
    }
    if args.first().is_some_and(|s| s == "--version" || s == "-V") {
        println!("vaultbox {}", crate::build_info::version());
        return Ok(());
    }
    if args.first().is_some_and(|s| s == "--help" || s == "help") {
        println!(
            "vaultbox [--config PATH] [open | tui | status [--json] | config-example | installation-info | drive-identity PATH | backup PATH...]\nNo command opens the native GUI. Paths in config must be absolute.\nOptional worker preview: worker run [--supervised] | status [--json] | pause | resume | stop | cancel-and-stop\nBackground service: worker service install | status | unit"
        );
        return Ok(());
    }
    if args.first().is_some_and(|s| s == "installation-info") {
        ensure!(args.len() == 1, "Usage: vaultbox installation-info");
        println!(
            "{}",
            serde_json::json!({
                "flatpak": vaultbox::sandbox::flatpak(),
                "host_mount_management": !vaultbox::sandbox::flatpak(),
                "computer_setup_recovery": !vaultbox::sandbox::flatpak(),
                "login_startup": startup::Setup::available(config_path.clone())?.is_some(),
                "file_manager": if vaultbox::sandbox::flatpak() { "desktop portal" } else { "configured desktop application" },
            })
        );
        return Ok(());
    }
    if args.first().is_some_and(|s| s == "drive-identity") {
        ensure!(
            args.len() == 2,
            "Usage: vaultbox drive-identity ABSOLUTE_PATH"
        );
        println!(
            "{}",
            serde_json::to_string(&local_backup::inspect(Path::new(&args[1]))?)?
        );
        return Ok(());
    }
    if args.first().is_some_and(|s| s == "config-example") {
        print!("{}", toml::to_string_pretty(&Config::defaults(&home))?);
        return Ok(());
    }
    config_path = std::path::absolute(&config_path)?;
    if args.first().is_some_and(|s| s == "worker") && args.get(1).is_some_and(|s| s == "service") {
        ensure!(
            args.len() == 3,
            "Usage: worker service install | status | unit"
        );
        return worker_service::command(&home, &config_path, &args[2]);
    }
    if args.first().is_some_and(|s| s == "hooks") {
        return backup_hooks::cli(&home, &args[1..]);
    }
    let worker_run =
        args.first().is_some_and(|s| s == "worker") && args.get(1).is_some_and(|s| s == "run");
    if args.first().is_some_and(|s| s == "worker") && !worker_run {
        let subcommand = args.get(1).map(String::as_str).unwrap_or("status");
        ensure!(
            args.len() <= 2 || (subcommand == "status" && args.len() == 3 && args[2] == "--json"),
            "Usage: worker run | status [--json] | pause | resume | stop | cancel-and-stop"
        );
        let command = match subcommand {
            "status" => worker_protocol::Command::Status,
            "pause" => worker_protocol::Command::Pause(true),
            "resume" => worker_protocol::Command::Pause(false),
            "stop" => worker_protocol::Command::Stop {
                cancel_running: false,
            },
            "cancel-and-stop" => worker_protocol::Command::Stop {
                cancel_running: true,
            },
            _ => bail!("Unknown worker command"),
        };
        let initial =
            worker_protocol::request(&config_path, worker_protocol::Command::Status, None)?;
        let snapshot = if matches!(command, worker_protocol::Command::Status) {
            initial
        } else {
            worker_protocol::request(&config_path, command, Some(&initial.instance))?
        };
        if args.get(2).is_some_and(|s| s == "--json") {
            println!("{}", serde_json::to_string_pretty(&snapshot)?);
        } else {
            println!(
                "Worker: {}",
                if snapshot.stopping {
                    "finishing and stopping"
                } else if snapshot.paused {
                    "schedules paused"
                } else {
                    "running"
                }
            );
            if let Some(error) = snapshot.error {
                println!("Needs attention: {error}");
            }
            for plan in snapshot.plans {
                println!(
                    "{} / {}: {}\n  {}",
                    plan.provider, plan.name, plan.state, plan.detail
                );
            }
            for job in snapshot.jobs.iter().take(10) {
                println!("{} / {}: {}", job.provider, job.id, job.state.label());
            }
        }
        return Ok(());
    }
    if worker_run {
        ensure!(
            args.len() == 2 || (args.len() == 3 && args[2] == "--supervised"),
            "Usage: vaultbox worker run [--supervised]"
        );
    }
    if let Some(command @ ("quit" | "pause" | "resume" | "hide")) = args.first().map(String::as_str)
    {
        return background::forward(command);
    }
    let wants_gui = args.is_empty() || args.first().is_some_and(|s| s == "open");
    let background_mode = args.first().is_some_and(|s| s == "background");
    let config = match Config::load(&config_path, &home) {
        Ok(config) => config,
        Err(e) if wants_gui => {
            return gui::startup_error(format!("{}: {e:#}", config_path.display()));
        }
        Err(e) => return Err(e),
    };
    // Status only observes state; it must remain usable while the resident
    // process owns mutation admission. Catalog reads see atomic snapshots.
    if args.first().is_some_and(|s| s == "status") {
        let (catalog, _) =
            vaultbox::catalog::Catalog::load(&config_path.with_extension("app.toml"), config)?;
        return App {
            config: catalog.active_config().clone(),
            mount: None,
            profile_id: catalog.active.clone(),
            jobs_path: terminal::jobs_path(&home),
        }
        .status(args.get(1).is_some_and(|s| s == "--json"));
    }
    // flock on the existing home directory serializes Vaultbox instances without creating config files.
    let lock = fs::File::open(&home)?;
    if let Err(e) = lock.try_lock() {
        if wants_gui || background_mode {
            if background_mode {
                return Ok(());
            }
            if let Ok(snapshot) =
                worker_protocol::request(&config_path, worker_protocol::Command::Status, None)
            {
                let opened = worker_protocol::request(
                    &config_path,
                    worker_protocol::Command::OpenDesktop,
                    Some(&snapshot.instance),
                );
                let destination = format!(
                    "open {}",
                    args.get(1).map(String::as_str).unwrap_or("backups")
                );
                let resident_opened = background::forward(&destination).is_ok();
                if opened.is_ok() || resident_opened {
                    return Ok(());
                }
                let mut snapshot = snapshot;
                snapshot.error = opened.err().map(|error| format!("{error:#}"));
                let settings = vaultbox::catalog::Catalog::load(
                    &config_path.with_extension("app.toml"),
                    config.clone(),
                )
                .map(|(catalog, _)| catalog.settings)
                .unwrap_or_default();
                return worker_ui::launch(snapshot, settings);
            }
            let command = format!("open {}", args.get(1).map(String::as_str).unwrap_or(""));
            for _ in 0..15 {
                if background::forward(&command).is_ok() {
                    return Ok(());
                }
                thread::sleep(Duration::from_millis(100));
            }
            return gui::startup_error(format!(
                "Another Vaultbox instance may be active: {e}. Close the existing window before opening another."
            ));
        }
        return Err(anyhow::anyhow!(
            "Another Vaultbox instance may be active: {e}"
        ));
    }
    if worker_run {
        return worker::run(
            &home,
            config_path,
            args.get(2).is_some_and(|s| s == "--supervised"),
        );
    }
    if wants_gui || background_mode {
        return gui::launch(
            config,
            config_path.with_extension("app.toml"),
            config_path.clone(),
            if background_mode {
                Some("background")
            } else {
                args.get(1).map(String::as_str)
            },
        );
    }
    let (mut catalog, revision) =
        vaultbox::catalog::Catalog::load(&config_path.with_extension("app.toml"), config)?;
    if args.first().is_some_and(|s| s == "file-manager") {
        if let Some(choice) = args.get(1) {
            ensure!(
                vaultbox::file_manager::valid_choice(choice),
                "Unknown file manager choice"
            );
            let _ = vaultbox::file_manager::command(choice, &home)?;
            catalog.settings.file_manager = choice.clone();
            catalog.save(&config_path.with_extension("app.toml"), revision.as_deref())?;
            println!("File manager saved: {choice}");
        } else {
            println!("Current: {}\nsystem\nyazi", catalog.settings.file_manager);
            for app in vaultbox::file_manager::installed() {
                println!("desktop:{}  {}", app.id, app.name);
            }
        }
        return Ok(());
    }
    let mut active = catalog.active_config().clone();
    active.file_manager = catalog.settings.file_manager;
    let mut app = App {
        config: active,
        mount: None,
        profile_id: catalog.active.clone(),
        jobs_path: terminal::jobs_path(&home),
    };
    match args.first().map(String::as_str) {
        Some("tui") => app.menu(),
        Some("status") => app.status(args.get(1).is_some_and(|s| s == "--json")),
        Some("backup") => app.task(jobs::Task::Backup {
            hooks: Default::default(),
            computer: None,
            extra_excludes: Vec::new(),
            expected_excludes: None,
            wait_for_network: true,
            conditions: Default::default(),
            source_mounts: None,
            folders: args[1..].iter().map(PathBuf::from).collect(),
            tag: None,
        }),
        _ => bail!("Unknown command; run vaultbox --help"),
    }
}
