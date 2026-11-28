//! Headless owner of scheduled backup execution. Desktop credentials are never
//! exported or resolved here; this opt-in adapter admits explicit password files.
use crate::{
    credentials::{Credentials, Retention},
    job_runtime::{Event, Runtime},
    jobs::{State, Task},
    plans::{Plan, Plans},
    worker_protocol::{self as wire, Command, JobStatus, PlanStatus, Snapshot},
};
use anyhow::{Context, Result, ensure};
use std::{
    fs,
    io::Read,
    os::unix::fs::{MetadataExt, OpenOptionsExt},
    path::{Path, PathBuf},
    sync::atomic::{AtomicBool, Ordering},
    time::{Duration, Instant},
};
use vaultbox::{Config, catalog::Catalog};
use zeroize::Zeroizing;

static ACTIVE: AtomicBool = AtomicBool::new(false);
static STOP: AtomicBool = AtomicBool::new(false);
thread_local! { static JOB_POLICY: std::cell::Cell<bool> = const { std::cell::Cell::new(false) }; }
pub struct JobPolicy(bool);
impl Drop for JobPolicy {
    fn drop(&mut self) {
        JOB_POLICY.set(self.0);
    }
}
pub fn job_policy(unattended: bool) -> JobPolicy {
    JobPolicy(JOB_POLICY.replace(unattended))
}
pub fn termination_requested() -> bool {
    STOP.load(Ordering::Relaxed)
}
pub fn active() -> bool {
    ACTIVE.load(Ordering::Relaxed)
}
extern "C" fn stop_signal(_: libc::c_int) {
    STOP.store(true, Ordering::Relaxed);
}
struct Signals(libc::sighandler_t, libc::sighandler_t);
impl Drop for Signals {
    fn drop(&mut self) {
        unsafe {
            libc::signal(libc::SIGINT, self.0);
            libc::signal(libc::SIGTERM, self.1);
        }
        ACTIVE.store(false, Ordering::Relaxed);
    }
}

fn password(config: &Config) -> Result<Zeroizing<String>> {
    let path = config.password_file.as_ref().context("Requires your login: this worker needs an explicitly configured private backup password file; desktop-wallet secrets are not exported")?;
    ensure!(
        path.is_absolute(),
        "Backup password file must use an absolute path"
    );
    let mut file = fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
        .context("Cannot open the configured backup password file")?;
    let meta = file.metadata()?;
    ensure!(
        meta.is_file() && meta.uid() == unsafe { libc::geteuid() } && meta.mode() & 0o077 == 0,
        "Backup password file must be a regular file owned by you with no group or other access (0600)"
    );
    ensure!(meta.len() <= 65536, "Backup password file exceeds 64 KiB");
    let mut secret = Zeroizing::new(String::new());
    (&mut file).take(65537).read_to_string(&mut secret)?;
    ensure!(secret.len() <= 65536, "Backup password file exceeds 64 KiB");
    if secret.ends_with('\n') {
        secret.pop();
        if secret.ends_with('\r') {
            secret.pop();
        }
    }
    ensure!(
        !secret.is_empty() && !secret.contains(['\n', '\r', '\0']),
        "Backup password file must contain one nonempty line"
    );
    Ok(secret)
}
fn supported(config: &Config) -> Result<()> {
    ensure!(
        config.repository.starts_with("sftp:") || Path::new(&config.repository).is_absolute(),
        "Requires the desktop app: unattended cloud-backend unlocking is not supported by this worker yet"
    );
    Ok(())
}
fn eligibility(plan: &Plan) -> Result<()> {
    supported(&plan.config)?;
    password(&plan.config).map(|_| ())
}

// Suppress interactive helpers and inherited restic password overrides. The
// admitted password is supplied in memory by the job runtime, never argv/IPC.
pub fn constrain(command: &mut std::process::Command, config: &Config) {
    if !active() && !JOB_POLICY.get() {
        return;
    }
    command
        .env_remove("RESTIC_PASSWORD")
        .env_remove("RESTIC_PASSWORD_FILE")
        .env_remove("RESTIC_PASSWORD_COMMAND")
        .env_remove("SSH_ASKPASS")
        .env("SSH_ASKPASS_REQUIRE", "never");
    if config.repository.starts_with("sftp:") {
        command.args(["-o", "sftp.args=-oBatchMode=yes -oStrictHostKeyChecking=yes -oConnectTimeout=10 -oServerAliveInterval=15 -oServerAliveCountMax=3"]);
    }
}

struct Worker {
    runtime: Runtime,
    plans: Plans,
    catalog: Catalog,
    credentials: Credentials,
    config_path: PathBuf,
    plans_path: PathBuf,
    instance: String,
    paused: bool,
    stopping: bool,
    error: Option<String>,
    last_refresh: Instant,
    gates: std::collections::BTreeMap<String, Result<(), String>>,
}
impl Worker {
    fn refresh(&mut self, home: &Path) {
        if self.runtime.dispatch_pending() {
            return;
        }
        let loaded = (|| -> Result<(Catalog, Plans)> {
            let config = Config::load(&self.config_path, home)?;
            let (catalog, _) = Catalog::load(&self.config_path.with_extension("app.toml"), config)?;
            Ok((catalog, Plans::load(&self.plans_path)?))
        })();
        match loaded {
            Ok((catalog, plans)) => {
                self.catalog = catalog;
                self.plans = plans;
                self.error = None;
                self.gates = self
                    .plans
                    .items
                    .iter()
                    .map(|plan| {
                        (
                            plan.id.clone(),
                            eligibility(plan).map_err(|e| format!("{e:#}")),
                        )
                    })
                    .collect();
            }
            Err(e) => {
                self.error = Some(format!(
                    "Configuration needs attention: {e:#}. New jobs are held."
                ))
            }
        }
        self.last_refresh = Instant::now();
    }
    fn readiness(&self, plan: &Plan) -> (String, String) {
        if !plan.enabled {
            return (
                "Off".into(),
                "Automatic backups are disabled for this plan.".into(),
            );
        }
        if let Some(error) = &self.error {
            return ("Needs attention".into(), error.clone());
        }
        match self.gates.get(&plan.id) {
            Some(Ok(())) => {}
            Some(Err(error)) => return ("Requires attention".into(), error.clone()),
            None => return ("Checking".into(), "Checking unattended credentials.".into()),
        }
        let state = crate::scheduling::readiness(
            plan,
            self.catalog
                .profiles
                .iter()
                .find(|p| p.id == plan.provider_id),
            &self.runtime,
            &self.credentials,
            self.paused || self.stopping,
            false,
        );
        if state == crate::scheduling::Readiness::Pending {
            let running = self.runtime.jobs().iter().any(|job| job.state == State::Running && matches!(&job.task, Task::Backup { tag: Some(tag), .. } if *tag == plan.tag()));
            return (
                format!(
                    "{} · Every {} hours",
                    if running {
                        "Backing up now"
                    } else {
                        "Backup queued"
                    },
                    plan.interval_hours
                ),
                "The next scheduled run waits for this backup to finish.".into(),
            );
        }
        (state.schedule_label(plan), state.explanation().into())
    }
    fn tick(&mut self) {
        self.runtime.watch_plans(&self.plans.items);
        self.runtime.watch_sources(
            self.plans
                .items
                .iter()
                .flat_map(|p| {
                    p.guarded_sources()
                        .into_iter()
                        .chain(p.config.destination_drive.clone())
                })
                .collect(),
        );
        self.runtime.poll_network();
        for event in self.runtime.poll() {
            match event {
                Event::ScheduleSaved(plans) => self.plans = plans,
                Event::PlanEdited { plans, warning, .. } => {
                    self.plans = plans;
                    self.error = warning;
                }
                Event::PlanEditFailed(error) => self.error = Some(error),
                Event::Warning(error) => self.error = Some(error),
                Event::Finished { job, persisted, .. } => {
                    if !persisted {
                        self.error =
                            Some("Job result could not be saved. New jobs are held.".into());
                    }
                    eprintln!("Backup {}: {}", job.id, job.state.label());
                }
                Event::Log(_) => {} // Tool details remain in the private journal.
            }
        }
        if let Some(error) = self.runtime.take_error() {
            self.error = Some(error);
        }
        if self.stopping || self.error.is_some() || self.runtime.blocked() {
            return;
        }
        let now = crate::history::now();
        for index in 0..self.plans.items.len() {
            let plan = &self.plans.items[index];
            if !matches!(self.gates.get(&plan.id), Some(Ok(()))) || plan.next_due > now {
                continue;
            }
            let profile = self
                .catalog
                .profiles
                .iter()
                .find(|p| p.id == plan.provider_id);
            if crate::scheduling::readiness(
                plan,
                profile,
                &self.runtime,
                &self.credentials,
                self.paused,
                false,
            ) != crate::scheduling::Readiness::Ready
            {
                continue;
            }
            match crate::scheduling::dispatch_plan(
                &self.plans,
                index,
                &self.plans_path,
                profile.unwrap(),
                &mut self.runtime,
                now,
            ) {
                Ok(true) => {}
                Ok(false) => break,
                Err(error) => {
                    self.error = Some(format!("{error:#}"));
                    return;
                }
            }
        }
        if self.paused || self.runtime.running() {
            return;
        }
        let next = self
            .runtime
            .jobs()
            .iter()
            .find(|job| job.state == State::Queued)
            .cloned();
        let Some(job) = next else {
            return;
        };
        // Only this adapter's freshly dispatched scheduled backups may execute.
        let Task::Backup { tag: Some(tag), .. } = &job.task else {
            self.error = Some("Unexpected queued operation. Stop the worker and review Activity in the desktop app.".into());
            return;
        };
        let valid = job.automatic
            && self.plans.items.iter().any(|plan| {
                plan.tag() == *tag
                    && plan.provider_id == job.provider_id
                    && plan.config == job.config
            });
        if !valid {
            self.error = Some("Queued backup no longer matches a saved plan. Stop the worker and review Activity.".into());
            return;
        }
        match supported(&job.config).and_then(|_| password(&job.config)) {
            Ok(secret) => self.runtime.launch(
                &job.id,
                secret.to_string(),
                &self.credentials,
                Retention::Once,
                || {},
            ),
            Err(error) => self.error = Some(format!("Backup is waiting: {error:#}")),
        }
    }
    fn snapshot(&self) -> Snapshot {
        Snapshot {
            version: wire::VERSION,
            instance: self.instance.clone(),
            config: self.config_path.clone(),
            paused: self.paused,
            stopping: self.stopping,
            plans: self
                .plans
                .items
                .iter()
                .take(100)
                .map(|plan| {
                    let (state, detail) = self.readiness(plan);
                    PlanStatus {
                        name: plan.name.clone(),
                        provider: plan.config.name.clone(),
                        state,
                        detail,
                        next_due: plan.next_due,
                    }
                })
                .collect(),
            jobs: self
                .runtime
                .jobs()
                .iter()
                .rev()
                .take(100)
                .map(|job| JobStatus {
                    id: job.id.clone(),
                    provider: job.provider_name.clone(),
                    state: job.state,
                    detail: job.detail.chars().take(8000).collect(),
                    progress: job.progress.clone(),
                })
                .collect(),
            error: self.error.clone(),
        }
    }
}

/// Foreground by design: a supervisor can own this process, but no desktop
/// session, tray, keyring or Wayland connection is created here.
pub fn run(home: &Path, config_path: PathBuf) -> Result<()> {
    ensure!(
        config_path.is_absolute(),
        "Worker configuration path must be absolute"
    );
    let mut runtime = Runtime::new(crate::terminal::jobs_path(home));
    ensure!(
        !runtime.blocked(),
        "{}",
        runtime
            .take_error()
            .unwrap_or_else(|| "Job queue is unavailable".into())
    );
    let config = Config::load(&config_path, home)?;
    let (catalog, _) = Catalog::load(&config_path.with_extension("app.toml"), config)?;
    let plans_path = crate::terminal::jobs_path(home).with_file_name("plans.json");
    let plans = Plans::load(&plans_path)?;
    let server = wire::Server::bind()?;
    ACTIVE.store(true, Ordering::Relaxed);
    STOP.store(false, Ordering::Relaxed);
    // Prevent cloud credential fallback into the graphical keyring in this process.
    crate::cloud_store::lock();
    let _signals = unsafe {
        Signals(
            libc::signal(libc::SIGINT, stop_signal as *const () as libc::sighandler_t),
            libc::signal(
                libc::SIGTERM,
                stop_signal as *const () as libc::sighandler_t,
            ),
        )
    };
    let mut worker = Worker {
        runtime,
        plans,
        catalog,
        credentials: Credentials::ephemeral(),
        config_path,
        plans_path,
        instance: crate::jobs::id(),
        paused: false,
        stopping: false,
        error: None,
        last_refresh: Instant::now() - Duration::from_secs(10),
        gates: Default::default(),
    };
    loop {
        let mut desktop = None;
        if STOP.load(Ordering::Relaxed) {
            worker.stopping = true;
            worker.runtime.request_cancel();
        }
        if worker.last_refresh.elapsed() >= Duration::from_secs(5) && !worker.stopping {
            worker.refresh(home);
        }
        // Bound work per iteration so a client cannot starve execution polling.
        for _ in 0..8 {
            let (stream, request) = match server.accept() {
                Ok(Some(pair)) => pair,
                Ok(None) => break,
                Err(_) => continue,
            };
            let error = if request.version != wire::VERSION
                || request.config != worker.config_path
                || (!matches!(request.command, Command::Status)
                    && request.instance.as_deref() != Some(&worker.instance))
            {
                Some(
                    "Worker configuration, instance or protocol differs; command was not applied"
                        .into(),
                )
            } else {
                match request.command {
                    Command::OpenDesktop => {
                        if worker.stopping {
                            let _ = server.reply(
                                stream,
                                worker.snapshot(),
                                Some("Worker is stopping; reopen Vaultbox after it exits".into()),
                            );
                            continue;
                        }
                        match crate::gui::DesktopAttachment::prepare(&worker.config_path, home) {
                            Ok(prepared) => desktop = Some(prepared),
                            Err(error) => {
                                let _ = server.reply(stream, worker.snapshot(), Some(format!("Cannot open the full app: {error:#}. Running backups were not stopped.")));
                                continue;
                            }
                        }
                    }
                    Command::Status => {}
                    Command::Pause(paused) => worker.paused = paused,
                    Command::Stop { cancel_running } => {
                        worker.stopping = true;
                        if cancel_running {
                            worker.runtime.request_cancel();
                        }
                    }
                }
                None
            };
            let _ = server.reply(stream, worker.snapshot(), error);
            if desktop.is_some() {
                break;
            }
        }
        if let Some(desktop) = desktop {
            // Move the actual live owner, not a reloaded journal. In-flight jobs
            // retain their per-thread noninteractive policy and existing permits.
            ACTIVE.store(false, Ordering::Relaxed);
            drop(server);
            return desktop.run(worker.runtime, worker.paused);
        }
        worker.tick();
        if worker.stopping && !worker.runtime.running() {
            if worker.runtime.cancel_queue() {
                break;
            }
            ensure!(
                !worker.runtime.blocked(),
                "Worker stopped, but queued cancellation could not be saved; review Activity before restarting"
            );
        }
        std::thread::sleep(Duration::from_millis(40));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;
    #[test]
    fn in_flight_worker_policy_survives_desktop_adoption() {
        let config = Config::defaults(std::path::Path::new("/fixture"));
        let mut normal = config.restic();
        constrain(&mut normal, &config);
        assert!(
            !normal
                .get_args()
                .any(|arg| arg.to_string_lossy().contains("sftp.args"))
        );
        {
            let _policy = job_policy(true);
            let mut running = config.restic();
            constrain(&mut running, &config);
            assert!(
                running
                    .get_args()
                    .any(|arg| arg.to_string_lossy().contains("BatchMode=yes"))
            );
        }
        let mut later = config.restic();
        constrain(&mut later, &config);
        assert!(
            !later
                .get_args()
                .any(|arg| arg.to_string_lossy().contains("sftp.args"))
        );
    }
    #[test]
    fn unattended_password_rejects_links_public_files_multiline_and_empty_values() {
        let temp = tempfile::tempdir().unwrap();
        let mut config = Config::defaults(temp.path());
        let path = temp.path().join("password");
        config.password_file = Some(path.clone());
        fs::write(&path, "fixture-value\n").unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
        assert_eq!(&*password(&config).unwrap(), "fixture-value");
        fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).unwrap();
        assert!(password(&config).is_err());
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
        for value in ["", "one\ntwo\n", "nul\0value"] {
            fs::write(&path, value).unwrap();
            assert!(password(&config).is_err());
        }
        let link = temp.path().join("link");
        std::os::unix::fs::symlink(&path, &link).unwrap();
        config.password_file = Some(link);
        assert!(password(&config).is_err());
        config.password_file = None;
        assert!(password(&config).is_err());
        config.repository = "rclone:fixture:backups".into();
        assert!(supported(&config).is_err());
    }
}
