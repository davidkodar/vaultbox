//! Change triggers for synced folders: recursive inotify watches on the local
//! folders, and wake-from-sleep detection.
use std::{
    collections::{BTreeSet, HashMap},
    ffi::CString,
    os::unix::ffi::OsStrExt,
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc::{self, Receiver, Sender},
    },
};

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Event {
    /// Something changed inside this pair's local folder.
    Changed(String),
    /// The kernel dropped events; every pair may have changed.
    Overflow,
    /// The folder could not be fully watched (watch limit reached); the pair
    /// still syncs on its regular cloud check.
    Unwatched(String),
}

/// Names sync skips anyway (temporary, swap and lock files), plus rclone's
/// own in-progress downloads (`*.partial`), so neither triggers a sync. The
/// rename into place still does.
fn ignored(name: &[u8]) -> bool {
    let name = String::from_utf8_lossy(name);
    crate::sync_pairs::default_excluded(&name) || name.ends_with(".partial")
}

const MASK: u32 = libc::IN_CLOSE_WRITE
    | libc::IN_MOVED_FROM
    | libc::IN_MOVED_TO
    | libc::IN_CREATE
    | libc::IN_DELETE
    | libc::IN_DELETE_SELF
    | libc::IN_MOVE_SELF
    | libc::IN_DONT_FOLLOW
    | libc::IN_EXCL_UNLINK;

struct Watches {
    fd: i32,
    dirs: HashMap<i32, (String, PathBuf)>,
    full: BTreeSet<String>,
}
impl Watches {
    fn add_tree(&mut self, id: &str, root: &Path, tx: &Sender<Event>, stop: &AtomicBool) {
        let mut stack = vec![root.to_path_buf()];
        while let Some(dir) = stack.pop() {
            if self.full.contains(id) || stop.load(Ordering::Relaxed) {
                return;
            }
            let Ok(path) = CString::new(dir.as_os_str().as_bytes()) else {
                continue;
            };
            let wd = unsafe { libc::inotify_add_watch(self.fd, path.as_ptr(), MASK) };
            if wd < 0 {
                if std::io::Error::last_os_error().raw_os_error() == Some(libc::ENOSPC) {
                    self.full.insert(id.to_string());
                    let _ = tx.send(Event::Unwatched(id.to_string()));
                }
                continue;
            }
            self.dirs.insert(wd, (id.to_string(), dir.clone()));
            for entry in std::fs::read_dir(&dir).into_iter().flatten().flatten() {
                if entry.file_type().is_ok_and(|t| t.is_dir()) {
                    stack.push(entry.path());
                }
            }
        }
    }
}
impl Drop for Watches {
    fn drop(&mut self) {
        unsafe {
            libc::close(self.fd);
        }
    }
}

/// Watches the given local folders on a background thread until dropped.
/// Dropping never waits: the thread notices the stop flag and exits by itself.
pub struct Watcher {
    stop: Arc<AtomicBool>,
    rx: Receiver<Event>,
}
impl Watcher {
    pub fn start(roots: Vec<(String, PathBuf)>) -> Self {
        let (tx, rx) = mpsc::channel();
        let stop = Arc::new(AtomicBool::new(false));
        let flag = stop.clone();
        let _ = std::thread::Builder::new()
            .name("vaultbox-sync-watch".into())
            .spawn(move || watch(roots, tx, flag));
        Self { stop, rx }
    }
    pub fn drain(&self) -> Vec<Event> {
        self.rx.try_iter().collect()
    }
}
impl Drop for Watcher {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
    }
}

fn watch(roots: Vec<(String, PathBuf)>, tx: Sender<Event>, stop: Arc<AtomicBool>) {
    let fd = unsafe { libc::inotify_init1(libc::IN_NONBLOCK | libc::IN_CLOEXEC) };
    if fd < 0 {
        for (id, _) in roots {
            let _ = tx.send(Event::Unwatched(id));
        }
        return;
    }
    let mut watches = Watches {
        fd,
        dirs: HashMap::new(),
        full: BTreeSet::new(),
    };
    for (id, root) in &roots {
        watches.add_tree(id, root, &tx, &stop);
    }
    let mut buffer = vec![0u8; 64 * 1024];
    let header = std::mem::size_of::<libc::inotify_event>();
    while !stop.load(Ordering::Relaxed) {
        let mut poll = libc::pollfd {
            fd,
            events: libc::POLLIN,
            revents: 0,
        };
        if unsafe { libc::poll(&mut poll, 1, 500) } <= 0 {
            continue;
        }
        let read = unsafe { libc::read(fd, buffer.as_mut_ptr().cast(), buffer.len()) };
        if read <= 0 {
            continue;
        }
        let read = read as usize;
        let mut changed = BTreeSet::new();
        let mut new_dirs = vec![];
        let mut offset = 0;
        while offset + header <= read {
            // The kernel writes whole, aligned events; read the header unaligned anyway.
            let event: libc::inotify_event =
                unsafe { std::ptr::read_unaligned(buffer[offset..].as_ptr().cast()) };
            let name_len = event.len as usize;
            let end = (offset + header + name_len).min(read);
            let name: &[u8] = &buffer[offset + header..end];
            let name = &name[..name.iter().position(|b| *b == 0).unwrap_or(name.len())];
            offset = offset + header + name_len;
            if event.mask & libc::IN_Q_OVERFLOW != 0 {
                let _ = tx.send(Event::Overflow);
                continue;
            }
            if event.mask & libc::IN_IGNORED != 0 {
                watches.dirs.remove(&event.wd);
                continue;
            }
            let Some((id, dir)) = watches.dirs.get(&event.wd) else {
                continue;
            };
            if event.mask & libc::IN_ISDIR != 0
                && event.mask & (libc::IN_CREATE | libc::IN_MOVED_TO) != 0
            {
                new_dirs.push((id.clone(), dir.join(std::ffi::OsStr::from_bytes(name))));
            }
            if !name.is_empty() && ignored(name) {
                continue;
            }
            changed.insert(id.clone());
        }
        for (id, dir) in new_dirs {
            watches.add_tree(&id, &dir, &tx, &stop);
        }
        for id in changed {
            let _ = tx.send(Event::Changed(id));
        }
    }
}

fn clock_ms(clock: libc::clockid_t) -> i128 {
    let mut time = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    unsafe {
        libc::clock_gettime(clock, &mut time);
    }
    i128::from(time.tv_sec) * 1000 + i128::from(time.tv_nsec) / 1_000_000
}

/// Detects a wake from sleep: CLOCK_BOOTTIME keeps counting during suspend,
/// CLOCK_MONOTONIC does not, so their difference jumps after a resume.
pub struct Resume {
    gap: i128,
}
impl Default for Resume {
    fn default() -> Self {
        Self { gap: current_gap() }
    }
}
fn current_gap() -> i128 {
    clock_ms(libc::CLOCK_BOOTTIME) - clock_ms(libc::CLOCK_MONOTONIC)
}
/// More than five seconds asleep since the last check counts as a resume.
pub fn resumed(previous_gap: i128, current_gap: i128) -> bool {
    current_gap - previous_gap > 5_000
}
impl Resume {
    pub fn check(&mut self) -> bool {
        let gap = current_gap();
        let result = resumed(self.gap, gap);
        self.gap = gap;
        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, Instant};

    fn wait_for(watcher: &Watcher, want: &Event) -> bool {
        let deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < deadline {
            if watcher.drain().iter().any(|e| e == want) {
                return true;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        false
    }

    #[test]
    fn watches_nested_and_new_folders_but_ignores_temp_files() {
        let d = tempfile::tempdir().unwrap();
        let root = d.path().join("Minni");
        std::fs::create_dir_all(root.join("notes")).unwrap();
        let watcher = Watcher::start(vec![("minni".into(), root.clone())]);
        std::thread::sleep(Duration::from_millis(200));
        std::fs::write(root.join("notes/a.md.tmp"), "half").unwrap();
        std::thread::sleep(Duration::from_millis(300));
        assert!(
            !watcher.drain().contains(&Event::Changed("minni".into())),
            "temp files alone do not trigger"
        );
        std::fs::rename(root.join("notes/a.md.tmp"), root.join("notes/a.md")).unwrap();
        assert!(
            wait_for(&watcher, &Event::Changed("minni".into())),
            "rename into place triggers"
        );
        std::fs::create_dir(root.join("images")).unwrap();
        std::thread::sleep(Duration::from_millis(300));
        watcher.drain();
        std::fs::write(root.join("images/pic.png"), "png").unwrap();
        assert!(
            wait_for(&watcher, &Event::Changed("minni".into())),
            "new folders are watched"
        );
    }

    #[test]
    fn dropping_a_watcher_never_waits_for_its_thread() {
        // The window replaces watchers on its own thread; that must not
        // wait for a folder scan or a poll timeout to finish.
        let d = tempfile::tempdir().unwrap();
        let root = d.path().join("Minni");
        for i in 0..400 {
            std::fs::create_dir_all(root.join(format!("{i}/a/b"))).unwrap();
        }
        let watcher = Watcher::start(vec![("minni".into(), root)]);
        std::thread::sleep(std::time::Duration::from_millis(20));
        let started = std::time::Instant::now();
        drop(watcher);
        assert!(
            started.elapsed() < std::time::Duration::from_millis(50),
            "drop took {:?}",
            started.elapsed()
        );
    }

    #[test]
    fn resume_needs_a_real_sleep_gap() {
        assert!(!resumed(1_000, 1_000));
        assert!(!resumed(1_000, 5_999));
        assert!(resumed(1_000, 7_000));
        assert!(!Resume::default().check(), "no sleep between two checks");
        assert!(ignored(b"x.md.tmp") && ignored(b".#lock") && !ignored(b"x.md"));
    }
}
