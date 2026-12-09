//! Complete page, backup subsection and one-shot focus transitions.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(usize)]
pub enum Page {
    Overview,
    Files,
    Backups,
    Exclusions,
    History,
    Security,
    Settings,
    Providers,
    Activity,
    Guide,
    Synced,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(usize)]
pub enum Backup {
    Settings,
    Plans,
    Snapshots,
    Maintenance,
    RecoveryCopies,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Focus {
    Progress,
    Sources,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(usize)]
pub enum Settings {
    General,
    Appearance,
    Background,
    Notifications,
    About,
    Credentials,
}
/// Every page-changing intent, including commands from the resident tray.
pub enum Route {
    Page(Page),
    Backup(Backup),
    Focus(Focus),
    Preferences(Settings),
    Open(String),
}
impl Route {
    pub fn leaves_preferences(&self) -> bool {
        match self {
            Self::Page(Page::Settings) | Self::Preferences(_) => false,
            Self::Open(name) => matches!(
                name.as_str(),
                "backups"
                    | "restore"
                    | "plans"
                    | "maintenance"
                    | "files"
                    | "security"
                    | "providers"
                    | "activity"
                    | "synced"
                    | "jobs"
                    | "getting-started"
                    | "edit-provider"
                    | "add-provider"
            ),
            _ => true,
        }
    }
}
pub struct Navigation {
    settings: Settings,
    page: Page,
    backup: Backup,
    focus: Option<Focus>,
}
impl Default for Navigation {
    fn default() -> Self {
        Self {
            settings: Settings::General,
            page: Page::Overview,
            backup: Backup::Snapshots,
            focus: None,
        }
    }
}
impl Navigation {
    pub fn apply(&mut self, route: Route) {
        match route {
            Route::Page(page) => self.go(page),
            Route::Backup(section) => self.backups(section),
            Route::Focus(focus) => self.focus(focus),
            Route::Preferences(section) => self.preferences(section),
            Route::Open(name) => self.open(&name),
        }
    }

    pub fn settings(&self) -> usize {
        self.settings as usize
    }
    /// Typed accessors for comparisons; the usize forms remain for id salts and tests.
    pub fn current(&self) -> Page {
        self.page
    }
    pub fn backup_section(&self) -> Backup {
        self.backup
    }
    pub fn settings_section(&self) -> Settings {
        self.settings
    }
    pub fn preferences(&mut self, section: Settings) {
        self.go(Page::Settings);
        self.settings = section;
    }
    pub fn page(&self) -> usize {
        self.page as usize
    }
    pub fn go(&mut self, page: Page) {
        self.page = page;
        self.focus = None;
    }
    pub fn backups(&mut self, section: Backup) {
        self.go(Page::Backups);
        self.backup = section;
    }
    pub fn focus(&mut self, focus: Focus) {
        self.backups(Backup::Settings);
        self.focus = Some(focus);
    }
    pub fn take_focus(&mut self, focus: Focus) -> bool {
        if self.focus == Some(focus) {
            self.focus = None;
            true
        } else {
            false
        }
    }
    pub fn startup(&mut self, name: Option<&str>, guide_dismissed: bool) {
        *self = Self::default();
        if name.is_none() && !guide_dismissed {
            self.go(Page::Guide);
        } else if name == Some("edit-provider") {
            self.go(Page::Providers);
        } else if let Some(name) = name {
            self.open(name);
        }
    }
    /// Unknown existing-window requests only reveal the window, preserving its route.
    pub fn open(&mut self, name: &str) {
        match name {
            "backups" | "restore" => self.backups(Backup::Snapshots),
            "plans" => self.backups(Backup::Plans),
            "maintenance" => self.backups(Backup::Maintenance),
            "files" => self.go(Page::Files),
            "security" => self.go(Page::Security),
            "settings" => self.go(Page::Settings),
            "providers" => self.go(Page::Providers),
            "activity" => self.go(Page::History),
            "jobs" => self.go(Page::Activity),
            "synced" => self.go(Page::Synced),
            "getting-started" => self.go(Page::Guide),
            _ => {}
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn routes_own_subsection_and_clear_stale_focus() {
        for (name, section) in [
            ("backups", Backup::Snapshots),
            ("restore", Backup::Snapshots),
            ("plans", Backup::Plans),
            ("maintenance", Backup::Maintenance),
        ] {
            let mut startup = Navigation::default();
            startup.startup(Some(name), false);
            let mut existing = Navigation::default();
            existing.focus(Focus::Progress);
            existing.open(name);
            assert_eq!(startup.page(), Page::Backups as usize);
            assert_eq!(existing.page(), startup.page());
            assert_eq!(existing.backup_section(), section);
            assert_eq!(startup.backup_section(), existing.backup_section());
            assert!(!existing.take_focus(Focus::Progress));
        }
    }
    #[test]
    fn reveal_preserves_route_and_startup_respects_guide() {
        let mut nav = Navigation::default();
        nav.startup(None, false);
        assert_eq!(nav.page(), Page::Guide as usize);
        nav.backups(Backup::Plans);
        nav.open("open");
        assert_eq!(nav.backup_section(), Backup::Plans);
        nav.focus(Focus::Sources);
        assert_eq!(nav.backup_section(), Backup::Settings);
        assert!(nav.take_focus(Focus::Sources));
        assert!(!nav.take_focus(Focus::Sources));
        nav.startup(None, true);
        assert_eq!(nav.page(), Page::Overview as usize);
    }
}
