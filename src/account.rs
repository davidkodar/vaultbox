//! Staged OAuth renewal with option-preserving, conflict-checked replacement.
use anyhow::{Context, Result, ensure};
use std::{collections::BTreeMap, fs, io::Write, os::unix::fs::PermissionsExt, path::Path};
use zeroize::Zeroizing;
fn bounds(text: &str, name: &str) -> Result<(usize, usize)> {
    ensure!(crate::onboarding::valid_name(name), "Invalid account name");
    let header = format!("[{name}]");
    let mut offset = 0;
    let mut start = None;
    let mut end = text.len();
    for line in text.split_inclusive('\n') {
        let trimmed = line.trim();
        if trimmed.starts_with('[') {
            if trimmed == header {
                ensure!(start.is_none(), "Duplicate account sections");
                start = Some(offset);
            } else if start.is_some() && end == text.len() {
                end = offset;
            }
        }
        offset += line.len();
    }
    Ok((
        start.context("Account was not found in rclone configuration")?,
        end,
    ))
}
fn values(section: &str) -> Result<BTreeMap<String, String>> {
    let mut values = BTreeMap::new();
    for line in section
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with(['#', ';', '[']))
    {
        let (key, value) = line
            .split_once('=')
            .context("Unrecognized account configuration line")?;
        ensure!(
            values
                .insert(key.trim().into(), value.trim().into())
                .is_none(),
            "Duplicate account option"
        );
    }
    Ok(values)
}
pub fn renewal_supported(backend: &str) -> bool {
    matches!(backend, "drive" | "onedrive" | "dropbox")
}

/// Return provider types only; credential values never leave this inspection.
pub fn backend_types(target: &Path) -> Result<BTreeMap<String, String>> {
    ensure!(
        fs::symlink_metadata(target)?.is_file(),
        "Account configuration must be a regular file, not a symlink"
    );
    let text = Zeroizing::new(fs::read_to_string(target)?);
    ensure!(
        !text.contains("RCLONE_ENCRYPT_V"),
        "Provider types cannot be inspected in an encrypted rclone configuration"
    );
    let mut types = BTreeMap::new();
    for line in text.lines().map(str::trim) {
        if let Some(name) = line.strip_prefix('[').and_then(|s| s.strip_suffix(']')) {
            let (a, b) = bounds(&text, name)?;
            let mut kind = None;
            for raw in text[a..b].lines().map(str::trim) {
                if raw.starts_with(['#', ';']) {
                    continue;
                }
                if let Some((key, value)) = raw.split_once('=')
                    && key.trim() == "type"
                {
                    ensure!(kind.is_none(), "Duplicate provider type");
                    kind = Some(value.trim());
                }
            }
            if let Some(kind) = kind {
                ensure!(
                    !kind.is_empty() && kind.chars().all(|c| c.is_ascii_alphanumeric() || c == '_'),
                    "Invalid provider type"
                );
                types.insert(name.into(), kind.into());
            }
        }
    }
    Ok(types)
}

pub fn stage(target: &Path, name: &str) -> Result<(Zeroizing<String>, Zeroizing<String>)> {
    ensure!(
        fs::symlink_metadata(target)?.is_file(),
        "Account configuration must be a regular file, not a symlink"
    );
    let original = Zeroizing::new(fs::read_to_string(target)?);
    ensure!(
        !original.contains("RCLONE_ENCRYPT_V"),
        "Renewal of encrypted rclone configurations is not supported; use rclone directly"
    );
    let (start, end) = bounds(&original, name)?;
    let section = Zeroizing::new(original[start..end].to_string());
    let values = values(&section)?;
    ensure!(
        values
            .get("type")
            .is_some_and(|kind| renewal_supported(kind)),
        "Guided renewal currently supports Google Drive, OneDrive and Dropbox OAuth accounts"
    );
    Ok((original, section))
}
pub fn save(stage: &Path, target: &Path, name: &str, original: &str) -> Result<()> {
    let staged = Zeroizing::new(fs::read_to_string(stage)?);
    let (a, b) = bounds(original, name)?;
    let (c, d) = bounds(&staged, name)?;
    ensure!(
        c == 0 && d == staged.len(),
        "Renewal must contain only the selected account"
    );
    let mut before = values(&original[a..b])?;
    let mut after = values(&staged[c..d])?;
    before.remove("token");
    let token = after
        .remove("token")
        .context("Renewed account has no OAuth token")?;
    ensure!(
        !token.is_empty(),
        "Renewed account has an empty OAuth token"
    );
    ensure!(
        before == after,
        "Provider options changed during sign-in. Nothing was saved; renew the same account and drive"
    );
    ensure!(
        fs::symlink_metadata(target)?.is_file(),
        "Account configuration is no longer a regular file"
    );
    let current = Zeroizing::new(fs::read_to_string(target)?);
    ensure!(
        current.as_str() == original,
        "Rclone configuration changed during sign-in. Nothing was saved; restart renewal"
    );
    let parent = target.parent().context("Missing configuration directory")?;
    let mut temp = tempfile::NamedTempFile::new_in(parent)?;
    temp.as_file()
        .set_permissions(fs::Permissions::from_mode(0o600))?;
    temp.write_all(&original.as_bytes()[..a])?;
    temp.write_all(staged.as_bytes())?;
    temp.write_all(b"\n")?;
    temp.write_all(&original.as_bytes()[b..])?;
    temp.as_file().sync_all()?;
    ensure!(
        Zeroizing::new(fs::read_to_string(target)?).as_str() == original,
        "Configuration changed while saving"
    );
    temp.persist(target)?;
    fs::File::open(parent)?.sync_all()?;
    Ok(())
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn capabilities_return_only_types_and_reject_ambiguous_config() {
        let d = tempfile::tempdir().unwrap();
        let path = d.path().join("rclone.conf");
        fs::write(&path, "[cloud]\ntype = drive\ntoken = private-secret\n[box]\ntype = sftp\npass = another-secret\n").unwrap();
        let types = backend_types(&path).unwrap();
        assert_eq!(types.len(), 2);
        assert_eq!(types["cloud"], "drive");
        assert_eq!(types["box"], "sftp");
        assert!(renewal_supported(&types["cloud"]));
        assert!(!renewal_supported(&types["box"]));
        for malformed in [
            "[cloud]\ntype=drive\ntype=sftp\n",
            "[cloud]\ntype=drive\n[cloud]\ntype=sftp\n",
            "RCLONE_ENCRYPT_V0:",
        ] {
            fs::write(&path, malformed).unwrap();
            assert!(backend_types(&path).is_err());
        }
    }
    #[test]
    fn renewal_preserves_other_accounts_and_refuses_identity_changes_and_conflicts() {
        let d = tempfile::tempdir().unwrap();
        let target = d.path().join("config");
        let staged = d.path().join("stage");
        let original = "[other]\ntype = local\n\n[cloud]\ntype = drive\nroot_folder_id = unchanged\ntoken = old\n\n[crypt]\ntype = crypt\nremote = cloud:vault\n";
        fs::write(&target, original).unwrap();
        let (baseline, section) = stage(&target, "cloud").unwrap();
        fs::write(&staged, section.replace("token = old", "token = new")).unwrap();
        save(&staged, &target, "cloud", &baseline).unwrap();
        let saved = fs::read_to_string(&target).unwrap();
        assert!(saved.contains("token = new"));
        assert!(saved.starts_with("[other]\ntype = local\n"));
        assert!(saved.ends_with("remote = cloud:vault\n"));
        assert!(save(&staged, &target, "cloud", &baseline).is_err());
        fs::write(&target, original).unwrap();
        fs::write(&staged, section.replace("unchanged", "different")).unwrap();
        assert!(save(&staged, &target, "cloud", &baseline).is_err());
        assert_eq!(fs::read_to_string(&target).unwrap(), original);
    }
}
