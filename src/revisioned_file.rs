//! Private JSON settings files saved atomically, and only when nobody changed
//! them since they were read. Backup plans and synced folders both use this.
use anyhow::{Context, Result, ensure};
use std::{fs, io::Write, os::unix::fs::PermissionsExt, path::Path};

/// Reads `path`, or `None` when it does not exist yet. `what` names the
/// contents in messages, for example "Backup plans".
pub fn read(path: &Path, limit: usize, what: &str) -> Result<Option<String>> {
    let text = match fs::read_to_string(path) {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e.into()),
    };
    ensure!(
        text.len() < limit,
        "{what} file exceeds {} MiB",
        limit / (1024 * 1024)
    );
    Ok(Some(text))
}

/// Replaces `path` with `encoded` (mode 0600, fsynced) if its current
/// contents still equal `revision`, the text last read or written. Refuses a
/// linked file and changes made by anything else, before and while saving.
pub fn save(path: &Path, revision: &Option<String>, encoded: &str, what: &str) -> Result<()> {
    let parent = path
        .parent()
        .with_context(|| format!("{what} have no parent directory"))?;
    fs::create_dir_all(parent)?;
    if let Ok(m) = fs::symlink_metadata(path) {
        ensure!(
            !m.file_type().is_symlink(),
            "Refusing to overwrite a linked {} file",
            what.to_lowercase()
        );
    }
    let current = || -> Result<Option<String>> {
        match fs::read_to_string(path) {
            Ok(text) => Ok(Some(text)),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e.into()),
        }
    };
    ensure!(
        current()? == *revision,
        "{what} changed outside Vaultbox. Reload before saving; the external file was not overwritten"
    );
    let mut temp = tempfile::NamedTempFile::new_in(parent)?;
    temp.as_file()
        .set_permissions(fs::Permissions::from_mode(0o600))?;
    temp.write_all(encoded.as_bytes())?;
    temp.as_file().sync_all()?;
    ensure!(
        current()? == *revision,
        "{what} changed while saving. Reload and review your edits"
    );
    temp.persist(path)?;
    fs::File::open(parent)?.sync_all()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn saves_only_over_the_revision_it_read() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("nested/things.json");
        assert_eq!(read(&path, 1024, "Things").unwrap(), None);
        save(&path, &None, "one\n", "Things").unwrap();
        assert_eq!(
            fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            0o600
        );
        let revision = read(&path, 1024, "Things").unwrap();
        assert_eq!(revision.as_deref(), Some("one\n"));
        fs::write(&path, "edited elsewhere\n").unwrap();
        let error = save(&path, &revision, "two\n", "Things").unwrap_err();
        assert!(error.to_string().contains("changed outside Vaultbox"));
        assert_eq!(fs::read_to_string(&path).unwrap(), "edited elsewhere\n");
        assert!(
            read(&path, 4, "Things")
                .unwrap_err()
                .to_string()
                .contains("exceeds")
        );
        let link = dir.path().join("link.json");
        std::os::unix::fs::symlink(&path, &link).unwrap();
        assert!(save(&link, &None, "x", "Things").is_err());
    }
}
