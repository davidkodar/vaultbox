//! Bounded, single-flight background inspection for UI-owned filesystem state.
//! A stalled filesystem consumes at most one worker per cache, never the UI thread.
use eframe::egui;
use std::{
    collections::BTreeMap,
    io::Read,
    path::{Path, PathBuf},
    sync::{Arc, mpsc},
    time::{Duration, Instant},
};

pub struct Cache<K, V> {
    load: Arc<dyn Fn(K) -> V + Send + Sync>,
    ttl: Duration,
    values: BTreeMap<K, (Instant, V)>,
    pending: Option<(K, u64, mpsc::Receiver<V>)>,
    generation: u64,
}
impl<K: Ord + Clone + Send + 'static, V: Send + 'static> Cache<K, V> {
    pub fn new(ttl: Duration, load: impl Fn(K) -> V + Send + Sync + 'static) -> Self {
        Self {
            load: Arc::new(load),
            ttl,
            values: BTreeMap::new(),
            pending: None,
            generation: 0,
        }
    }
    pub fn peek(&self, key: &K) -> Option<&V> {
        self.values.get(key).map(|(_, value)| value)
    }
    pub fn invalidate(&mut self) {
        self.values.clear();
        self.generation = self.generation.wrapping_add(1);
    }
    pub fn get(&mut self, key: K, ctx: &egui::Context) -> Option<&V> {
        if let Some((_, _, rx)) = &self.pending {
            match rx.try_recv() {
                Ok(value) => {
                    let (key, generation, _) = self.pending.take().unwrap();
                    if generation == self.generation {
                        if self.values.len() >= 16
                            && let Some(oldest) = self
                                .values
                                .iter()
                                .min_by_key(|(_, (time, _))| *time)
                                .map(|(key, _)| key.clone())
                        {
                            self.values.remove(&oldest);
                        }
                        self.values.insert(key, (Instant::now(), value));
                    }
                }
                Err(mpsc::TryRecvError::Disconnected) => {
                    self.pending = None;
                }
                Err(mpsc::TryRecvError::Empty) => {}
            }
        }
        let fresh = self
            .values
            .get(&key)
            .is_some_and(|(time, _)| time.elapsed() < self.ttl);
        if !fresh && self.pending.is_none() {
            let (tx, rx) = mpsc::sync_channel(1);
            self.pending = Some((key.clone(), self.generation, rx));
            let load = self.load.clone();
            let wake = ctx.clone();
            let key = key.clone();
            std::thread::spawn(move || {
                let _ = tx.send(load(key));
                wake.request_repaint();
            });
        }
        if self.pending.is_some() {
            ctx.request_repaint_after(Duration::from_millis(100));
        }
        self.values.get(&key).map(|(_, value)| value)
    }
}
pub type Files = Cache<PathBuf, bool>;
pub fn files() -> Files {
    Cache::new(Duration::from_secs(5), |path: PathBuf| path.is_file())
}
pub type Text = Cache<PathBuf, Result<String, String>>;
/// Reads an exclusions file; one that does not exist yet is an empty list
/// (like [`vaultbox::read_excludes`]).
pub fn text() -> Text {
    Cache::new(Duration::from_secs(3600), |path: PathBuf| {
        if matches!(path.symlink_metadata(), Err(e) if e.kind() == std::io::ErrorKind::NotFound) {
            return Ok(String::new());
        }
        read_text(&path, 1024 * 1024).map_err(|e| format!("{e:#}"))
    })
}

pub fn read_text(path: &Path, limit: u64) -> anyhow::Result<String> {
    use std::os::unix::fs::OpenOptionsExt;
    let file = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NONBLOCK)
        .open(path)?;
    anyhow::ensure!(file.metadata()?.is_file(), "Expected a regular text file");
    let mut text = String::new();
    file.take(limit + 1).read_to_string(&mut text)?;
    anyhow::ensure!(
        text.len() as u64 <= limit,
        "Text file exceeds the safe size limit"
    );
    Ok(text)
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn held_inspection_never_blocks_ui_or_spawns_replacements_and_discards_stale_results() {
        use std::sync::{
            Mutex,
            atomic::{AtomicUsize, Ordering},
        };
        let (tx, rx) = mpsc::channel();
        let rx = Mutex::new(rx);
        let count = Arc::new(AtomicUsize::new(0));
        let calls = count.clone();
        let mut cache = Cache::new(Duration::from_secs(60), move |key: usize| {
            calls.fetch_add(1, Ordering::SeqCst);
            rx.lock().unwrap().recv().unwrap();
            key
        });
        let ctx = egui::Context::default();
        assert!(cache.get(1, &ctx).is_none());
        cache.invalidate();
        for key in 2..100 {
            assert!(cache.get(key, &ctx).is_none());
        }
        tx.send(()).unwrap();
        let deadline = Instant::now() + Duration::from_secs(3);
        while count.load(Ordering::SeqCst) < 2 {
            assert!(cache.get(2, &ctx).is_none());
            assert!(Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(1));
        }
        assert!(!cache.values.contains_key(&1));
        tx.send(()).unwrap();
        while cache.get(2, &ctx).is_none() {
            assert!(Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(1));
        }
        assert_eq!(cache.get(2, &ctx), Some(&2));
        assert_eq!(count.load(Ordering::SeqCst), 2);
    }
    #[test]
    fn text_reads_reject_nonregular_and_oversized_inputs() {
        let dir = tempfile::tempdir().unwrap();
        assert!(read_text(dir.path(), 10).is_err());
        let file = dir.path().join("text");
        std::fs::write(&file, "12345").unwrap();
        assert!(read_text(&file, 4).is_err());
        assert_eq!(read_text(&file, 5).unwrap(), "12345");
    }
}
