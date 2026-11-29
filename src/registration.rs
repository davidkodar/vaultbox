//! Register completed storage setup without repeating remote creation on retry.
use anyhow::{Result, ensure};
use std::path::Path;
use vaultbox::{
    CapacitySource, Config,
    catalog::{Catalog, Profile},
};
#[derive(Clone)]
pub struct Completed {
    profile: Profile,
    brand: Option<String>,
}
pub struct Registration {
    catalog: Catalog,
}
impl Completed {
    pub fn profile(profile: Profile, brand: Option<String>) -> Self {
        Self { profile, brand }
    }
    pub fn cloud(
        home: &Path,
        id: String,
        name: String,
        remote: &str,
        brand: Option<String>,
    ) -> Self {
        let mut config = Config::defaults(home);
        config.name = name;
        config.capacity_source = CapacitySource::Rclone;
        config.quota_remote = format!("{remote}:");
        config.vault_remote = config.quota_remote.clone();
        config.vault_enabled = false;
        config.backup_enabled = false;
        config.password_file = None;
        config.ssh_alias.clear();
        config.repository.clear();
        config.vault_mount = home.join("mnt").join(&id).join("files");
        config.backup_mount = home.join("mnt").join(&id).join("snapshots");
        Self::profile(Profile { id, config }, brand)
    }
    pub fn prepare(&self, current: &Catalog) -> Result<Registration> {
        let mut catalog = current.clone();
        if let Some(existing) = catalog.profiles.iter().find(|p| p.id == self.profile.id) {
            ensure!(
                existing == &self.profile,
                "This provider ID already belongs to a different configuration. The completed storage was not changed; review or import it separately."
            );
        } else {
            catalog.profiles.push(self.profile.clone());
        }
        if let Some(brand) = &self.brand {
            catalog
                .settings
                .provider_logos
                .entry(self.profile.id.clone())
                .or_insert_with(|| brand.clone());
        }
        catalog.active = self.profile.id.clone();
        catalog.validate()?;
        Ok(Registration { catalog })
    }
}
impl Registration {
    pub fn active_config(&self) -> &Config {
        self.catalog.active_config()
    }
    /// Return the activation state only after the revision-checked save succeeds.
    pub fn persist(self, path: &Path, revision: Option<&str>) -> Result<(Catalog, String)> {
        let revision = self.catalog.save(path, revision)?;
        Ok((self.catalog, revision))
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn registration_is_durable_idempotent_and_preserves_existing_settings() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("catalog.toml");
        let current = Catalog::initial(Config::defaults(root.path()));
        let completed = Completed::cloud(
            root.path(),
            "cloud".into(),
            "Cloud".into(),
            "drive",
            Some("google-drive".into()),
        );
        let (saved, revision) = completed
            .prepare(&current)
            .unwrap()
            .persist(&path, None)
            .unwrap();
        assert_eq!(current.profiles.len(), 1);
        assert_eq!(saved.active, "cloud");
        assert_eq!(saved.profiles.len(), 2);
        let (again, _) = completed
            .prepare(&saved)
            .unwrap()
            .persist(&path, Some(&revision))
            .unwrap();
        assert_eq!(again, saved);
        assert_eq!(
            Catalog::load(&path, Config::defaults(root.path()))
                .unwrap()
                .0,
            saved
        );
        let conflict = Completed::cloud(root.path(), "cloud".into(), "Other".into(), "other", None);
        assert!(conflict.prepare(&saved).is_err());
        assert!(
            completed
                .prepare(&current)
                .unwrap()
                .persist(&path, None)
                .is_err()
        );
        assert_eq!(
            Catalog::load(&path, Config::defaults(root.path()))
                .unwrap()
                .0,
            saved
        );
    }
    #[test]
    fn failed_save_keeps_completed_setup_retryable_and_validation_precedes_save() {
        let root = tempfile::tempdir().unwrap();
        let current = Catalog::initial(Config::defaults(root.path()));
        let completed =
            Completed::cloud(root.path(), "cloud".into(), "Cloud".into(), "drive", None);
        let blocked = root.path().join("blocked");
        std::fs::write(&blocked, "file").unwrap();
        assert!(
            completed
                .prepare(&current)
                .unwrap()
                .persist(&blocked.join("catalog"), None)
                .is_err()
        );
        assert_eq!(current.active, "provider-1");
        let (saved, _) = completed
            .prepare(&current)
            .unwrap()
            .persist(&root.path().join("catalog"), None)
            .unwrap();
        assert_eq!(saved.active, "cloud");
        let invalid = Completed::cloud(root.path(), "".into(), "Cloud".into(), "drive", None);
        assert!(invalid.prepare(&current).is_err());
    }
}
