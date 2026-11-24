//! Observe replacement of this executable without stopping work or checking the network.
use std::{
    fs,
    os::unix::fs::MetadataExt,
    path::PathBuf,
    sync::mpsc::{self, Receiver},
    thread,
    time::{Duration, Instant},
};

#[derive(Clone, Copy, PartialEq, Eq)]
struct Identity {
    device: u64,
    inode: u64,
    size: u64,
    modified: i64,
    nanos: i64,
}
impl From<fs::Metadata> for Identity {
    fn from(m: fs::Metadata) -> Self {
        Self {
            device: m.dev(),
            inode: m.ino(),
            size: m.len(),
            modified: m.mtime(),
            nanos: m.mtime_nsec(),
        }
    }
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum State {
    Checking,
    Current,
    Changed,
    Unavailable,
}
fn inspect(path: &std::path::Path, running: Identity) -> State {
    match fs::metadata(path) {
        Ok(m) if m.is_file() => {
            if Identity::from(m) == running {
                State::Current
            } else {
                State::Changed
            }
        }
        _ => State::Unavailable,
    }
}
pub struct Monitor {
    path: Option<PathBuf>,
    running: Option<Identity>,
    pub state: State,
    checked: Option<Instant>,
    pending: Option<Receiver<State>>,
}
impl Monitor {
    pub fn new() -> Self {
        Self {
            path: std::env::current_exe().ok(),
            running: fs::metadata("/proc/self/exe").ok().map(Identity::from),
            state: State::Checking,
            checked: None,
            pending: None,
        }
    }
    pub fn poll(&mut self) {
        if let Some(rx) = &self.pending {
            match rx.try_recv() {
                Ok(state) => {
                    self.state = state;
                    self.pending = None;
                }
                Err(mpsc::TryRecvError::Disconnected) => {
                    self.state = State::Unavailable;
                    self.pending = None;
                }
                Err(mpsc::TryRecvError::Empty) => {}
            }
        }
        if self.pending.is_some()
            || self
                .checked
                .is_some_and(|t| t.elapsed() < Duration::from_secs(15))
        {
            return;
        }
        self.checked = Some(Instant::now());
        let (Some(path), Some(running)) = (self.path.clone(), self.running) else {
            self.state = State::Unavailable;
            return;
        };
        let (tx, rx) = mpsc::channel();
        self.pending = Some(rx);
        thread::spawn(move || {
            let _ = tx.send(inspect(&path, running));
        });
    }
    pub fn description(&self) -> &'static str {
        match self.state {
            State::Checking => "Checking the installed executable locally…",
            State::Current => {
                "The running executable matches the installed file at the last local check."
            }
            State::Changed => {
                "The installed executable changed. Fully quit and reopen Vaultbox to use it. Current jobs continue in this process."
            }
            State::Unavailable => {
                "The executable at the launch path could not be checked. Make sure Vaultbox is installed before quitting; current jobs can continue."
            }
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn atomic_updates_and_missing_files_are_distinct_from_the_running_build() {
        let d = tempfile::tempdir().unwrap();
        let target = d.path().join("vaultbox");
        fs::write(&target, "old executable").unwrap();
        let identity = fs::metadata(&target).unwrap().into();
        assert_eq!(inspect(&target, identity), State::Current);
        let next = d.path().join("new");
        fs::write(&next, "new executable").unwrap();
        fs::rename(&next, &target).unwrap();
        assert_eq!(inspect(&target, identity), State::Changed);
        fs::remove_file(&target).unwrap();
        assert_eq!(inspect(&target, identity), State::Unavailable);
    }
}
