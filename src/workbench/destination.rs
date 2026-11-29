//! Destination selection stays responsive; execution still rechecks before writing.
use super::*;
pub(super) fn validate(path: &std::path::Path) -> anyhow::Result<()> {
    anyhow::ensure!(
        path.parent().is_some_and(|p| p.is_dir()),
        "Choose an existing local parent folder"
    );
    match std::fs::symlink_metadata(path) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error.into()),
        Ok(_) => anyhow::bail!(
            "The proposed destination already exists. Enter a different new destination path"
        ),
    }
}
impl Workbench {
    pub(super) fn destination_candidate(
        &self,
        profile: &Profile,
        task: &Task,
        parent: PathBuf,
    ) -> anyhow::Result<PathBuf> {
        anyhow::ensure!(
            parent.is_absolute(),
            "Choose an existing local parent folder"
        );
        let name = match task {
            Task::Restore { snapshot, .. } => {
                anyhow::ensure!(
                    profile.id == self.browser.provider
                        && self.browser.config.as_ref() == Some(&profile.config)
                        && snapshot == &self.browser.backup.view().snapshot,
                    "The provider or snapshot changed. Choose the destination again"
                );
                format!("restored-{}", snapshot.chars().take(8).collect::<String>())
            }
            Task::Download { path, .. } => {
                anyhow::ensure!(
                    self.compose
                        .as_ref()
                        .is_some_and(|(p, current)| p.id == profile.id
                            && p.config == profile.config
                            && current == task),
                    "The download form changed. Choose the destination again"
                );
                path.rsplit('/').next().unwrap_or("").into()
            }
            _ => anyhow::bail!("Unsupported destination selection"),
        };
        anyhow::ensure!(
            !name.is_empty() && name != "." && name != ".." && !name.contains('/'),
            "Invalid destination name"
        );
        let destination = parent.join(name);
        Ok(destination)
    }

    fn accept_destination(
        &mut self,
        profile: &Profile,
        task: &Task,
        destination: PathBuf,
    ) -> anyhow::Result<()> {
        let parent = destination
            .parent()
            .ok_or_else(|| anyhow::anyhow!("Invalid parent folder"))?;
        anyhow::ensure!(
            self.destination_candidate(profile, task, parent.into())? == destination,
            "Destination selection changed; choose it again"
        );
        let value = destination
            .into_os_string()
            .into_string()
            .map_err(|_| anyhow::anyhow!("Destination must be valid UTF-8"))?;
        if matches!(task, Task::Restore { .. }) {
            self.destination = value;
        } else {
            self.input = value;
        }
        Ok(())
    }
    pub(super) fn poll_destination(&mut self, ctx: &egui::Context) {
        if let Some((profile, task, path, expected)) = self.destination_pending.clone()
            && let Some(result) = self.destination_inspection.get(path.clone(), ctx).cloned()
        {
            self.destination_pending = None;
            let current = if matches!(task, Task::Restore { .. }) {
                &self.destination
            } else {
                &self.input
            };
            if current != &expected {
                return;
            }
            if let Err(error) = result
                .map_err(anyhow::Error::msg)
                .and_then(|_| self.accept_destination(&profile, &task, path))
            {
                self.error = Some(error.to_string());
            }
        }
    }
    #[cfg(test)]
    pub(super) fn apply_destination_pick(
        &mut self,
        profile: &Profile,
        task: &Task,
        parent: PathBuf,
    ) -> anyhow::Result<()> {
        let path = self.destination_candidate(profile, task, parent)?;
        validate(&path)?;
        self.accept_destination(profile, task, path)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn completed_inspection_does_not_replace_a_newer_destination_edit() {
        let dir = tempfile::tempdir().unwrap();
        let mut workbench = Workbench::new(dir.path().join("jobs.json"));
        let profile = Profile {
            id: "fixture".into(),
            config: vaultbox::Config::defaults(dir.path()),
        };
        let task = Task::Download {
            path: "file.txt".into(),
            is_dir: false,
            destination: PathBuf::new(),
        };
        workbench.provider(&profile);
        workbench.compose = Some((profile.clone(), task.clone()));
        workbench.input = "original".into();
        let (tx, rx) = mpsc::channel();
        let rx = std::sync::Mutex::new(rx);
        workbench.destination_inspection =
            crate::inspection::Cache::new(std::time::Duration::from_secs(60), move |_| {
                rx.lock().unwrap().recv().unwrap();
                Ok(())
            });
        workbench.destination_pending = Some((
            profile,
            task,
            dir.path().join("file.txt"),
            "original".into(),
        ));
        let ctx = egui::Context::default();
        workbench.poll_destination(&ctx);
        workbench.input = "newer selection".into();
        tx.send(()).unwrap();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while workbench.destination_pending.is_some() {
            workbench.poll_destination(&ctx);
            assert!(std::time::Instant::now() < deadline);
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
        assert_eq!(workbench.input, "newer selection");
        assert!(workbench.error.is_none());
    }
}
