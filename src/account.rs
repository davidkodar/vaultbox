//! Staged OAuth renewal with option-preserving, conflict-checked replacement.
use anyhow::{Context, Result, ensure};
use std::{collections::BTreeMap, fs, path::Path};
use zeroize::Zeroizing;
fn bounds(text: &str, name: &str) -> Result<(usize, usize)> {
    crate::rclone_document::Document::parse(text)?.bounds(name)
}
fn values(text: &str) -> Result<BTreeMap<&str, &str>> {
    let document = crate::rclone_document::Document::parse(text)?;
    ensure!(document.sections.len() == 1, "Expected exactly one account");
    Ok(document.sections.values().next().unwrap().clone())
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
    let text = crate::rclone_document::read(target)?.context("Missing account configuration")?;
    ensure!(
        !text.contains("RCLONE_ENCRYPT_V"),
        "Provider types cannot be inspected in an encrypted rclone configuration"
    );
    let document = crate::rclone_document::Document::parse(&text)?;
    let mut types = BTreeMap::new();
    for (name, values) in &document.sections {
        if let Some(kind) = values.get("type") {
            ensure!(
                !kind.is_empty() && kind.chars().all(|c| c.is_ascii_alphanumeric() || c == '_'),
                "Invalid provider type"
            );
            types.insert(name.to_string(), kind.to_string());
        }
    }
    Ok(types)
}

pub fn stage(target: &Path, name: &str) -> Result<(Zeroizing<String>, Zeroizing<String>)> {
    ensure!(
        fs::symlink_metadata(target)?.is_file(),
        "Account configuration must be a regular file, not a symlink"
    );
    let original =
        crate::rclone_document::read(target)?.context("Missing account configuration")?;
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
    let staged = crate::rclone_document::read(stage)?.context("Missing staged configuration")?;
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
    let current = crate::rclone_document::read(target)?.context("Missing account configuration")?;
    ensure!(
        current.as_str() == original,
        "Rclone configuration changed during sign-in. Nothing was saved; restart renewal"
    );
    let mut replacement = Zeroizing::new(String::new());
    replacement.push_str(&original[..a]);
    replacement.push_str(&staged);
    replacement.push('\n');
    replacement.push_str(&original[b..]);
    crate::rclone_document::replace(target, Some(original), &replacement)?;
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
