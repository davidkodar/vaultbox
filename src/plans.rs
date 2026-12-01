use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use std::{
    fs,
    io::Write,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
};
use vaultbox::Config;

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct Retention {
    pub last: u32,
    pub daily: u32,
    pub weekly: u32,
    pub monthly: u32,
}
impl Default for Retention {
    fn default() -> Self {
        Self {
            last: 5,
            daily: 7,
            weekly: 4,
            monthly: 12,
        }
    }
}
impl Retention {
    pub fn validate(&self) -> Result<()> {
        ensure!(
            [self.last, self.daily, self.weekly, self.monthly]
                .iter()
                .any(|n| *n > 0),
            "Keep at least one snapshot"
        );
        ensure!(
            [self.last, self.daily, self.weekly, self.monthly]
                .iter()
                .all(|n| *n <= 10000),
            "Retention values must not exceed 10,000"
        );
        Ok(())
    }
    pub fn args(&self) -> Vec<String> {
        [
            ("--keep-last", self.last),
            ("--keep-daily", self.daily),
            ("--keep-weekly", self.weekly),
            ("--keep-monthly", self.monthly),
        ]
        .into_iter()
        .flat_map(|(k, v)| [k.into(), v.to_string()])
        .collect()
    }
}
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct AutomaticRetention {
    pub policy: Retention,
    #[serde(default)]
    pub prune: bool,
}
pub fn wait_for_network_default() -> bool {
    true
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Plan {
    #[serde(default)]
    pub hooks: crate::backup_hooks::Hooks,
    #[serde(default)]
    pub automatic_retention: Option<AutomaticRetention>,
    #[serde(default)]
    pub computer: Option<crate::computer_recovery::Recipe>,
    pub id: String,
    pub name: String,
    pub provider_id: String,
    pub config: Config,
    pub folders: Vec<PathBuf>,
    #[serde(default)]
    pub source_mounts: Option<Vec<crate::source_mounts::Guard>>,
    #[serde(default = "wait_for_network_default")]
    pub wait_for_network: bool,
    #[serde(default)]
    pub conditions: crate::backup_conditions::Policy,
    pub interval_hours: u32,
    pub enabled: bool,
    pub next_due: u64,
    pub retention: Retention,
}
impl Plan {
    pub fn guarded_sources(&self) -> Vec<crate::source_mounts::Guard> {
        let mut guards = self.source_mounts.clone().unwrap_or_default();
        if let Some(guard) = self
            .computer
            .as_ref()
            .and_then(|recipe| recipe.kit_guard.as_ref())
        {
            guards.push(guard.clone());
        }
        guards
    }
    pub fn task(&self) -> crate::jobs::Task {
        crate::jobs::Task::Backup {
            hooks: self.hooks.clone(),
            computer: self.computer.clone().map(Box::new),
            folders: self.folders.clone(),
            tag: Some(self.tag()),
            source_mounts: self.source_mounts.clone(),
            wait_for_network: self.wait_for_network,
            conditions: self.conditions.clone(),
            extra_excludes: vec![],
            expected_excludes: None,
        }
    }
    pub fn tag(&self) -> String {
        format!("vaultbox-plan-{}", self.id)
    }
    pub fn validate(&self) -> Result<()> {
        vaultbox::repository_location::validate(&self.config.repository)?;
        ensure!(!self.name.trim().is_empty(), "Give this backup plan a name");
        ensure!(
            !self.id.is_empty()
                && self
                    .id
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'-'),
            "Invalid plan identifier"
        );
        ensure!(
            (1..=8760).contains(&self.interval_hours),
            "Choose an interval between 1 and 8,760 hours"
        );
        ensure!(
            self.config.backup_enabled,
            "This provider has no backup repository"
        );
        ensure!(
            !self.folders.is_empty() && self.folders.iter().all(|p| p.is_absolute()),
            "Select at least one absolute folder path"
        );
        if let Some(guards) = &self.source_mounts {
            crate::source_mounts::coverage(guards, &self.folders)?;
        }
        if let Some(recipe) = &self.computer {
            recipe.validate()?;
        }
        if let Some(automatic) = &self.automatic_retention {
            ensure!(
                automatic.policy == self.retention,
                "Retention policy changed; preview and authorize automatic retention again"
            );
        }
        self.hooks.validate()?;
        self.retention.validate()?;
        Ok(())
    }
    pub fn advance(&mut self, now: u64) {
        self.next_due = now.saturating_add(u64::from(self.interval_hours) * 3600);
    }
}
#[derive(Clone, Default, Serialize, Deserialize)]
pub struct Plans {
    pub version: u32,
    pub items: Vec<Plan>,
    #[serde(skip)]
    pub(crate) revision: Option<String>,
}
impl Plans {
    pub fn load(path: &Path) -> Result<Self> {
        let text = match fs::read_to_string(path) {
            Ok(v) => v,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                return Ok(Self {
                    version: 1,
                    items: vec![],
                    revision: None,
                });
            }
            Err(e) => return Err(e.into()),
        };
        ensure!(
            text.len() < 4 * 1024 * 1024,
            "Backup plan file exceeds 4 MiB"
        );
        let mut result: Self = serde_json::from_str(&text)
            .context("Backup plans are damaged; the file has not been replaced")?;
        ensure!(
            matches!(result.version, 1 | 2),
            "Unsupported backup-plan version"
        );
        let mut ids = std::collections::HashSet::new();
        for p in &result.items {
            p.validate()?;
            ensure!(ids.insert(&p.id), "Duplicate backup-plan ID");
        }
        result.revision = Some(text);
        Ok(result)
    }
    pub fn save(&mut self, path: &Path) -> Result<()> {
        for p in &self.items {
            p.validate()?;
        }
        let parent = path
            .parent()
            .context("Backup plans have no parent directory")?;
        fs::create_dir_all(parent)?;
        if let Ok(m) = fs::symlink_metadata(path) {
            ensure!(
                !m.file_type().is_symlink(),
                "Refusing to overwrite a backup-plan symlink"
            );
        }
        let read_current = || -> Result<Option<String>> {
            match fs::read_to_string(path) {
                Ok(text) => Ok(Some(text)),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
                Err(e) => Err(e.into()),
            }
        };
        ensure!(
            read_current()? == self.revision,
            "Backup plans changed outside Vaultbox. Reload plans before saving; the external file was not overwritten"
        );
        // Old builds must refuse plans requiring preparation scripts, not ignore them.
        let mut snapshot = self.clone();
        snapshot.version = if self.items.iter().any(|plan| plan.hooks.enabled()) {
            2
        } else {
            1
        };
        let mut encoded = serde_json::to_string_pretty(&snapshot)?;
        encoded.push('\n');
        let mut temp = tempfile::NamedTempFile::new_in(parent)?;
        temp.as_file()
            .set_permissions(fs::Permissions::from_mode(0o600))?;
        temp.write_all(encoded.as_bytes())?;
        temp.as_file().sync_all()?;
        ensure!(
            read_current()? == self.revision,
            "Backup plans changed while saving. Reload plans and review your edits"
        );
        temp.persist(path)?;
        fs::File::open(parent)?.sync_all()?;
        self.version = snapshot.version;
        self.revision = Some(encoded);
        Ok(())
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn legacy_plans_remain_readable_and_source_guards_roundtrip() {
        let d = tempfile::tempdir().unwrap();
        let mut value = serde_json::json!({"id":"fixture", "name":"Daily", "provider_id":"fixture", "config": Config::defaults(d.path()), "folders":[d.path()], "interval_hours":24, "enabled":false, "next_due":0, "retention": Retention::default()});
        let legacy: Plan = serde_json::from_value(value.clone()).unwrap();
        assert!(legacy.source_mounts.is_none());
        assert!(legacy.automatic_retention.is_none());
        assert!(!legacy.hooks.enabled());
        assert!(legacy.wait_for_network);
        legacy.validate().unwrap();
        value["source_mounts"] = serde_json::json!([{ "folder":d.path(), "target":d.path(), "uuid":"fixture", "fstype":"ext4", "fsroot":"/" }]);
        let protected: Plan = serde_json::from_value(value).unwrap();
        protected.validate().unwrap();
        let mut roundtrip: Plan =
            serde_json::from_str(&serde_json::to_string(&protected).unwrap()).unwrap();
        assert_eq!(roundtrip.source_mounts, protected.source_mounts);
        roundtrip.folders.push(d.path().join("other"));
        assert!(roundtrip.validate().is_err());
    }
    #[test]
    fn hook_plans_use_version_two_so_older_builds_cannot_ignore_preparation() {
        let d = tempfile::tempdir().unwrap();
        let path = d.path().join("plans.json");
        let plan: Plan = serde_json::from_value(serde_json::json!({"id":"fixture", "name":"Daily", "provider_id":"fixture", "config": Config::defaults(d.path()), "folders":[d.path()], "interval_hours":24, "enabled":false, "next_due":0, "retention": Retention::default(), "hooks":{"before":"/tmp/reviewed-script.sh","after":null,"timeout_seconds":60}})).unwrap();
        let mut plans = Plans::load(&path).unwrap();
        plans.items.push(plan);
        plans.save(&path).unwrap();
        assert_eq!(plans.version, 2);
        let encoded: serde_json::Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        assert_eq!(encoded["version"], 2);
        let mut loaded = Plans::load(&path).unwrap();
        assert!(loaded.items[0].hooks.enabled());
        loaded.items[0].hooks = Default::default();
        loaded.save(&path).unwrap();
        assert_eq!(Plans::load(&path).unwrap().version, 1);
    }

    #[test]
    fn detects_external_edits_and_creation_before_save() {
        let d = tempfile::tempdir().unwrap();
        let path = d.path().join("plans.json");
        let mut initial = Plans::load(&path).unwrap();
        initial.save(&path).unwrap();
        let mut stale = Plans::load(&path).unwrap();
        let changed = "{\"version\":1,\"items\":[]}\n";
        fs::write(&path, changed).unwrap();
        assert!(stale.save(&path).is_err());
        assert_eq!(fs::read_to_string(&path).unwrap(), changed);
        let mut fresh = Plans::load(&path).unwrap();
        fresh.save(&path).unwrap();
        let missing = d.path().join("new.json");
        let mut stale = Plans::load(&missing).unwrap();
        fs::write(&missing, changed).unwrap();
        assert!(stale.save(&missing).is_err());
    }
    #[test]
    fn plans_preserve_corruption_and_private_roundtrip() {
        let d = tempfile::tempdir().unwrap();
        let path = d.path().join("plans.json");
        let mut p = Plan {
            computer: None,
            wait_for_network: true,
            conditions: Default::default(),
            source_mounts: None,
            id: "test".into(),
            name: "Documents".into(),
            provider_id: "p".into(),
            config: Config::defaults(d.path()),
            folders: vec![d.path().into()],
            interval_hours: 24,
            enabled: false,
            next_due: 0,
            automatic_retention: None,
            hooks: Default::default(),
            retention: Retention::default(),
        };
        let mut legacy = serde_json::to_value(&p).unwrap();
        legacy.as_object_mut().unwrap().remove("computer");
        assert!(
            serde_json::from_value::<Plan>(legacy)
                .unwrap()
                .computer
                .is_none()
        );
        p.computer = Some(crate::computer_recovery::Recipe {
            home: d.path().into(),
            kit_root: d.path().join("kits"),
            kit_guard: None,
            extra_excludes: vec!["cache".into()],
            expected_excludes: "reviewed\n".into(),
            include_shell: true,
        });
        assert!(
            matches!(p.task(), crate::jobs::Task::Backup { computer: Some(recipe), tag: Some(tag), .. }
            if Some(recipe.as_ref()) == p.computer.as_ref() && tag == p.tag())
        );
        p.advance(100);
        assert_eq!(p.next_due, 86500);
        let mut plans = Plans {
            version: 1,
            items: vec![p],
            revision: None,
        };
        plans.save(&path).unwrap();
        let loaded = Plans::load(&path).unwrap();
        assert_eq!(loaded.items[0].name, "Documents");
        assert_eq!(loaded.items[0].computer, plans.items[0].computer);
        assert_eq!(
            fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            0o600
        );
        fs::write(&path, "damaged").unwrap();
        assert!(Plans::load(&path).is_err());
        assert_eq!(fs::read_to_string(path).unwrap(), "damaged");
    }
}
