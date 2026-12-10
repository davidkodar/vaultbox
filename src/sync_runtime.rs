//! The synced-folder lane: decides when each pair syncs, runs one sync at a
//! time on a background thread (separately from the backup job queue), keeps
//! each pair's state, and publishes the machine-readable status file. Disk and
//! network work never runs on the window's thread: syncs and folder checks
//! run on workers, and settings and the status file are written by their own
//! writer threads.
use crate::{
    history,
    network_status::State as Network,
    sync_engine::{Change, Engine, Outcome, Pending, Preview, Side, check_reachable},
    sync_pairs::{
        Established, Forbidden, Locations, Pair, Pairs, check_local, check_overlaps,
        conflict_copies, rclone_for, remote_in, storage_root,
    },
    sync_watch::{Event, Resume, Watcher},
};
use anyhow::{Context as _, Result, ensure};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeSet, HashMap},
    fs,
    io::Write,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc::{self, Receiver, Sender},
    },
    time::{Duration, Instant},
};
use vaultbox::catalog::Profile;

/// Keep the status file fresh so readers can tell Vaultbox is running.
const HEARTBEAT: Duration = Duration::from_secs(300);
/// Notify once when a pair has been unable to sync for this long.
const ALERT_AFTER: u64 = 1800;
const CLEAN_EVERY: u64 = 86400;
/// A cancelled sync that has not stopped after this long is stuck in the
/// system (for example on a hung network drive); closing stops waiting.
const GIVE_UP_AFTER: Duration = Duration::from_secs(15);

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum State {
    Synced,
    Syncing,
    Waiting,
    Paused,
    Error,
    NeedsReview,
}
impl State {
    pub fn label(self) -> &'static str {
        match self {
            Self::Synced => "Up to date",
            Self::Syncing => "Syncing",
            Self::Waiting => "Waiting",
            Self::Paused => "Paused",
            Self::Error => "Needs attention",
            Self::NeedsReview => "Needs review",
        }
    }
    fn needs_user(self) -> bool {
        matches!(self, Self::Error | Self::NeedsReview)
    }
}

#[derive(Clone, Debug)]
pub struct Status {
    pub state: State,
    pub last_success: Option<u64>,
    pub last_attempt: Option<u64>,
    pub message: Option<String>,
    pub conflicts: usize,
    /// Set by safety stops: automatic runs wait until the user acts.
    pub blocked: bool,
    failing_since: Option<u64>,
    alerted: bool,
}
impl Default for Status {
    fn default() -> Self {
        Self {
            state: State::Waiting,
            last_success: None,
            last_attempt: None,
            message: Some("Waiting for the first check".into()),
            conflicts: 0,
            blocked: false,
            failing_since: None,
            alerted: false,
        }
    }
}

/// Version 1 of the status contract read by other apps (for example Minni).
/// Changing its shape requires a new version number.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct StatusFile {
    pub version: u32,
    pub pairs: Vec<FilePair>,
}
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct FilePair {
    pub name: String,
    pub local: PathBuf,
    pub remote: String,
    pub state: State,
    pub last_success: Option<u64>,
    pub last_attempt: Option<u64>,
    pub message: Option<String>,
    pub conflicts: usize,
}

/// Writes the status file atomically. Private to the user (0600): readers
/// such as Minni run as the same user.
pub fn write_status(path: &Path, file: &StatusFile) -> Result<()> {
    let parent = path.parent().context("Status file has no folder")?;
    fs::create_dir_all(parent)?;
    if let Ok(meta) = fs::symlink_metadata(path) {
        ensure!(
            !meta.file_type().is_symlink(),
            "Refusing to replace a linked status file"
        );
    }
    let mut text = serde_json::to_string_pretty(file)?;
    text.push('\n');
    let mut temp = tempfile::NamedTempFile::new_in(parent)?;
    temp.as_file()
        .set_permissions(fs::Permissions::from_mode(0o600))?;
    temp.write_all(text.as_bytes())?;
    temp.as_file().sync_all()?;
    temp.persist(path)?;
    Ok(())
}

/// "14:02" for today, otherwise "8 Dec 14:02", in local time.
pub fn short_time(secs: u64) -> String {
    let local = |secs: u64| {
        let time = secs as libc::time_t;
        // SAFETY: localtime_r only writes the zero-initialised tm it is given.
        let mut tm: libc::tm = unsafe { std::mem::zeroed() };
        unsafe { libc::localtime_r(&time, &mut tm) };
        tm
    };
    const MONTHS: [&str; 12] = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ];
    let (tm, today) = (local(secs), local(history::now()));
    if tm.tm_year == today.tm_year && tm.tm_yday == today.tm_yday {
        format!("{:02}:{:02}", tm.tm_hour, tm.tm_min)
    } else {
        format!(
            "{} {} {:02}:{:02}",
            tm.tm_mday,
            MONTHS[tm.tm_mon.clamp(0, 11) as usize],
            tm.tm_hour,
            tm.tm_min
        )
    }
}

/// Pure per-pair scheduling in monotonic milliseconds.
#[derive(Clone, Debug, Default)]
pub struct Timer {
    local_due: Option<u64>,
    poll_due: Option<u64>,
    backoff: usize,
}
impl Timer {
    /// Quiet time after the last local change before syncing.
    pub const DEBOUNCE: u64 = 5_000;
    const BACKOFF: [u64; 4] = [60_000, 120_000, 300_000, 600_000];

    /// Each change restarts the quiet period. A file that never stops
    /// changing still syncs at the regular cloud check.
    pub fn local_change(&mut self, now: u64) {
        self.local_due = Some(now + Self::DEBOUNCE);
    }
    pub fn trigger(&mut self, now: u64) {
        self.poll_due = Some(self.poll_due.map_or(now, |d| d.min(now)));
    }
    pub fn due(&self) -> Option<u64> {
        match (self.local_due, self.poll_due) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (a, b) => a.or(b),
        }
    }
    pub fn started(&mut self) {
        *self = Self {
            backoff: self.backoff,
            ..Self::default()
        };
    }
    /// Plans the next run. Changes seen while the run was going are kept.
    pub fn finished(&mut self, outcome: &Outcome, now: u64, poll_minutes: u32) {
        let next = match outcome {
            Outcome::Synced { .. } => {
                self.backoff = 0;
                Some(now + u64::from(poll_minutes) * 60_000)
            }
            Outcome::Waiting(_) | Outcome::Failed(_) => {
                let delay = Self::BACKOFF[self.backoff.min(Self::BACKOFF.len() - 1)];
                self.backoff += 1;
                Some(now + delay)
            }
            Outcome::NeedsReview(_) | Outcome::NeedsFirstSync(_) => None,
        };
        self.poll_due = match (self.poll_due, next) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (a, b) => a.or(b),
        };
    }
    pub fn reset_backoff(&mut self) {
        self.backoff = 0;
    }
}

/// Facts from the rest of Vaultbox the lane needs each poll.
pub struct SyncContext<'a> {
    pub profiles: &'a [Profile],
    pub network: Network,
    pub cloud_locked: bool,
    pub now: u64,
}

/// Something for the window to show: an Activity entry or a notification.
#[derive(Clone, Debug, PartialEq)]
pub enum Notice {
    History(history::Entry),
    Notify { title: String, body: String },
}

/// Results of review steps the Synced folders page shows. Shared, so the
/// page can draw them every frame without copying long lists.
#[derive(Clone, Debug)]
pub enum Review {
    Loading,
    Preview(Arc<Preview>),
    Pending(Arc<PendingReview>),
    Error(String),
}

/// What continuing past a safety stop would do, grouped once for display.
#[derive(Debug)]
pub struct PendingReview {
    /// Exactly what the user reviews; continuing requires it unchanged.
    pub changes: Vec<Pending>,
    pub deleted_here: Vec<String>,
    pub deleted_in_storage: Vec<String>,
    pub new_or_changed: Vec<String>,
}
impl PendingReview {
    pub fn new(changes: Vec<Pending>) -> Self {
        let paths = |keep: &dyn Fn(&Pending) -> bool| -> Vec<String> {
            changes
                .iter()
                .filter(|p| keep(p))
                .map(|p| p.path.clone())
                .collect()
        };
        let deleted = |side| move |p: &Pending| p.side == side && p.change == Change::Deleted;
        Self {
            deleted_here: paths(&deleted(Side::Local)),
            deleted_in_storage: paths(&deleted(Side::Cloud)),
            new_or_changed: paths(&|p| p.change != Change::Deleted),
            changes,
        }
    }
}

#[derive(Clone, Debug)]
enum Work {
    Sync {
        clean: bool,
    },
    /// Continue past a safety stop with exactly these reviewed changes.
    Continue(Vec<Pending>),
    Preview,
    FirstSync(Preview),
    Pending,
}
impl Work {
    /// Runs that change files, as opposed to read-only reviews.
    fn changes_files(&self) -> bool {
        matches!(
            self,
            Self::Sync { .. } | Self::Continue(_) | Self::FirstSync(_)
        )
    }
    /// Runs that need the folder to be set up, online and unpaused.
    fn needs_gate(&self) -> bool {
        matches!(self, Self::Sync { .. } | Self::Continue(_))
    }
}
enum Done {
    Sync(Outcome),
    Preview(Result<Preview, String>),
    FirstSync(Result<Outcome, String>),
    Pending(Result<Vec<Pending>, String>),
}
struct Running {
    id: String,
    work: Work,
    manual: bool,
    started: u64,
    cancel: Arc<AtomicBool>,
    /// When the run was asked to stop (paused or closing).
    cancelled_at: Option<Instant>,
    /// The finished work and the conflict copies counted after it.
    rx: Receiver<(Done, Option<usize>)>,
}
impl Running {
    fn cancel(&mut self) {
        self.cancel.store(true, Ordering::Relaxed);
        self.cancelled_at.get_or_insert_with(Instant::now);
    }
    fn cancelled(&self) -> bool {
        self.cancelled_at.is_some()
    }
}

/// A save waiting for its folder and storage checks.
struct EditCheck {
    pair: Pair,
    rx: Receiver<Result<(), String>>,
}

/// Does file writes on its own thread, in order, so the window never waits
/// for the disk. Counts unfinished writes, so closing can wait for them.
struct Writer<T> {
    tx: Sender<T>,
    rx: Receiver<Result<(), String>>,
    in_flight: usize,
    /// Set when the writer thread is gone, so the failure is reported.
    broken: Option<String>,
}
impl<T: Send + 'static> Writer<T> {
    fn start(name: &str, mut write: impl FnMut(T) -> Result<()> + Send + 'static) -> Self {
        let (tx, requests) = mpsc::channel::<T>();
        let (results, rx) = mpsc::channel();
        let spawned = std::thread::Builder::new()
            .name(name.into())
            .spawn(move || {
                for request in requests {
                    // A panic is reported like any failed write, so the
                    // count of unfinished writes stays right.
                    let result =
                        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| write(request)))
                            .unwrap_or_else(|_| {
                                Err(anyhow::anyhow!("the writer stopped unexpectedly"))
                            });
                    let _ = results.send(result.map_err(|e| format!("{e:#}")));
                }
            });
        Self {
            tx,
            rx,
            in_flight: 0,
            broken: spawned.err().map(|e| format!("Cannot start {name}: {e}")),
        }
    }
    fn send(&mut self, request: T) {
        if self.tx.send(request).is_ok() {
            self.in_flight += 1;
        } else {
            self.broken
                .get_or_insert_with(|| "the writer stopped unexpectedly".into());
        }
    }
    /// The result of the most recent finished write, if any finished. Every
    /// write is a complete snapshot, so a later success supersedes an
    /// earlier failure.
    fn latest(&mut self) -> Option<Result<(), String>> {
        let mut last = None;
        for result in self.rx.try_iter() {
            self.in_flight = self.in_flight.saturating_sub(1);
            last = Some(result);
        }
        match &self.broken {
            Some(e) => Some(Err(e.clone())),
            None => last,
        }
    }
}

/// A complete pair list to save, and the sync records it made obsolete.
struct SettingsSave {
    pairs: Vec<Pair>,
    obsolete: Vec<PathBuf>,
}

/// Saves the pair list, then deletes the sync records it made obsolete:
/// only after the save succeeded.
fn settings_writer(path: PathBuf, mut pairs: Pairs) -> Writer<SettingsSave> {
    Writer::start("vaultbox-sync-settings", move |save: SettingsSave| {
        pairs.items = save.pairs;
        pairs.save(&path)?;
        for dir in save.obsolete {
            let _ = fs::remove_dir_all(dir);
        }
        Ok(())
    })
}

pub struct Service {
    places: Locations,
    pairs: Pairs,
    load_error: Option<String>,
    save_error: Option<String>,
    status_error: Option<String>,
    store: Writer<SettingsSave>,
    edit: Option<EditCheck>,
    edit_result: Option<Result<(), String>>,
    status: HashMap<String, Status>,
    timers: HashMap<String, Timer>,
    pub review: HashMap<String, Review>,
    watcher: Option<Watcher>,
    watched: Vec<(String, PathBuf)>,
    unwatched: BTreeSet<String>,
    resume: Resume,
    epoch: Instant,
    running: Option<Running>,
    queued: Vec<(String, Work, bool)>,
    network: Network,
    written: Option<Instant>,
    dirty: bool,
    /// Vaultbox is closing: see [`Service::set_closing`].
    closing: Option<Instant>,
    last_clean: HashMap<String, u64>,
    status_writer: Writer<StatusFile>,
    /// Tests point rclone at a fixture configuration; the app uses the default.
    rclone_config: Option<PathBuf>,
}

impl Service {
    /// Reads the saved folders once at startup, like the catalog.
    pub fn new(places: Locations) -> Self {
        let (pairs, load_error) = match Pairs::load(&places.pairs_file()) {
            Ok(pairs) => (pairs, None),
            Err(e) => (Pairs::default(), Some(format!("{e:#}"))),
        };
        let previous: Option<StatusFile> = fs::read_to_string(places.status_file())
            .ok()
            .and_then(|t| serde_json::from_str(&t).ok())
            .filter(|f: &StatusFile| f.version == 1);
        let mut service = Self {
            status_writer: {
                let path = places.status_file();
                Writer::start("vaultbox-sync-status", move |file| {
                    write_status(&path, &file)
                })
            },
            store: settings_writer(places.pairs_file(), pairs.clone()),
            places,
            pairs,
            load_error,
            save_error: None,
            status_error: None,
            edit: None,
            edit_result: None,
            status: HashMap::new(),
            timers: HashMap::new(),
            review: HashMap::new(),
            watcher: None,
            watched: vec![],
            unwatched: BTreeSet::new(),
            resume: Resume::default(),
            epoch: Instant::now(),
            running: None,
            queued: vec![],
            network: Network::Unknown,
            written: None,
            dirty: true,
            closing: None,
            last_clean: HashMap::new(),
            rclone_config: None,
        };
        let now = service.ms();
        for pair in &service.pairs.items {
            let mut status = Status::default();
            if let Some(old) = previous
                .as_ref()
                .and_then(|f| f.pairs.iter().find(|p| p.local == pair.local))
            {
                status.last_success = old.last_success;
                status.last_attempt = old.last_attempt;
                status.conflicts = old.conflicts;
                if old.state == State::Synced {
                    status.state = State::Synced;
                    status.message = None;
                }
            }
            service.status.insert(pair.id.clone(), status);
            let mut timer = Timer::default();
            timer.trigger(now);
            service.timers.insert(pair.id.clone(), timer);
        }
        service
    }

    fn ms(&self) -> u64 {
        self.epoch.elapsed().as_millis() as u64
    }
    pub fn places(&self) -> &Locations {
        &self.places
    }
    pub fn pairs(&self) -> &[Pair] {
        &self.pairs.items
    }
    pub fn load_error(&self) -> Option<&str> {
        self.load_error.as_deref()
    }
    /// Set when saving synced-folder settings failed; changes made since
    /// then are kept in memory but may be lost when Vaultbox closes.
    pub fn save_error(&self) -> Option<&str> {
        self.save_error.as_deref()
    }
    pub fn status(&self, id: &str) -> Option<&Status> {
        self.status.get(id)
    }
    /// True while the folder has work running or queued, and for every
    /// folder while closing (nothing new can start then).
    pub fn busy(&self, id: &str) -> bool {
        self.closing.is_some() || self.is_running(id) || self.queued.iter().any(|(q, ..)| q == id)
    }
    pub fn running(&self) -> Option<&str> {
        self.running.as_ref().map(|r| r.id.as_str())
    }
    /// True while a save is being checked (folder and storage).
    pub fn edit_checking(&self) -> bool {
        self.edit.is_some()
    }
    /// The result of the last [`Service::save_pair`], once.
    pub fn take_edit_result(&mut self) -> Option<Result<(), String>> {
        self.edit_result.take()
    }
    /// Safe to close: no sync is running and every settings and status write
    /// finished. A save still being checked is dropped when closing. Writes
    /// stuck on a hung drive stop blocking after [`GIVE_UP_AFTER`] twice.
    pub fn idle(&self) -> bool {
        self.running.is_none() && self.store.in_flight == 0 && self.status_writer.in_flight == 0
            || self.given_up()
    }
    /// Closing has waited long enough for anything stuck on a hung drive.
    pub fn given_up(&self) -> bool {
        self.closing
            .is_some_and(|t| t.elapsed() >= 2 * GIVE_UP_AFTER)
    }
    /// While closing, a cancelled sync that has not stopped after
    /// [`GIVE_UP_AFTER`] (for example on a hung network drive) is left
    /// behind: rclone's lock and `--recover` handle it next time. The folder
    /// is recorded as waiting, never as still syncing.
    fn give_up_stuck_run(&mut self) {
        let Some(running) = &self.running else {
            return;
        };
        if running
            .cancelled_at
            .is_some_and(|t| t.elapsed() >= GIVE_UP_AFTER)
        {
            let id = running.id.clone();
            self.running = None;
            self.set_state(
                &id,
                State::Waiting,
                Some("The sync was stopped before it finished; it will run again.".into()),
            );
            self.dirty = true;
        }
    }
    /// Set when the status file could not be written.
    pub fn status_error(&self) -> Option<&str> {
        self.status_error.as_deref()
    }
    fn is_running(&self, id: &str) -> bool {
        self.running.as_ref().is_some_and(|r| r.id == id)
    }
    /// Saves the pair list in the background; `obsolete` sync records are
    /// deleted once the save succeeded.
    fn save_pairs(&mut self, obsolete: Vec<PathBuf>) {
        self.store.send(SettingsSave {
            pairs: self.pairs.items.clone(),
            obsolete,
        });
    }
    /// False when the folder could not be watched (too many folders for the
    /// system's watch limit); it then syncs on its cloud check only.
    pub fn watching(&self, id: &str) -> bool {
        self.watcher.is_some() && !self.unwatched.contains(id)
    }

    /// One line for the tray, for example "Notes synced 14:02".
    pub fn summary(&self) -> Option<String> {
        let enabled: Vec<_> = self.pairs.items.iter().filter(|p| p.enabled).collect();
        let only = match enabled.as_slice() {
            [] => return None,
            [one] => Some(one.name.as_str()),
            _ => None,
        };
        let status = |p: &Pair| self.status.get(&p.id).cloned().unwrap_or_default();
        let attention = enabled
            .iter()
            .filter(|p| status(p).state.needs_user())
            .count();
        let last = enabled.iter().filter_map(|p| status(p).last_success).max();
        Some(match (only, self.running.is_some()) {
            (Some(name), true) => format!("{name} syncing"),
            (None, true) => "Synced folders syncing".into(),
            (Some(name), false) if attention > 0 => format!("{name} needs attention"),
            (None, false) if attention > 0 => format!("{attention} synced folders need attention"),
            (Some(name), false) => match (status(enabled[0]).state, last) {
                (State::Synced, Some(t)) => format!("{name} synced {}", short_time(t)),
                (state, _) => format!("{name}: {}", state.label().to_lowercase()),
            },
            (None, false) => {
                let waiting = enabled.iter().any(|p| status(p).state != State::Synced);
                match (waiting, last) {
                    (false, Some(t)) => {
                        format!("Synced folders up to date, last {}", short_time(t))
                    }
                    (false, None) => "Synced folders up to date".into(),
                    (true, _) => "Synced folders waiting".into(),
                }
            }
        })
    }

    fn forbidden(&self, ctx: &SyncContext) -> Forbidden {
        let mut paths = self.places.private_folders();
        for profile in ctx.profiles {
            paths.push(profile.config.vault_mount.clone());
            paths.push(profile.config.backup_mount.clone());
            // A folder holding a backup password file would upload it.
            paths.extend(profile.config.password_file.clone());
        }
        paths.retain(|p| p.is_absolute() && p != Path::new("/"));
        Forbidden {
            home: self.places.home.clone(),
            paths,
        }
    }

    /// Checks and saves a new or edited pair. Quick checks answer at once;
    /// the folder check and, for a new or moved folder, the storage
    /// reachability check run in the background. The result arrives through
    /// [`Service::take_edit_result`].
    pub fn save_pair(&mut self, pair: Pair, ctx: &SyncContext) -> Result<()> {
        pair.validate()?;
        let profile = ctx
            .profiles
            .iter()
            .find(|p| p.id == pair.provider_id)
            .context("Choose a storage for this folder")?;
        ensure!(
            profile.config == pair.config,
            "The storage settings changed; choose the storage again"
        );
        ensure!(self.edit.is_none(), "Wait for the previous save to finish");
        ensure!(
            !self.busy(&pair.id),
            "Wait for this folder's sync to finish before editing it"
        );
        check_overlaps(&self.with_pair(&pair))?;
        let reach = self
            .pairs
            .items
            .iter()
            .find(|p| p.id == pair.id)
            .is_none_or(|existing| moved(existing, &pair));
        let forbidden = self.forbidden(ctx);
        let rclone_config = self.rclone_config.clone();
        let candidate = pair.clone();
        let (tx, rx) = mpsc::channel();
        std::thread::Builder::new()
            .name("vaultbox-sync-check".into())
            .spawn(move || {
                let mountinfo = fs::read_to_string("/proc/self/mountinfo").unwrap_or_default();
                let mut result = check_local(&candidate, &forbidden, &mountinfo);
                if result.is_ok() && reach {
                    let runtime = rclone_for(&candidate.config, rclone_config.as_deref());
                    result = check_reachable(&runtime, &AtomicBool::new(false));
                }
                let _ = tx.send(result.map_err(|e| format!("{e:#}")));
            })
            .context("Cannot start the folder check")?;
        self.edit = Some(EditCheck { pair, rx });
        Ok(())
    }

    /// The pair list with `pair` added or replacing its earlier version.
    fn with_pair(&self, pair: &Pair) -> Vec<Pair> {
        let mut items = self.pairs.items.clone();
        match items.iter_mut().find(|p| p.id == pair.id) {
            Some(existing) => *existing = pair.clone(),
            None => items.push(pair.clone()),
        }
        items
    }

    /// Applies a save whose checks passed.
    fn finish_edit(&mut self) {
        let Some(check) = &self.edit else {
            return;
        };
        let result = match check.rx.try_recv() {
            Ok(result) => result,
            Err(mpsc::TryRecvError::Empty) => return,
            Err(mpsc::TryRecvError::Disconnected) => {
                Err("The folder check stopped unexpectedly".into())
            }
        };
        let Some(EditCheck { pair, .. }) = self.edit.take() else {
            return;
        };
        let result = result.and_then(|()| {
            if self.busy(&pair.id) {
                return Err("Wait for this folder's sync to finish before editing it".into());
            }
            check_overlaps(&self.with_pair(&pair)).map_err(|e| format!("{e:#}"))
        });
        if result.is_ok() {
            let existing = self.pairs.items.iter().find(|p| p.id == pair.id);
            let moved = existing.is_some_and(|e| moved(e, &pair));
            let established = existing
                .filter(|_| !moved)
                .and_then(|e| e.established.clone());
            let saved = Pair {
                established,
                ..pair
            };
            let obsolete = if moved {
                vec![self.places.workdir(&saved.id)]
            } else {
                vec![]
            };
            let id = saved.id.clone();
            self.pairs.items = self.with_pair(&saved);
            self.save_pairs(obsolete);
            if moved {
                self.review.remove(&id);
            }
            let now = self.ms();
            self.status.entry(id.clone()).or_default();
            self.timers.entry(id).or_default().trigger(now);
            self.dirty = true;
        }
        self.edit_result = Some(result);
    }

    /// Removes a pair. Its files and safety copies stay; its sync records
    /// are removed once the change is saved.
    pub fn remove_pair(&mut self, id: &str) -> Result<()> {
        ensure!(
            !self.busy(id),
            "Wait for this folder's sync to finish before removing it"
        );
        self.pairs.items.retain(|p| p.id != id);
        self.save_pairs(vec![self.places.workdir(id)]);
        self.status.remove(id);
        self.timers.remove(id);
        self.review.remove(id);
        self.dirty = true;
        Ok(())
    }

    pub fn set_enabled(&mut self, id: &str, enabled: bool) -> Result<()> {
        let pair = self
            .pairs
            .items
            .iter_mut()
            .find(|p| p.id == id)
            .context("Synced folder not found")?;
        pair.enabled = enabled;
        self.save_pairs(vec![]);
        if enabled {
            let now = self.ms();
            self.timers.entry(id.into()).or_default().trigger(now);
            if let Some(status) = self.status.get_mut(id) {
                status.state = State::Waiting;
                status.message = Some("Resumed; syncing shortly".into());
            }
        } else if let Some(running) = &mut self.running
            && running.id == id
        {
            running.cancel();
        }
        self.dirty = true;
        Ok(())
    }

    /// Changes one pair's saved record and saves it in the background.
    fn update_pair(&mut self, id: &str, change: impl FnOnce(&mut Pair)) {
        if let Some(pair) = self.pairs.items.iter_mut().find(|p| p.id == id) {
            change(pair);
            self.save_pairs(vec![]);
        }
    }

    /// Keeps each pair on its storage's current settings. If the storage now
    /// points somewhere else, the old sync records describe a different place:
    /// the pair needs a new reviewed first sync.
    fn follow_storages(&mut self, ctx: &SyncContext) {
        let mut changed = false;
        let mut moved_ids = vec![];
        let running = self.running().map(str::to_owned);
        for pair in &mut self.pairs.items {
            if running.as_ref() == Some(&pair.id) {
                continue;
            }
            let Some(profile) = ctx.profiles.iter().find(|p| p.id == pair.provider_id) else {
                continue;
            };
            if profile.config == pair.config {
                continue;
            }
            if storage_root(&profile.config) != storage_root(&pair.config)
                && pair.established.take().is_some()
            {
                moved_ids.push(pair.id.clone());
            }
            pair.config = profile.config.clone();
            changed = true;
        }
        if changed {
            self.save_pairs(vec![]);
            self.dirty = true;
        }
        for id in moved_ids {
            self.review.remove(&id);
            self.queued.retain(|(q, ..)| *q != id);
            if let Some(status) = self.status.get_mut(&id) {
                status.blocked = false;
            }
            self.set_state(
                &id,
                State::NeedsReview,
                Some(
                    "The storage's location changed. Review a new first sync; nothing was changed."
                        .into(),
                ),
            );
        }
    }

    /// "Sync now": runs as soon as possible, even after a safety stop (the
    /// stop will simply trigger again if the situation has not changed).
    pub fn sync_now(&mut self, id: &str) {
        if let Some(status) = self.status.get_mut(id) {
            status.blocked = false;
        }
        let now = self.ms();
        if let Some(timer) = self.timers.get_mut(id) {
            timer.reset_backoff();
            timer.trigger(now);
        }
        self.queue(id, Work::Sync { clean: false }, true);
    }
    pub fn request_preview(&mut self, id: &str) {
        if self.closing.is_some() {
            return;
        }
        self.review.insert(id.into(), Review::Loading);
        self.queue(id, Work::Preview, true);
    }
    pub fn start_first_sync(&mut self, id: &str, reviewed: Preview) {
        if self.closing.is_some() {
            return;
        }
        self.review.remove(id);
        self.queue(id, Work::FirstSync(reviewed), true);
    }
    pub fn request_pending(&mut self, id: &str) {
        if self.closing.is_some() {
            return;
        }
        self.review.insert(id.into(), Review::Loading);
        self.queue(id, Work::Pending, true);
    }
    /// Continues past a safety stop with exactly the changes the user
    /// reviewed; if anything differs by then, the folder asks again.
    pub fn force_reviewed(&mut self, id: &str, reviewed: Vec<Pending>) {
        if self.closing.is_some() {
            return;
        }
        self.review.remove(id);
        if let Some(status) = self.status.get_mut(id) {
            status.blocked = false;
        }
        self.queue(id, Work::Continue(reviewed), true);
    }
    fn queue(&mut self, id: &str, work: Work, manual: bool) {
        if self.closing.is_some() {
            return;
        }
        self.queued.retain(|(q, ..)| q != id);
        self.queued.push((id.into(), work, manual));
    }
    /// Follows Vaultbox closing. While closing, the running sync is
    /// cancelled, a save still being checked is dropped and nothing new
    /// starts; keep polling until [`Service::idle`]. If the user keeps
    /// Vaultbox open after all, syncing simply resumes.
    pub fn set_closing(&mut self, closing: bool) {
        if closing == self.closing.is_some() {
            return;
        }
        self.closing = closing.then(Instant::now);
        if !closing {
            return;
        }
        self.queued.clear();
        self.edit = None;
        // Requests that will never run must not wait forever on the page.
        self.review.retain(|_, r| !matches!(r, Review::Loading));
        if let Some(running) = &mut self.running {
            running.cancel();
        }
    }

    fn set_state(&mut self, id: &str, state: State, message: Option<String>) {
        if let Some(status) = self.status.get_mut(id)
            && (status.state != state || status.message != message)
        {
            status.state = state;
            status.message = message;
            self.dirty = true;
        }
    }

    /// Why a pair cannot run now, as the state and message to show.
    fn gate(&self, pair: &Pair, ctx: &SyncContext) -> Option<(State, String)> {
        if !pair.enabled {
            return Some((State::Paused, "Paused".into()));
        }
        if pair.needs_first_sync() {
            return Some((
                State::NeedsReview,
                "Review the first sync to start syncing this folder.".into(),
            ));
        }
        if !ctx.profiles.iter().any(|p| p.id == pair.provider_id) {
            return Some((
                State::Error,
                "The storage this folder uses was removed. Edit the synced folder to choose another.".into(),
            ));
        }
        if ctx.network == Network::Offline {
            return Some((State::Waiting, "Waiting for a network connection".into()));
        }
        if ctx.cloud_locked {
            return Some((
                State::Waiting,
                "Unlock cloud credentials in Vaultbox to sync".into(),
            ));
        }
        None
    }

    /// Advances triggers and the running sync. Call often (every frame is
    /// fine): it never waits for the disk or the network.
    pub fn poll(&mut self, ctx: &SyncContext) -> Vec<Notice> {
        if let Some(result) = self.store.latest() {
            self.save_error = result.err().map(|e| {
                format!("Synced folder changes could not be saved: {e}. They apply until Vaultbox closes.")
            });
        }
        if let Some(result) = self.status_writer.latest() {
            self.status_error = result
                .err()
                .map(|e| format!("The sync status file could not be written: {e}"));
        }
        self.finish_edit();
        let notices = self.finish(ctx);
        if self.closing.is_some() {
            self.give_up_stuck_run();
            // Still publish the final state (for example "waiting" after a
            // cancelled sync); closing waits for the write.
            self.publish();
            return notices;
        }
        self.follow_storages(ctx);
        let now_ms = self.ms();
        self.refresh_watcher();
        let mut changed = vec![];
        if let Some(watcher) = &self.watcher {
            for event in watcher.drain() {
                match event {
                    Event::Changed(id) => changed.push(id),
                    Event::Overflow => {
                        changed.extend(self.pairs.items.iter().map(|p| p.id.clone()))
                    }
                    Event::Unwatched(id) => {
                        self.unwatched.insert(id);
                    }
                }
            }
        }
        for id in changed {
            if let Some(timer) = self.timers.get_mut(&id) {
                timer.local_change(now_ms);
            }
        }
        let reconnected = self.network == Network::Offline && ctx.network == Network::Available;
        self.network = ctx.network;
        let woke = self.resume.check();
        if reconnected || woke {
            for timer in self.timers.values_mut() {
                timer.reset_backoff();
                timer.trigger(now_ms);
            }
            self.dirty = true;
        }

        // Settle the shown state of idle pairs and pick the next run.
        let pairs = self.pairs.items.clone();
        for pair in &pairs {
            if self.is_running(&pair.id) {
                continue;
            }
            if let Some((state, message)) = self.gate(pair, ctx) {
                let blocked = self.status.get(&pair.id).is_some_and(|s| s.blocked);
                if !(blocked && state == State::NeedsReview) {
                    self.set_state(&pair.id, state, Some(message));
                }
                continue;
            }
            let status = self.status.get(&pair.id).cloned().unwrap_or_default();
            if status.blocked {
                continue;
            }
            let due = self.timers.get(&pair.id).and_then(Timer::due);
            if due.is_some_and(|d| d <= now_ms) && !self.queued.iter().any(|(q, ..)| q == &pair.id)
            {
                let clean = self
                    .last_clean
                    .get(&pair.id)
                    .is_none_or(|t| ctx.now.saturating_sub(*t) >= CLEAN_EVERY);
                self.queued
                    .push((pair.id.clone(), Work::Sync { clean }, false));
            }
        }
        // Settings being saved may remove sync records; wait for them.
        if self.running.is_none() && self.store.in_flight == 0 {
            self.start_next(ctx);
        }
        self.publish();
        notices
    }

    fn refresh_watcher(&mut self) {
        let wanted: Vec<_> = self
            .pairs
            .items
            .iter()
            .filter(|p| p.enabled && !p.needs_first_sync())
            .map(|p| (p.id.clone(), p.local.clone()))
            .collect();
        if wanted != self.watched {
            self.watcher = None;
            self.unwatched.clear();
            self.watcher = (!wanted.is_empty()).then(|| Watcher::start(wanted.clone()));
            self.watched = wanted;
        }
    }

    fn start_next(&mut self, ctx: &SyncContext) {
        while !self.queued.is_empty() {
            let (id, work, manual) = self.queued.remove(0);
            let Some(pair) = self.pairs.items.iter().find(|p| p.id == id).cloned() else {
                continue;
            };
            // Review steps may run before the first sync; syncs need the gate.
            if let Some((state, message)) = self.gate(&pair, ctx) {
                let review_only = !work.needs_gate() && state == State::NeedsReview;
                if !review_only {
                    if !work.needs_gate() {
                        self.review
                            .insert(id.clone(), Review::Error(message.clone()));
                    }
                    self.set_state(&id, state, Some(message));
                    continue;
                }
            }
            if work.changes_files() {
                if let Some(timer) = self.timers.get_mut(&id) {
                    timer.started();
                }
                if let Some(status) = self.status.get_mut(&id) {
                    status.last_attempt = Some(ctx.now);
                }
                self.set_state(&id, State::Syncing, None);
            }
            let cancel = Arc::new(AtomicBool::new(false));
            let (tx, rx) = mpsc::channel();
            let places = self.places.clone();
            let forbidden = self.forbidden(ctx);
            let rclone_config = self.rclone_config.clone();
            let flag = cancel.clone();
            let job = work.clone();
            let now = ctx.now;
            let _ = std::thread::Builder::new()
                .name("vaultbox-sync".into())
                .spawn(move || {
                    // The folder is checked here, not on the window's
                    // thread: a stalled network drive must not freeze it.
                    let mountinfo = fs::read_to_string("/proc/self/mountinfo").unwrap_or_default();
                    let engine = check_local(&pair, &forbidden, &mountinfo)
                        .map(|()| Engine {
                            runtime: rclone_for(&pair.config, rclone_config.as_deref()),
                            pair: &pair,
                            places: &places,
                        })
                        .map_err(|e| format!("{e:#}"));
                    let done = run(engine.as_ref(), &job, now, &flag);
                    let _ = tx.send((done, Some(conflict_copies(&pair.local))));
                });
            self.running = Some(Running {
                id,
                work,
                manual,
                started: ctx.now,
                cancel,
                cancelled_at: None,
                rx,
            });
            return;
        }
    }

    fn finish(&mut self, ctx: &SyncContext) -> Vec<Notice> {
        let Some(running) = self.running.as_ref() else {
            return vec![];
        };
        let (done, conflicts) = match running.rx.try_recv() {
            Ok(result) => result,
            Err(mpsc::TryRecvError::Empty) => return vec![],
            Err(mpsc::TryRecvError::Disconnected) => (
                run(
                    Err(&"The sync worker stopped unexpectedly".to_string()),
                    &running.work,
                    ctx.now,
                    &AtomicBool::new(false),
                ),
                None,
            ),
        };
        let Some(running) = self.running.take() else {
            return vec![];
        };
        let id = running.id.clone();
        let Some(pair) = self.pairs.items.iter().find(|p| p.id == id).cloned() else {
            return vec![];
        };
        if let Some(status) = self.status.get_mut(&id)
            && let Some(conflicts) = conflicts
        {
            status.conflicts = conflicts;
        }
        self.dirty = true;
        // A run stopped by pausing or closing did not fail: it will simply
        // run again, and an interrupted review can be started again.
        let done = if running.cancelled() {
            match done {
                Done::Sync(Outcome::Failed(_)) | Done::FirstSync(Err(_)) => {
                    Done::Sync(Outcome::Waiting(
                        "The sync was stopped before it finished; it will run again.".into(),
                    ))
                }
                Done::Preview(Err(_)) | Done::Pending(Err(_)) => {
                    self.review.remove(&id);
                    return vec![];
                }
                done => done,
            }
        } else {
            done
        };
        let outcome = match done {
            Done::Preview(result) => {
                self.review.insert(
                    id.clone(),
                    result.map_or_else(Review::Error, |p| Review::Preview(Arc::new(p))),
                );
                self.settle_after_review(&pair, ctx);
                return vec![];
            }
            Done::Pending(result) => {
                self.review.insert(
                    id.clone(),
                    result.map_or_else(Review::Error, |p| {
                        Review::Pending(Arc::new(PendingReview::new(p)))
                    }),
                );
                return vec![];
            }
            Done::FirstSync(Err(e)) => {
                self.review.insert(id.clone(), Review::Error(e.clone()));
                Outcome::Failed(e)
            }
            Done::FirstSync(Ok(outcome)) => {
                if matches!(outcome, Outcome::Synced { .. }) {
                    let at = ctx.now;
                    self.update_pair(&id, |p| {
                        p.established = Some(Established {
                            filters_sha256: p.filters_sha256(),
                            at,
                        });
                    });
                }
                outcome
            }
            Done::Sync(outcome) => {
                if let Work::Sync { clean: true } = running.work {
                    self.last_clean.insert(id.clone(), ctx.now);
                }
                outcome
            }
        };
        self.record(&pair, &running, outcome, ctx)
    }

    fn settle_after_review(&mut self, pair: &Pair, ctx: &SyncContext) {
        if let Some((state, message)) = self.gate(pair, ctx) {
            self.set_state(&pair.id, state, Some(message));
        }
    }

    /// Records an outcome: state, timers, Activity entry and notifications.
    /// Notifications name the folder but never paths or error details.
    fn record(
        &mut self,
        pair: &Pair,
        running: &Running,
        outcome: Outcome,
        ctx: &SyncContext,
    ) -> Vec<Notice> {
        let mut notices = vec![];
        let now_ms = self.ms();
        if let Some(timer) = self.timers.get_mut(&pair.id) {
            timer.finished(&outcome, now_ms, pair.poll_minutes);
        }
        let previous = self.status.get(&pair.id).cloned().unwrap_or_default();
        let entry = |outcome: &str, detail: String| {
            Notice::History(history::Entry {
                time: ctx.now,
                provider_id: pair.provider_id.clone(),
                provider_name: pair.config.name.clone(),
                action: format!("Sync folder · {}", pair.name),
                source: if running.manual {
                    "Manual"
                } else {
                    "Automatic"
                }
                .into(),
                outcome: outcome.into(),
                seconds: ctx.now.saturating_sub(running.started) as f64,
                detail,
            })
        };
        let notify = |title: &str, body: String| Notice::Notify {
            title: format!("Vaultbox · {title}"),
            body,
        };
        match &outcome {
            Outcome::Synced { changes, conflicts } => {
                if let Some(status) = self.status.get_mut(&pair.id) {
                    status.last_success = Some(ctx.now);
                    status.failing_since = None;
                    status.alerted = false;
                    status.blocked = false;
                }
                self.set_state(&pair.id, State::Synced, None);
                if let Work::FirstSync(reviewed) = &running.work {
                    // A resync prints no per-path change counts; report the
                    // reviewed preview, which is what the user approved.
                    let mut detail = format!(
                        "First sync between {} and {}: {} file(s) copied to the storage, {} copied to this computer, {} already the same.",
                        pair.local.display(),
                        pair.config.name,
                        reviewed.to_cloud.len(),
                        reviewed.to_local.len(),
                        reviewed.same
                    );
                    if !reviewed.differ.is_empty() {
                        detail.push_str(&format!(
                            " {} file(s) differed: the newer version kept its name and the older one was kept as a .conflict copy.",
                            reviewed.differ.len()
                        ));
                        notices.push(notify(
                            "Conflict copy kept",
                            format!(
                                "{}: {} file(s) differed at the first sync. The newer version kept its name; the older one is saved next to it as name.conflictN. Nothing was lost.",
                                pair.name,
                                reviewed.differ.len()
                            ),
                        ));
                    }
                    notices.push(entry("Succeeded", detail));
                } else if *changes > 0 || *conflicts > 0 {
                    let mut detail = format!(
                        "{changes} change(s) synced between {} and {}.",
                        pair.local.display(),
                        pair.config.name
                    );
                    if *conflicts > 0 {
                        detail.push_str(&format!(
                            " {conflicts} file(s) changed on both sides: the newer version kept its name and the older one was kept as a .conflict copy."
                        ));
                    }
                    notices.push(entry("Succeeded", detail));
                }
                if *conflicts > 0 {
                    notices.push(notify(
                        "Conflict copy kept",
                        format!(
                            "{}: {conflicts} file(s) changed in both places. The newer version kept its name; the older one is saved next to it as name.conflictN. Nothing was lost.",
                            pair.name
                        ),
                    ));
                }
            }
            Outcome::NeedsFirstSync(message) => {
                // The records cannot be used again: only a new reviewed
                // first sync can continue. The page shows its preview.
                self.update_pair(&pair.id, |p| p.established = None);
                if let Some(status) = self.status.get_mut(&pair.id) {
                    status.blocked = false;
                }
                self.set_state(&pair.id, State::NeedsReview, Some(message.clone()));
                if previous.state != State::NeedsReview
                    || previous.message.as_deref() != Some(message)
                {
                    notices.push(entry("Needs review", message.clone()));
                    notices.push(notify(
                        "Sync needs your review",
                        format!(
                            "{}: review a new first sync. Open Synced folders.",
                            pair.name
                        ),
                    ));
                }
            }
            Outcome::NeedsReview(message) => {
                if let Some(status) = self.status.get_mut(&pair.id) {
                    status.blocked = true;
                }
                self.set_state(&pair.id, State::NeedsReview, Some(message.clone()));
                if previous.state != State::NeedsReview
                    || previous.message.as_deref() != Some(message)
                {
                    notices.push(entry("Needs review", message.clone()));
                    notices.push(notify(
                        "Sync needs your review",
                        format!("{}: sync stopped before changing files. Open Synced folders to review.", pair.name),
                    ));
                }
            }
            Outcome::Waiting(message) | Outcome::Failed(message) => {
                let failed = matches!(outcome, Outcome::Failed(_));
                let state = if failed { State::Error } else { State::Waiting };
                self.set_state(&pair.id, state, Some(message.clone()));
                // Waiting (storage down, credentials locked, offline) is
                // quiet: only real failures count toward the alert.
                if !failed {
                    return notices;
                }
                let since = previous.failing_since.unwrap_or(ctx.now);
                if let Some(status) = self.status.get_mut(&pair.id) {
                    status.failing_since = Some(since);
                }
                if previous.state != State::Error || previous.message.as_deref() != Some(message) {
                    notices.push(entry("Failed", message.clone()));
                }
                if !previous.alerted && ctx.now.saturating_sub(since) >= ALERT_AFTER {
                    if let Some(status) = self.status.get_mut(&pair.id) {
                        status.alerted = true;
                    }
                    notices.push(notify(
                        "Sync is not working",
                        format!(
                            "{} has not synced for over 30 minutes. Your local files are safe; Vaultbox keeps trying. Open Synced folders for details.",
                            pair.name
                        ),
                    ));
                }
            }
        }
        notices
    }

    /// Builds the status file and writes it when something changed or the
    /// heartbeat is due.
    fn publish(&mut self) {
        let due = self.written.is_none_or(|w| w.elapsed() >= HEARTBEAT);
        if !(self.dirty || due) {
            return;
        }
        self.dirty = false;
        self.written = Some(Instant::now());
        let file = self.status_file();
        self.status_writer.send(file);
    }

    pub fn status_file(&self) -> StatusFile {
        StatusFile {
            version: 1,
            pairs: self
                .pairs
                .items
                .iter()
                .map(|pair| {
                    let status = self.status.get(&pair.id).cloned().unwrap_or_default();
                    let state = if !pair.enabled {
                        State::Paused
                    } else if self
                        .running
                        .as_ref()
                        .filter(|r| r.work.changes_files())
                        .is_some_and(|r| r.id == pair.id)
                    {
                        State::Syncing
                    } else {
                        status.state
                    };
                    FilePair {
                        name: pair.name.clone(),
                        local: pair.local.clone(),
                        remote: remote_in(&pair.config, &pair.remote_path),
                        state,
                        last_success: status.last_success,
                        last_attempt: status.last_attempt,
                        // Error text comes from rclone and can name files or
                        // remote paths: other programs get a fixed sentence,
                        // the details stay on Vaultbox's page.
                        message: match state {
                            State::Syncing => None,
                            State::Error => Some(
                                "Sync failed. Open Synced folders in Vaultbox for details.".into(),
                            ),
                            _ => status.message.clone(),
                        },
                        conflicts: status.conflicts,
                    }
                })
                .collect(),
        }
    }
}

/// Whether an edit points the pair at a different folder or storage place,
/// so its sync records no longer apply.
fn moved(existing: &Pair, edited: &Pair) -> bool {
    existing.local != edited.local
        || existing.remote_path != edited.remote_path
        || existing.provider_id != edited.provider_id
        || storage_root(&existing.config) != storage_root(&edited.config)
}

/// Runs one piece of work. `engine` is an error when the folder check
/// refused to start it (or the worker was lost); each kind of work reports
/// that in its own way.
fn run(engine: Result<&Engine, &String>, work: &Work, now: u64, cancel: &AtomicBool) -> Done {
    let failed = |e: &String| e.clone();
    match work {
        Work::Sync { clean } => Done::Sync(match engine {
            Err(e) => Outcome::Failed(failed(e)),
            Ok(engine) => {
                let outcome = engine.sync(now, cancel);
                if *clean && matches!(outcome, Outcome::Synced { .. }) {
                    let _ = engine.clean_safety(now, cancel);
                }
                outcome
            }
        }),
        Work::Continue(reviewed) => Done::Sync(match engine {
            Err(e) => Outcome::Failed(failed(e)),
            Ok(engine) => engine.sync_reviewed(reviewed, now, cancel),
        }),
        Work::Preview => Done::Preview(
            engine
                .map_err(failed)
                .and_then(|engine| engine.preview(cancel).map_err(|e| format!("{e:#}"))),
        ),
        Work::FirstSync(reviewed) => Done::FirstSync(engine.map_err(failed).and_then(|engine| {
            engine
                .first_sync(reviewed, now, cancel)
                .map_err(|e| format!("{e:#}"))
        })),
        Work::Pending => Done::Pending(
            engine
                .map_err(failed)
                .and_then(|engine| engine.pending(now, cancel).map_err(|e| format!("{e:#}"))),
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn debounce_waits_for_a_quiet_moment() {
        let mut t = Timer::default();
        assert_eq!(t.due(), None);
        t.local_change(0);
        assert_eq!(t.due(), Some(5_000));
        t.local_change(4_000);
        assert_eq!(
            t.due(),
            Some(9_000),
            "each change restarts the quiet period"
        );
        for now in (8_000..70_000).step_by(4_000) {
            t.local_change(now);
        }
        assert_eq!(
            t.due(),
            Some(73_000),
            "only a quiet moment triggers a local sync"
        );
        t.trigger(70_000);
        assert_eq!(t.due(), Some(70_000), "the cloud check still runs");
        t.started();
        assert_eq!(t.due(), None);
    }

    #[test]
    fn outcomes_plan_the_next_run() {
        let mut t = Timer::default();
        t.finished(
            &Outcome::Synced {
                changes: 0,
                conflicts: 0,
            },
            1_000,
            5,
        );
        assert_eq!(
            t.due(),
            Some(301_000),
            "cloud check after the poll interval"
        );
        let mut t = Timer::default();
        for expected in [60_000, 120_000, 300_000, 600_000, 600_000] {
            t.started();
            t.finished(&Outcome::Waiting("offline".into()), 0, 5);
            assert_eq!(t.due(), Some(expected));
        }
        t.started();
        t.finished(
            &Outcome::Synced {
                changes: 1,
                conflicts: 0,
            },
            0,
            5,
        );
        assert_eq!(t.due(), Some(300_000), "success resets the backoff");
        let mut t = Timer::default();
        t.finished(&Outcome::NeedsReview("stop".into()), 0, 5);
        assert_eq!(t.due(), None, "safety stops wait for the user");
        let mut t = Timer::default();
        t.started();
        t.local_change(10);
        t.finished(
            &Outcome::Synced {
                changes: 0,
                conflicts: 0,
            },
            20,
            5,
        );
        assert_eq!(
            t.due(),
            Some(5_010),
            "changes during a run sync right after it"
        );
        t.trigger(7);
        assert_eq!(t.due(), Some(7));
    }

    fn context(profiles: &[Profile], network: Network, now: u64) -> SyncContext<'_> {
        SyncContext {
            profiles,
            network,
            cloud_locked: false,
            now,
        }
    }

    /// A run that already finished with `done`, as if its worker reported.
    fn finished_run(service: &mut Service, work: Work, done: Done, cancelled: bool) {
        let (tx, rx) = mpsc::channel();
        tx.send((done, None)).unwrap();
        service.running = Some(Running {
            id: "minni".into(),
            work,
            manual: false,
            started: 0,
            cancel: Arc::new(AtomicBool::new(cancelled)),
            cancelled_at: cancelled.then(Instant::now),
            rx,
        });
    }

    struct Fixture {
        _dir: tempfile::TempDir,
        root: PathBuf,
        local: PathBuf,
        cloud: PathBuf,
        profiles: Vec<Profile>,
        service: Service,
        /// The wall clock the service sees; tests move it forward.
        now: u64,
        cloud_locked: bool,
    }
    impl Fixture {
        fn new() -> Self {
            let dir = tempfile::tempdir().unwrap();
            let root = fs::canonicalize(dir.path()).unwrap();
            let local = root.join("Minni");
            fs::create_dir_all(local.join("notes")).unwrap();
            fs::create_dir_all(root.join("storage")).unwrap();
            fs::write(root.join("rclone.conf"), "[fixture]\ntype = local\n").unwrap();
            let mut config = vaultbox::Config::defaults(&root);
            config.vault_remote = format!("fixture:{}", root.join("storage").display());
            config.vault_mount = root.join("mounts/vault");
            config.backup_mount = root.join("mounts/backup");
            let places = Locations {
                home: root.clone(),
                config: root.join("config/vaultbox"),
                rclone_config: root.join("config/rclone/rclone.conf"),
                state: root.join("state/vaultbox/sync"),
                safety: root.join("data/vaultbox/sync-safety"),
                status: root.join("state/vaultbox/sync-status.json"),
                host_private: vec![],
            };
            let mut service = Service::new(places);
            service.rclone_config = Some(root.join("rclone.conf"));
            Self {
                cloud: root.join("storage/Minni"),
                profiles: vec![Profile {
                    id: "fixture".into(),
                    config,
                }],
                _dir: dir,
                root,
                local,
                service,
                now: history::now(),
                cloud_locked: false,
            }
        }

        /// Polls until `done` holds, collecting notices.
        fn poll_until(&mut self, network: Network, done: impl Fn(&Service) -> bool) -> Vec<Notice> {
            let deadline = Instant::now() + Duration::from_secs(30);
            let mut notices = vec![];
            loop {
                let profiles = self.profiles.clone();
                let mut ctx = context(&profiles, network, self.now);
                ctx.cloud_locked = self.cloud_locked;
                notices.extend(self.service.poll(&ctx));
                if done(&self.service) {
                    return notices;
                }
                assert!(
                    Instant::now() < deadline,
                    "timed out; status {:?}",
                    self.service.status("minni")
                );
                std::thread::sleep(Duration::from_millis(20));
            }
        }
        /// Saves a pair and waits for the background checks and the save.
        fn save(&mut self, pair: Pair) -> Result<(), String> {
            let profiles = self.profiles.clone();
            self.service
                .save_pair(pair, &context(&profiles, Network::Available, self.now))
                .map_err(|e| format!("{e:#}"))?;
            let mut result = None;
            self.poll_until(Network::Available, |s| !s.edit_checking());
            while result.is_none() {
                result = self.service.take_edit_result();
            }
            self.poll_until(Network::Available, |s| s.store.in_flight == 0);
            result.unwrap()
        }
        fn minni(&self) -> Pair {
            let mut pair =
                crate::sync_pairs::tests::pair(&self.root, "minni", &self.local, "Minni");
            pair.name = "Minni notes".into();
            pair.config = self.profiles[0].config.clone();
            pair
        }
        /// Saves the Minni pair and runs its reviewed first sync.
        fn establish(&mut self) {
            self.save(self.minni()).unwrap();
            self.service.request_preview("minni");
            self.poll_until(Network::Available, |s| {
                matches!(s.review.get("minni"), Some(Review::Preview(_)))
            });
            let Some(Review::Preview(preview)) = self.service.review.get("minni").cloned() else {
                unreachable!()
            };
            self.service.start_first_sync("minni", (*preview).clone());
            self.poll_until(Network::Available, |s| {
                s.status("minni")
                    .is_some_and(|st| st.state == State::Synced)
                    && s.store.in_flight == 0
            });
        }
        fn saved(&self) -> Pairs {
            Pairs::load(&self.service.places().pairs_file()).unwrap()
        }
        /// Polls until the written status file satisfies `want`.
        fn status_file(&mut self, want: impl Fn(&serde_json::Value) -> bool) -> serde_json::Value {
            let path = self.service.places().status_file();
            let deadline = Instant::now() + Duration::from_secs(10);
            loop {
                if let Ok(text) = fs::read_to_string(&path)
                    && let Ok(value) = serde_json::from_str::<serde_json::Value>(&text)
                    && want(&value)
                {
                    return value;
                }
                assert!(Instant::now() < deadline, "status file never matched");
                self.poll_until(Network::Available, |_| true);
                std::thread::sleep(Duration::from_millis(20));
            }
        }
    }

    #[test]
    fn service_reviews_first_sync_then_syncs_local_changes_and_publishes_status() {
        let mut f = Fixture::new();
        fs::write(f.local.join("notes/a.md"), "a").unwrap();
        fs::write(f.local.join("notes/b.md"), "b").unwrap();
        let pair = f.minni();
        // The home folder itself is refused.
        let mut home_pair = pair.clone();
        home_pair.local = f.root.clone();
        assert!(f.save(home_pair).is_err());
        f.save(pair).unwrap();

        // Nothing syncs before the first sync is reviewed.
        f.poll_until(Network::Available, |s| {
            s.status("minni")
                .is_some_and(|st| st.state == State::NeedsReview)
        });
        assert!(!f.cloud.exists());
        f.service.request_preview("minni");
        f.poll_until(Network::Available, |s| {
            matches!(s.review.get("minni"), Some(Review::Preview(_)))
        });
        let Some(Review::Preview(preview)) = f.service.review.get("minni").cloned() else {
            unreachable!()
        };
        assert_eq!(preview.to_cloud, vec!["notes/a.md", "notes/b.md"]);
        f.service.start_first_sync("minni", (*preview).clone());
        let notices = f.poll_until(Network::Available, |s| {
            s.status("minni")
                .is_some_and(|st| st.state == State::Synced)
        });
        // A first sync prints no per-path change counts, yet it is the
        // biggest sync of all: it must always reach Activity.
        assert!(
            notices.iter().any(|n| matches!(n, Notice::History(e)
                if e.outcome == "Succeeded" && e.detail.starts_with("First sync"))),
            "{notices:?}"
        );
        assert_eq!(fs::read_to_string(f.cloud.join("notes/a.md")).unwrap(), "a");
        assert!(
            !f.service.pairs()[0].needs_first_sync(),
            "first sync is recorded"
        );

        let status = f.status_file(|v| v["pairs"][0]["state"] == "synced");
        let entry = &status["pairs"][0];
        assert_eq!(status["version"], 1);
        assert_eq!(entry["name"], "Minni notes");
        assert_eq!(entry["local"], f.local.display().to_string());
        assert_eq!(
            entry["remote"],
            format!("fixture:{}/Minni", f.root.join("storage").display())
        );
        assert_eq!(entry["state"], "synced");
        assert!(entry["last_success"].is_u64());

        // Offline: nothing runs, the pair waits.
        fs::write(f.local.join("notes/c.md"), "c").unwrap();
        f.service.sync_now("minni");
        f.poll_until(Network::Offline, |s| {
            s.status("minni")
                .is_some_and(|st| st.state == State::Waiting)
        });
        assert!(!f.cloud.join("notes/c.md").exists());
        let path = f.service.places().status_file();
        let deadline = Instant::now() + Duration::from_secs(10);
        while !fs::read_to_string(&path).is_ok_and(|t| t.contains("\"waiting\"")) {
            assert!(Instant::now() < deadline, "offline state not published");
            f.poll_until(Network::Offline, |_| true);
        }

        // Back online: the local change syncs (reconnect trigger), and a
        // change that made a conflict copy is reported.
        fs::write(f.cloud.join("notes/a.md"), "cloud edit").unwrap();
        let file = fs::File::options()
            .write(true)
            .open(f.local.join("notes/a.md"))
            .unwrap();
        fs::write(f.local.join("notes/a.md"), "older local edit").unwrap();
        file.set_modified(std::time::SystemTime::now() - Duration::from_secs(600))
            .unwrap();
        let notices = f.poll_until(Network::Available, |s| {
            s.status("minni")
                .is_some_and(|st| st.state == State::Synced && st.conflicts == 1)
        });
        assert_eq!(fs::read_to_string(f.cloud.join("notes/c.md")).unwrap(), "c");
        assert_eq!(
            fs::read_to_string(f.local.join("notes/a.md")).unwrap(),
            "cloud edit"
        );
        assert!(
            notices
                .iter()
                .any(|n| matches!(n, Notice::Notify { title, .. } if title.contains("Conflict")))
        );
        assert!(
            notices
                .iter()
                .any(|n| matches!(n, Notice::History(e) if e.outcome == "Succeeded"))
        );
        f.status_file(|v| v["pairs"][0]["conflicts"] == 1);

        // Pausing is published; a paused pair never runs.
        f.service.set_enabled("minni", false).unwrap();
        f.poll_until(Network::Available, |s| {
            s.status("minni")
                .is_some_and(|st| st.state == State::Paused)
        });
        f.status_file(|v| v["pairs"][0]["state"] == "paused");
    }

    #[test]
    fn saving_refuses_vaultbox_folders_and_unreachable_storage() {
        let mut f = Fixture::new();
        // Vaultbox's own settings (which can hold password files) and state.
        for private in ["config/vaultbox", "state/vaultbox"] {
            let folder = f.root.join(private);
            fs::create_dir_all(&folder).unwrap();
            let mut pair = f.minni();
            pair.local = folder;
            let error = f.save(pair).unwrap_err();
            assert!(error.contains("Vaultbox manages"), "{private}: {error}");
        }
        // A storage that does not answer is refused before anything is saved.
        let port = std::net::TcpListener::bind("127.0.0.1:0")
            .unwrap()
            .local_addr()
            .unwrap()
            .port();
        fs::write(
            f.root.join("rclone.conf"),
            format!("[fixture]\ntype = local\n[offline]\ntype = webdav\nurl = https://127.0.0.1:{port}/dav\nvendor = other\n"),
        )
        .unwrap();
        f.profiles[0].config.vault_remote = "offline:".into();
        let error = f.save(f.minni()).unwrap_err();
        assert!(error.contains("The storage did not answer"), "{error}");
        assert!(f.service.pairs().is_empty());
        assert!(
            !f.service.places().pairs_file().exists(),
            "nothing was saved"
        );
    }

    #[test]
    fn damaged_records_lead_back_to_a_reviewed_first_sync() {
        let mut f = Fixture::new();
        fs::write(f.local.join("notes/a.md"), "a").unwrap();
        f.establish();
        fs::remove_dir_all(f.service.places().workdir("minni")).unwrap();
        f.service.sync_now("minni");
        f.poll_until(Network::Available, |s| {
            s.pairs()[0].needs_first_sync() && s.store.in_flight == 0
        });
        let status = f.service.status("minni").unwrap();
        assert_eq!(status.state, State::NeedsReview);
        assert!(
            !status.blocked,
            "the page offers the first-sync preview, not a safety review"
        );
        assert!(
            f.saved().items[0].established.is_none(),
            "saved, not only in memory"
        );
    }

    #[test]
    fn a_storage_pointing_elsewhere_needs_a_new_first_sync() {
        let mut f = Fixture::new();
        fs::write(f.local.join("notes/a.md"), "a").unwrap();
        f.establish();
        // Other storage settings change: the pair follows and stays set up.
        f.profiles[0].config.name = "Renamed storage".into();
        f.poll_until(Network::Available, |s| {
            s.pairs()[0].config.name == "Renamed storage" && s.store.in_flight == 0
        });
        assert!(!f.service.pairs()[0].needs_first_sync());
        // The storage now points at another place: old records do not apply.
        fs::create_dir_all(f.root.join("elsewhere")).unwrap();
        f.profiles[0].config.vault_remote =
            format!("fixture:{}", f.root.join("elsewhere").display());
        f.poll_until(Network::Available, |s| {
            s.pairs()[0].needs_first_sync() && s.store.in_flight == 0
        });
        assert_eq!(f.service.status("minni").unwrap().state, State::NeedsReview);
        assert!(f.saved().items[0].established.is_none());
        assert!(
            !f.root.join("elsewhere/Minni").exists(),
            "nothing syncs to the new place before a review"
        );
    }

    #[test]
    fn moving_a_folder_keeps_its_records_until_the_change_is_saved() {
        let mut f = Fixture::new();
        fs::write(f.local.join("notes/a.md"), "a").unwrap();
        f.establish();
        let workdir = f.service.places().workdir("minni");
        assert!(workdir.is_dir());
        // Something else edits the settings file: the save is refused.
        let path = f.service.places().pairs_file();
        let edited =
            fs::read_to_string(&path)
                .unwrap()
                .replacen("Minni notes", "Edited elsewhere", 1);
        fs::write(&path, edited).unwrap();
        let mut moved = f.minni();
        moved.remote_path = "Elsewhere".into();
        f.save(moved).unwrap();
        assert!(
            f.service
                .save_error()
                .is_some_and(|e| e.contains("changed outside Vaultbox"))
        );
        assert!(
            workdir.is_dir(),
            "records stay while the change is not saved"
        );
    }

    #[test]
    fn closing_cancels_the_sync_and_starts_nothing_new() {
        let mut f = Fixture::new();
        fs::write(f.local.join("notes/a.md"), "a").unwrap();
        f.establish();
        assert!(f.service.idle());
        f.service.sync_now("minni");
        f.poll_until(Network::Available, |s| s.running().is_some());
        assert!(!f.service.idle(), "closing must wait for this sync");
        f.service.set_closing(true);
        f.poll_until(Network::Available, Service::idle);
        f.service.sync_now("minni");
        f.poll_until(Network::Available, |_| true);
        assert!(
            f.service.running().is_none(),
            "nothing starts while closing"
        );
        // The last state was published before closing: never "syncing".
        let status = f.status_file(|_| true);
        assert_ne!(status["pairs"][0]["state"], "syncing", "{status}");

        // "Keep Vaultbox open": syncing works again.
        f.service.set_closing(false);
        fs::write(f.local.join("notes/after.md"), "after").unwrap();
        f.service.sync_now("minni");
        f.poll_until(Network::Available, |s| {
            s.running().is_none() && f_cloud_has(s, "notes/after.md")
        });
    }

    fn f_cloud_has(service: &Service, path: &str) -> bool {
        let pair = &service.pairs()[0];
        let root = pair.config.vault_remote.trim_start_matches("fixture:");
        Path::new(root).join(&pair.remote_path).join(path).exists()
    }

    #[test]
    fn stopped_runs_are_not_failures_and_stuck_ones_do_not_block_closing() {
        let mut f = Fixture::new();
        f.save(f.minni()).unwrap();
        f.service.pairs.items[0].established = Some(Established {
            filters_sha256: f.service.pairs.items[0].filters_sha256(),
            at: 1,
        });
        // Pausing or closing stops a sync: rclone reports a cancellation.
        finished_run(
            &mut f.service,
            Work::Sync { clean: false },
            Done::Sync(Outcome::Failed(
                "Operation cancelled before starting".into(),
            )),
            true,
        );
        let notices = f.poll_until(Network::Offline, |s| s.running().is_none());
        assert!(
            !notices
                .iter()
                .any(|n| matches!(n, Notice::History(e) if e.outcome == "Failed")),
            "{notices:?}"
        );
        assert_ne!(f.service.status("minni").unwrap().state, State::Error);
        // An interrupted review simply offers its button again.
        f.service.review.insert("minni".into(), Review::Loading);
        finished_run(
            &mut f.service,
            Work::Pending,
            Done::Pending(Err(
                "Cannot list the pending changes: cancelled by you".into()
            )),
            true,
        );
        f.poll_until(Network::Offline, |s| s.running().is_none());
        assert!(!f.service.review.contains_key("minni"));
        // While closing, a cancelled run stuck in the system (hung network
        // drive) is left behind after a grace period, recorded as waiting.
        f.poll_until(Network::Offline, |s| {
            s.store.in_flight == 0 && s.status_writer.in_flight == 0
        });
        f.service.set_closing(true);
        let (_keep, rx) = mpsc::channel();
        f.service.running = Some(Running {
            id: "minni".into(),
            work: Work::Sync { clean: false },
            manual: false,
            started: 0,
            cancel: Arc::new(AtomicBool::new(true)),
            cancelled_at: Some(Instant::now()),
            rx,
        });
        f.poll_until(Network::Offline, |_| true);
        assert!(!f.service.idle());
        f.service.running.as_mut().unwrap().cancelled_at =
            Instant::now().checked_sub(GIVE_UP_AFTER);
        f.poll_until(Network::Offline, Service::idle);
        assert_eq!(f.service.status("minni").unwrap().state, State::Waiting);
        let status = f.status_file(|_| true);
        assert_eq!(status["pairs"][0]["state"], "waiting", "{status}");
        // Writes stuck on a hung drive stop blocking closing as well.
        f.service.store.in_flight = 1;
        assert!(!f.service.idle());
        f.service.closing = Instant::now().checked_sub(2 * GIVE_UP_AFTER);
        assert!(f.service.idle());
    }

    #[test]
    fn nothing_new_starts_or_spins_while_closing() {
        let mut f = Fixture::new();
        f.save(f.minni()).unwrap();
        f.service.set_closing(true);
        assert!(
            f.service.busy("minni"),
            "buttons are disabled while closing"
        );
        f.service.request_preview("minni");
        f.service.request_pending("minni");
        assert!(
            f.service.review.is_empty(),
            "no review is left loading forever"
        );
        f.service.set_closing(false);
        assert!(!f.service.busy("minni"));
    }

    #[test]
    fn waiting_is_quiet_and_errors_stay_private() {
        let mut f = Fixture::new();
        f.establish();
        let start = f.now;
        for minutes in [0, 31, 62] {
            f.now = start + minutes * 60;
            finished_run(
                &mut f.service,
                Work::Sync { clean: false },
                Done::Sync(Outcome::Waiting(
                    "The storage cannot be reached right now.".into(),
                )),
                false,
            );
            let notices = f.poll_until(Network::Offline, |s| s.running().is_none());
            assert!(
                notices.is_empty(),
                "a storage that is down is quiet: {notices:?}"
            );
        }
        finished_run(
            &mut f.service,
            Work::Sync { clean: false },
            Done::Sync(Outcome::Failed(
                "notes/diary.md: Failed to copy: 403".into(),
            )),
            false,
        );
        let notices = f.poll_until(Network::Offline, |s| s.running().is_none());
        assert!(
            notices
                .iter()
                .any(|n| matches!(n, Notice::History(e) if e.detail.contains("diary"))),
            "Activity keeps the details: {notices:?}"
        );
        // Other programs reading the status file get a fixed sentence.
        let detail = "notes/diary.md: Failed to copy: 403".to_string();
        f.service
            .set_state("minni", State::Error, Some(detail.clone()));
        let message = f.service.status_file().pairs[0].message.clone().unwrap();
        assert!(!message.contains("diary"), "{message}");
        assert_eq!(f.service.status("minni").unwrap().message, Some(detail));
    }

    #[test]
    fn closing_drops_a_save_still_being_checked() {
        let mut f = Fixture::new();
        let profiles = f.profiles.clone();
        f.service
            .save_pair(f.minni(), &context(&profiles, Network::Available, f.now))
            .unwrap();
        assert!(f.service.edit_checking());
        f.service.set_closing(true);
        assert!(!f.service.edit_checking());
        assert!(f.service.idle(), "closing never waits for a storage check");
    }

    #[test]
    fn locked_credentials_wait_quietly() {
        let mut f = Fixture::new();
        fs::write(f.local.join("notes/a.md"), "a").unwrap();
        f.establish();
        f.cloud_locked = true;
        f.service.sync_now("minni");
        let notices = f.poll_until(Network::Available, |s| {
            s.status("minni")
                .is_some_and(|st| st.state == State::Waiting)
        });
        assert!(
            notices.is_empty(),
            "no Activity entry or notification: {notices:?}"
        );
        assert!(
            f.service
                .status("minni")
                .unwrap()
                .message
                .as_deref()
                .is_some_and(|m| m.contains("Unlock"))
        );
    }

    #[test]
    fn first_sync_conflict_copies_are_notified_and_password_folders_refused() {
        let mut f = Fixture::new();
        fs::write(f.local.join("notes/a.md"), "local").unwrap();
        fs::create_dir_all(f.cloud.join("notes")).unwrap();
        fs::write(f.cloud.join("notes/a.md"), "cloud version").unwrap();
        f.save(f.minni()).unwrap();
        f.service.request_preview("minni");
        f.poll_until(Network::Available, |s| {
            matches!(s.review.get("minni"), Some(Review::Preview(_)))
        });
        let Some(Review::Preview(preview)) = f.service.review.get("minni").cloned() else {
            unreachable!()
        };
        f.service.start_first_sync("minni", (*preview).clone());
        let notices = f.poll_until(Network::Available, |s| {
            s.status("minni")
                .is_some_and(|st| st.state == State::Synced)
        });
        assert!(
            notices
                .iter()
                .any(|n| matches!(n, Notice::Notify { title, .. } if title.contains("Conflict"))),
            "{notices:?}"
        );
        // A folder holding a backup password file is never synced.
        let secrets = f.root.join("secrets");
        fs::create_dir_all(&secrets).unwrap();
        f.profiles[0].config.password_file = Some(secrets.join("restic-password"));
        let mut pair = f.minni();
        pair.id = "secrets".into();
        pair.local = secrets;
        pair.remote_path = "Secrets".into();
        pair.config = f.profiles[0].config.clone();
        let error = f.save(pair).unwrap_err();
        assert!(error.contains("Vaultbox manages"), "{error}");
    }

    #[test]
    fn a_failing_writer_is_reported_and_never_blocks_closing() {
        let mut writer = Writer::start("test-writer", |()| -> Result<()> { panic!("bug") });
        writer.send(());
        let deadline = Instant::now() + Duration::from_secs(5);
        let mut last = None;
        while writer.in_flight > 0 {
            assert!(
                Instant::now() < deadline,
                "the panicked write never finished"
            );
            last = writer.latest().or(last);
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(matches!(last, Some(Err(_))), "{last:?}");
        // A writer whose thread is gone reports it instead of saving nothing.
        let (tx, _) = mpsc::channel();
        let (_results, rx) = mpsc::channel();
        let mut gone = Writer::<()> {
            tx,
            rx,
            in_flight: 0,
            broken: None,
        };
        gone.send(());
        assert!(matches!(gone.latest(), Some(Err(_))));
    }

    #[test]
    fn a_later_successful_write_clears_an_earlier_failure() {
        let mut fail = true;
        let mut writer = Writer::start("test-writer", move |()| {
            let result = if fail {
                Err(anyhow::anyhow!("disk full"))
            } else {
                Ok(())
            };
            fail = false;
            result
        });
        writer.send(());
        writer.send(());
        let deadline = Instant::now() + Duration::from_secs(5);
        let mut last = None;
        while writer.in_flight > 0 {
            assert!(Instant::now() < deadline, "writes never finished");
            if let Some(result) = writer.latest() {
                last = Some(result);
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(last, Some(Ok(())), "the newer snapshot was saved");
        assert_eq!(writer.in_flight, 0);
    }

    #[test]
    fn failure_notifications_name_the_folder_but_no_paths_or_errors() {
        let mut f = Fixture::new();
        fs::write(f.local.join("notes/a.md"), "a").unwrap();
        f.establish();
        let summary = f.service.summary().unwrap();
        assert!(summary.starts_with("Minni notes synced "), "{summary}");
        // The folder disappears: every run fails with a message naming it.
        fs::rename(&f.local, f.root.join("moved-away")).unwrap();
        f.service.sync_now("minni");
        let notices = f.poll_until(Network::Available, |s| {
            s.status("minni").is_some_and(|st| st.state == State::Error)
        });
        assert!(
            notices
                .iter()
                .any(|n| matches!(n, Notice::History(e) if e.detail.contains("Minni")))
        );
        assert_eq!(f.service.summary().unwrap(), "Minni notes needs attention");
        f.now += ALERT_AFTER + 60;
        f.service.sync_now("minni");
        let notices = f.poll_until(Network::Available, |s| {
            s.status("minni").is_some_and(|st| st.alerted)
        });
        let body = notices
            .iter()
            .find_map(|n| match n {
                Notice::Notify { body, .. } => Some(body.clone()),
                _ => None,
            })
            .expect("an alert");
        assert!(body.starts_with("Minni notes has not synced"), "{body}");
        assert!(!body.contains('/'), "no paths in notifications: {body}");
        assert!(
            !body.contains("not found"),
            "no error details in notifications: {body}"
        );
    }

    #[test]
    fn status_file_matches_the_published_contract() {
        let d = tempfile::tempdir().unwrap();
        let path = d.path().join("vaultbox/sync-status.json");
        let file = StatusFile {
            version: 1,
            pairs: vec![FilePair {
                name: "Minni notes".into(),
                local: "/home/u/Documents/Minni".into(),
                remote: "hetzner-vault:Minni".into(),
                state: State::NeedsReview,
                last_success: Some(1_765_200_000),
                last_attempt: None,
                message: None,
                conflicts: 2,
            }],
        };
        write_status(&path, &file).unwrap();
        assert_eq!(
            fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            0o600,
            "private to the user"
        );
        let value: serde_json::Value =
            serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(
            value,
            serde_json::json!({"version":1,"pairs":[{"name":"Minni notes","local":"/home/u/Documents/Minni","remote":"hetzner-vault:Minni","state":"needs_review","last_success":1765200000,"last_attempt":null,"message":null,"conflicts":2}]})
        );
        let names: Vec<_> = fs::read_dir(path.parent().unwrap())
            .unwrap()
            .flatten()
            .map(|e| e.file_name())
            .collect();
        assert_eq!(names.len(), 1, "no temp file left behind");
        for (state, text) in [
            (State::Synced, "synced"),
            (State::Syncing, "syncing"),
            (State::Waiting, "waiting"),
            (State::Paused, "paused"),
            (State::Error, "error"),
        ] {
            assert_eq!(serde_json::to_value(state).unwrap(), text);
        }
    }
}
