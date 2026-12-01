//! Conservative health evidence from retained jobs, scoped to the current setup.
use crate::{
    jobs::{Job, State, Task},
    plans::Plan,
};
use vaultbox::catalog::Profile;

pub fn latest_backup<'a>(jobs: &'a [Job], p: &Profile, succeeded_only: bool) -> Option<&'a Job> {
    jobs.iter()
        .filter(|j| {
            j.provider_id == p.id
                && j.config == p.config
                && matches!(j.task, Task::Backup { .. })
                && (!succeeded_only || j.state == State::Succeeded)
        })
        .max_by_key(|j| j.finished.or(j.started).unwrap_or(j.created))
}

pub fn overdue(plan: &Plan, jobs: &[Job], now: u64) -> bool {
    if !plan.enabled {
        return false;
    }
    let last = jobs
        .iter()
        .filter(|j| {
            j.provider_id == plan.provider_id
                && j.config == plan.config
                && j.state == State::Succeeded
                && matches!(&j.task, Task::Backup { tag: Some(tag), .. } if *tag == plan.tag())
        })
        .filter_map(|j| j.finished)
        .max();
    let deadline = last
        .map(|t| t.saturating_add(u64::from(plan.interval_hours) * 3600))
        .unwrap_or(plan.next_due);
    now >= deadline
}

pub fn latest_confirmed_restore<'a>(jobs: &'a [Job], p: &Profile) -> Option<&'a Job> {
    jobs.iter()
        .filter(|j| {
            j.provider_id == p.id
                && j.config == p.config
                && j.state == State::Succeeded
                && j.task.restored_selection().is_some()
                && j.restore_confirmed.is_some()
        })
        .max_by_key(|j| j.restore_confirmed)
}

pub fn latest_rehearsal<'a>(jobs: &'a [Job], p: &Profile) -> Option<&'a Job> {
    jobs.iter()
        .filter(|j| {
            j.provider_id == p.id
                && j.config == p.config
                && matches!(j.task, Task::RehearseRestore { .. })
        })
        .max_by_key(|j| j.finished.or(j.started).unwrap_or(j.created))
}

/// Successful verification remains evidence even when a later attempt fails.
/// It covers only that selected file and snapshot, never the whole repository.
pub fn latest_verified_recovery<'a>(jobs: &'a [Job], p: &Profile) -> Option<&'a Job> {
    jobs.iter()
        .filter(|j| {
            j.provider_id == p.id
                && j.config == p.config
                && matches!(j.task, Task::RehearseRestore { .. })
                && j.state == State::Succeeded
        })
        .max_by_key(|j| j.finished.or(j.started).unwrap_or(j.created))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn health_uses_successful_plan_runs_and_never_borrows_another_setup() {
        let dir = tempfile::tempdir().unwrap();
        let profile = Profile {
            id: "p".into(),
            config: vaultbox::Config::defaults(dir.path()),
        };
        let mut runtime = crate::job_runtime::Runtime::new(dir.path().join("jobs.json"));
        let plan = Plan {
            computer: None,
            wait_for_network: true,
            conditions: Default::default(),
            source_mounts: None,
            id: "daily".into(),
            name: "Daily".into(),
            provider_id: profile.id.clone(),
            config: profile.config.clone(),
            folders: vec![dir.path().into()],
            interval_hours: 24,
            enabled: true,
            next_due: 200_000,
            automatic_retention: None,
            hooks: Default::default(),
            retention: Default::default(),
        };
        assert!(runtime.enqueue_source(
            &profile,
            Task::Backup {
                hooks: Default::default(),
                computer: None,
                extra_excludes: Vec::new(),
                expected_excludes: None,
                wait_for_network: true,
                conditions: Default::default(),
                source_mounts: None,
                folders: plan.folders.clone(),
                tag: Some(plan.tag())
            },
            false
        ));
        let job = &mut runtime.fixture().jobs[0];
        job.state = State::Succeeded;
        job.finished = Some(10);
        assert!(!overdue(&plan, runtime.jobs(), 86_409));
        assert!(overdue(&plan, runtime.jobs(), 86_410));
        // Advancing the schedule or failing a later run does not make old protection fresh.
        let mut failed = runtime.jobs()[0].clone();
        failed.id = "later".into();
        failed.state = State::Failed;
        failed.finished = Some(100_000);
        runtime.fixture().jobs.push(failed);
        assert_eq!(
            latest_backup(runtime.jobs(), &profile, true)
                .unwrap()
                .finished,
            Some(10)
        );
        assert_eq!(
            latest_backup(runtime.jobs(), &profile, false)
                .unwrap()
                .state,
            State::Failed
        );
        assert!(overdue(&plan, runtime.jobs(), 100_001));
        let mut changed = profile.clone();
        changed.config.repository = "different".into();
        assert!(latest_backup(runtime.jobs(), &changed, true).is_none());
        let mut disabled = plan.clone();
        disabled.enabled = false;
        assert!(!overdue(&disabled, runtime.jobs(), 999_999));
        assert!(!overdue(&plan, &[], 199_999));
        assert!(overdue(&plan, &[], 200_000));
        // A manual backup without this plan's tag cannot silently satisfy its coverage.
        runtime.fixture().jobs[0].task = Task::Backup {
            hooks: Default::default(),
            computer: None,
            extra_excludes: Vec::new(),
            expected_excludes: None,
            wait_for_network: true,
            conditions: Default::default(),
            source_mounts: None,
            folders: vec![],
            tag: None,
        };
        assert!(overdue(&plan, runtime.jobs(), 200_000));

        // A failed newer recovery check must not erase successful verification.
        let job = &mut runtime.fixture().jobs[0];
        job.task = Task::RehearseRestore {
            snapshot: "a".repeat(64),
            paths: vec!["/sample.txt".into()],
            destination: dir.path().join("recovered"),
        };
        job.state = State::Succeeded;
        job.finished = Some(20);
        let mut later = job.clone();
        later.id = "failed-recovery".into();
        later.state = State::Failed;
        later.finished = Some(30);
        runtime.fixture().jobs.push(later);
        assert_eq!(
            latest_rehearsal(runtime.jobs(), &profile).unwrap().state,
            State::Failed
        );
        assert_eq!(
            latest_verified_recovery(runtime.jobs(), &profile)
                .unwrap()
                .finished,
            Some(20)
        );
        assert!(latest_verified_recovery(runtime.jobs(), &changed).is_none());
        let mut another_provider = profile.clone();
        another_provider.id = "other-provider".into();
        assert!(latest_verified_recovery(runtime.jobs(), &another_provider).is_none());
    }
}
