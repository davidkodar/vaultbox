//! Shared schedule eligibility, explanation and durable dispatch.
use crate::{
    credentials::Credentials,
    job_runtime::Runtime,
    jobs::Task,
    plans::{Plan, Plans},
};
use anyhow::{Context, Result};
use std::path::Path;
use vaultbox::catalog::Profile;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Readiness {
    Disabled,
    MissingProvider,
    ChangedProvider,
    StorageError,
    Recovery,
    Credentials,
    CloudCredentials,
    Paused,
    Pending,
    SourceDrives,
    DestinationDrive,
    DestinationNetwork,
    CheckingSources,
    CheckingCredentials,
    LoadingPlans,
    SourceAttention,
    Offline,
    Laptop(&'static str),
    Ready,
}
impl Readiness {
    pub fn warning(self) -> bool {
        matches!(
            self,
            Self::SourceAttention
                | Self::Offline
                | Self::SourceDrives
                | Self::DestinationDrive
                | Self::DestinationNetwork
                | Self::MissingProvider
                | Self::ChangedProvider
                | Self::StorageError
                | Self::Recovery
                | Self::Credentials
                | Self::CloudCredentials
        )
    }
    pub fn explanation(self) -> &'static str {
        match self {
            Self::Laptop(reason) => reason,
            Self::LoadingPlans => {
                "Loading saved plans in the background. Scheduling waits until loading finishes."
            }
            Self::CheckingCredentials => {
                "Checking the backup password file in the background. No backup has started."
            }
            Self::CheckingSources => {
                "Checking selected backup folders and exclusions in the background. No backup has started."
            }
            Self::SourceAttention => {
                "Needs attention: review selected folders, exclusions and script authorization in this backup plan. Missing folders are still selected; no backup has started."
            }
            Self::Offline => crate::network_status::WAITING,
            Self::DestinationNetwork => crate::local_backup::WAITING_NETWORK,
            Self::DestinationDrive => crate::local_backup::WAITING,
            Self::SourceDrives => {
                "Waiting for the expected source drives. Reconnect them at their original locations; no backup has started."
            }
            Self::Disabled => "Automatic backups are disabled for this plan.",
            Self::MissingProvider => "Blocked: the storage provider is no longer available.",
            Self::ChangedProvider => {
                "Blocked: the provider connection changed. Review and create a replacement plan."
            }
            Self::StorageError => "Blocked: resolve the job or backup-plan storage error.",
            Self::Recovery => {
                "Blocked: review interrupted storage jobs in Activity before automatic backups resume."
            }
            Self::Credentials => {
                "Blocked: scheduled backups need a saved keyring password or an existing private password file. Unlock backups to configure credentials."
            }
            Self::CloudCredentials => {
                "Waiting: unlock cloud credentials in Settings → Credentials. The scheduled backup has not started."
            }
            Self::Paused => "Scheduling is temporarily paused. Running backups continue.",
            Self::Pending => {
                "A backup for this plan is already queued or running. No duplicate will be scheduled."
            }
            Self::Ready => {
                "Scheduling enabled while Vaultbox is running. After sleep or time with Vaultbox closed, one missed run catches up when eligible; missed intervals do not create a backlog. Repository access is checked when the backup runs."
            }
        }
    }
    pub fn schedule_label(self, plan: &Plan) -> String {
        match self {
            Self::Disabled => format!(
                "Automatic backups are off · Saved interval: every {} hours · No backup is scheduled",
                plan.interval_hours
            ),
            Self::Ready => format!(
                "Automatic backups on · Every {} hours · Next due {}",
                plan.interval_hours,
                crate::history::local_timestamp(plan.next_due)
            ),
            _ => format!(
                "Schedule {} · Every {} hours · Next run waits until this is resolved",
                if self == Self::Paused {
                    "paused for this session"
                } else if self == Self::Pending {
                    "waiting for current backup"
                } else if self == Self::LoadingPlans {
                    "loading saved plans"
                } else if self == Self::CheckingCredentials {
                    "checking credentials"
                } else if self == Self::CheckingSources {
                    "checking selected folders"
                } else if self == Self::SourceAttention {
                    "needs attention"
                } else if matches!(self, Self::Laptop(_)) {
                    "waiting for laptop preferences"
                } else if self == Self::Offline {
                    "waiting for network"
                } else if self == Self::DestinationNetwork {
                    "waiting for NAS"
                } else if self == Self::DestinationDrive {
                    "waiting for backup drive"
                } else if self == Self::SourceDrives {
                    "waiting for source drives"
                } else if matches!(self, Self::Credentials | Self::CloudCredentials) {
                    "waiting for credentials"
                } else {
                    "blocked"
                },
                plan.interval_hours
            ),
        }
    }
}
pub fn readiness(
    plan: &Plan,
    profile: Option<&Profile>,
    jobs: &Runtime,
    credentials: &Credentials,
    paused: bool,
    plans_error: bool,
) -> Readiness {
    if !plan.enabled {
        return Readiness::Disabled;
    }
    let Some(profile) = profile else {
        return Readiness::MissingProvider;
    };
    if plan.config != profile.config {
        return Readiness::ChangedProvider;
    }
    if jobs.blocked() || plans_error {
        return Readiness::StorageError;
    }
    if jobs.dispatch_pending() {
        return Readiness::Pending;
    }
    if jobs.recovery_blocks(profile) {
        return Readiness::Recovery;
    }
    if plan.config.repository.starts_with("rclone:") && crate::cloud_store::waiting() {
        return Readiness::CloudCredentials;
    }
    if let Some(drive) = &plan.config.destination_drive
        && jobs.source_problem(std::slice::from_ref(drive)).is_some()
    {
        return if drive.is_network() {
            Readiness::DestinationNetwork
        } else {
            Readiness::DestinationDrive
        };
    }
    if !(credentials.remembered(&plan.config.repository)
        && credentials.available(&plan.config.repository))
    {
        match jobs.plan_password_file_exists(plan) {
            Some(true) => {}
            Some(false) => return Readiness::Credentials,
            None => return Readiness::CheckingCredentials,
        }
    }
    let guarded_sources = plan.guarded_sources();
    if !guarded_sources.is_empty() && jobs.source_problem(&guarded_sources).is_some() {
        return Readiness::SourceDrives;
    }
    {
        match jobs.plan_status(plan) {
            crate::plan_monitor::Status::Checking => return Readiness::CheckingSources,
            crate::plan_monitor::Status::Attention(_) => {
                return Readiness::SourceAttention;
            }
            crate::plan_monitor::Status::Ready => {}
        }
    }
    if paused {
        return Readiness::Paused;
    }
    if plan.wait_for_network
        && crate::network_status::config_uses_network(&plan.config)
        && jobs.network_state() == crate::network_status::State::Offline
    {
        return Readiness::Offline;
    }
    if let Some(reason) = jobs.condition_wait(&plan.conditions, &plan.config) {
        return Readiness::Laptop(reason);
    }
    if jobs.jobs().iter().any(|j| {
        j.state.unfinished() && matches!(&j.task,Task::Backup{tag:Some(tag),..} if *tag==plan.tag())
    }) {
        return Readiness::Pending;
    }
    Readiness::Ready
}

pub fn dispatch_due(
    plans: &Plans,
    path: &Path,
    profiles: &[Profile],
    jobs: &mut Runtime,
    credentials: &Credentials,
    paused: bool,
    now: u64,
) -> Result<()> {
    for index in 0..plans.items.len() {
        let plan = plans.items[index].clone();
        let profile = profiles.iter().find(|p| p.id == plan.provider_id);
        if readiness(&plan, profile, jobs, credentials, paused, false) != Readiness::Ready
            || plan.next_due > now
        {
            continue;
        }
        let profile = profile.expect("Ready requires matching provider");
        if !dispatch_plan(plans, index, path, profile, jobs, now)? {
            break;
        }
    }
    Ok(())
}

/// Submit one reviewed due plan. Polling delivers the durable schedule update.
pub fn dispatch_plan(
    plans: &Plans,
    index: usize,
    path: &Path,
    profile: &Profile,
    jobs: &mut Runtime,
    now: u64,
) -> Result<bool> {
    let plan = plans
        .items
        .get(index)
        .context("Backup plan disappeared")?
        .clone();
    anyhow::ensure!(
        plan.provider_id == profile.id && plan.config == profile.config,
        "Provider changed before dispatch"
    );
    let mut next = plans.clone();
    next.items[index].advance(now);
    Ok(jobs.dispatch_plan(profile, plan.task(), next, path.to_path_buf()))
}

#[cfg(test)]
mod tests {
    use super::*;
    // Most policy tests assert the settled dispatch outcome. The dedicated
    // runtime tests hold the adapter to inspect the pending transaction itself.
    fn dispatch_due(
        plans: &mut Plans,
        path: &Path,
        profiles: &[Profile],
        jobs: &mut Runtime,
        credentials: &Credentials,
        paused: bool,
        now: u64,
    ) -> Result<()> {
        super::dispatch_due(plans, path, profiles, jobs, credentials, paused, now)?;
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while jobs.dispatch_pending() {
            for event in jobs.poll() {
                match event {
                    crate::job_runtime::Event::ScheduleSaved(saved) => *plans = saved,
                    crate::job_runtime::Event::Warning(error) => anyhow::bail!(error),
                    _ => {}
                }
            }
            anyhow::ensure!(
                std::time::Instant::now() < deadline,
                "Dispatch did not finish"
            );
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        Ok(())
    }
    fn fixture(root: &Path) -> (Plans, Profile, Runtime, Credentials) {
        let mut config = vaultbox::Config::defaults(root);
        let password = root.join("password");
        std::fs::write(&password, "fixture").unwrap();
        config.password_file = Some(password);
        config.excludes = root.join("excludes");
        std::fs::write(&config.excludes, "").unwrap();
        let profile = Profile {
            id: "fixture".into(),
            config: config.clone(),
        };
        let mut plans = Plans::load(&root.join("plans.json")).unwrap();
        plans.items.push(Plan {
            computer: None,
            wait_for_network: true,
            conditions: Default::default(),
            source_mounts: None,
            id: "plan".into(),
            name: "Daily".into(),
            provider_id: profile.id.clone(),
            config,
            folders: vec![root.into()],
            interval_hours: 24,
            enabled: true,
            next_due: 1,
            automatic_retention: None,
            hooks: Default::default(),
            retention: Default::default(),
        });
        let mut runtime = Runtime::new(root.join("jobs.json"));
        settle_plans(&mut runtime, &plans);
        (
            plans,
            profile,
            runtime,
            Credentials::new(root.join("credentials.json")),
        )
    }
    fn settle_plans(runtime: &mut Runtime, plans: &Plans) {
        runtime.watch_plans(&plans.items);
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
        while plans.items.iter().filter(|plan| plan.enabled).any(|plan| {
            matches!(
                runtime.plan_status(plan),
                crate::plan_monitor::Status::Checking
            )
        }) {
            assert!(std::time::Instant::now() < deadline);
            runtime.poll();
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
    }
    #[test]
    fn computer_selection_attention_does_not_enqueue_or_advance_due_time() {
        let d = tempfile::tempdir().unwrap();
        let (mut plans, mut profile, mut jobs, credentials) = fixture(d.path());
        profile.config.excludes = d.path().join("excludes");
        std::fs::write(&profile.config.excludes, "reviewed\n").unwrap();
        plans.items[0].config = profile.config.clone();
        plans.items[0].folders = vec![d.path().join("missing-settings")];
        plans.items[0].computer = Some(crate::computer_recovery::Recipe {
            home: std::env::var_os("HOME").unwrap().into(),
            kit_root: d.path().join("kits"),
            kit_guard: None,
            extra_excludes: vec![],
            expected_excludes: "reviewed\n".into(),
            include_shell: false,
        });
        jobs.watch_plans(&plans.items);
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
        while matches!(
            jobs.plan_status(&plans.items[0]),
            crate::plan_monitor::Status::Checking
        ) {
            assert!(std::time::Instant::now() < deadline);
            jobs.poll();
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        assert_eq!(
            readiness(
                &plans.items[0],
                Some(&profile),
                &jobs,
                &credentials,
                false,
                false
            ),
            Readiness::SourceAttention
        );
        dispatch_due(
            &mut plans,
            &d.path().join("plans.json"),
            &[profile],
            &mut jobs,
            &credentials,
            false,
            100,
        )
        .unwrap();
        assert!(jobs.jobs().is_empty());
        assert_eq!(plans.items[0].next_due, 1);
        assert_eq!(
            plans.items[0].folders,
            vec![d.path().join("missing-settings")]
        );
    }
    #[test]
    fn ordinary_selection_attention_does_not_enqueue_or_advance_due_time() {
        let d = tempfile::tempdir().unwrap();
        let (mut plans, mut profile, mut jobs, credentials) = fixture(d.path());
        profile.config.excludes = d.path().join("excludes");
        std::fs::write(&profile.config.excludes, "reviewed\n").unwrap();
        plans.items[0].config = profile.config.clone();
        plans.items[0].folders = vec![d.path().join("missing-settings")];
        plans.items[0].computer = Some(crate::computer_recovery::Recipe {
            home: std::env::var_os("HOME").unwrap().into(),
            kit_root: d.path().join("kits"),
            kit_guard: None,
            extra_excludes: vec![],
            expected_excludes: "reviewed\n".into(),
            include_shell: false,
        });
        plans.items[0].computer = None;
        jobs.watch_plans(&plans.items);
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
        while matches!(
            jobs.plan_status(&plans.items[0]),
            crate::plan_monitor::Status::Checking
        ) {
            assert!(std::time::Instant::now() < deadline);
            jobs.poll();
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        assert_eq!(
            readiness(
                &plans.items[0],
                Some(&profile),
                &jobs,
                &credentials,
                false,
                false
            ),
            Readiness::SourceAttention
        );
        dispatch_due(
            &mut plans,
            &d.path().join("plans.json"),
            &[profile],
            &mut jobs,
            &credentials,
            false,
            100,
        )
        .unwrap();
        assert!(jobs.jobs().is_empty());
        assert_eq!(plans.items[0].next_due, 1);
        assert_eq!(
            plans.items[0].folders,
            vec![d.path().join("missing-settings")]
        );
    }
    #[test]
    fn offline_schedules_wait_then_catch_up_once_and_worker_rechecks() {
        use crate::network_status::State as Network;
        use std::sync::{
            Arc,
            atomic::{AtomicBool, Ordering},
        };
        let d = tempfile::tempdir().unwrap();
        let (mut plans, mut profile, mut jobs, credentials) = fixture(d.path());
        let online = Arc::new(AtomicBool::new(false));
        let state = online.clone();
        let probe: crate::network_status::Probe = Arc::new(move || {
            if state.load(Ordering::Relaxed) {
                Network::Available
            } else {
                Network::Offline
            }
        });
        jobs.set_network_probe(probe.clone());
        let refresh = |jobs: &mut Runtime, expected| {
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(1);
            while jobs.network_state() != expected {
                assert!(std::time::Instant::now() < deadline);
                jobs.poll();
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
        };
        refresh(&mut jobs, Network::Offline);
        assert_eq!(
            readiness(
                &plans.items[0],
                Some(&profile),
                &jobs,
                &credentials,
                false,
                false
            ),
            Readiness::Offline
        );
        dispatch_due(
            &mut plans,
            &d.path().join("plans.json"),
            std::slice::from_ref(&profile),
            &mut jobs,
            &credentials,
            false,
            100,
        )
        .unwrap();
        assert!(jobs.jobs().is_empty());
        assert_eq!(plans.items[0].next_due, 1);
        plans.items[0].wait_for_network = false;
        assert_eq!(
            readiness(
                &plans.items[0],
                Some(&profile),
                &jobs,
                &credentials,
                false,
                false
            ),
            Readiness::Ready
        );
        plans.items[0].wait_for_network = true;
        let remote = profile.config.repository.clone();
        profile.config.repository = d.path().join("local-repo").display().to_string();
        plans.items[0].config = profile.config.clone();
        assert_eq!(
            readiness(
                &plans.items[0],
                Some(&profile),
                &jobs,
                &credentials,
                false,
                false
            ),
            Readiness::Ready
        );
        profile.config.repository = remote;
        plans.items[0].config = profile.config.clone();
        online.store(true, Ordering::Relaxed);
        jobs.set_network_probe(probe);
        refresh(&mut jobs, Network::Available);
        dispatch_due(
            &mut plans,
            &d.path().join("plans.json"),
            std::slice::from_ref(&profile),
            &mut jobs,
            &credentials,
            false,
            100,
        )
        .unwrap();
        assert_eq!(jobs.jobs().len(), 1);
        assert!(matches!(
            &jobs.jobs()[0].task,
            Task::Backup {
                wait_for_network: true,
                ..
            }
        ));
        dispatch_due(
            &mut plans,
            &d.path().join("plans.json"),
            std::slice::from_ref(&profile),
            &mut jobs,
            &credentials,
            false,
            999999,
        )
        .unwrap();
        assert_eq!(jobs.jobs().len(), 1);
        // Lose connectivity after the cached check, before worker startup.
        online.store(false, Ordering::Relaxed);
        let id = jobs.jobs()[0].id.clone();
        jobs.launch(
            &id,
            "fixture".into(),
            &credentials,
            crate::credentials::Retention::Once,
            || {},
        );
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(1);
        while jobs.running() {
            assert!(std::time::Instant::now() < deadline);
            assert!(
                !jobs
                    .poll()
                    .iter()
                    .any(|e| matches!(e, crate::job_runtime::Event::Finished { .. }))
            );
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        assert_eq!(jobs.jobs()[0].state, crate::jobs::State::Queued);
        assert!(jobs.jobs()[0].started.is_none());
        assert_eq!(jobs.jobs()[0].detail, crate::network_status::WAITING);
        let saved: crate::jobs::Journal =
            serde_json::from_str(&std::fs::read_to_string(d.path().join("jobs.json")).unwrap())
                .unwrap();
        assert_eq!(saved.jobs[0].state, crate::jobs::State::Queued);
        // An unknown cache allows a fresh worker probe, and starting clears the
        // previous waiting text even if that fresh probe holds it again.
        jobs.set_network_probe(Arc::new(|| Network::Offline));
        jobs.launch(
            &id,
            "fixture".into(),
            &credentials,
            crate::credentials::Retention::Once,
            || {},
        );
        assert_eq!(jobs.jobs()[0].detail, "Saving operation before starting…");
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(1);
        while jobs.running() {
            assert!(std::time::Instant::now() < deadline);
            jobs.poll();
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        assert_eq!(jobs.jobs()[0].state, crate::jobs::State::Queued);
        // The same task remains available for manual operation or an explicit opt-out.
        let mut manual = jobs.jobs()[0].clone();
        manual.automatic = false;
        assert!(!crate::job_runtime::waits_for_network(&manual));
        let mut local = jobs.jobs()[0].clone();
        local.config.repository = "/local/repo".into();
        assert!(!crate::job_runtime::waits_for_network(&local));
    }

    #[test]
    fn disconnected_source_holds_due_plan_then_reconnection_dispatches_once() {
        const CHILD: &str = "VAULTBOX_TEST_SOURCE_MOUNT_CHILD";
        if std::env::var_os(CHILD).is_none() {
            let output = std::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact", "scheduling::tests::disconnected_source_holds_due_plan_then_reconnection_dispatches_once"])
                .env(CHILD, "1").output().unwrap();
            assert!(
                output.status.success(),
                "{}\n{}",
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            );
            return;
        }
        use std::os::unix::fs::PermissionsExt;
        let d = tempfile::tempdir().unwrap();
        let (mut plans, profile, mut jobs, credentials) = fixture(d.path());
        let bin = d.path().join("bin");
        std::fs::create_dir(&bin).unwrap();
        let probe = bin.join("findmnt");
        std::fs::write(
            &probe,
            r#"#!/bin/sh
/usr/bin/cat "$VAULTBOX_MOUNT_FIXTURE"
"#,
        )
        .unwrap();
        std::fs::set_permissions(&probe, std::fs::Permissions::from_mode(0o700)).unwrap();
        let report = d.path().join("mount.json");
        unsafe {
            std::env::set_var("PATH", &bin);
            std::env::set_var("VAULTBOX_MOUNT_FIXTURE", &report);
        }
        let guard = crate::source_mounts::Guard {
            folder: d.path().into(),
            target: d.path().into(),
            uuid: "expected-drive".into(),
            network_source: None,
            fstype: "ext4".into(),
            fsroot: "/".into(),
        };
        let guards = vec![guard.clone()];
        plans.items[0].source_mounts = Some(guards.clone());
        // Changing remembered mounts changes the inspection request. It must
        // obtain fresh observations instead of inheriting the old readiness.
        assert_eq!(
            readiness(
                &plans.items[0],
                Some(&profile),
                &jobs,
                &credentials,
                false,
                false
            ),
            Readiness::CheckingCredentials
        );
        settle_plans(&mut jobs, &plans);
        let write_report = |uuid: &str, target: &std::path::Path| {
            std::fs::write(&report, serde_json::json!({"filesystems":[{"target":target,"uuid":uuid,"fstype":"ext4","fsroot":"/"}]}).to_string()).unwrap();
        };
        // The selected folder still exists, on the parent/system disk.
        write_report("system-disk", std::path::Path::new("/"));
        jobs.watch_sources(guards.clone());
        assert_eq!(
            readiness(
                &plans.items[0],
                Some(&profile),
                &jobs,
                &credentials,
                false,
                false
            ),
            Readiness::SourceDrives
        );
        dispatch_due(
            &mut plans,
            &d.path().join("plans.json"),
            std::slice::from_ref(&profile),
            &mut jobs,
            &credentials,
            false,
            100,
        )
        .unwrap();
        assert!(jobs.jobs().is_empty());
        assert_eq!(plans.items[0].next_due, 1);
        assert!(
            crate::source_mounts::verify(&guards, &std::sync::atomic::AtomicBool::new(false))
                .is_err()
        );
        // A different disk at the same path must not release the hold either.
        write_report("wrong-drive", d.path());
        assert!(
            crate::source_mounts::verify(&guards, &std::sync::atomic::AtomicBool::new(false))
                .is_err()
        );
        // Reopen the runtime to get a fresh probe, as after application restart.
        drop(jobs);
        let mut jobs = Runtime::new(d.path().join("jobs.json"));
        settle_plans(&mut jobs, &plans);
        write_report("expected-drive", d.path());
        jobs.watch_sources(guards.clone());
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
        while jobs.source_problem(&guards).is_some() {
            assert!(std::time::Instant::now() < deadline);
            jobs.poll();
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        dispatch_due(
            &mut plans,
            &d.path().join("plans.json"),
            std::slice::from_ref(&profile),
            &mut jobs,
            &credentials,
            false,
            100,
        )
        .unwrap();
        assert_eq!(jobs.jobs().len(), 1);
        assert!(
            matches!(&jobs.jobs()[0].task, Task::Backup { source_mounts: Some(saved), .. } if saved == &guards)
        );
        // Cached checks cannot authorize repository access after a drive changes.
        write_report("wrong-drive", d.path());
        let id = jobs.jobs()[0].id.clone();
        jobs.launch(
            &id,
            "fixture".into(),
            &credentials,
            crate::credentials::Retention::Once,
            || {},
        );
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
        while jobs.running() {
            assert!(std::time::Instant::now() < deadline);
            jobs.poll();
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        assert_eq!(jobs.jobs()[0].state, crate::jobs::State::Queued);
        assert!(jobs.jobs()[0].detail.contains("Waiting for source drive"));

        dispatch_due(
            &mut plans,
            &d.path().join("plans.json"),
            &[profile],
            &mut jobs,
            &credentials,
            false,
            999999,
        )
        .unwrap();
        assert_eq!(jobs.jobs().len(), 1);
    }

    #[test]
    fn locked_cloud_holds_rclone_schedule_without_advancing_due_time() {
        if std::env::var_os("VAULTBOX_TEST_SCHEDULE_CLOUD_CHILD").is_none() {
            let result = std::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact", "scheduling::tests::locked_cloud_holds_rclone_schedule_without_advancing_due_time"])
                .env("VAULTBOX_TEST_SCHEDULE_CLOUD_CHILD", "1").output().unwrap();
            assert!(
                result.status.success(),
                "{}",
                String::from_utf8_lossy(&result.stdout)
            );
            return;
        }
        let d = tempfile::tempdir().unwrap();
        let (mut plans, mut profile, mut jobs, credentials) = fixture(d.path());
        let root = d.path().join("cloud");
        std::fs::create_dir(&root).unwrap();
        crate::cloud_store::configure(root);
        crate::cloud_store::lock();
        assert_eq!(
            readiness(
                &plans.items[0],
                Some(&profile),
                &jobs,
                &credentials,
                false,
                false
            ),
            Readiness::Ready
        );
        profile.config.repository = "rclone:fixture:backups".into();
        plans.items[0].config = profile.config.clone();
        assert_eq!(
            readiness(
                &plans.items[0],
                Some(&profile),
                &jobs,
                &credentials,
                false,
                false
            ),
            Readiness::CloudCredentials
        );
        dispatch_due(
            &mut plans,
            &d.path().join("plans.json"),
            &[profile],
            &mut jobs,
            &credentials,
            false,
            100,
        )
        .unwrap();
        assert!(jobs.jobs().is_empty());
        assert_eq!(plans.items[0].next_due, 1);
    }

    #[test]
    fn displayed_blockers_and_dispatch_use_the_same_decision() {
        let d = tempfile::tempdir().unwrap();
        let (mut plans, profile, mut jobs, credentials) = fixture(d.path());
        assert_eq!(
            readiness(
                &plans.items[0],
                Some(&profile),
                &jobs,
                &credentials,
                false,
                false
            ),
            Readiness::Ready
        );
        for expected in [
            Readiness::Disabled,
            Readiness::Paused,
            Readiness::Credentials,
            Readiness::ChangedProvider,
        ] {
            let mut candidate = profile.clone();
            plans.items[0].enabled = expected != Readiness::Disabled;
            if expected == Readiness::Credentials {
                std::fs::remove_file(profile.config.password_file.as_ref().unwrap()).unwrap();
                jobs.watch_plans(&[]);
                settle_plans(&mut jobs, &plans);
            }
            if expected == Readiness::ChangedProvider {
                candidate.config.repository = "different".into();
            }
            let paused = expected == Readiness::Paused;
            let state = readiness(
                &plans.items[0],
                Some(&candidate),
                &jobs,
                &credentials,
                paused,
                false,
            );
            assert_eq!(state, expected);
            assert!(!state.explanation().is_empty());
            assert!(!state.schedule_label(&plans.items[0]).contains("Next due"));
            dispatch_due(
                &mut plans,
                &d.path().join("plans.json"),
                &[candidate],
                &mut jobs,
                &credentials,
                paused,
                100,
            )
            .unwrap();
            assert!(jobs.jobs().is_empty());
            assert_eq!(plans.items[0].next_due, 1);
        }
        std::fs::write(profile.config.password_file.as_ref().unwrap(), "fixture").unwrap();
        jobs.watch_plans(&[]);
        settle_plans(&mut jobs, &plans);
        dispatch_due(
            &mut plans,
            &d.path().join("plans.json"),
            std::slice::from_ref(&profile),
            &mut jobs,
            &credentials,
            false,
            100,
        )
        .unwrap();
        assert_eq!(jobs.jobs().len(), 1);
        assert_eq!(
            readiness(
                &plans.items[0],
                Some(&profile),
                &jobs,
                &credentials,
                false,
                false
            ),
            Readiness::Pending
        );
        dispatch_due(
            &mut plans,
            &d.path().join("plans.json"),
            &[profile],
            &mut jobs,
            &credentials,
            false,
            200000,
        )
        .unwrap();
        assert_eq!(jobs.jobs().len(), 1);
    }
    #[test]
    fn recovered_job_holds_display_and_dispatch_until_reviewed() {
        let d = tempfile::tempdir().unwrap();
        let (mut plans, profile, mut jobs, credentials) = fixture(d.path());
        jobs.enqueue_source(
            &profile,
            Task::Backup {
                hooks: Default::default(),
                computer: None,
                extra_excludes: Vec::new(),
                expected_excludes: None,
                wait_for_network: true,
                conditions: Default::default(),
                source_mounts: None,
                folders: vec![d.path().into()],
                tag: None,
            },
            false,
        );
        let id = jobs.jobs()[0].id.clone();
        drop(jobs);
        let mut jobs = Runtime::new(d.path().join("jobs.json"));
        settle_plans(&mut jobs, &plans);
        let state = readiness(
            &plans.items[0],
            Some(&profile),
            &jobs,
            &credentials,
            false,
            false,
        );
        assert_eq!(state, Readiness::Recovery);
        assert!(state.warning());
        assert!(state.explanation().contains("interrupted"));
        dispatch_due(
            &mut plans,
            &d.path().join("plans.json"),
            std::slice::from_ref(&profile),
            &mut jobs,
            &credentials,
            false,
            100,
        )
        .unwrap();
        assert_eq!(jobs.jobs().len(), 1);
        assert_eq!(plans.items[0].next_due, 1);
        jobs.acknowledge_recovery(&id);
        jobs.settle_state_fixture();
        assert_eq!(
            readiness(
                &plans.items[0],
                Some(&profile),
                &jobs,
                &credentials,
                false,
                false
            ),
            Readiness::Ready
        );
        dispatch_due(
            &mut plans,
            &d.path().join("plans.json"),
            &[profile],
            &mut jobs,
            &credentials,
            false,
            100,
        )
        .unwrap();
        assert_eq!(jobs.jobs().len(), 2);
    }
    #[test]
    fn crash_between_queue_and_plan_write_leaves_visible_recovery_hold() {
        let d = tempfile::tempdir().unwrap();
        let (mut plans, profile, mut jobs, credentials) = fixture(d.path());
        let path = d.path().join("plans.json");
        plans.save(&path).unwrap();
        // Simulate an external plan edit: the second persistence step must fail.
        std::fs::write(
            &path,
            format!("{}\n", std::fs::read_to_string(&path).unwrap()),
        )
        .unwrap();
        assert!(
            dispatch_due(
                &mut plans,
                &path,
                std::slice::from_ref(&profile),
                &mut jobs,
                &credentials,
                false,
                100
            )
            .is_err()
        );
        assert_eq!(jobs.jobs().len(), 1);
        drop(jobs);
        let mut jobs = Runtime::new(d.path().join("jobs.json"));
        settle_plans(&mut jobs, &plans);
        let mut plans = Plans::load(&path).unwrap();
        assert_eq!(plans.items[0].next_due, 1);
        assert_eq!(
            readiness(
                &plans.items[0],
                Some(&profile),
                &jobs,
                &credentials,
                false,
                false
            ),
            Readiness::Recovery
        );
        dispatch_due(
            &mut plans,
            &path,
            &[profile],
            &mut jobs,
            &credentials,
            false,
            100,
        )
        .unwrap();
        assert_eq!(jobs.jobs().len(), 1);
    }
    #[test]
    fn failed_enqueue_restores_due_time_and_reports_storage_blocker() {
        let d = tempfile::tempdir().unwrap();
        let (mut plans, profile, mut jobs, credentials) = fixture(d.path());
        plans.save(&d.path().join("plans.json")).unwrap();
        std::fs::create_dir(d.path().join("jobs.json")).unwrap();
        dispatch_due(
            &mut plans,
            &d.path().join("plans.json"),
            std::slice::from_ref(&profile),
            &mut jobs,
            &credentials,
            false,
            100,
        )
        .unwrap_err();
        assert!(jobs.jobs().is_empty());
        assert_eq!(plans.items[0].next_due, 1);
        assert_eq!(
            Plans::load(&d.path().join("plans.json")).unwrap().items[0].next_due,
            1
        );
        assert_eq!(
            readiness(
                &plans.items[0],
                Some(&profile),
                &jobs,
                &credentials,
                false,
                false
            ),
            Readiness::StorageError
        );
    }
}
