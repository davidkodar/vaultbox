//! Shared admission and stop ownership for legacy and queued storage execution.
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, Ordering},
};
#[derive(Clone, Default)]
pub struct Execution(Arc<Mutex<State>>);
#[derive(Default)]
struct State {
    active: Option<Arc<AtomicBool>>,
    stopping: bool,
}
pub struct Permit {
    execution: Execution,
}
impl Execution {
    pub fn acquire(&self, cancel: Arc<AtomicBool>, shutdown: bool) -> Option<Permit> {
        let mut state = self.0.lock().unwrap();
        if state.active.is_some() || (state.stopping && !shutdown) {
            return None;
        }
        cancel.store(false, Ordering::Relaxed);
        state.active = Some(cancel);
        Some(Permit {
            execution: self.clone(),
        })
    }
    pub fn stop(&self) {
        self.request_stop(true);
    }
    pub fn request_stop(&self, cancel_running: bool) {
        let mut state = self.0.lock().unwrap();
        state.stopping = true;
        if cancel_running && let Some(cancel) = &state.active {
            cancel.store(true, Ordering::Relaxed);
        }
    }
    pub fn stopping(&self) -> bool {
        self.0.lock().unwrap().stopping
    }
    pub fn ready_to_close(&self) -> bool {
        let state = self.0.lock().unwrap();
        state.stopping && state.active.is_none()
    }
    pub fn keep_open(&self) {
        self.0.lock().unwrap().stopping = false;
    }
}
impl Drop for Permit {
    fn drop(&mut self) {
        self.execution.0.lock().unwrap().active = None;
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn stop_cancels_owner_blocks_admission_and_waits_for_completion() {
        let execution = Execution::default();
        let cancel = Arc::new(AtomicBool::new(false));
        let permit = execution.acquire(cancel.clone(), false).unwrap();
        assert!(
            execution
                .acquire(Arc::new(AtomicBool::new(false)), false)
                .is_none()
        );
        execution.stop();
        assert!(cancel.load(Ordering::Relaxed));
        assert!(!execution.ready_to_close());
        assert!(execution.acquire(cancel.clone(), true).is_none());
        drop(permit);
        assert!(execution.ready_to_close());
        assert!(execution.acquire(cancel.clone(), false).is_none());
        let closing = execution.acquire(cancel.clone(), true).unwrap();
        assert!(!cancel.load(Ordering::Relaxed));
        drop(closing);
        execution.keep_open();
        assert!(execution.acquire(cancel, false).is_some());
    }
}
