//! The synced-folder lane: decides when each pair syncs, runs one sync at a
//! time on a background thread (separately from the backup job queue), keeps
//! each pair's state, and publishes the machine-readable status file.
use crate::{
    history,
    network_status::State as Network,
    operations,
    sync_engine::{Engine, Outcome, Pending, Preview},
    sync_pairs::{
        Established, Forbidden, Locations, Pair, Pairs, check_local, check_overlaps,
        conflict_copies,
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
        .set_permissions(fs::Permissions::from_mode(0o644))?;
    temp.write_all(text.as_bytes())?;
    temp.as_file().sync_all()?;
    temp.persist(path)?;
    Ok(())
}

/// Pure per-pair scheduling in monotonic milliseconds.
#[derive(Clone, Debug, Default)]
pub struct Timer {
    local_due: Option<u64>,
    poll_due: Option<u64>,
    first_change: Option<u64>,
    backoff: usize,
}
impl Timer {
    /// Quiet time after the last local change before syncing.
    pub const DEBOUNCE: u64 = 5_000;
    /// Continuous changes still sync at least this often.
    pub const MAX_DELAY: u64 = 60_000;
    const BACKOFF: [u64; 4] = [60_000, 120_000, 300_000, 600_000];

    pub fn local_change(&mut self, now: u64) {
        let first = *self.first_change.get_or_insert(now);
        self.local_due = Some((now + Self::DEBOUNCE).min(first + Self::MAX_DELAY));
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
pub struct Context<'a> {
    pub profiles: &'a [Profile],
    pub network: Network,
    pub cloud_locked: bool,
    pub home: &'a Path,
    pub now: u64,
}

/// Something for the window to show: an Activity entry or a notification.
#[derive(Clone, Debug, PartialEq)]
pub enum Notice {
    History(history::Entry),
    Notify { title: String, body: String },
}

/// Results of review steps the Synced folders page shows.
#[derive(Clone, Debug)]
pub enum Review {
    Loading,
    Preview(Preview),
    Pending(Vec<Pending>),
    Error(String),
}

#[derive(Clone, Debug)]
enum Work {
    Sync { force: bool, clean: bool },
    Preview,
    First(Preview),
    Pending,
}
enum Done {
    Sync(Outcome),
    Preview(Result<Preview, String>),
    First(Result<Outcome, String>),
    Pending(Result<Vec<Pending>, String>),
}
struct Running {
    id: String,
    work: Work,
    manual: bool,
    started: u64,
    cancel: Arc<AtomicBool>,
    rx: Receiver<(Done, usize)>,
}

pub struct Service {
    places: Locations,
    pairs: Pairs,
    load_error: Option<String>,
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
    last_clean: HashMap<String, u64>,
    writer: Sender<StatusFile>,
    /// Tests point rclone at a fixture configuration; the app uses the default.
    rclone_config: Option<PathBuf>,
}

fn status_writer(path: PathBuf) -> Sender<StatusFile> {
    let (tx, rx) = mpsc::channel::<StatusFile>();
    let _ = std::thread::Builder::new()
        .name("vaultbox-sync-status".into())
        .spawn(move || {
            while let Ok(mut latest) = rx.recv() {
                for newer in rx.try_iter() {
                    latest = newer;
                }
                let _ = write_status(&path, &latest);
            }
        });
    tx
}

impl Service {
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
            writer: status_writer(places.status_file()),
            places,
            pairs,
            load_error,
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
    pub fn status(&self, id: &str) -> Option<&Status> {
        self.status.get(id)
    }
    pub fn busy(&self, id: &str) -> bool {
        self.running.as_ref().is_some_and(|r| r.id == id)
            || self.queued.iter().any(|(q, ..)| q == id)
    }
    pub fn running(&self) -> Option<&str> {
        self.running.as_ref().map(|r| r.id.as_str())
    }
    pub fn watching(&self, id: &str) -> bool {
        self.watched.iter().any(|(w, _)| w == id) && !self.unwatched.contains(id)
    }

    /// One-line summary for the tray, or None without synced folders.
    pub fn summary(&self) -> Option<String> {
        let enabled: Vec<_> = self.pairs.items.iter().filter(|p| p.enabled).collect();
        if enabled.is_empty() {
            return None;
        }
        let count = |state| {
            enabled
                .iter()
                .filter(|p| self.status.get(&p.id).is_some_and(|s| s.state == state))
                .count()
        };
        Some(if self.running.is_some() {
            "Synced folders: syncing".into()
        } else if count(State::Error) + count(State::NeedsReview) > 0 {
            format!(
                "Synced folders: {} need attention",
                count(State::Error) + count(State::NeedsReview)
            )
        } else if count(State::Waiting) > 0 {
            "Synced folders: waiting".into()
        } else {
            "Synced folders: up to date".into()
        })
    }

    fn forbidden(&self, ctx: &Context) -> Forbidden {
        let mut paths = vec![
            self.places.state.clone(),
            self.places.safety.clone(),
            self.places.pairs_file(),
        ];
        for profile in ctx.profiles {
            paths.push(profile.config.vault_mount.clone());
            paths.push(profile.config.backup_mount.clone());
        }
        paths.retain(|p| p.is_absolute() && p != Path::new("/"));
        Forbidden {
            home: ctx.home.to_path_buf(),
            paths,
        }
    }

    /// Validates and saves a new or edited pair. Editing the excludes of an
    /// established pair requires a new reviewed first sync.
    pub fn save_pair(&mut self, pair: Pair, ctx: &Context) -> Result<()> {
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
        let mountinfo = fs::read_to_string("/proc/self/mountinfo").unwrap_or_default();
        check_local(&pair, &self.forbidden(ctx), &mountinfo)?;
        ensure!(
            !self.busy(&pair.id),
            "Wait for this folder's sync to finish before editing it"
        );
        let mut next = self.pairs.clone();
        match next.items.iter_mut().find(|p| p.id == pair.id) {
            Some(existing) => {
                let moved = existing.local != pair.local
                    || existing.remote_path != pair.remote_path
                    || existing.provider_id != pair.provider_id;
                let established = if moved {
                    None
                } else {
                    existing.established.clone()
                };
                *existing = Pair {
                    established,
                    ..pair.clone()
                };
                if moved {
                    let _ = fs::remove_dir_all(self.places.workdir(&pair.id));
                }
            }
            None => next.items.push(Pair {
                established: None,
                ..pair.clone()
            }),
        }
        check_overlaps(&next.items)?;
        next.save(&self.places.pairs_file())?;
        self.pairs = next;
        let now = self.ms();
        self.status.entry(pair.id.clone()).or_default();
        self.timers.entry(pair.id.clone()).or_default().trigger(now);
        self.dirty = true;
        Ok(())
    }

    /// Removes a pair and its sync records. Files and safety copies stay.
    pub fn remove_pair(&mut self, id: &str) -> Result<()> {
        ensure!(
            !self.busy(id),
            "Wait for this folder's sync to finish before removing it"
        );
        let mut next = self.pairs.clone();
        next.items.retain(|p| p.id != id);
        next.save(&self.places.pairs_file())?;
        self.pairs = next;
        self.status.remove(id);
        self.timers.remove(id);
        self.review.remove(id);
        let _ = fs::remove_dir_all(self.places.workdir(id));
        self.dirty = true;
        Ok(())
    }

    pub fn set_enabled(&mut self, id: &str, enabled: bool) -> Result<()> {
        let mut next = self.pairs.clone();
        let pair = next
            .items
            .iter_mut()
            .find(|p| p.id == id)
            .context("Synced folder not found")?;
        pair.enabled = enabled;
        next.save(&self.places.pairs_file())?;
        self.pairs = next;
        if enabled {
            let now = self.ms();
            self.timers.entry(id.into()).or_default().trigger(now);
            if let Some(status) = self.status.get_mut(id) {
                status.state = State::Waiting;
                status.message = Some("Resumed; syncing shortly".into());
            }
        } else if let Some(running) = &self.running
            && running.id == id
        {
            running.cancel.store(true, Ordering::Relaxed);
        }
        self.dirty = true;
        Ok(())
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
        self.queue(
            id,
            Work::Sync {
                force: false,
                clean: false,
            },
            true,
        );
    }
    pub fn request_preview(&mut self, id: &str) {
        self.review.insert(id.into(), Review::Loading);
        self.queue(id, Work::Preview, true);
    }
    pub fn start_first_sync(&mut self, id: &str, reviewed: Preview) {
        self.review.remove(id);
        self.queue(id, Work::First(reviewed), true);
    }
    pub fn request_pending(&mut self, id: &str) {
        self.review.insert(id.into(), Review::Loading);
        self.queue(id, Work::Pending, true);
    }
    /// Continues past a safety stop after the user reviewed the pending list.
    pub fn force_reviewed(&mut self, id: &str) {
        self.review.remove(id);
        if let Some(status) = self.status.get_mut(id) {
            status.blocked = false;
        }
        self.queue(
            id,
            Work::Sync {
                force: true,
                clean: false,
            },
            true,
        );
    }
    fn queue(&mut self, id: &str, work: Work, manual: bool) {
        self.queued.retain(|(q, ..)| q != id);
        self.queued.push((id.into(), work, manual));
    }
    pub fn cancel_all(&mut self) {
        self.queued.clear();
        if let Some(running) = &self.running {
            running.cancel.store(true, Ordering::Relaxed);
        }
    }

    fn set(&mut self, id: &str, state: State, message: Option<String>) {
        if let Some(status) = self.status.get_mut(id)
            && (status.state != state || status.message != message)
        {
            status.state = state;
            status.message = message;
            self.dirty = true;
        }
    }

    /// Why a pair cannot run now, as the state and message to show.
    fn gate(&self, pair: &Pair, ctx: &Context) -> Option<(State, String)> {
        if !pair.enabled {
            return Some((State::Paused, "Paused".into()));
        }
        if pair.needs_first_sync() {
            return Some((
                State::NeedsReview,
                "Review the first sync to start syncing this folder.".into(),
            ));
        }
        match ctx.profiles.iter().find(|p| p.id == pair.provider_id) {
            Some(profile) if profile.config == pair.config => {}
            _ => {
                return Some((
                    State::Error,
                    "The storage this folder uses was removed or its settings changed. Edit the synced folder to continue.".into(),
                ));
            }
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

    /// Advances triggers and the running sync. Call often (every frame is fine).
    pub fn poll(&mut self, ctx: &Context) -> Vec<Notice> {
        let mut notices = vec![];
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

        notices.extend(self.finish(ctx));

        // Settle the shown state of idle pairs and pick the next run.
        let pairs = self.pairs.items.clone();
        for pair in &pairs {
            if self.running.as_ref().is_some_and(|r| r.id == pair.id) {
                continue;
            }
            if let Some((state, message)) = self.gate(pair, ctx) {
                let blocked = self.status.get(&pair.id).is_some_and(|s| s.blocked);
                if !(blocked && state == State::NeedsReview) {
                    self.set(&pair.id, state, Some(message));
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
                self.queued.push((
                    pair.id.clone(),
                    Work::Sync {
                        force: false,
                        clean,
                    },
                    false,
                ));
            }
        }
        if self.running.is_none() {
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

    fn start_next(&mut self, ctx: &Context) {
        while !self.queued.is_empty() {
            let (id, work, manual) = self.queued.remove(0);
            let Some(pair) = self.pairs.items.iter().find(|p| p.id == id).cloned() else {
                continue;
            };
            // Review steps may run before the first sync; syncs need the gate.
            let needs_gate = matches!(work, Work::Sync { .. });
            let gate = self.gate(&pair, ctx);
            if let Some((state, message)) = &gate {
                let review_only = !needs_gate && *state == State::NeedsReview;
                if !review_only {
                    if !needs_gate {
                        self.review
                            .insert(id.clone(), Review::Error(message.clone()));
                    }
                    let (state, message) = (*state, message.clone());
                    self.set(&id, state, Some(message));
                    continue;
                }
            }
            let mountinfo = fs::read_to_string("/proc/self/mountinfo").unwrap_or_default();
            if let Err(e) = check_local(&pair, &self.forbidden(ctx), &mountinfo) {
                let message = format!("{e:#}");
                if !needs_gate {
                    self.review
                        .insert(id.clone(), Review::Error(message.clone()));
                }
                self.set(&id, State::Error, Some(message));
                continue;
            }
            if let Some(timer) = self.timers.get_mut(&id)
                && (needs_gate || matches!(work, Work::First(_)))
            {
                timer.started();
            }
            if needs_gate || matches!(work, Work::First(_)) {
                if let Some(status) = self.status.get_mut(&id) {
                    status.last_attempt = Some(ctx.now);
                }
                self.set(&id, State::Syncing, None);
            }
            let cancel = Arc::new(AtomicBool::new(false));
            let (tx, rx) = mpsc::channel();
            let places = self.places.clone();
            let rclone_config = self.rclone_config.clone();
            let flag = cancel.clone();
            let job = work.clone();
            let now = ctx.now;
            let _ = std::thread::Builder::new()
                .name("vaultbox-sync".into())
                .spawn(move || {
                    let engine = Engine {
                        runtime: operations::Runtime {
                            config: &pair.config,
                            password: "",
                            rclone_config: rclone_config.as_deref(),
                        },
                        pair: &pair,
                        places: &places,
                    };
                    let done = run(&engine, &job, now, &flag);
                    let conflicts = conflict_copies(&pair.local);
                    let _ = tx.send((done, conflicts));
                });
            self.running = Some(Running {
                id,
                work,
                manual,
                started: ctx.now,
                cancel,
                rx,
            });
            return;
        }
    }

    fn finish(&mut self, ctx: &Context) -> Vec<Notice> {
        let Some(running) = self.running.as_ref() else {
            return vec![];
        };
        let (done, conflicts) = match running.rx.try_recv() {
            Ok(result) => result,
            Err(mpsc::TryRecvError::Empty) => return vec![],
            Err(mpsc::TryRecvError::Disconnected) => (
                Done::Sync(Outcome::Failed(
                    "The sync worker stopped unexpectedly".into(),
                )),
                0,
            ),
        };
        let Some(running) = self.running.take() else {
            return vec![];
        };
        let id = running.id.clone();
        let Some(pair) = self.pairs.items.iter().find(|p| p.id == id).cloned() else {
            return vec![];
        };
        if let Some(status) = self.status.get_mut(&id) {
            status.conflicts = conflicts;
        }
        self.dirty = true;
        let outcome = match done {
            Done::Preview(result) => {
                self.review.insert(
                    id.clone(),
                    result.map_or_else(Review::Error, Review::Preview),
                );
                self.settle_after_review(&pair, ctx);
                return vec![];
            }
            Done::Pending(result) => {
                self.review.insert(
                    id.clone(),
                    result.map_or_else(Review::Error, Review::Pending),
                );
                return vec![];
            }
            Done::First(Err(e)) => {
                self.review.insert(id.clone(), Review::Error(e.clone()));
                Outcome::Failed(e)
            }
            Done::First(Ok(outcome)) => {
                if matches!(outcome, Outcome::Synced { .. }) {
                    let mut next = self.pairs.clone();
                    if let Some(p) = next.items.iter_mut().find(|p| p.id == id) {
                        p.established = Some(Established {
                            filters_sha256: p.filters_sha256(),
                            at: ctx.now,
                        });
                    }
                    match next.save(&self.places.pairs_file()) {
                        Ok(()) => self.pairs = next,
                        Err(e) => {
                            let failure = Outcome::Failed(format!(
                                "The first sync finished but could not be recorded: {e:#}"
                            ));
                            return self.apply(&pair, &running, failure, ctx);
                        }
                    }
                }
                outcome
            }
            Done::Sync(outcome) => {
                if let Work::Sync { clean: true, .. } = running.work {
                    self.last_clean.insert(id.clone(), ctx.now);
                }
                outcome
            }
        };
        self.apply(&pair, &running, outcome, ctx)
    }

    fn settle_after_review(&mut self, pair: &Pair, ctx: &Context) {
        if let Some((state, message)) = self.gate(pair, ctx) {
            self.set(&pair.id, state, Some(message));
        }
    }

    /// Records an outcome: state, timers, Activity entry and notifications.
    fn apply(
        &mut self,
        pair: &Pair,
        running: &Running,
        outcome: Outcome,
        ctx: &Context,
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
                self.set(&pair.id, State::Synced, None);
                if let Work::First(reviewed) = &running.work {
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
            Outcome::NeedsReview(message) | Outcome::NeedsFirstSync(message) => {
                if let Some(status) = self.status.get_mut(&pair.id) {
                    status.blocked = true;
                }
                self.set(&pair.id, State::NeedsReview, Some(message.clone()));
                if previous.state != State::NeedsReview
                    || previous.message.as_deref() != Some(message)
                {
                    notices.push(entry("Needs review", message.clone()));
                    notices.push(notify(
                        "Sync needs your review",
                        format!("{}: {message} Open Synced folders to review.", pair.name),
                    ));
                }
            }
            Outcome::Waiting(message) | Outcome::Failed(message) => {
                let failed = matches!(outcome, Outcome::Failed(_));
                let state = if failed { State::Error } else { State::Waiting };
                let since = previous.failing_since.unwrap_or(ctx.now);
                if let Some(status) = self.status.get_mut(&pair.id) {
                    status.failing_since = Some(since);
                }
                self.set(&pair.id, state, Some(message.clone()));
                if failed
                    && (previous.state != State::Error
                        || previous.message.as_deref() != Some(message))
                {
                    notices.push(entry("Failed", message.clone()));
                }
                if !previous.alerted && ctx.now.saturating_sub(since) >= ALERT_AFTER {
                    if let Some(status) = self.status.get_mut(&pair.id) {
                        status.alerted = true;
                    }
                    notices.push(notify(
                        "Sync is not working",
                        format!(
                            "{} has not synced for over 30 minutes: {message} Your local files are safe; Vaultbox keeps trying.",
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
        let _ = self.writer.send(self.status_file());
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
                    } else if self.running.as_ref().is_some_and(|r| {
                        r.id == pair.id && matches!(r.work, Work::Sync { .. } | Work::First(_))
                    }) {
                        State::Syncing
                    } else {
                        status.state
                    };
                    FilePair {
                        name: pair.name.clone(),
                        local: pair.local.clone(),
                        remote: operations::Runtime {
                            config: &pair.config,
                            password: "",
                            rclone_config: None,
                        }
                        .remote(&pair.remote_path)
                        .unwrap_or_default(),
                        state,
                        last_success: status.last_success,
                        last_attempt: status.last_attempt,
                        message: if state == State::Syncing {
                            None
                        } else {
                            status.message.clone()
                        },
                        conflicts: status.conflicts,
                    }
                })
                .collect(),
        }
    }
}

fn run(engine: &Engine, work: &Work, now: u64, cancel: &AtomicBool) -> Done {
    match work {
        Work::Sync { force, clean } => {
            let outcome = engine.sync(*force, now, cancel);
            if *clean && matches!(outcome, Outcome::Synced { .. }) {
                let _ = engine.clean_safety(now, cancel);
            }
            Done::Sync(outcome)
        }
        Work::Preview => Done::Preview(engine.preview(cancel).map_err(|e| format!("{e:#}"))),
        Work::First(reviewed) => Done::First(
            engine
                .first_sync(reviewed, now, cancel)
                .map_err(|e| format!("{e:#}")),
        ),
        Work::Pending => Done::Pending(engine.pending(now, cancel).map_err(|e| format!("{e:#}"))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn debounce_waits_for_quiet_but_not_forever() {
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
            Some(60_000),
            "continuous changes still sync within a minute"
        );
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

    fn context<'a>(profiles: &'a [Profile], home: &'a Path, network: Network) -> Context<'a> {
        Context {
            profiles,
            network,
            cloud_locked: false,
            home,
            now: history::now(),
        }
    }

    struct Fixture {
        _dir: tempfile::TempDir,
        root: PathBuf,
        local: PathBuf,
        cloud: PathBuf,
        profiles: Vec<Profile>,
        service: Service,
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
                state: root.join("state/vaultbox/sync"),
                safety: root.join("data/vaultbox/sync-safety"),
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
            }
        }

        /// Polls until `done` holds, collecting notices.
        fn poll_until(&mut self, network: Network, done: impl Fn(&Service) -> bool) -> Vec<Notice> {
            let deadline = Instant::now() + Duration::from_secs(30);
            let mut notices = vec![];
            loop {
                let (profiles, root) = (self.profiles.clone(), self.root.clone());
                notices.extend(self.service.poll(&context(&profiles, &root, network)));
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
        let mut pair = crate::sync_pairs::tests::pair(&f.root, "minni", &f.local, "Minni");
        pair.name = "Minni notes".into();
        pair.config = f.profiles[0].config.clone();
        // Folders inside the home folder only; the home folder itself is refused.
        let mut home_pair = pair.clone();
        home_pair.local = f.root.clone();
        let (profiles, root) = (f.profiles.clone(), f.root.clone());
        assert!(
            f.service
                .save_pair(home_pair, &context(&profiles, &root, Network::Available))
                .is_err()
        );
        f.service
            .save_pair(pair, &context(&profiles, &root, Network::Available))
            .unwrap();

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
        f.service.start_first_sync("minni", preview);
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
