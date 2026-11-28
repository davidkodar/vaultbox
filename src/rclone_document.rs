//! Strict, borrowed rclone document inspection and conflict-checked persistence.
//! Secret values remain borrowed from callers' zeroizing buffers.
use anyhow::{Context, Result, ensure};
use std::{collections::BTreeMap, fs, io::Write, os::unix::fs::PermissionsExt, path::Path};
pub struct Document<'a> {
    pub sections: BTreeMap<&'a str, BTreeMap<&'a str, &'a str>>,
    spans: BTreeMap<&'a str, (usize, usize)>,
}
impl<'a> Document<'a> {
    pub fn parse(text: &'a str) -> Result<Self> {
        ensure!(
            !text.contains("RCLONE_ENCRYPT_V"),
            "Encrypted rclone configuration cannot be inspected or edited here; use rclone directly"
        );
        let mut result = Self {
            sections: BTreeMap::new(),
            spans: BTreeMap::new(),
        };
        let mut current = None;
        let mut offset = 0;
        for raw in text.split_inclusive('\n') {
            let line = raw.trim();
            if line.is_empty() || line.starts_with(['#', ';']) {
                offset += raw.len();
                continue;
            }
            if line.starts_with('[') {
                let name = line
                    .strip_prefix('[')
                    .and_then(|s| s.strip_suffix(']'))
                    .context("Malformed rclone section")?;
                ensure!(
                    !name.is_empty() && !name.contains(['[', ']']),
                    "Invalid rclone section"
                );
                ensure!(
                    !result.sections.contains_key(name),
                    "Duplicate account sections"
                );
                if let Some(previous) = current {
                    result.spans.get_mut(previous).unwrap().1 = offset;
                }
                result.sections.insert(name, BTreeMap::new());
                result.spans.insert(name, (offset, text.len()));
                current = Some(name);
            } else {
                let section = current.context("Rclone option outside an account section")?;
                let (key, value) = line
                    .split_once('=')
                    .context("Unrecognized account configuration line")?;
                ensure!(!key.trim().is_empty(), "Empty account option");
                ensure!(
                    result
                        .sections
                        .get_mut(section)
                        .unwrap()
                        .insert(key.trim(), value.trim())
                        .is_none(),
                    "Duplicate account option"
                );
            }
            offset += raw.len();
        }
        Ok(result)
    }
    pub fn bounds(&self, name: &str) -> Result<(usize, usize)> {
        self.spans
            .get(name)
            .copied()
            .context("Account was not found in rclone configuration")
    }
    pub fn get(&self, section: &str, key: &str) -> &str {
        self.sections
            .get(section)
            .and_then(|s| s.get(key))
            .copied()
            .unwrap_or("")
    }
}
pub fn read(path: &Path) -> Result<Option<zeroize::Zeroizing<String>>> {
    let session = crate::cloud_store::session();
    read_in(path, session.as_ref())
}
pub(crate) fn read_in(
    path: &Path,
    session: Option<&crate::cloud_store::Session>,
) -> Result<Option<zeroize::Zeroizing<String>>> {
    if let Some(session) = session {
        session.validate()?;
    }
    let raw = read_raw(path)?;
    if session.is_some_and(|s| s.path() == path && s.enabled()) {
        ensure!(
            raw.as_ref()
                .is_some_and(|s| crate::cloud_store::encrypted(s)),
            "Managed credential configuration is missing or unencrypted; refusing fallback"
        );
    }
    raw.map(|text| {
        if let Some(session) = session {
            session.decode(text)
        } else {
            ensure!(
                !crate::cloud_store::encrypted(&text),
                "Cloud credential storage is not configured"
            );
            Ok(text)
        }
    })
    .transpose()
}
pub fn read_raw(path: &Path) -> Result<Option<zeroize::Zeroizing<String>>> {
    match fs::symlink_metadata(path) {
        Ok(meta) => ensure!(
            meta.is_file() && !meta.file_type().is_symlink(),
            "Rclone configuration must be a regular file, not a symlink"
        ),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error.into()),
    }
    Ok(Some(zeroize::Zeroizing::new(fs::read_to_string(path)?)))
}
pub fn replace(path: &Path, expected: Option<&str>, text: &str) -> Result<()> {
    Document::parse(text)?;
    let session = crate::cloud_store::session();
    let unchanged = || -> Result<()> {
        let current = read_in(path, session.as_ref())?;
        ensure!(
            current.as_ref().map(|s| s.as_str()) == expected,
            "Rclone configuration changed while saving; nothing was overwritten. Reload and retry."
        );
        Ok(())
    };
    unchanged()?;
    let parent = path.parent().context("Missing configuration directory")?;
    fs::create_dir_all(parent)?;
    let mut temp = tempfile::NamedTempFile::new_in(parent)?;
    temp.as_file()
        .set_permissions(fs::Permissions::from_mode(0o600))?;
    let encrypted = read_raw(path)?
        .as_ref()
        .is_some_and(|s| crate::cloud_store::encrypted(s))
        || session.as_ref().is_some_and(|s| s.path() == path);
    let sealed = if encrypted {
        Some(
            session
                .as_ref()
                .context("Cloud credential storage is not configured")?
                .encode(text)?,
        )
    } else {
        None
    };
    temp.write_all(sealed.as_deref().unwrap_or(text).as_bytes())?;
    temp.as_file().sync_all()?;
    unchanged()?;
    if let Some(session) = &session {
        session.validate()?;
    }
    temp.persist(path)?;
    fs::File::open(parent)?.sync_all()?;
    Ok(())
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn ambiguity_and_conflicts_are_rejected_without_replacing_contents() {
        for text in [
            "[a]\ntype=x\ntype=y",
            "[a]\n[a]\n",
            "[bad\n",
            "orphan=x",
            "RCLONE_ENCRYPT_V0:",
        ] {
            assert!(Document::parse(text).is_err(), "{text}");
        }
        let d = tempfile::tempdir().unwrap();
        let path = d.path().join("rclone.conf");
        let original = "# preserved\n[a]\ntype = drive\n";
        replace(&path, None, original).unwrap();
        assert!(replace(&path, None, "[b]\ntype=sftp\n").is_err());
        assert_eq!(fs::read_to_string(&path).unwrap(), original);
        let link = d.path().join("link");
        std::os::unix::fs::symlink(&path, &link).unwrap();
        assert!(read(&link).is_err());
    }
}
