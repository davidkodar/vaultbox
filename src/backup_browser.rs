//! Snapshot navigation and restore selection, independent of rendering.
use crate::operations::SnapshotItem;

pub struct State {
    pub snapshot: String,
    pub snapshot_directory: String,
    pub snapshot_loaded: bool,
    pub snapshot_items: Vec<SnapshotItem>,
    pub selected_paths: Vec<String>,
    pub restore_entire: bool,
}
impl Default for State {
    fn default() -> Self {
        Self {
            snapshot: String::new(),
            snapshot_directory: "/".into(),
            snapshot_loaded: false,
            snapshot_items: vec![],
            selected_paths: vec![],
            restore_entire: false,
        }
    }
}
#[derive(Default)]
pub struct Selection {
    state: State,
    requested: Option<(String, String, String)>,
    catalog_request: Option<String>,
    search_request: Option<String>,
    comparison_request: Option<String>,
}
impl Selection {
    pub fn view(&self) -> &State {
        &self.state
    }
    #[cfg(test)]
    pub fn fixture(&mut self) -> &mut State {
        &mut self.state
    }
    pub fn reset(&mut self) {
        *self = Self::default();
    }
    pub fn request_folder(&mut self, id: &str, snapshot: &str, directory: &str) {
        if self.state.snapshot != snapshot {
            self.state = State {
                snapshot: snapshot.into(),
                snapshot_directory: directory.into(),
                ..State::default()
            };
        }
        self.requested = Some((id.into(), snapshot.into(), directory.into()));
    }
    pub fn select_paths(&mut self, paths: Vec<String>) {
        self.state.selected_paths = paths;
        self.state.restore_entire = false;
    }
    pub fn clear_paths(&mut self) {
        self.state.selected_paths.clear();
    }
    pub fn request_comparison(&mut self, id: &str) {
        self.comparison_request = Some(id.into());
    }
    pub fn accepts_comparison(&self, id: &str) -> bool {
        self.comparison_request.as_deref() == Some(id)
    }
    pub fn entire(&mut self, selected: bool) {
        self.state.restore_entire = selected;
    }
    pub fn toggle_path(&mut self, path: &str, selected: bool) {
        self.state.selected_paths.retain(|p| p != path);
        if selected {
            self.state.selected_paths.push(path.into());
        }
    }
    pub fn accept_folder(
        &mut self,
        id: &str,
        snapshot: &str,
        directory: &str,
        items: Vec<SnapshotItem>,
    ) -> bool {
        if self
            .requested
            .as_ref()
            .is_none_or(|(job, snap, dir)| job != id || snap != snapshot || dir != directory)
            || self.state.snapshot != snapshot
        {
            return false;
        }
        self.requested = None;
        self.state.snapshot_directory = directory.into();
        self.state.snapshot_items = items;
        self.state.snapshot_loaded = true;
        true
    }
    pub fn request_catalog(&mut self, id: &str, search: bool) {
        self.catalog_request = Some(id.into());
        if search {
            self.search_request = Some(id.into());
        }
    }
    pub fn accepts_catalog(&self, id: &str) -> bool {
        self.catalog_request.as_deref() == Some(id)
    }
    pub fn accepts_search(&self, id: &str) -> bool {
        self.search_request.as_deref() == Some(id)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn items(path: &str) -> Vec<SnapshotItem> {
        vec![SnapshotItem {
            path: path.into(),
            kind: "file".into(),
            size: 1,
        }]
    }
    #[test]
    fn newest_folder_request_wins_even_for_the_same_snapshot_and_path() {
        let mut selection = Selection::default();
        selection.request_folder("first", "snapshot", "/old");
        selection.request_folder("second", "snapshot", "/new");
        assert!(!selection.accept_folder("first", "snapshot", "/old", items("/old/file")));
        assert!(!selection.view().snapshot_loaded);
        assert!(!selection.accept_folder("second", "snapshot", "/wrong", vec![]));
        assert!(selection.accept_folder("second", "snapshot", "/new", items("/new/file")));
        selection.request_folder("refresh", "snapshot", "/new");
        assert!(!selection.accept_folder("second", "snapshot", "/new", vec![]));
        assert_eq!(selection.view().snapshot_items[0].path, "/new/file");
        assert!(selection.accept_folder("refresh", "snapshot", "/new", vec![]));
        assert!(!selection.accept_folder("refresh", "snapshot", "/new", items("/duplicate")));
    }
    #[test]
    fn navigation_preserves_confirmed_contents_and_selection_until_success() {
        let mut selection = Selection::default();
        selection.request_folder("load", "snapshot", "/old");
        assert!(selection.accept_folder("load", "snapshot", "/old", items("/old/keep")));
        selection.select_paths(vec!["/old/keep".into()]);
        selection.request_folder("failed", "snapshot", "/new");
        assert_eq!(selection.view().snapshot_directory, "/old");
        assert_eq!(selection.view().selected_paths, ["/old/keep"]);
        selection.request_folder("retry", "snapshot", "/new");
        assert!(selection.accept_folder("retry", "snapshot", "/new", vec![]));
        assert_eq!(selection.view().selected_paths, ["/old/keep"]);
        selection.entire(true);
        selection.request_folder("other", "different-snapshot", "/");
        assert!(!selection.view().restore_entire);
        assert!(selection.view().selected_paths.is_empty());
        assert!(selection.view().snapshot_items.is_empty());
        assert!(!selection.view().snapshot_loaded);
    }
    #[test]
    fn reset_invalidates_results_even_after_returning_to_the_same_provider_and_snapshot() {
        let mut selection = Selection::default();
        selection.request_folder("old", "snapshot", "/");
        selection.request_catalog("old-list", true);
        selection.request_comparison("old-comparison");
        selection.select_paths(vec!["/private/file".into()]);
        selection.reset();
        assert!(selection.view().selected_paths.is_empty());
        selection.request_folder("new", "snapshot", "/");
        assert!(!selection.accept_folder("old", "snapshot", "/", items("/stale")));
        assert!(!selection.accepts_catalog("old-list"));
        assert!(!selection.accepts_search("old-list"));
        assert!(!selection.accepts_comparison("old-comparison"));
    }
    #[test]
    fn search_and_catalog_requests_do_not_roll_back_newer_results() {
        let mut selection = Selection::default();
        selection.request_catalog("search-one", true);
        selection.request_catalog("list", false);
        assert!(selection.accepts_search("search-one"));
        assert!(!selection.accepts_catalog("search-one"));
        assert!(selection.accepts_catalog("list"));
        selection.request_catalog("search-two", true);
        assert!(!selection.accepts_search("search-one"));
        assert!(!selection.accepts_catalog("list"));
        assert!(selection.accepts_catalog("search-two"));
    }
}
