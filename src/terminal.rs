//! Terminal adapter for the same durable storage runtime used by the desktop.
use crate::{
    credentials::{Credentials, Retention},
    job_runtime::{Event, Runtime},
    jobs::{State, Task},
};
use anyhow::{Result, bail, ensure};
use std::{
    path::{Path, PathBuf},
    sync::atomic::{AtomicBool, Ordering},
    time::Duration,
};
use vaultbox::catalog::Profile;
static CANCELLED: AtomicBool = AtomicBool::new(false);
extern "C" fn cancel(_: libc::c_int) {
    CANCELLED.store(true, Ordering::Relaxed);
}
struct Signals(libc::sighandler_t, libc::sighandler_t);
impl Drop for Signals {
    fn drop(&mut self) {
        unsafe {
            libc::signal(libc::SIGINT, self.0);
            libc::signal(libc::SIGTERM, self.1);
        }
    }
}
pub fn jobs_path(home: &Path) -> PathBuf {
    std::env::var_os("XDG_STATE_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| home.join(".local/state"))
        .join("vaultbox/jobs.json")
}
pub fn run(profile: &Profile, path: &Path, task: Task) -> Result<()> {
    let mut runtime = Runtime::new(path.to_owned());
    ensure!(
        !runtime.blocked(),
        "{}",
        runtime.take_error().unwrap_or_default()
    );
    ensure!(
        !runtime.recovery_blocks(profile),
        "Review interrupted storage jobs in Vaultbox Activity before starting another operation"
    );
    let credentials = Credentials::new(path.with_file_name("credentials.json"));
    ensure!(
        !task.needs_password()
            || !crate::repository_access::needs_prompt(&profile.config, &credentials),
        "Unlock backups and remember the password in Vaultbox, or configure a private restic password file before running terminal jobs"
    );
    ensure!(
        runtime.enqueue_source(profile, task, false),
        "{}",
        runtime.take_error().unwrap_or_default()
    );
    let id = runtime.jobs().last().unwrap().id.clone();
    CANCELLED.store(false, Ordering::Relaxed);
    let _signals = unsafe {
        Signals(
            libc::signal(libc::SIGINT, cancel as *const () as libc::sighandler_t),
            libc::signal(libc::SIGTERM, cancel as *const () as libc::sighandler_t),
        )
    };
    loop {
        if CANCELLED.load(Ordering::Relaxed) {
            runtime.cancel(&id);
        }
        for event in runtime.poll() {
            match event {
                Event::ScheduleSaved(_) | Event::PlanEdited { .. } | Event::PlanEditFailed(_) => {
                    unreachable!("terminal jobs do not dispatch schedules")
                }
                Event::Log(line) => println!("{line}"),
                Event::Warning(message) => eprintln!("{message}"),
                Event::Finished { job, persisted, .. } => {
                    ensure!(
                        persisted,
                        "Operation finished but its journal could not be saved; review Activity before retrying"
                    );
                    ensure!(
                        job.state == State::Succeeded,
                        "{}: {}",
                        job.state.label(),
                        job.detail
                    );
                    println!("{}", job.detail);
                    return Ok(());
                }
            }
        }
        if !runtime.running()
            && !runtime.blocked()
            && !CANCELLED.load(Ordering::Relaxed)
            && runtime
                .jobs()
                .iter()
                .any(|job| job.id == id && job.state == State::Queued)
        {
            runtime.launch(&id, String::new(), &credentials, Retention::Session, || {});
        }
        if !runtime.running() {
            if CANCELLED.load(Ordering::Relaxed) {
                bail!("Operation cancelled before it started");
            }
            bail!(
                "Job could not start: {}",
                runtime.take_error().unwrap_or_default()
            );
        }
        std::thread::sleep(Duration::from_millis(40));
    }
}
