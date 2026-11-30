//! Local preflight shared by backup callers. Does not contact the repository.
use anyhow::{Result, bail};
use std::{
    fs,
    io::Read,
    path::{Path, PathBuf},
};

/// A preview only: callers must obtain explicit consent before replacing paths.
#[derive(Clone, Debug)]
pub struct LinkReview {
    pub folders: Vec<PathBuf>,
    pub replacements: Vec<(PathBuf, PathBuf)>,
}

pub fn review_links(folders: &[PathBuf]) -> Result<LinkReview> {
    anyhow::ensure!(!folders.is_empty(), "Select at least one source folder");
    let mut review = LinkReview {
        folders: Vec::new(),
        replacements: Vec::new(),
    };
    for folder in folders {
        anyhow::ensure!(folder.is_absolute(), "Use an absolute source folder path");
        let selected: PathBuf = folder.components().collect();
        let metadata = fs::symlink_metadata(&selected)
            .map_err(|error| anyhow::anyhow!("Source {}: {error}", folder.display()))?;
        let target = if metadata.file_type().is_symlink() {
            let target = fs::canonicalize(&selected)
                .map_err(|error| anyhow::anyhow!("Cannot resolve {}: {error}", folder.display()))?;
            review.replacements.push((folder.clone(), target.clone()));
            target
        } else {
            folder.clone()
        };
        anyhow::ensure!(
            fs::metadata(&target)?.is_dir(),
            "Source {} is not a folder",
            target.display()
        );
        if let Some(entry) = fs::read_dir(&target)?.next() {
            entry?;
        }
        review.folders.push(target);
    }
    Ok(review)
}

pub fn validate(folders: &[PathBuf], excludes: &Path) -> Result<()> {
    let mut problems = Vec::new();
    if folders.is_empty() {
        problems.push("Select at least one source folder".to_owned());
    }
    for folder in folders {
        let result = (|| -> Result<()> {
            anyhow::ensure!(folder.is_absolute(), "use an absolute folder path");
            // Strip trailing separators and `.` before lstat: those spellings
            // otherwise follow a final symlink and hide the selection mistake.
            let selected: PathBuf = folder.components().collect();
            let metadata = fs::symlink_metadata(&selected)?;
            anyhow::ensure!(
                !metadata.file_type().is_symlink(),
                "this selected folder is a symbolic link. Restic would save the link, not the files it points to. Select the real target folder instead, then review and save the backup plan"
            );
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
    fn link_review_resolves_relative_chains_without_rewriting_normal_folders() {
        let d = tempfile::tempdir().unwrap();
        let target = d.path().join("actual folder ");
        fs::create_dir(&target).unwrap();
        let link = d.path().join("link");
        std::os::unix::fs::symlink("actual folder ", &link).unwrap();
        let chain = d.path().join("chain");
        std::os::unix::fs::symlink("link", &chain).unwrap();
        let original = vec![chain.join("."), target.clone()];
        let review = review_links(&original).unwrap();
        assert_eq!(review.folders, vec![target.clone(), target.clone()]);
        assert_eq!(review.replacements, vec![(chain.join("."), target)]);
        assert_eq!(original[0], chain.join("."));
        assert!(fs::symlink_metadata(link).unwrap().file_type().is_symlink());
    }
    #[test]
    fn link_review_rejects_broken_looping_and_non_directory_targets() {
        let d = tempfile::tempdir().unwrap();
        fs::write(d.path().join("file"), "data").unwrap();
        for (name, target) in [
            ("broken", "missing"),
            ("loop", "loop"),
            ("file-link", "file"),
        ] {
            let link = d.path().join(name);
            std::os::unix::fs::symlink(target, &link).unwrap();
            assert!(review_links(&[link]).is_err());
        }
        assert!(review_links(&[]).is_err());
        assert!(review_links(&["relative".into()]).is_err());
    }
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
    fn selected_symlinks_are_rejected_including_directory_spellings() {
        let d = tempfile::tempdir().unwrap();
        let source = d.path().join("source");
        fs::create_dir(&source).unwrap();
        let link = d.path().join("linked source");
        std::os::unix::fs::symlink(&source, &link).unwrap();
        let excludes = d.path().join("excludes");
        fs::write(&excludes, "").unwrap();
        validate(std::slice::from_ref(&source), &excludes).unwrap();
        for selected in [link.clone(), link.join(""), link.join(".")] {
            let error = validate(&[selected], &excludes).unwrap_err().to_string();
            assert!(error.contains("symbolic link"));
            assert!(error.contains("Select the real target folder"));
            assert!(error.contains("Restic has not started"));
        }
        fs::remove_dir(source).unwrap();
        assert!(validate(&[link], &excludes).is_err());
        assert!(validate(&[], &excludes).is_err());
    }
    #[test]
    fn links_inside_a_selected_directory_do_not_reject_the_directory() {
        let d = tempfile::tempdir().unwrap();
        let source = d.path().join("source");
        fs::create_dir(&source).unwrap();
        std::os::unix::fs::symlink("missing target", source.join("nested link")).unwrap();
        let excludes = d.path().join("excludes");
        fs::write(&excludes, "").unwrap();
        validate(&[source], &excludes).unwrap();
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
