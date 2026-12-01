//! Independent off-thread checks for enabled schedules. Execution rechecks sources.
use crate::{computer_recovery::Recipe, plans::Plan};
use std::path::PathBuf;

#[derive(Clone, PartialEq)]
struct Request {
    id: String,
    hooks: Option<crate::backup_hooks::Request>,
    recipe: Option<Recipe>,
    folders: Vec<PathBuf>,
    excludes: PathBuf,
    password_file: Option<PathBuf>,
    mounts: Vec<PathBuf>,
}
impl From<&Plan> for Request {
    fn from(plan: &Plan) -> Self {
        Self {
            id: plan.id.clone(),
            hooks: plan
                .hooks
                .enabled()
                .then(|| crate::backup_hooks::Request::from_plan(plan)),
            recipe: plan.computer.clone(),
            folders: plan.folders.clone(),
            excludes: plan.config.excludes.clone(),
            password_file: plan.config.password_file.clone(),
            mounts: plan
                .guarded_sources()
                .iter()
                .map(|g| g.target.clone())
                .collect(),
        }
    }
}
fn conflicts(a: &Request, b: &Request) -> bool {
    a.id == b.id
        || a.mounts.iter().any(|m| b.mounts.contains(m))
        || a.folders.iter().any(|a| {
            b.folders
                .iter()
                .any(|b| a.starts_with(b) || b.starts_with(a))
        })
}
struct Inspection {
    sources: Result<(), String>,
    password_file_exists: bool,
}
pub struct Monitor {
    checks: crate::background_checks::Checks<Request, Inspection>,
}
impl Default for Monitor {
    fn default() -> Self {
        Self {
            checks: crate::background_checks::Checks::new(
                |request: Request| Inspection {
                    password_file_exists: request
                        .password_file
                        .as_ref()
                        .is_some_and(|p| p.is_file()),
                    sources: (|| -> anyhow::Result<()> {
                        if let Some(hooks) = &request.hooks {
                            anyhow::ensure!(
                                crate::backup_hooks::review(hooks)?.trusted,
                                "Backup scripts require local authorization in Edit plan"
                            );
                        }
                        match &request.recipe {
                            Some(recipe) => recipe.review(&request.folders, &request.excludes),
                            None => vaultbox::backup_sources::validate(
                                &request.folders,
                                &request.excludes,
                            ),
                        }
                    })()
                    .map_err(|error| format!("{error:#}")),
                },
                conflicts,
            ),
        }
    }
}
pub enum Status<'a> {
    Checking,
    Attention(&'a str),
    Ready,
}
impl Monitor {
    pub fn watch(&mut self, plans: &[Plan]) {
        self.checks.watch(
            plans
                .iter()
                .filter(|p| p.enabled)
                .map(Request::from)
                .collect(),
        );
    }
    pub fn poll(&mut self) {
        self.checks.poll();
    }
    pub fn password_file_exists(&self, plan: &Plan) -> Option<bool> {
        if plan.config.password_file.is_none() {
            return Some(false);
        }
        self.checks
            .get(&Request::from(plan))
            .map(|result| result.password_file_exists)
    }
    pub fn status(&self, plan: &Plan) -> Status<'_> {
        match self
            .checks
            .get(&Request::from(plan))
            .map(|result| &result.sources)
        {
            Some(Ok(())) => Status::Ready,
            Some(Err(error)) => Status::Attention(error),
            None => Status::Checking,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, Instant};
    #[test]
    fn disabled_and_stalled_plans_do_not_block_an_independent_plan() {
        use std::sync::{Arc, Mutex, mpsc};
        let make_plan = |id: &str| Plan {
            id: id.into(),
            name: id.into(),
            provider_id: "fixture".into(),
            config: vaultbox::Config::defaults(std::path::Path::new("/fixture")),
            folders: vec![PathBuf::from(format!("/fixture/{id}"))],
            enabled: true,
            computer: None,
            source_mounts: None,
            wait_for_network: false,
            conditions: Default::default(),
            interval_hours: 24,
            next_due: 1,
            automatic_retention: None,
            hooks: Default::default(),
            retention: Default::default(),
        };
        let mut disabled = make_plan("disabled");
        disabled.enabled = false;
        let blocked = make_plan("blocked");
        let healthy = make_plan("healthy");
        let (release, rx) = mpsc::channel();
        let rx = Arc::new(Mutex::new(rx));
        let mut monitor = Monitor {
            checks: crate::background_checks::Checks::new(
                move |request: Request| {
                    assert_ne!(
                        request.id, "disabled",
                        "Disabled schedules must not consume inspection workers"
                    );
                    if request.id == "blocked" {
                        let _ = rx.lock().unwrap().recv();
                    }
                    Inspection {
                        sources: Ok(()),
                        password_file_exists: false,
                    }
                },
                conflicts,
            ),
        };
        monitor.watch(&[disabled, blocked.clone(), healthy.clone()]);
        assert_eq!(
            monitor.checks.pending_count(),
            2,
            "Only enabled plans are inspected"
        );
        settle(&mut monitor, &healthy);
        assert!(matches!(monitor.status(&healthy), Status::Ready));
        assert!(matches!(monitor.status(&blocked), Status::Checking));
        // Updating the blocked plan must not erase the other plan's result.
        let mut changed = blocked.clone();
        changed.folders.push("/other".into());
        monitor.watch(&[changed, healthy.clone()]);
        assert!(matches!(monitor.status(&healthy), Status::Ready));
        monitor.watch(std::slice::from_ref(&healthy));
        release.send(()).unwrap();
        assert!(matches!(monitor.status(&blocked), Status::Checking));
        // Plans with different IDs but the same remembered mount share a slot.
        let mut first = Request::from(&blocked);
        let mut second = Request::from(&healthy);
        first.mounts = vec!["/mnt/nas".into()];
        second.mounts = first.mounts.clone();
        assert!(conflicts(&first, &second));
    }
    fn settle(monitor: &mut Monitor, plan: &Plan) {
        let deadline = Instant::now() + Duration::from_secs(3);
        while matches!(monitor.status(plan), Status::Checking) {
            assert!(Instant::now() < deadline);
            monitor.poll();
            std::thread::sleep(Duration::from_millis(10));
        }
    }
    #[test]
    fn missing_folders_and_exclusion_drift_hold_the_plan_without_dropping_sources() {
        let temp = tempfile::tempdir().unwrap();
        let folder = temp.path().join("settings");
        std::fs::create_dir(&folder).unwrap();
        let mut config = vaultbox::Config::defaults(temp.path());
        config.excludes = temp.path().join("excludes");
        std::fs::write(&config.excludes, "cache\n").unwrap();
        let mut plan = Plan {
            id: "fixture".into(),
            name: "Computer setup".into(),
            provider_id: "fixture".into(),
            config,
            folders: vec![folder.clone()],
            source_mounts: None,
            wait_for_network: false,
            conditions: Default::default(),
            interval_hours: 24,
            enabled: true,
            next_due: 1,
            automatic_retention: None,
            hooks: Default::default(),
            retention: Default::default(),
            computer: Some(Recipe {
                home: std::env::var_os("HOME").unwrap().into(),
                kit_root: temp.path().join("kits"),
                kit_guard: None,
                extra_excludes: vec![],
                expected_excludes: "cache\n".into(),
                include_shell: false,
            }),
        };
        let mut monitor = Monitor::default();
        monitor.watch(std::slice::from_ref(&plan));
        assert!(matches!(monitor.status(&plan), Status::Checking));
        settle(&mut monitor, &plan);
        assert!(matches!(monitor.status(&plan), Status::Ready));
        plan.folders.push(temp.path().join("missing"));
        assert!(
            matches!(monitor.status(&plan), Status::Checking),
            "A changed selection cannot reuse cached readiness"
        );
        monitor.watch(std::slice::from_ref(&plan));
        settle(&mut monitor, &plan);
        assert!(
            matches!(monitor.status(&plan), Status::Attention(reason) if reason.contains("missing"))
        );
        assert_eq!(plan.folders.len(), 2);
        assert_eq!(plan.next_due, 1);
        plan.folders.pop();
        std::fs::write(&plan.config.excludes, "different\n").unwrap();
        monitor.watch(std::slice::from_ref(&plan));
        settle(&mut monitor, &plan);
        assert!(
            matches!(monitor.status(&plan), Status::Attention(reason) if reason.contains("Exclusions changed"))
        );
        plan.computer.as_mut().unwrap().expected_excludes = "different\n".into();
        monitor.watch(std::slice::from_ref(&plan));
        settle(&mut monitor, &plan);
        assert!(matches!(monitor.status(&plan), Status::Ready));
        // Ordinary scheduled folder backups must reject linked selections too,
        // rather than authorizing a snapshot containing only the link.
        plan.computer = None;
        let link = temp.path().join("linked settings");
        std::os::unix::fs::symlink(&folder, &link).unwrap();
        plan.folders = vec![link];
        monitor.watch(std::slice::from_ref(&plan));
        settle(&mut monitor, &plan);
        assert!(
            matches!(monitor.status(&plan), Status::Attention(reason) if reason.contains("Select the real target folder"))
        );
        assert_eq!(plan.folders.len(), 1);
        assert_eq!(plan.next_due, 1);
        // Password-file readiness is an expiring observation, not filesystem
        // work performed by each render/scheduling query.
        plan.computer = None;
        plan.folders = vec![folder];
        let password = temp.path().join("password");
        std::fs::write(&password, "fixture").unwrap();
        plan.config.password_file = Some(password.clone());
        assert_eq!(monitor.password_file_exists(&plan), None);
        monitor.watch(std::slice::from_ref(&plan));
        settle(&mut monitor, &plan);
        assert_eq!(monitor.password_file_exists(&plan), Some(true));
        std::fs::remove_file(password).unwrap();
        assert_eq!(monitor.password_file_exists(&plan), Some(true));
        monitor.checks.expire();
        assert_eq!(monitor.password_file_exists(&plan), None);
        settle(&mut monitor, &plan);
        assert_eq!(monitor.password_file_exists(&plan), Some(false));
    }
}
