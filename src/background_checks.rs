//! Independent, expiring observations with bounded background work.
//! A removed/edited request never inherits an old result. In-flight filesystem
//! calls keep their slots until they return: timeouts must not spawn replacements.
use std::{
    sync::{Arc, mpsc},
    time::{Duration, Instant},
};

const LIMIT: usize = 4;
const REFRESH: Duration = Duration::from_secs(5);
const FRESH: Duration = Duration::from_secs(20);
struct Entry<K, V> {
    key: K,
    ticket: u64,
    attempted: Option<Instant>,
    value: Option<(Instant, V)>,
}
struct Running<K, V> {
    key: K,
    ticket: u64,
    rx: mpsc::Receiver<V>,
}
pub struct Checks<K, V> {
    entries: Vec<Entry<K, V>>,
    running: Vec<Running<K, V>>,
    next_ticket: u64,
    cursor: usize,
    probe: Arc<dyn Fn(K) -> V + Send + Sync>,
    conflicts: fn(&K, &K) -> bool,
}
impl<K: Clone + PartialEq + Send + 'static, V: Send + 'static> Checks<K, V> {
    pub fn new(
        probe: impl Fn(K) -> V + Send + Sync + 'static,
        conflicts: fn(&K, &K) -> bool,
    ) -> Self {
        Self {
            entries: vec![],
            running: vec![],
            next_ticket: 0,
            cursor: 0,
            probe: Arc::new(probe),
            conflicts,
        }
    }
    pub fn watch(&mut self, keys: Vec<K>) {
        self.entries.retain(|entry| keys.contains(&entry.key));
        for key in keys {
            if !self.entries.iter().any(|entry| entry.key == key) {
                self.next_ticket = self.next_ticket.wrapping_add(1);
                self.entries.push(Entry {
                    key,
                    ticket: self.next_ticket,
                    attempted: None,
                    value: None,
                });
            }
        }
        self.poll();
    }
    pub fn poll(&mut self) {
        let mut index = 0;
        while index < self.running.len() {
            let value = match self.running[index].rx.try_recv() {
                Ok(value) => Some(value),
                Err(mpsc::TryRecvError::Empty) => {
                    index += 1;
                    continue;
                }
                Err(mpsc::TryRecvError::Disconnected) => None,
            };
            let done = self.running.swap_remove(index);
            if let Some(entry) = self.entries.iter_mut().find(|e| e.ticket == done.ticket) {
                let now = Instant::now();
                entry.attempted = Some(now);
                entry.value = value.map(|v| (now, v));
            }
        }
        let count = self.entries.len();
        let start = self.cursor;
        for offset in 0..count {
            if self.running.len() >= LIMIT {
                break;
            }
            let index = (start + offset) % count;
            let entry = &mut self.entries[index];
            if entry.attempted.is_some_and(|t| t.elapsed() < REFRESH)
                || self
                    .running
                    .iter()
                    .any(|r| r.key == entry.key || (self.conflicts)(&r.key, &entry.key))
            {
                continue;
            }
            entry.attempted = Some(Instant::now());
            let key = entry.key.clone();
            let probe = self.probe.clone();
            let (tx, rx) = mpsc::channel();
            let input = key.clone();
            if std::thread::Builder::new()
                .name("vaultbox-check".into())
                .spawn(move || {
                    let _ = tx.send(probe(input));
                })
                .is_ok()
            {
                self.running.push(Running {
                    key,
                    ticket: entry.ticket,
                    rx,
                });
            }
            self.cursor = (index + 1) % count;
        }
    }
    pub fn get(&self, key: &K) -> Option<&V> {
        self.entries
            .iter()
            .find(|e| &e.key == key)
            .and_then(|e| e.value.as_ref())
            .filter(|(time, _)| time.elapsed() <= FRESH)
            .map(|(_, value)| value)
    }
    pub fn invalidate(&mut self) {
        for entry in &mut self.entries {
            self.next_ticket = self.next_ticket.wrapping_add(1);
            entry.ticket = self.next_ticket;
            entry.attempted = None;
            entry.value = None;
        }
    }
    #[cfg(test)]
    pub fn pending_count(&self) -> usize {
        self.running.len()
    }
    #[cfg(test)]
    pub fn expire(&mut self) {
        for entry in &mut self.entries {
            entry.attempted = None;
            if let Some((time, _)) = &mut entry.value {
                *time = Instant::now() - FRESH - Duration::from_secs(1);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{
        Condvar, Mutex,
        atomic::{AtomicUsize, Ordering},
    };
    fn until(mut condition: impl FnMut() -> bool) {
        let deadline = Instant::now() + Duration::from_secs(3);
        while !condition() {
            assert!(Instant::now() < deadline, "background check did not finish");
            std::thread::sleep(Duration::from_millis(1));
        }
    }
    struct Gate(Arc<(Mutex<bool>, Condvar)>);
    impl Gate {
        fn new() -> Self {
            Self(Arc::new((Mutex::new(false), Condvar::new())))
        }
        fn release(&self) {
            *self.0.0.lock().unwrap() = true;
            self.0.1.notify_all();
        }
    }
    impl Drop for Gate {
        fn drop(&mut self) {
            self.release();
        }
    }
    fn wait(gate: &Arc<(Mutex<bool>, Condvar)>) {
        let _guard = gate
            .1
            .wait_while(gate.0.lock().unwrap(), |open| !*open)
            .unwrap();
    }
    #[test]
    fn blocked_mount_does_not_hold_unrelated_results_or_consume_multiple_slots() {
        // Keys 0..10 share one stalled mount; key 20 is independent.
        let gate = Gate::new();
        let blocked = gate.0.clone();
        let started = Arc::new(AtomicUsize::new(0));
        let calls = started.clone();
        let mut checks = Checks::new(
            move |key: u32| {
                if key < 10 {
                    calls.fetch_add(1, Ordering::SeqCst);
                    wait(&blocked);
                }
                key
            },
            |a, b| a == b || (*a < 10 && *b < 10),
        );
        checks.watch((0..10).chain([20]).collect());
        until(|| {
            checks.poll();
            checks.get(&20) == Some(&20)
        });
        assert_eq!(started.load(Ordering::SeqCst), 1);
        assert!(checks.get(&0).is_none());
        checks.expire();
        assert!(checks.get(&20).is_none());
        until(|| {
            checks.poll();
            checks.get(&20) == Some(&20)
        });
        assert_eq!(
            started.load(Ordering::SeqCst),
            1,
            "A stalled probe cannot be replaced"
        );
        checks.watch(vec![20]); // Removing requests must not discard healthy observations.
        assert_eq!(checks.get(&20), Some(&20));
        gate.release();
        until(|| {
            checks.poll();
            checks.running.is_empty()
        });
        assert!(
            checks.get(&0).is_none(),
            "Removed result must not be adopted"
        );
    }
    #[test]
    fn total_workers_stay_bounded_even_when_requests_are_repeatedly_replaced() {
        let gate = Gate::new();
        let blocked = gate.0.clone();
        let calls = Arc::new(AtomicUsize::new(0));
        let count = calls.clone();
        let mut checks = Checks::new(
            move |key: u32| {
                count.fetch_add(1, Ordering::SeqCst);
                wait(&blocked);
                key
            },
            |a, b| a == b,
        );
        checks.watch((0..100).collect());
        until(|| calls.load(Ordering::SeqCst) == LIMIT);
        for index in 100..200 {
            checks.watch(vec![index]);
            checks.invalidate();
            checks.expire();
            checks.poll();
            assert_eq!(checks.running.len(), LIMIT);
            assert_eq!(calls.load(Ordering::SeqCst), LIMIT);
        }
        checks.watch(vec![]);
        gate.release();
        until(|| {
            checks.poll();
            checks.running.is_empty()
        });
    }
    #[test]
    fn invalidation_rejects_inflight_results_and_worker_failure_is_throttled() {
        let gate = Gate::new();
        let blocked = gate.0.clone();
        let calls = Arc::new(AtomicUsize::new(0));
        let count = calls.clone();
        let mut checks = Checks::new(
            move |key: u32| {
                count.fetch_add(1, Ordering::SeqCst);
                wait(&blocked);
                key
            },
            |a, b| a == b,
        );
        checks.watch(vec![1]);
        checks.watch(vec![]);
        checks.watch(vec![1]);
        checks.invalidate();
        gate.release();
        until(|| {
            checks.poll();
            checks.get(&1) == Some(&1)
        });
        assert_eq!(
            calls.load(Ordering::SeqCst),
            2,
            "Invalidation requires a new observation"
        );
        let mut failed = Checks::<u32, ()>::new(|_| panic!("synthetic probe panic"), |a, b| a == b);
        failed.watch(vec![1]);
        until(|| {
            failed.poll();
            failed.running.is_empty()
        });
        assert!(failed.get(&1).is_none());
        for _ in 0..100 {
            failed.poll();
            assert!(failed.running.is_empty());
        }
    }
}
