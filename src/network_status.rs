//! Local interface availability, not an Internet or provider reachability test.
use std::{
    sync::{
        Arc,
        mpsc::{self, Receiver},
    },
    time::{Duration, Instant},
};
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum State {
    Available,
    Offline,
    Unknown,
}
pub const WAITING: &str = "Waiting for a network connection — automatic backup has not started";
pub type Probe = Arc<dyn Fn() -> State + Send + Sync>;

pub fn config_uses_network(config: &vaultbox::Config) -> bool {
    config
        .destination_drive
        .as_ref()
        .is_some_and(|d| d.is_network())
        || remote_repository(&config.repository)
}
pub fn remote_repository(repository: &str) -> bool {
    [
        "sftp:", "s3:", "gs:", "azure:", "b2:", "swift:", "rest:", "rclone:",
    ]
    .iter()
    .any(|prefix| repository.starts_with(prefix))
}
fn usable(flags: u32, family: i32) -> bool {
    flags & libc::IFF_LOOPBACK as u32 == 0
        && flags & libc::IFF_UP as u32 != 0
        && flags & libc::IFF_RUNNING as u32 != 0
        && matches!(family, libc::AF_INET | libc::AF_INET6)
}
pub fn inspect() -> State {
    // getifaddrs owns an allocated linked list until freeifaddrs. Only inspect
    // the sockaddr family after checking for null; no addresses are retained.
    let mut head = std::ptr::null_mut();
    if unsafe { libc::getifaddrs(&mut head) } != 0 {
        return State::Unknown;
    }
    struct Addresses(*mut libc::ifaddrs);
    impl Drop for Addresses {
        fn drop(&mut self) {
            unsafe {
                libc::freeifaddrs(self.0);
            }
        }
    }
    let _owned = Addresses(head);
    let mut current = head;
    while !current.is_null() {
        let entry = unsafe { &*current };
        if !entry.ifa_addr.is_null()
            && usable(entry.ifa_flags, unsafe {
                (*entry.ifa_addr).sa_family as i32
            })
        {
            return State::Available;
        }
        current = entry.ifa_next;
    }
    State::Offline
}
pub struct Monitor {
    state: State,
    checked: Option<Instant>,
    pending: Option<Receiver<State>>,
    probe: Probe,
}
impl Default for Monitor {
    fn default() -> Self {
        Self::new(Arc::new(inspect))
    }
}
impl Monitor {
    pub fn new(probe: Probe) -> Self {
        Self {
            state: State::Unknown,
            checked: None,
            pending: None,
            probe,
        }
    }
    pub fn probe(&self) -> Probe {
        self.probe.clone()
    }
    pub fn state(&self) -> State {
        if self
            .checked
            .is_none_or(|t| t.elapsed() > Duration::from_secs(15))
        {
            State::Unknown
        } else {
            self.state
        }
    }
    pub fn poll(&mut self) {
        if let Some(rx) = &self.pending {
            match rx.try_recv() {
                Ok(state) => {
                    self.state = state;
                    self.checked = Some(Instant::now());
                    self.pending = None;
                }
                Err(mpsc::TryRecvError::Disconnected) => {
                    self.state = State::Unknown;
                    self.checked = Some(Instant::now());
                    self.pending = None;
                }
                Err(mpsc::TryRecvError::Empty) => {}
            }
        }
        if self.pending.is_none()
            && self
                .checked
                .is_none_or(|t| t.elapsed() >= Duration::from_secs(3))
        {
            let (tx, rx) = mpsc::channel();
            self.pending = Some(rx);
            let probe = self.probe.clone();
            std::thread::spawn(move || {
                let _ = tx.send(probe());
            });
        }
    }
    pub fn record_offline(&mut self) {
        self.state = State::Offline;
        self.checked = Some(Instant::now());
        self.pending = None;
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn link_and_address_are_required_but_lan_and_ipv6_are_allowed() {
        let up = (libc::IFF_UP | libc::IFF_RUNNING) as u32;
        assert!(usable(up, libc::AF_INET));
        assert!(usable(up, libc::AF_INET6));
        assert!(!usable(up | libc::IFF_LOOPBACK as u32, libc::AF_INET));
        assert!(!usable(libc::IFF_UP as u32, libc::AF_INET));
        assert!(!usable(libc::IFF_RUNNING as u32, libc::AF_INET));
        assert!(!usable(up, libc::AF_PACKET));
    }
    #[test]
    fn mounted_nas_destinations_use_network_preferences_despite_local_paths() {
        let mut config = vaultbox::Config::defaults(std::path::Path::new("/home/fixture"));
        config.repository = "/mnt/nas/repo".into();
        assert!(!config_uses_network(&config));
        config.destination_drive = Some(vaultbox::DriveIdentity {
            folder: "/mnt/nas/repo".into(),
            target: "/mnt/nas".into(),
            uuid: String::new(),
            network_source: Some("nas:/backup".into()),
            fstype: "nfs4".into(),
            fsroot: "/".into(),
        });
        assert!(config_uses_network(&config));
    }
    #[test]
    fn local_repositories_are_not_network_gated() {
        for repo in [
            "/backups",
            "./repo",
            "../repo",
            "relative",
            "local:/backups",
        ] {
            assert!(!remote_repository(repo));
        }
        for repo in [
            "sftp:alias:repo",
            "rest:http://localhost:8000/",
            "rclone:remote:repo",
            "s3:s3.amazonaws.com/bucket",
        ] {
            assert!(remote_repository(repo));
        }
    }
    #[test]
    fn polling_observes_reconnection_without_blocking_the_caller() {
        use std::sync::atomic::{AtomicBool, Ordering};
        let connected = Arc::new(AtomicBool::new(false));
        let state = connected.clone();
        let mut monitor = Monitor::new(Arc::new(move || {
            if state.load(Ordering::Relaxed) {
                State::Available
            } else {
                State::Offline
            }
        }));
        for expected in [State::Offline, State::Available] {
            let deadline = Instant::now() + Duration::from_secs(1);
            while monitor.state() != expected {
                assert!(Instant::now() < deadline);
                monitor.poll();
                std::thread::sleep(Duration::from_millis(5));
            }
            connected.store(true, Ordering::Relaxed);
            monitor.checked = Some(Instant::now() - Duration::from_secs(4));
        }
    }
    #[test]
    fn unavailable_or_stale_inspection_is_not_reported_as_offline() {
        let mut monitor = Monitor::default();
        assert_eq!(monitor.state(), State::Unknown);
        monitor.record_offline();
        assert_eq!(monitor.state(), State::Offline);
        monitor.checked = Some(Instant::now() - Duration::from_secs(16));
        assert_eq!(monitor.state(), State::Unknown);
    }
}
