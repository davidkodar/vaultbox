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
    Paused,
    Pending,
    Ready,
}
impl Readiness {
    pub fn warning(self) -> bool {
        matches!(
            self,
            Self::MissingProvider
                | Self::ChangedProvider
                | Self::StorageError
                | Self::Recovery
                | Self::Credentials
        )
    }
    pub fn explanation(self) -> &'static str {
        match self {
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
            Self::Paused => "Scheduling is temporarily paused. Running backups continue.",
            Self::Pending => {
                "A backup for this plan is already queued or running. No duplicate will be scheduled."
            }
            Self::Ready => {
                "Scheduling enabled while Vaultbox is running. Repository access and credentials are checked when each backup runs."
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
    if jobs.recovery_blocks(profile) {
        return Readiness::Recovery;
    }
    if !(credentials.remembered(&plan.config.repository)
        && credentials.available(&plan.config.repository))
        && !plan
            .config
            .password_file
            .as_ref()
            .is_some_and(|p| p.is_file())
    {
        return Readiness::Credentials;
    }
    if paused {
        return Readiness::Paused;
    }
    if jobs.jobs().iter().any(|j| {
        j.state.unfinished() && matches!(&j.task,Task::Backup{tag:Some(tag),..} if *tag==plan.tag())
    }) {
        return Readiness::Pending;
    }
    Readiness::Ready
}

pub fn dispatch_due(
    plans: &mut Plans,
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
        // The durable queued job is the dispatch intent. Never advance the plan
        // until that intent exists. A crash between these writes leaves a visible
        // interrupted job and the existing recovery hold prevents automatic replay.
        if !jobs.enqueue_source(
            profile,
            Task::Backup {
                folders: plan.folders.clone(),
                tag: Some(plan.tag()),
            },
            true,
        ) {
            return Ok(()); // Journal failure blocks further dispatch.
        }
        plans.items[index].advance(now);
        if let Err(error) = plans.save(path) {
            plans.items[index].next_due = plan.next_due;
            return Err(error).context("Backup queued, but its next due time could not be saved. Reload plans before scheduling resumes");
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    fn fixture(root: &Path) -> (Plans, Profile, Runtime, Credentials) {
        let mut config = vaultbox::Config::defaults(root);
        let password = root.join("password");
        std::fs::write(&password, "fixture").unwrap();
        config.password_file = Some(password);
        let profile = Profile {
            id: "fixture".into(),
            config: config.clone(),
        };
        let mut plans = Plans::load(&root.join("plans.json")).unwrap();
        plans.items.push(Plan {
            id: "plan".into(),
            name: "Daily".into(),
            provider_id: profile.id.clone(),
            config,
            folders: vec![root.into()],
            interval_hours: 24,
            enabled: true,
            next_due: 1,
            retention: Default::default(),
        });
        (
            plans,
            profile,
            Runtime::new(root.join("jobs.json")),
            Credentials::new(root.join("credentials.json")),
        )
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
                folders: vec![d.path().into()],
                tag: None,
            },
            false,
        );
        let id = jobs.jobs()[0].id.clone();
        drop(jobs);
        let mut jobs = Runtime::new(d.path().join("jobs.json"));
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
        .unwrap();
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
