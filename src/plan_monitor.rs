//! Off-thread checks of every backup plan’s selected folders and exclusions. Cached results authorize
//! scheduling only; execution repeats the checks before contacting the repository.
use crate::{computer_recovery::Recipe, plans::Plan};
use std::{
    collections::BTreeMap,
    path::PathBuf,
    sync::mpsc,
    time::{Duration, Instant},
};

#[derive(Clone, PartialEq)]
struct Request {
    id: String,
    recipe: Option<Recipe>,
    folders: Vec<PathBuf>,
    excludes: PathBuf,
}
type Results = BTreeMap<String, Result<(), String>>;
#[derive(Default)]
pub struct Monitor {
    watched: Vec<Request>,
    results: Results,
    checked: Option<Instant>,
    rx: Option<mpsc::Receiver<(Vec<Request>, Results)>>,
}
pub enum Status<'a> {
    Checking,
    Attention(&'a str),
    Ready,
}
impl Monitor {
    pub fn watch(&mut self, plans: &[Plan]) {
        let watched = plans
            .iter()
            .map(|plan| Request {
                id: plan.id.clone(),
                recipe: plan.computer.clone(),
                folders: plan.folders.clone(),
                excludes: plan.config.excludes.clone(),
            })
            .collect::<Vec<_>>();
        if watched != self.watched {
            self.watched = watched;
            self.results.clear();
            self.checked = None;
        }
        self.poll();
    }
    pub fn poll(&mut self) {
        if let Some(rx) = &self.rx {
            match rx.try_recv() {
                Ok((requests, results)) => {
                    self.rx = None;
                    if requests == self.watched {
                        self.results = results;
                        self.checked = Some(Instant::now());
                    }
                }
                Err(mpsc::TryRecvError::Disconnected) => {
                    self.rx = None;
                    self.results.clear();
                    self.checked = None;
                }
                Err(mpsc::TryRecvError::Empty) => {}
            }
        }
        if self.rx.is_none()
            && !self.watched.is_empty()
            && self
                .checked
                .is_none_or(|time| time.elapsed() >= Duration::from_secs(5))
        {
            let requests = self.watched.clone();
            let (tx, rx) = mpsc::channel();
            self.rx = Some(rx);
            std::thread::spawn(move || {
                let results = requests
                    .iter()
                    .map(|request| {
                        (
                            request.id.clone(),
                            match &request.recipe {
                                Some(recipe) => recipe.review(&request.folders, &request.excludes),
                                None => vaultbox::backup_sources::validate(
                                    &request.folders,
                                    &request.excludes,
                                ),
                            }
                            .map_err(|error| format!("{error:#}")),
                        )
                    })
                    .collect();
                let _ = tx.send((requests, results));
            });
        }
    }
    pub fn status(&self, plan: &Plan) -> Status<'_> {
        // An edited plan must not inherit its previous selection's cached success.
        if self
            .checked
            .is_none_or(|time| time.elapsed() > Duration::from_secs(20))
            || !self.watched.iter().any(|request| {
                request.id == plan.id
                    && request.recipe.as_ref() == plan.computer.as_ref()
                    && request.folders == plan.folders
                    && request.excludes == plan.config.excludes
            })
        {
            return Status::Checking;
        }
        match self.results.get(&plan.id) {
            Some(Ok(())) => Status::Ready,
            Some(Err(error)) => Status::Attention(error),
            None => Status::Checking,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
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
    }
}
