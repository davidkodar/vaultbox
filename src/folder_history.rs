//! Session-only navigation, committed only when a matching folder load succeeds.
#[derive(Default)]
pub struct History {
    entries: Vec<String>,
    cursor: usize,
    pending: Option<(String, usize)>,
}
impl History {
    pub fn target(&self, forward: bool) -> Option<(usize, String)> {
        let index = if forward {
            self.cursor.checked_add(1)?
        } else {
            self.cursor.checked_sub(1)?
        };
        self.entries.get(index).map(|path| (index, path.clone()))
    }
    pub fn requested(&mut self, job: String, index: usize) {
        self.pending = Some((job, index));
    }
    pub fn loaded(&mut self, job: &str, directory: &str) {
        if let Some((expected_job, index)) = self.pending.take()
            && expected_job == job
            && self.entries.get(index).is_some_and(|p| p == directory)
        {
            self.cursor = index;
            return;
        }
        // Refreshing the current folder keeps forward history intact.
        if self
            .entries
            .get(self.cursor)
            .is_some_and(|p| p == directory)
        {
            return;
        }
        self.entries.truncate(self.cursor + 1);
        self.entries.push(directory.to_owned());
        if self.entries.len() > 100 {
            self.entries.remove(0);
        }
        self.cursor = self.entries.len() - 1;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn only_successful_matching_loads_move_history() {
        let mut h = History::default();
        assert!(h.target(false).is_none());
        h.loaded("root", "");
        h.loaded("a", "A");
        h.loaded("b", "B");
        let (index, path) = h.target(false).unwrap();
        assert_eq!(path, "A");
        h.requested("failed-or-cancelled".into(), index);
        assert_eq!(h.target(false).unwrap().1, "A");
        assert!(h.target(true).is_none());
        h.requested("retry".into(), index);
        h.loaded("retry", "A");
        assert_eq!(h.target(true).unwrap().1, "B");
        h.loaded("refresh", "A");
        assert_eq!(h.target(true).unwrap().1, "B");
        let (index, _) = h.target(true).unwrap();
        h.requested("forward".into(), index);
        h.loaded("forward", "B");
        assert!(h.target(true).is_none());
        let (index, _) = h.target(false).unwrap();
        h.requested("back".into(), index);
        h.loaded("back", "A");
        h.loaded("new-folder", "C");
        assert!(h.target(true).is_none());
        assert_eq!(h.target(false).unwrap().1, "A");
    }
    #[test]
    fn unrelated_results_cannot_complete_pending_navigation_and_history_is_bounded() {
        let mut h = History::default();
        h.loaded("root", "");
        h.loaded("a", "A");
        h.requested("cancelled".into(), 0);
        h.loaded("different-job", "B");
        assert_eq!(h.target(false).unwrap().1, "A");
        for i in 0..200 {
            h.loaded("new", &i.to_string());
        }
        assert_eq!(h.entries.len(), 100);
        assert_eq!(h.target(false).unwrap().1, "198");
    }
}
