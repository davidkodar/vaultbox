//! Discover durable receipts independently of retained jobs; reviewed local-only cleanup.
use super::*;

#[derive(Clone)]
pub struct CopySet {
    pub transaction: PathBuf,
    pub destination: PathBuf,
    pub files: usize,
    pub created: u64,
    pub disk_bytes: u64,
    pub complete: bool,
    pub undone: bool,
    pub deleting: bool,
    pub receipt_hash: String,
}
#[derive(Default)]
pub struct Inventory {
    pub copies: Vec<CopySet>,
    pub notices: Vec<String>,
}
fn root(home: &Path) -> PathBuf {
    home.join(".local/state/vaultbox/recovery-undo")
}

pub(super) struct RecoveryLock(File);

impl Drop for RecoveryLock {
    fn drop(&mut self) {
        // Closing our descriptor alone can leave a flock held by a concurrently
        // forked child until it execs. Release the shared open-file-description
        // lock explicitly once the protected operation has finished.
        unsafe { libc::flock(self.0.as_raw_fd(), libc::LOCK_UN) };
    }
}

pub(super) fn lock(home: &Path) -> Result<RecoveryLock> {
    let home_dir = Dir::absolute(home)?;
    let (parent, leaf) =
        home_dir.parent(Path::new(".local/state/vaultbox/recovery-undo/.lock"), true)?;
    let n = name(&leaf)?;
    let fd = unsafe {
        libc::openat(
            parent.0.as_raw_fd(),
            n.as_ptr(),
            libc::O_RDWR | libc::O_CREAT | libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_NONBLOCK,
            0o600,
        )
    };
    ensure!(fd >= 0, "Cannot open recovery coordination lock");
    let file = unsafe { File::from_raw_fd(fd) };
    ensure!(
        file.metadata()?.is_file(),
        "Recovery lock must be a regular file"
    );
    ensure!(
        unsafe { libc::flock(fd, libc::LOCK_EX | libc::LOCK_NB) } == 0,
        "Another apply, undo or cleanup is running. Wait for it to finish"
    );
    Ok(RecoveryLock(file))
}
fn read(home: &Path, transaction: &Path) -> Result<(Dir, Receipt, String, bool)> {
    ensure!(
        transaction.parent() == Some(root(home).as_path()),
        "Choose a local recovery receipt for this home"
    );
    let dir = Dir::absolute(transaction)?;
    let mut bytes = Vec::new();
    dir.file(Path::new("manifest.json"), false)?
        .take(MAX_MANIFEST + 1)
        .read_to_end(&mut bytes)?;
    ensure!(
        bytes.len() as u64 <= MAX_MANIFEST,
        "Recovery receipt is too large"
    );
    let receipt: Receipt = serde_json::from_slice(&bytes)?;
    ensure!(receipt.version == 1, "Unknown recovery receipt version");
    validate(&receipt.plan, home)?;
    let cleanup = root(home).join(format!(".cleanup-{}", receipt.plan.id));
    let deleting = transaction == cleanup;
    ensure!(
        transaction == receipt.plan.transaction() || deleting,
        "Recovery receipt does not match this folder"
    );
    Ok((
        dir,
        receipt,
        format!("{:x}", Sha256::digest(bytes)),
        deleting,
    ))
}
type CopyGroups = Vec<(PathBuf, Vec<PathBuf>)>;
// Accept only our own regular copy files. Never traverse arbitrary trees or links.
fn contents(dir: &Dir, receipt: &Receipt, cancel: &AtomicBool) -> Result<(CopyGroups, u64)> {
    let mut groups = vec![];
    let mut bytes = 0u64;
    for leaf in dir.list()? {
        cancelled(cancel)?;
        if leaf == Path::new("incoming") || leaf == Path::new("previous") {
            let child = dir.child(&leaf, false)?;
            let files = child.list()?;
            for file in &files {
                let index = file
                    .to_str()
                    .and_then(|s| s.parse::<usize>().ok())
                    .context("Unexpected undo-copy filename; cleanup refused")?;
                ensure!(
                    receipt.plan.entries.get(index).is_some_and(|e| e.selected),
                    "Unknown undo-copy slot; cleanup refused"
                );
                let meta = child.file(file, false)?.metadata()?;
                bytes = bytes.saturating_add(meta.blocks().saturating_mul(512));
            }
            groups.push((leaf, files));
        } else {
            ensure!(
                leaf == Path::new("manifest.json")
                    || leaf.to_string_lossy().starts_with("manifest-"),
                "Unexpected recovery file; cleanup refused"
            );
            bytes = bytes.saturating_add(
                dir.file(&leaf, false)?
                    .metadata()?
                    .blocks()
                    .saturating_mul(512),
            );
        }
    }
    Ok((groups, bytes))
}
pub fn scan(home: &Path, cancel: &AtomicBool) -> Result<Inventory> {
    if !root(home).try_exists()? {
        return Ok(Inventory::default());
    }
    let base = Dir::absolute(&root(home))?;
    let mut result = Inventory::default();
    for leaf in base.list()? {
        cancelled(cancel)?;
        if leaf == Path::new(".lock") {
            continue;
        }
        let path = root(home).join(leaf);
        let entry = (|| -> Result<CopySet> {
            let (dir, receipt, receipt_hash, deleting) = read(home, &path)?;
            let (_, disk_bytes) = contents(&dir, &receipt, cancel)?;
            Ok(CopySet {
                transaction: path.clone(),
                destination: home.join(&receipt.plan.destination),
                files: receipt.plan.selected(),
                created: receipt
                    .plan
                    .id
                    .split('-')
                    .next()
                    .and_then(|s| s.parse::<u128>().ok())
                    .map(|n| (n / 1_000_000_000) as u64)
                    .unwrap_or(0),
                disk_bytes,
                complete: receipt.complete,
                undone: receipt.undone,
                deleting,
                receipt_hash,
            })
        })();
        match entry {
            Ok(entry) => result.copies.push(entry),
            Err(e) => result.notices.push(format!(
                "{}: {e:#}. Left untouched; inspect this folder manually if needed.",
                path.display()
            )),
        }
    }
    result.copies.reverse();
    Ok(result)
}
pub fn cleanup(
    home: &Path,
    transaction: &Path,
    expected_hash: &str,
    cancel: &AtomicBool,
) -> Result<()> {
    let _lock = lock(home)?;
    let (dir, receipt, hash, deleting) = read(home, transaction)?;
    ensure!(
        hash == expected_hash,
        "The recovery receipt changed after review. Refresh Recovery copies before deleting"
    );
    let (groups, _) = contents(&dir, &receipt, cancel)?;
    cancelled(cancel)?;
    let base = Dir::absolute(&root(home))?;
    let quarantine = format!(".cleanup-{}", receipt.plan.id);
    if !deleting {
        let source = name(
            transaction
                .file_name()
                .context("Missing recovery identifier")?
                .as_ref(),
        )?;
        let target = name(Path::new(&quarantine))?;
        ensure!(
            unsafe {
                libc::renameat2(
                    base.0.as_raw_fd(),
                    source.as_ptr(),
                    base.0.as_raw_fd(),
                    target.as_ptr(),
                    libc::RENAME_NOREPLACE,
                )
            } == 0,
            "Cannot mark recovery copies for deletion"
        );
        base.0.sync_all()?;
    }
    // The manifest remains until all copies are deleted. Interrupted cleanup is discoverable.
    for (group, files) in groups {
        let child = dir.child(&group, false)?;
        for file in files {
            cancelled(cancel)?;
            child.remove(&file)?;
        }
        rmdir(&dir, &group)?;
    }
    for leaf in dir.list()? {
        if leaf != Path::new("manifest.json") {
            cancelled(cancel)?;
            ensure!(
                leaf.to_string_lossy().starts_with("manifest-"),
                "Unexpected file appeared during cleanup; remaining files were kept"
            );
            dir.file(&leaf, false)?;
            dir.remove(&leaf)?;
        }
    }
    cancelled(cancel)?;
    dir.remove(Path::new("manifest.json"))?;
    rmdir(&base, Path::new(&quarantine))?;
    Ok(())
}
fn rmdir(parent: &Dir, leaf: &Path) -> Result<()> {
    let n = name(leaf)?;
    ensure!(
        unsafe { libc::unlinkat(parent.0.as_raw_fd(), n.as_ptr(), libc::AT_REMOVEDIR) } == 0,
        "Could not remove empty recovery directory: {}",
        std::io::Error::last_os_error()
    );
    parent.0.sync_all()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finished_operation_releases_lock_even_while_forked_child_retains_descriptor() {
        let home = tempfile::tempdir().unwrap();
        let held = lock(home.path()).unwrap();
        // A concurrent Command spawn can inherit descriptors until exec closes
        // CLOEXEC files. The child uses only async-signal-safe libc calls.
        let pid = unsafe { libc::fork() };
        assert!(pid >= 0);
        if pid == 0 {
            unsafe {
                libc::raise(libc::SIGSTOP);
                libc::_exit(0);
            }
        }
        let mut status = 0;
        let waited = unsafe { libc::waitpid(pid, &mut status, libc::WUNTRACED) };
        drop(held);
        let reacquired = lock(home.path());
        unsafe {
            libc::kill(pid, libc::SIGCONT);
            libc::waitpid(pid, &mut status, 0);
        }
        assert_eq!(waited, pid);
        assert!(
            reacquired.is_ok(),
            "A completed operation left its lock held"
        );
    }
    #[test]
    fn quarantined_cleanup_can_resume_and_concurrent_mutations_are_blocked() {
        let t = tempfile::tempdir().unwrap();
        let home = t.path().join("home");
        let source = t.path().join("source");
        fs::create_dir_all(&home).unwrap();
        fs::create_dir_all(&source).unwrap();
        fs::write(source.join("file"), "data").unwrap();
        let cancel = AtomicBool::new(false);
        let plan = compare(&source, &home, Path::new("Documents"), false, &cancel).unwrap();
        apply(&plan, &home, &cancel, |_| {}).unwrap();
        let item = scan(&home, &cancel).unwrap().copies.remove(0);
        let held = lock(&home).unwrap();
        assert!(cleanup(&home, &item.transaction, &item.receipt_hash, &cancel).is_err());
        assert!(undo(&item.transaction, &home, &cancel, |_| {}).is_err());
        drop(held);
        let quarantine = root(&home).join(format!(".cleanup-{}", plan.id));
        fs::rename(&item.transaction, &quarantine).unwrap();
        fs::remove_file(quarantine.join("incoming/0")).unwrap();
        let partial = scan(&home, &cancel).unwrap().copies.remove(0);
        assert!(partial.deleting);
        cancel.store(true, Ordering::Relaxed);
        assert!(cleanup(&home, &partial.transaction, &partial.receipt_hash, &cancel).is_err());
        assert!(quarantine.join("manifest.json").exists());
        cancel.store(false, Ordering::Relaxed);
        cleanup(&home, &partial.transaction, &partial.receipt_hash, &cancel).unwrap();
        assert!(scan(&home, &cancel).unwrap().copies.is_empty());
        assert_eq!(
            fs::read_to_string(home.join("Documents/file")).unwrap(),
            "data"
        );
    }
    #[test]
    fn receipts_survive_history_and_cleanup_never_changes_live_files() {
        let t = tempfile::tempdir().unwrap();
        let home = t.path().join("home");
        let staged = t.path().join("staged");
        fs::create_dir_all(&home).unwrap();
        fs::create_dir_all(&staged).unwrap();
        fs::write(staged.join("file"), "recovered").unwrap();
        let cancel = AtomicBool::new(false);
        let plan = compare(&staged, &home, Path::new("Documents"), false, &cancel).unwrap();
        apply(&plan, &home, &cancel, |_| {}).unwrap();
        let item = scan(&home, &cancel).unwrap().copies.remove(0);
        assert!(item.disk_bytes > 0 && item.complete && !item.undone);
        assert!(cleanup(&home, &item.transaction, "stale", &cancel).is_err());
        let outside = t.path().join("outside");
        fs::write(&outside, "keep").unwrap();
        std::os::unix::fs::symlink(&outside, item.transaction.join("incoming/99")).unwrap();
        assert!(cleanup(&home, &item.transaction, &item.receipt_hash, &cancel).is_err());
        fs::remove_file(item.transaction.join("incoming/99")).unwrap();
        cleanup(&home, &item.transaction, &item.receipt_hash, &cancel).unwrap();
        assert!(scan(&home, &cancel).unwrap().copies.is_empty());
        assert_eq!(
            fs::read_to_string(home.join("Documents/file")).unwrap(),
            "recovered"
        );
        assert_eq!(fs::read_to_string(outside).unwrap(), "keep");
    }
}
