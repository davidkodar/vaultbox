//! Local preflight shared by backup callers. Does not contact the repository.
use anyhow::{Result, bail};
use std::{
    fs,
    io::Read,
    path::{Path, PathBuf},
};

pub fn validate(folders: &[PathBuf], excludes: &Path) -> Result<()> {
    let mut problems = Vec::new();
    if folders.is_empty() {
        problems.push("Select at least one source folder".to_owned());
    }
    for folder in folders {
        let result = (|| -> Result<()> {
            anyhow::ensure!(folder.is_absolute(), "use an absolute folder path");
            let metadata = fs::metadata(folder)?;
            anyhow::ensure!(metadata.is_dir(), "this path is not a folder");
            // Opening and advancing the directory iterator catches access errors
            // without scanning a large tree. Empty folders remain valid.
            if let Some(entry) = fs::read_dir(folder)?.next() {
                entry?;
            }
            Ok(())
        })();
        if let Err(error) = result {
            problems.push(format!("Source {}: {error}", folder.display()));
        }
    }
    let result = (|| -> Result<()> {
        anyhow::ensure!(
            fs::metadata(excludes)?.is_file(),
            "this path is not a regular file"
        );
        let mut file = fs::File::open(excludes)?;
        // Probe readability without loading arbitrary-sized exclusion files.
        let _bytes_read = file.read(&mut [0u8; 1])?; // Both EOF and one byte are valid.
        Ok(())
    })();
    if let Err(error) = result {
        problems.push(format!("Exclusions {}: {error}", excludes.display()));
    }
    if !problems.is_empty() {
        bail!(
            "Backup source check failed. Restic has not started.\n{}",
            problems.join("\n")
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn reports_all_missing_and_invalid_paths_together() {
        let d = tempfile::tempdir().unwrap();
        let file = d.path().join("a file");
        fs::write(&file, "data").unwrap();
        let missing = d.path().join("missing folder");
        let excludes = d.path().join("missing exclusions");
        let error = validate(
            &[file.clone(), missing.clone(), "relative".into()],
            &excludes,
        )
        .unwrap_err()
        .to_string();
        for path in [&file, &missing, &excludes] {
            assert!(error.contains(path.to_str().unwrap()));
        }
        assert!(error.contains("not a folder"));
        assert!(error.contains("absolute folder path"));
        assert!(error.contains("Restic has not started"));
    }
    #[test]
    fn empty_folders_and_readable_symlinks_are_valid_but_broken_links_are_not() {
        let d = tempfile::tempdir().unwrap();
        let source = d.path().join("source");
        fs::create_dir(&source).unwrap();
        let link = d.path().join("linked source");
        std::os::unix::fs::symlink(&source, &link).unwrap();
        let excludes = d.path().join("excludes");
        fs::write(&excludes, "").unwrap();
        validate(std::slice::from_ref(&link), &excludes).unwrap();
        fs::remove_dir(source).unwrap();
        assert!(validate(&[link], &excludes).is_err());
        assert!(validate(&[], &excludes).is_err());
    }
    #[test]
    fn directory_cannot_be_used_as_exclusions() {
        let d = tempfile::tempdir().unwrap();
        let error = validate(&[d.path().into()], d.path())
            .unwrap_err()
            .to_string();
        assert!(error.contains("Exclusions"));
        assert!(error.contains("not a regular file"));
    }
    #[test]
    fn inaccessible_folder_and_exclusions_are_reported() {
        use std::os::unix::fs::PermissionsExt;
        let d = tempfile::tempdir().unwrap();
        let source = d.path().join("source");
        fs::create_dir(&source).unwrap();
        let excludes = d.path().join("excludes");
        fs::write(&excludes, "").unwrap();
        fs::set_permissions(&source, fs::Permissions::from_mode(0o000)).unwrap();
        fs::set_permissions(&excludes, fs::Permissions::from_mode(0o000)).unwrap();
        let result = validate(std::slice::from_ref(&source), &excludes);
        fs::set_permissions(&source, fs::Permissions::from_mode(0o700)).unwrap();
        fs::set_permissions(&excludes, fs::Permissions::from_mode(0o600)).unwrap();
        // Root can read mode-000 files; test the effective access, not mode bits.
        if unsafe { libc::geteuid() } != 0 {
            let error = result.unwrap_err().to_string();
            assert!(error.contains("Source"));
            assert!(error.contains("Exclusions"));
        }
    }
}
