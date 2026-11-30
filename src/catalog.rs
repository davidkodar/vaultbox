use crate::Config;
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use std::{collections::HashSet, fs, io::Write, os::unix::fs::PermissionsExt, path::Path};

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Appearance {
    #[default]
    Automatic,
    System,
    Light,
    Dark,
}
#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct Settings {
    /// Display-only provider identity, keyed by profile ID.
    pub provider_logos: std::collections::BTreeMap<String, String>,
    pub appearance: Appearance,
    /// The starting guide was explicitly dismissed; this is not setup completion.
    pub guide_dismissed: bool,
    pub binary_units: bool,
    pub notifications: bool,
    pub automatic_update_checks: bool,
    /// Legacy preference retained for configuration compatibility; closing always asks.
    pub close_to_background: bool,
    pub file_manager: String,
    pub refresh_seconds: u32,
    pub text_scale: f32,
    pub background_opacity: f32,
}
impl Default for Settings {
    fn default() -> Self {
        Self {
            provider_logos: Default::default(),
            appearance: Appearance::Automatic,
            guide_dismissed: false,
            binary_units: false,
            notifications: false,
            automatic_update_checks: false,
            close_to_background: true,
            file_manager: "system".into(),
            refresh_seconds: 60,
            text_scale: 1.,
            background_opacity: 1.,
        }
    }
}
#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Profile {
    pub id: String,
    pub config: Config,
}
#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Catalog {
    pub version: u32,
    pub active: String,
    pub settings: Settings,
    pub profiles: Vec<Profile>,
}
impl Catalog {
    pub fn initial(config: Config) -> Self {
        Self {
            version: 1,
            active: "provider-1".into(),
            settings: Settings::default(),
            profiles: vec![Profile {
                id: "provider-1".into(),
                config,
            }],
        }
    }
    pub fn active_config(&self) -> &Config {
        &self
            .profiles
            .iter()
            .find(|p| p.id == self.active)
            .expect("validated active profile")
            .config
    }
    pub fn validate(&self) -> Result<()> {
        ensure!(
            self.version == 1,
            "Unsupported settings version {}; update Vaultbox before opening this file",
            self.version
        );
        ensure!(!self.profiles.is_empty(), "Keep at least one provider");
        ensure!(
            self.profiles.iter().any(|p| p.id == self.active),
            "Active provider is missing"
        );
        let mut ids = HashSet::new();
        let mut mounts = Vec::new();
        for p in &self.profiles {
            ensure!(
                !p.id.is_empty() && ids.insert(&p.id),
                "Provider IDs must be unique"
            );
            p.config
                .validate()
                .with_context(|| format!("Provider {}", p.config.name))?;
            for mount in [
                (p.config.vault_enabled, &p.config.vault_mount),
                (p.config.backup_enabled, &p.config.backup_mount),
            ]
            .into_iter()
            .filter_map(|(enabled, path)| enabled.then_some(path))
            {
                ensure!(
                    !mounts
                        .iter()
                        .any(|existing: &&std::path::PathBuf| mount.starts_with(existing)
                            || existing.starts_with(mount)),
                    "Provider mount paths must not overlap: {}",
                    mount.display()
                );
                mounts.push(mount);
            }
        }
        ensure!(
            crate::file_manager::valid_choice(&self.settings.file_manager),
            "Unsupported file manager"
        );
        ensure!(
            (15..=3600).contains(&self.settings.refresh_seconds),
            "Refresh interval must be 15–3600 seconds"
        );
        ensure!(
            self.settings.text_scale.is_finite() && (0.5..=4.0).contains(&self.settings.text_scale),
            "UI scale must be 50–400%"
        );
        ensure!(
            self.settings.background_opacity.is_finite()
                && (0.7..=1.0).contains(&self.settings.background_opacity),
            "Background opacity must be 70–100%"
        );
        Ok(())
    }
    pub fn load(path: &Path, initial: Config) -> Result<(Self, Option<String>)> {
        match fs::read_to_string(path) {
            Ok(text) => {
                let result: Self = toml::from_str(&text)
                    .context("Cannot parse provider/settings file; it has not been overwritten")?;
                result.validate()?;
                Ok((result, Some(text)))
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                let c = Self::initial(initial);
                c.validate()?;
                Ok((c, None))
            }
            Err(e) => Err(e.into()),
        }
    }
    pub fn save(&self, path: &Path, expected: Option<&str>) -> Result<String> {
        self.validate()?;
        let current = match fs::read_to_string(path) {
            Ok(s) => Some(s),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
            Err(e) => return Err(e.into()),
        };
        ensure!(
            current.as_deref() == expected,
            "Settings changed outside Vaultbox. Restart to reload; nothing was overwritten."
        );
        if let Ok(meta) = fs::symlink_metadata(path) {
            ensure!(
                !meta.file_type().is_symlink(),
                "Settings file is a symlink; refusing to replace it"
            );
        }
        let parent = path.parent().context("Missing settings directory")?;
        fs::create_dir_all(parent)?;
        let text = toml::to_string_pretty(self)?;
        let mut temp = tempfile::NamedTempFile::new_in(parent)?;
        temp.as_file()
            .set_permissions(fs::Permissions::from_mode(0o600))?;
        temp.write_all(text.as_bytes())?;
        temp.as_file().sync_all()?;
        temp.persist(path)?;
        fs::File::open(parent)?.sync_all()?;
        Ok(text)
    }
    pub fn next_id(&self) -> Result<String> {
        // Random identity is never recycled when a profile is removed; its
        // history and interrupted jobs deliberately outlive the catalog entry.
        loop {
            use std::io::Read;
            let mut bytes = [0u8; 16];
            std::fs::File::open("/dev/urandom")
                .and_then(|mut f| f.read_exact(&mut bytes))
                .context("Cannot allocate a secure provider identity")?;
            let id = format!(
                "provider-{}",
                bytes.iter().map(|b| format!("{b:02x}")).collect::<String>()
            );
            if !self.profiles.iter().any(|p| p.id == id) {
                return Ok(id);
            }
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn provider_logos_default_empty_and_survive_catalog_roundtrip() {
        let old: Settings = toml::from_str("binary_units = true").unwrap();
        assert!(old.provider_logos.is_empty());
        let dir = tempfile::tempdir().unwrap();
        let mut catalog = Catalog::initial(Config::defaults(dir.path()));
        catalog
            .settings
            .provider_logos
            .insert(catalog.active.clone(), "hetzner".into());
        let path = dir.path().join("catalog.toml");
        catalog.save(&path, None).unwrap();
        let (loaded, _) = Catalog::load(&path, Config::defaults(dir.path())).unwrap();
        assert_eq!(
            loaded.settings.provider_logos,
            catalog.settings.provider_logos
        );
    }

    #[test]
    fn removed_provider_identity_is_never_recycled() {
        let d = tempfile::tempdir().unwrap();
        let mut c = Catalog::initial(Config::defaults(d.path()));
        let old = c.next_id().unwrap();
        let mut config = Config::defaults(d.path());
        config.vault_enabled = false;
        config.backup_enabled = false;
        c.profiles.push(Profile {
            id: old.clone(),
            config,
        });
        c.profiles.retain(|p| p.id != old);
        let path = d.path().join("catalog.toml");
        c.save(&path, None).unwrap();
        let (loaded, _) = Catalog::load(&path, Config::defaults(d.path())).unwrap();
        assert_ne!(loaded.next_id().unwrap(), old);
    }
    #[test]
    fn scale_presets_roundtrip_and_invalid_scales_are_rejected() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("settings.toml");
        let mut catalog = Catalog::initial(Config::defaults(dir.path()));
        let mut revision = None;
        for scale in [0.5, 0.8, 1.0, 1.25, 1.6, 2.0, 3.0, 4.0] {
            catalog.settings.text_scale = scale;
            revision = Some(catalog.save(&path, revision.as_deref()).unwrap());
            assert_eq!(
                Catalog::load(&path, Config::defaults(dir.path()))
                    .unwrap()
                    .0
                    .settings
                    .text_scale,
                scale
            );
        }
        for scale in [0.49, 4.01, f32::NAN, f32::INFINITY] {
            catalog.settings.text_scale = scale;
            assert!(catalog.validate().is_err());
        }
    }
    #[test]
    fn guide_preference_is_compatible_with_existing_settings() {
        let legacy: Settings = toml::from_str("text_scale = 0.8").unwrap();
        assert!(!legacy.guide_dismissed);
        assert_eq!(legacy.text_scale, 0.8);
        let dismissed = Settings {
            guide_dismissed: true,
            ..legacy
        };
        let saved = toml::to_string(&dismissed).unwrap();
        let loaded: Settings = toml::from_str(&saved).unwrap();
        assert!(loaded.guide_dismissed);
        assert_eq!(loaded.text_scale, 0.8);
    }

    #[test]
    fn background_opacity_defaults_and_validates() {
        let legacy: Settings = toml::from_str("text_scale = 0.8").unwrap();
        assert_eq!(legacy.background_opacity, 1.);
        let mut catalog = Catalog::initial(Config::defaults(Path::new("/home/test")));
        for opacity in [0.7, 0.85, 1.] {
            catalog.settings.background_opacity = opacity;
            assert!(catalog.validate().is_ok());
            let restored: Catalog = toml::from_str(&toml::to_string(&catalog).unwrap()).unwrap();
            assert_eq!(restored.settings.background_opacity, opacity);
        }
        for opacity in [0.69, 1.01, f32::NAN, f32::INFINITY] {
            catalog.settings.background_opacity = opacity;
            assert!(catalog.validate().is_err());
        }
    }
    #[test]
    fn atomic_private_roundtrip_and_conflict() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("app.toml");
        let c = Catalog::initial(Config::defaults(d.path()));
        let text = c.save(&p, None).unwrap();
        assert_eq!(
            fs::metadata(&p).unwrap().permissions().mode() & 0o777,
            0o600
        );
        assert_eq!(Catalog::load(&p, Config::defaults(d.path())).unwrap().0, c);
        fs::write(&p, "external").unwrap();
        assert!(c.save(&p, Some(&text)).is_err());
        assert_eq!(fs::read_to_string(p).unwrap(), "external");
    }
    #[test]
    fn rejects_duplicate_mounts_missing_active_and_schema() {
        let mut c = Catalog::initial(Config::defaults(Path::new("/home/test")));
        let mut copy = c.profiles[0].clone();
        copy.id = "other".into();
        c.profiles.push(copy);
        assert!(c.validate().is_err());
        c.profiles.pop();
        c.active = "missing".into();
        assert!(c.validate().is_err());
        c.active = "provider-1".into();
        c.version = 2;
        assert!(c.validate().is_err());
    }
}
