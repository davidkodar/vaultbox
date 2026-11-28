//! Reviewed local recovery with durable undo copies. No remote storage or package execution.
use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    ffi::CString,
    fs::{self, File},
    io::{Read, Seek, SeekFrom, Write},
    os::{
        fd::{AsRawFd, FromRawFd},
        unix::{ffi::OsStrExt, fs::MetadataExt},
    },
    path::{Component, Path, PathBuf},
    sync::atomic::{AtomicBool, Ordering},
};

pub mod catalog;
pub mod management;

const MAX_FILES: usize = 20_000;
const MAX_MANIFEST: u64 = 16 * 1024 * 1024;
fn cancelled(cancel: &AtomicBool) -> Result<()> {
    ensure!(
        !cancel.load(Ordering::Relaxed),
        "Recovery stopped; any completed changes retain their undo copies"
    );
    Ok(())
}
fn name(path: &Path) -> Result<CString> {
    Ok(CString::new(path.as_os_str().as_bytes())?)
}
fn relative(path: &Path) -> Result<()> {
    ensure!(
        !path.as_os_str().is_empty()
            && path.components().all(|c| matches!(c, Component::Normal(_))),
        "Use a specific relative path without '..'"
    );
    Ok(())
}
struct Dir(File);
impl Dir {
    fn absolute(path: &Path) -> Result<Self> {
        ensure!(path.is_absolute(), "Expected an absolute folder");
        let mut dir = Self(File::open("/")?);
        for part in path.components() {
            match part {
                Component::RootDir => {}
                Component::Normal(p) => dir = dir.child(Path::new(p), false)?,
                _ => bail!("Ambiguous folder path"),
            }
        }
        Ok(dir)
    }
    fn child(&self, path: &Path, create: bool) -> Result<Self> {
        relative(path)?;
        let n = name(path)?;
        if create {
            let result = unsafe { libc::mkdirat(self.0.as_raw_fd(), n.as_ptr(), 0o700) };
            if result != 0
                && std::io::Error::last_os_error().kind() != std::io::ErrorKind::AlreadyExists
            {
                return Err(std::io::Error::last_os_error().into());
            }
            self.0.sync_all()?;
        }
        let fd = unsafe {
            libc::openat(
                self.0.as_raw_fd(),
                n.as_ptr(),
                libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
            )
        };
        ensure!(
            fd >= 0,
            "Cannot open folder {} safely: {}",
            path.display(),
            std::io::Error::last_os_error()
        );
        Ok(Self(unsafe { File::from_raw_fd(fd) }))
    }
    fn parent(&self, path: &Path, create: bool) -> Result<(Self, PathBuf)> {
        relative(path)?;
        let mut dir = Self(self.0.try_clone()?);
        let parts: Vec<_> = path.components().collect();
        for part in &parts[..parts.len() - 1] {
            dir = dir.child(Path::new(part.as_os_str()), create)?;
        }
        Ok((dir, PathBuf::from(parts.last().unwrap().as_os_str())))
    }
    fn file(&self, leaf: &Path, create: bool) -> Result<File> {
        relative(leaf)?;
        let n = name(leaf)?;
        let flags = if create {
            libc::O_RDWR | libc::O_CREAT | libc::O_EXCL
        } else {
            libc::O_RDONLY
        };
        let fd = unsafe {
            libc::openat(
                self.0.as_raw_fd(),
                n.as_ptr(),
                flags | libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC,
                0o600,
            )
        };
        if fd < 0 {
            return Err(std::io::Error::last_os_error().into());
        }
        let f = unsafe { File::from_raw_fd(fd) };
        ensure!(
            f.metadata()?.is_file(),
            "Only regular files can be recovered"
        );
        Ok(f)
    }
    fn list(&self) -> Result<Vec<PathBuf>> {
        let mut paths = fs::read_dir(format!("/proc/self/fd/{}", self.0.as_raw_fd()))?
            .take(MAX_FILES + 1)
            .map(|e| e.map(|e| PathBuf::from(e.file_name())))
            .collect::<std::io::Result<Vec<_>>>()?;
        ensure!(
            paths.len() <= MAX_FILES,
            "Too many directory entries; choose a smaller component"
        );
        paths.sort();
        Ok(paths)
    }
    fn remove(&self, leaf: &Path) -> Result<()> {
        let n = name(leaf)?;
        ensure!(
            unsafe { libc::unlinkat(self.0.as_raw_fd(), n.as_ptr(), 0) } == 0,
            "Cannot remove file: {}",
            std::io::Error::last_os_error()
        );
        self.0.sync_all()?;
        Ok(())
    }
}
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct Stamp {
    pub bytes: u64,
    pub sha256: String,
    pub mode: u32,
}
fn stamp(mut file: File, cancel: &AtomicBool) -> Result<Stamp> {
    let before = file.metadata()?;
    ensure!(before.is_file(), "Only regular files are supported");
    file.seek(SeekFrom::Start(0))?;
    let mut hash = Sha256::new();
    let mut buf = [0; 128 * 1024];
    loop {
        cancelled(cancel)?;
        let n = file.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hash.update(&buf[..n]);
    }
    let after = file.metadata()?;
    ensure!(
        (
            before.len(),
            before.mtime(),
            before.mtime_nsec(),
            before.ctime(),
            before.ctime_nsec()
        ) == (
            after.len(),
            after.mtime(),
            after.mtime_nsec(),
            after.ctime(),
            after.ctime_nsec()
        ),
        "A file changed while it was being read; close the app and compare again"
    );
    Ok(Stamp {
        bytes: after.len(),
        sha256: format!("{:x}", hash.finalize()),
        mode: after.mode() & 0o777,
    })
}
fn current(root: &Dir, path: &Path, cancel: &AtomicBool) -> Result<Option<Stamp>> {
    // Missing ancestors are absent; existing symlinks or non-directories fail closed.
    relative(path)?;
    let mut dir = Dir(root.0.try_clone()?);
    let parts: Vec<_> = path.components().collect();
    for part in &parts[..parts.len() - 1] {
        let p = Path::new(part.as_os_str());
        let n = name(p)?;
        let mut st: libc::stat = unsafe { std::mem::zeroed() };
        if unsafe {
            libc::fstatat(
                dir.0.as_raw_fd(),
                n.as_ptr(),
                &mut st,
                libc::AT_SYMLINK_NOFOLLOW,
            )
        } != 0
        {
            let error = std::io::Error::last_os_error();
            if error.kind() == std::io::ErrorKind::NotFound {
                return Ok(None);
            }
            return Err(error.into());
        }
        dir = dir.child(p, false)?;
    }
    let leaf = Path::new(parts.last().unwrap().as_os_str());
    match dir.file(leaf, false) {
        Ok(file) => Ok(Some(stamp(file, cancel)?)),
        Err(e)
            if e.downcast_ref::<std::io::Error>()
                .is_some_and(|e| e.kind() == std::io::ErrorKind::NotFound) =>
        {
            Ok(None)
        }
        Err(e) => Err(e).context(
            "A destination is a link, special file or inaccessible; it will not be overwritten",
        ),
    }
}
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct Entry {
    pub path: PathBuf,
    pub source: Stamp,
    pub before: Option<Stamp>,
    selected: bool,
}
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct Plan {
    pub id: String,
    pub home: PathBuf,
    pub source: PathBuf,
    pub destination: PathBuf, // relative to current home
    entries: Vec<Entry>,
    #[serde(default, skip_serializing)]
    summary_files: usize,
    pub warnings: Vec<String>,
    pub firefox: bool,
}
impl Plan {
    pub fn transaction(&self) -> PathBuf {
        self.home
            .join(".local/state/vaultbox/recovery-undo")
            .join(&self.id)
    }
    pub fn selected(&self) -> usize {
        self.entries.iter().filter(|e| e.selected).count()
    }
    pub fn entries(&self) -> &[Entry] {
        &self.entries
    }
    pub fn select(&mut self, index: usize, selected: bool) {
        if let Some(entry) = self.entries.get_mut(index) {
            entry.selected = selected && !entry.same_contents();
        }
    }
    pub fn select_missing(&mut self) {
        for entry in &mut self.entries {
            entry.selected = entry.before.is_none();
        }
    }
    pub fn summary(&self) -> Summary {
        Summary {
            id: self.id.clone(),
            home: self.home.clone(),
            source: self.source.clone(),
            destination: self.destination.clone(),
            files: if self.entries.is_empty() {
                self.summary_files
            } else {
                self.selected()
            },
            firefox: self.firefox,
        }
    }
}
impl Entry {
    pub fn selected(&self) -> bool {
        self.selected
    }
    pub fn same_contents(&self) -> bool {
        self.before
            .as_ref()
            .is_some_and(|b| b.sha256 == self.source.sha256 && b.bytes == self.source.bytes)
    }
}
/// Display and receipt reference only; never accepted by apply().
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct Summary {
    pub id: String,
    pub home: PathBuf,
    pub source: PathBuf,
    pub destination: PathBuf,
    pub files: usize,
    pub firefox: bool,
}
impl Summary {
    pub fn transaction(&self) -> PathBuf {
        self.home
            .join(".local/state/vaultbox/recovery-undo")
            .join(&self.id)
    }
}

fn walk(
    dir: &Dir,
    prefix: &Path,
    paths: &mut Vec<PathBuf>,
    warnings: &mut Vec<String>,
    cancel: &AtomicBool,
    depth: usize,
) -> Result<()> {
    ensure!(
        depth < 64,
        "Folder nesting is too deep; choose a smaller component"
    );
    for leaf in dir.list()? {
        cancelled(cancel)?;
        ensure!(
            paths.len() + warnings.len() < MAX_FILES,
            "This component exceeds 20,000 entries. Choose a smaller folder"
        );
        let path = prefix.join(&leaf);
        let n = name(&leaf)?;
        let mut st: libc::stat = unsafe { std::mem::zeroed() };
        ensure!(
            unsafe {
                libc::fstatat(
                    dir.0.as_raw_fd(),
                    n.as_ptr(),
                    &mut st,
                    libc::AT_SYMLINK_NOFOLLOW,
                )
            } == 0,
            "Cannot inspect {}",
            path.display()
        );
        match st.st_mode & libc::S_IFMT {
            libc::S_IFDIR => walk(
                &dir.child(&leaf, false)?,
                &path,
                paths,
                warnings,
                cancel,
                depth + 1,
            )?,
            libc::S_IFREG => paths.push(path),
            _ => warnings.push(format!("Skipped link or special file: {}", path.display())),
        }
    }
    Ok(())
}
pub fn compare(
    source: &Path,
    home: &Path,
    destination: &Path,
    firefox: bool,
    cancel: &AtomicBool,
) -> Result<Plan> {
    let single_file = fs::symlink_metadata(source)?.is_file();
    let destination = if destination == Path::new(".") && single_file {
        Path::new("")
    } else {
        destination
    };
    if !destination.as_os_str().is_empty() {
        relative(destination)?;
    }
    ensure!(
        single_file || !destination.as_os_str().is_empty(),
        "Choose a specific destination folder"
    );
    ensure!(
        !destination.starts_with(".local/state/vaultbox")
            && !destination.starts_with(".config/vaultbox"),
        "Vaultbox's own state cannot be replaced during recovery"
    );
    let source_root = if single_file {
        source.parent().context("Source has no parent")?
    } else {
        source
    };
    let src = Dir::absolute(source_root)
        .context("Cannot open the staged source without following links")?;
    let target = Dir::absolute(home)?;
    ensure!(
        (!source.starts_with(home.join(destination)) || single_file)
            && !home.join(destination).starts_with(source),
        "Source and destination must not overlap"
    );
    if firefox {
        ensure!(
            !home.join(destination).try_exists()?,
            "Firefox recovery must use a new profile folder"
        );
    }
    let mut paths = vec![];
    let mut warnings = vec![];
    if single_file {
        paths.push(PathBuf::from(
            source.file_name().context("Source has no filename")?,
        ));
    } else {
        walk(&src, Path::new(""), &mut paths, &mut warnings, cancel, 0)?;
    }
    let mut entries = vec![];
    for path in paths {
        ensure!(
            !reserved(home, &destination.join(&path)),
            "Vaultbox's own state cannot be replaced during recovery"
        );
        let (parent, leaf) = src.parent(&path, false)?;
        let source_stamp = stamp(parent.file(&leaf, false)?, cancel)?;
        let before = current(&target, &destination.join(&path), cancel)?;
        let selected = before.is_none();
        entries.push(Entry {
            path,
            source: source_stamp,
            before,
            selected,
        });
    }
    ensure!(
        !entries.is_empty(),
        "No regular files were found in this folder"
    );
    Ok(Plan {
        id: crate::jobs::id(),
        home: home.into(),
        source: source_root.into(),
        destination: destination.into(),
        entries,
        summary_files: 0,
        warnings,
        firefox,
    })
}
#[derive(Serialize, Deserialize)]
struct Receipt {
    version: u32,
    plan: Plan,
    complete: bool,
    undone: bool,
}
fn write_json(dir: &Dir, receipt: &Receipt) -> Result<()> {
    let leaf = PathBuf::from(format!("manifest-{}", crate::jobs::id()));
    let bytes = serde_json::to_vec_pretty(receipt)?;
    ensure!(
        bytes.len() as u64 <= MAX_MANIFEST,
        "Recovery receipt exceeds the safe size limit; choose fewer files"
    );
    let mut file = dir.file(&leaf, true)?;
    file.write_all(&bytes)?;
    file.sync_all()?;
    let a = name(&leaf)?;
    let b = name(Path::new("manifest.json"))?;
    ensure!(
        unsafe { libc::renameat(dir.0.as_raw_fd(), a.as_ptr(), dir.0.as_raw_fd(), b.as_ptr()) }
            == 0,
        "Cannot save recovery receipt"
    );
    dir.0.sync_all()?;
    Ok(())
}
fn copy_file(mut from: File, mut to: File, mode: u32, cancel: &AtomicBool) -> Result<()> {
    from.seek(SeekFrom::Start(0))?;
    let mut buf = [0; 128 * 1024];
    loop {
        cancelled(cancel)?;
        let n = from.read(&mut buf)?;
        if n == 0 {
            break;
        }
        to.write_all(&buf[..n])?;
    }
    ensure!(
        unsafe { libc::fchmod(to.as_raw_fd(), mode & 0o777) } == 0,
        "Cannot set recovered file permissions"
    );
    to.sync_all()?;
    Ok(())
}
fn installed(entry: &Entry) -> Stamp {
    let mut stamp = entry.source.clone();
    stamp.mode &= 0o700;
    stamp
}
fn publish(
    root: &Dir,
    path: &Path,
    from: File,
    expected: &Option<Stamp>,
    next: &Stamp,
    cancel: &AtomicBool,
) -> Result<()> {
    let (parent, leaf) = root.parent(path, true)?;
    let temp = PathBuf::from(format!(".vaultbox-recovery-{}", crate::jobs::id()));
    let result = (|| -> Result<()> {
        copy_file(from, parent.file(&temp, true)?, next.mode, cancel)?;
        ensure!(
            stamp(parent.file(&temp, false)?, cancel)? == *next,
            "Copied file failed verification"
        );
        ensure!(
            current(&parent, &leaf, cancel)? == *expected,
            "Destination changed after review: {}. Compare again",
            path.display()
        );
        cancelled(cancel)?;
        let a = name(&temp)?;
        let b = name(&leaf)?;
        let flags = if expected.is_none() {
            libc::RENAME_NOREPLACE
        } else {
            0
        };
        ensure!(
            unsafe {
                libc::renameat2(
                    parent.0.as_raw_fd(),
                    a.as_ptr(),
                    parent.0.as_raw_fd(),
                    b.as_ptr(),
                    flags,
                )
            } == 0,
            "Cannot publish recovered file: {}",
            std::io::Error::last_os_error()
        );
        parent.0.sync_all()?;
        Ok(())
    })();
    if result.is_err() {
        let _ = parent.remove(&temp);
    }
    result
}
fn reserved(home: &Path, target: &Path) -> bool {
    let path = home.join(target);
    [
        std::env::var_os("XDG_CONFIG_HOME")
            .map(PathBuf::from)
            .filter(|p| p.is_absolute())
            .unwrap_or_else(|| home.join(".config")),
        std::env::var_os("XDG_STATE_HOME")
            .map(PathBuf::from)
            .filter(|p| p.is_absolute())
            .unwrap_or_else(|| home.join(".local/state")),
    ]
    .iter()
    .any(|root| path.starts_with(root.join("vaultbox")))
        || target.starts_with(".local/state/vaultbox")
        || target.starts_with(".config/vaultbox")
}
fn validate(plan: &Plan, home: &Path) -> Result<()> {
    ensure!(
        plan.home == home && home.is_absolute(),
        "Recovery belongs to a different home folder; compare again on this computer"
    );
    if !plan.destination.as_os_str().is_empty() {
        relative(&plan.destination)?;
    }
    relative(Path::new(&plan.id))?;
    ensure!(
        Path::new(&plan.id).components().count() == 1,
        "Invalid recovery identifier"
    );
    ensure!(
        plan.selected() > 0 && !plan.entries.is_empty() && plan.entries.len() <= MAX_FILES,
        "Select files to recover"
    );
    ensure!(
        !plan.destination.starts_with(".local/state/vaultbox")
            && !plan.destination.starts_with(".config/vaultbox"),
        "Cannot replace Vaultbox state"
    );
    let mut seen = std::collections::BTreeSet::new();
    for entry in &plan.entries {
        relative(&entry.path)?;
        let target = plan.destination.join(&entry.path);
        ensure!(!reserved(home, &target), "Cannot replace Vaultbox state");
        ensure!(seen.insert(&entry.path), "Duplicate recovery path");
    }
    Ok(())
}
pub fn firefox_closed() -> Result<()> {
    for entry in fs::read_dir("/proc")? {
        let entry = entry?;
        if !entry
            .file_name()
            .to_string_lossy()
            .chars()
            .all(|c| c.is_ascii_digit())
        {
            continue;
        }
        if let Ok(meta) = entry.metadata()
            && meta.uid() == unsafe { libc::geteuid() }
            && let Ok(comm) = fs::read_to_string(entry.path().join("comm"))
        {
            ensure!(
                !comm.trim().to_lowercase().starts_with("firefox"),
                "Close Firefox before applying or undoing its recovered profile"
            );
        }
    }
    Ok(())
}
pub fn validate_firefox_profile(profile: &Path, home: &Path) -> Result<()> {
    ensure!(
        profile.parent() == Some(home.join(".mozilla/firefox").as_path())
            && profile
                .file_name()
                .is_some_and(|n| n.to_string_lossy().starts_with("vaultbox-recovered-")),
        "Only a separate Vaultbox-recovered Firefox profile can be launched"
    );
    firefox_closed()?;
    Dir::absolute(profile)?.file(Path::new("prefs.js"), false)?;
    Ok(())
}

pub struct Status {
    pub phase: &'static str,
    pub done: usize,
    pub total: usize,
    pub path: String,
}

pub fn apply(
    plan: &Plan,
    home: &Path,
    cancel: &AtomicBool,
    mut progress: impl FnMut(Status),
) -> Result<String> {
    validate(plan, home)?;
    let _lock = management::lock(home)?;
    let selected_count = plan.selected();
    if plan.firefox {
        firefox_closed()?;
        ensure!(
            !home.join(&plan.destination).try_exists()?,
            "Firefox profile destination already exists; compare again"
        );
    }
    let target = Dir::absolute(home)?;
    let src = Dir::absolute(&plan.source)?;
    for (index, entry) in plan.entries.iter().filter(|e| e.selected).enumerate() {
        progress(Status {
            phase: "Checking reviewed files",
            done: index,
            total: selected_count,
            path: entry.path.display().to_string(),
        });
        let (parent, leaf) = src.parent(&entry.path, false)?;
        ensure!(
            stamp(parent.file(&leaf, false)?, cancel)? == entry.source,
            "Staged source changed after review: {}",
            entry.path.display()
        );
        ensure!(
            current(&target, &plan.destination.join(&entry.path), cancel)? == entry.before,
            "Current file changed after review: {}",
            entry.path.display()
        );
    }
    let transaction = plan.transaction();
    let (base, leaf) = target.parent(transaction.strip_prefix(home)?, true)?;
    let n = name(&leaf)?;
    ensure!(
        unsafe { libc::mkdirat(base.0.as_raw_fd(), n.as_ptr(), 0o700) } == 0,
        "Recovery transaction already exists or cannot be created. Inspect its undo receipt before retrying"
    );
    base.0.sync_all()?;
    let dir = base.child(&leaf, false)?;
    let incoming = dir.child(Path::new("incoming"), true)?;
    let previous = dir.child(Path::new("previous"), true)?;
    let mut receipt = Receipt {
        version: 1,
        plan: plan.clone(),
        complete: false,
        undone: false,
    };
    // All before/after copies become durable before the first live file changes.
    for (prepared, (index, entry)) in plan
        .entries
        .iter()
        .enumerate()
        .filter(|(_, e)| e.selected)
        .enumerate()
    {
        progress(Status {
            phase: "Saving undo and recovered copies",
            done: prepared,
            total: selected_count,
            path: entry.path.display().to_string(),
        });
        let slot = PathBuf::from(index.to_string());
        let (parent, leaf) = src.parent(&entry.path, false)?;
        copy_file(
            parent.file(&leaf, false)?,
            incoming.file(&slot, true)?,
            installed(entry).mode,
            cancel,
        )?;
        ensure!(
            stamp(incoming.file(&slot, false)?, cancel)? == installed(entry),
            "Staged file changed while preparing recovery"
        );
        if let Some(before) = &entry.before {
            let (parent, leaf) = target.parent(&plan.destination.join(&entry.path), false)?;
            copy_file(
                parent.file(&leaf, false)?,
                previous.file(&slot, true)?,
                before.mode,
                cancel,
            )?;
            ensure!(
                stamp(previous.file(&slot, false)?, cancel)? == *before,
                "Current file changed while preparing undo copies"
            );
        }
    }
    incoming.0.sync_all()?;
    previous.0.sync_all()?;
    write_json(&dir, &receipt)?;
    let result = (|| -> Result<()> {
        for (count, (index, entry)) in plan
            .entries
            .iter()
            .enumerate()
            .filter(|(_, e)| e.selected)
            .enumerate()
        {
            cancelled(cancel)?;
            publish(
                &target,
                &plan.destination.join(&entry.path),
                incoming.file(Path::new(&index.to_string()), false)?,
                &entry.before,
                &installed(entry),
                cancel,
            )?;
            progress(Status {
                phase: "Applying recovered files",
                done: count + 1,
                total: selected_count,
                path: entry.path.display().to_string(),
            });
        }
        receipt.complete = true;
        write_json(&dir, &receipt)?;
        Ok(())
    })();
    result.with_context(|| format!("Recovery may be partial. Undo copies and receipt: {}. Review Activity before further changes", transaction.display()))?;
    Ok(format!(
        "Applied and verified {} files to {}. Undo receipt: {}. Other files were kept. Recovered files use owner-only permissions; apps and settings compatibility still require checking.",
        plan.selected(),
        home.join(&plan.destination).display(),
        transaction.display()
    ))
}
pub fn undo(
    transaction: &Path,
    home: &Path,
    cancel: &AtomicBool,
    mut progress: impl FnMut(Status),
) -> Result<String> {
    ensure!(
        transaction.parent() == Some(home.join(".local/state/vaultbox/recovery-undo").as_path()),
        "Select a recovery receipt for this home folder"
    );
    let _lock = management::lock(home)?;
    let dir = Dir::absolute(transaction)?;
    let mut data = Vec::new();
    dir.file(Path::new("manifest.json"), false).context("No durable undo receipt exists. If preparation was interrupted before creating the receipt, no live files were applied by this transaction")?
        .take(MAX_MANIFEST + 1)
        .read_to_end(&mut data)?;
    ensure!(
        data.len() as u64 <= MAX_MANIFEST,
        "Recovery receipt is too large"
    );
    let mut receipt: Receipt = serde_json::from_slice(&data)?;
    ensure!(
        receipt.version == 1 && receipt.plan.transaction() == transaction,
        "Unknown or moved recovery receipt"
    );
    validate(&receipt.plan, home)?;
    if receipt.plan.firefox {
        firefox_closed()?;
    }
    let root = Dir::absolute(home)?;
    let previous = dir.child(Path::new("previous"), false)?;
    progress(Status {
        phase: "Checking files before undo",
        done: 0,
        total: receipt.plan.selected(),
        path: transaction.display().to_string(),
    });
    // Refuse to undo any file if subsequent edits would be lost.
    for (index, entry) in receipt
        .plan
        .entries
        .iter()
        .enumerate()
        .filter(|(_, e)| e.selected)
    {
        let actual = current(&root, &receipt.plan.destination.join(&entry.path), cancel)?;
        ensure!(
            actual == entry.before || actual == Some(installed(entry)),
            "File changed since recovery: {}. Undo stopped without changing files; preserve or move the edited file first",
            entry.path.display()
        );
        if let Some(before) = &entry.before {
            ensure!(
                stamp(previous.file(Path::new(&index.to_string()), false)?, cancel)? == *before,
                "Undo copy failed verification"
            );
        }
    }
    for (index, entry) in receipt
        .plan
        .entries
        .iter()
        .enumerate()
        .filter(|(_, e)| e.selected)
    {
        let path = receipt.plan.destination.join(&entry.path);
        let actual = current(&root, &path, cancel)?;
        if actual == entry.before {
            continue;
        }
        ensure!(
            actual == Some(installed(entry)),
            "File changed during undo; remaining changes were stopped"
        );
        if let Some(before) = &entry.before {
            publish(
                &root,
                &path,
                previous.file(Path::new(&index.to_string()), false)?,
                &actual,
                before,
                cancel,
            )?;
        } else {
            cancelled(cancel)?;
            let (parent, leaf) = root.parent(&path, false)?;
            parent.remove(&leaf)?;
        }
        progress(Status {
            phase: "Undoing recovered files",
            done: index + 1,
            total: receipt.plan.entries.len(),
            path: path.display().to_string(),
        });
    }
    receipt.undone = true;
    write_json(&dir, &receipt)?;
    Ok("Recovery changes undone. Undo copies remain available; empty directories are kept. Package installations and later application activity are not undone.".into())
}

#[cfg(test)]
mod tests {
    use super::*;
    fn fixture() -> (tempfile::TempDir, PathBuf, PathBuf) {
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path().join("home");
        let source = temp.path().join("staged");
        fs::create_dir_all(home.join("Documents")).unwrap();
        fs::create_dir(&source).unwrap();
        fs::write(source.join("new.txt"), "recovered new").unwrap();
        fs::write(source.join("conflict.txt"), "old backed-up version").unwrap();
        fs::write(home.join("Documents/conflict.txt"), "current version").unwrap();
        (temp, home, source)
    }
    #[test]
    fn applied_history_is_non_executable_and_receipts_still_undo_after_reload() {
        use crate::jobs::{Journal, State, Task};
        let (temp, home, source) = fixture();
        let cancel = AtomicBool::new(false);
        let mut plan = compare(&source, &home, Path::new("Documents"), false, &cancel).unwrap();
        for index in 0..plan.entries().len() {
            plan.select(index, true);
        }
        assert_eq!(plan.selected(), 2);
        let profile = vaultbox::catalog::Profile {
            id: "fixture".into(),
            config: vaultbox::Config::defaults(&home),
        };
        let path = temp.path().join("jobs.json");
        let mut runtime = crate::job_runtime::Runtime::new(path.clone());
        assert!(runtime.enqueue_fixture(
            &profile,
            Task::ApplyRecovered { plan: plan.clone() },
            false
        ));
        let mut journal = runtime.fixture().clone();
        drop(runtime);
        apply(&plan, &home, &cancel, |_| {}).unwrap();
        journal.jobs[0].state = State::Succeeded;
        journal.save(&path).unwrap();
        assert!(matches!(journal.jobs[0].task, Task::RecoveryHistory { .. }));
        let loaded = Journal::load(&path).unwrap();
        let summary = loaded.jobs[0].task.recovery_summary().unwrap();
        assert_eq!(summary.files, 2);
        assert_eq!(summary.transaction(), plan.transaction());
        assert!(!loaded.jobs[0].task.retryable());
        assert!(!crate::job_runtime::uses_cloud(&loaded.jobs[0]));
        let operation = crate::operations::Runtime {
            config: &profile.config,
            password: "",
            rclone_config: None,
        };
        assert!(
            crate::operations::execute(&loaded.jobs[0].task, &operation, &cancel, |_| {}).is_err()
        );
        let mut runtime = crate::job_runtime::Runtime::new(path.clone());
        assert!(!runtime.enqueue_source(&profile, loaded.jobs[0].task.clone(), false));
        drop(runtime);
        undo(&summary.transaction(), &home, &cancel, |_| {}).unwrap();
        assert_eq!(
            fs::read_to_string(home.join("Documents/conflict.txt")).unwrap(),
            "current version"
        );
        assert!(!home.join("Documents/new.txt").exists());

        // Old compact records and full interrupted plans migrate to display
        // summaries, while the durable undo receipt keeps its complete manifest.
        let mut legacy_plan = serde_json::to_value(&plan).unwrap();
        legacy_plan["entries"] = serde_json::json!([]);
        legacy_plan["summary_files"] = serde_json::json!(2);
        let compact: Plan = serde_json::from_value(legacy_plan.clone()).unwrap();
        assert_eq!(compact.selected(), 0);
        assert!(apply(&compact, &home, &cancel, |_| {}).is_err());
        for state in [
            "Succeeded",
            "Failed",
            "Cancelled",
            "Interrupted",
            "Queued",
            "Running",
        ] {
            let mut legacy = serde_json::to_value(&journal).unwrap();
            legacy["jobs"][0]["state"] = serde_json::json!(state);
            legacy["jobs"][0]["task"] = serde_json::json!({"type":"apply_recovered", "plan":
                if ["Queued", "Running", "Failed"].contains(&state) { serde_json::to_value(&plan).unwrap() } else { legacy_plan.clone() }
            });
            fs::write(&path, serde_json::to_vec(&legacy).unwrap()).unwrap();
            let migrated = Journal::load(&path).unwrap();
            assert!(matches!(
                migrated.jobs[0].task,
                Task::RecoveryHistory { .. }
            ));
            assert_eq!(migrated.jobs[0].task.recovery_summary().unwrap().files, 2);
            if ["Queued", "Running", "Interrupted"].contains(&state) {
                assert!(migrated.jobs[0].needs_recovery());
            }
        }
    }

    #[test]
    fn review_selection_cannot_select_identical_files_and_missing_only_is_explicit() {
        let (_temp, home, source) = fixture();
        fs::write(source.join("same.txt"), "same").unwrap();
        fs::write(home.join("Documents/same.txt"), "same").unwrap();
        let mut plan = compare(
            &source,
            &home,
            Path::new("Documents"),
            false,
            &AtomicBool::new(false),
        )
        .unwrap();
        for index in 0..plan.entries().len() {
            plan.select(index, true);
        }
        assert_eq!(plan.selected(), 2);
        plan.select_missing();
        assert_eq!(plan.selected(), 1);
        assert!(
            plan.entries()
                .iter()
                .filter(|e| e.selected())
                .all(|e| e.before.is_none())
        );
    }

    #[test]
    fn reviewed_files_apply_to_home_and_durable_undo_preserves_later_changes() {
        let (_temp, home, source) = fixture();
        let cancel = AtomicBool::new(false);
        let mut plan = compare(&source, &home, Path::new("Documents"), false, &cancel).unwrap();
        assert_eq!(plan.selected(), 1, "Conflicts are not selected by default");
        for index in 0..plan.entries().len() {
            plan.select(index, true);
        }
        apply(&plan, &home, &cancel, |_| {}).unwrap();
        assert_eq!(
            fs::read_to_string(home.join("Documents/conflict.txt")).unwrap(),
            "old backed-up version"
        );
        assert_eq!(
            fs::metadata(plan.transaction()).unwrap().mode() & 0o777,
            0o700
        );
        fs::write(home.join("Documents/new.txt"), "later edit").unwrap();
        assert!(
            undo(&plan.transaction(), &home, &cancel, |_| {})
                .unwrap_err()
                .to_string()
                .contains("changed since recovery")
        );
        assert_eq!(
            fs::read_to_string(home.join("Documents/conflict.txt")).unwrap(),
            "old backed-up version"
        );
        fs::write(home.join("Documents/new.txt"), "recovered new").unwrap();
        undo(&plan.transaction(), &home, &cancel, |_| {}).unwrap();
        assert_eq!(
            fs::read_to_string(home.join("Documents/conflict.txt")).unwrap(),
            "current version"
        );
        assert!(!home.join("Documents/new.txt").exists());
        undo(&plan.transaction(), &home, &cancel, |_| {}).unwrap();
    }
    #[test]
    fn default_preserves_conflicts_and_rejects_stale_reviews() {
        let (_temp, home, source) = fixture();
        let cancel = AtomicBool::new(false);
        let plan = compare(&source, &home, Path::new("Documents"), false, &cancel).unwrap();
        fs::write(source.join("new.txt"), "modified after review").unwrap();
        assert!(apply(&plan, &home, &cancel, |_| {}).is_err());
        assert!(!plan.transaction().exists());
        let plan = compare(&source, &home, Path::new("Documents"), false, &cancel).unwrap();
        fs::write(home.join("Documents/new.txt"), "new local file").unwrap();
        assert!(apply(&plan, &home, &cancel, |_| {}).is_err());
        assert!(!plan.transaction().exists());
        fs::remove_file(home.join("Documents/new.txt")).unwrap();
        apply(&plan, &home, &cancel, |_| {}).unwrap();
        assert_eq!(
            fs::read_to_string(home.join("Documents/conflict.txt")).unwrap(),
            "current version"
        );
    }
    #[test]
    fn cancelled_partial_apply_is_undoable_and_never_auto_replayed() {
        let (_temp, home, source) = fixture();
        let cancel = AtomicBool::new(false);
        let mut plan = compare(&source, &home, Path::new("Documents"), false, &cancel).unwrap();
        for index in 0..plan.entries().len() {
            plan.select(index, true);
        }
        assert!(
            apply(&plan, &home, &cancel, |status| {
                if status.phase == "Applying recovered files" {
                    cancel.store(true, Ordering::Relaxed);
                }
            })
            .is_err()
        );
        assert!(plan.transaction().join("manifest.json").is_file());
        cancel.store(false, Ordering::Relaxed);
        assert!(apply(&plan, &home, &cancel, |_| {}).is_err());
        undo(&plan.transaction(), &home, &cancel, |_| {}).unwrap();
        assert_eq!(
            fs::read_to_string(home.join("Documents/conflict.txt")).unwrap(),
            "current version"
        );
        assert!(!home.join("Documents/new.txt").exists());
    }
    #[test]
    fn links_special_files_traversal_and_foreign_receipts_cannot_write_outside_home() {
        let (temp, home, source) = fixture();
        let cancel = AtomicBool::new(false);
        std::os::unix::fs::symlink(temp.path(), source.join("link")).unwrap();
        let plan = compare(&source, &home, Path::new("Documents"), false, &cancel).unwrap();
        assert_eq!(plan.warnings.len(), 1);
        for dest in ["../outside", "/tmp/outside", ".", ".config/vaultbox"] {
            assert!(compare(&source, &home, Path::new(dest), false, &cancel).is_err());
        }
        std::os::unix::fs::symlink(temp.path(), home.join("escape")).unwrap();
        assert!(compare(&source, &home, Path::new("escape"), false, &cancel).is_err());
        std::os::unix::fs::symlink(temp.path().join("victim"), home.join("Documents/new.txt"))
            .unwrap();
        assert!(apply(&plan, &home, &cancel, |_| {}).is_err());
        assert!(!temp.path().join("victim").exists());
        assert!(undo(&temp.path().join("untrusted"), &home, &cancel, |_| {}).is_err());
    }
}
