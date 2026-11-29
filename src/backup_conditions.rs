//! Opt-in automatic-backup conditions; unknown readings wait rather than bypass policy.
use serde::{Deserialize, Serialize};
use std::{
    fs,
    path::Path,
    process::Command,
    sync::{atomic::AtomicBool, mpsc},
    time::{Duration, Instant},
};
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Policy {
    pub ac_only: bool,
    pub avoid_metered: bool,
    pub upload_kib: u32,
    pub download_kib: u32,
}
#[derive(Clone, Copy, Debug, Default)]
pub struct State {
    pub external_power: Option<bool>,
    pub metered: Option<bool>,
}
impl Policy {
    pub fn observed(&self) -> bool {
        self.ac_only || self.avoid_metered
    }
    pub fn waiting(&self, state: State, remote: bool) -> Option<&'static str> {
        if self.ac_only {
            match state.external_power {
                Some(true) => {}
                Some(false) => {
                    return Some("Waiting for AC power. Run anyway starts one manual backup.");
                }
                None => {
                    return Some(
                        "Power status is unavailable. Reconnect power or use Run anyway for one backup.",
                    );
                }
            }
        }
        if self.avoid_metered && remote {
            match state.metered {
                Some(false) => {}
                Some(true) => {
                    return Some(
                        "Waiting for an unmetered connection. Run anyway may use paid mobile data.",
                    );
                }
                None => {
                    return Some(
                        "Metered status is unavailable. NetworkManager/nmcli is needed for this preference; use Run anyway or change the plan.",
                    );
                }
            }
        }
        None
    }
    pub fn apply_limits(&self, command: &mut Command) {
        if self.upload_kib > 0 {
            command
                .arg("--limit-upload")
                .arg(self.upload_kib.to_string());
        }
        if self.download_kib > 0 {
            command
                .arg("--limit-download")
                .arg(self.download_kib.to_string());
        }
    }
}
fn power(root: &Path) -> Option<bool> {
    let entries = fs::read_dir(root).ok()?;
    let mut battery = false;
    let mut online = false;
    for entry in entries {
        let path = entry.ok()?.path();
        let kind = fs::read_to_string(path.join("type")).ok()?;
        if kind.trim() == "Battery" {
            battery = true;
        }
        if matches!(
            kind.trim(),
            "Mains" | "USB" | "USB_C" | "USB_PD" | "Wireless"
        ) {
            online |= fs::read_to_string(path.join("online")).ok()?.trim() == "1";
        }
    }
    Some(!battery || online)
}
fn metered(text: &str) -> Option<bool> {
    let mut connected = false;
    let mut found = false;
    let mut unknown = false;
    for line in text.lines() {
        if let Some(state) = line.strip_prefix("GENERAL.STATE:") {
            connected = state.starts_with("100");
        }
        if connected && let Some(value) = line.strip_prefix("GENERAL.METERED:") {
            match value.trim() {
                "yes" | "guess-yes" => return Some(true),
                "no" | "guess-no" => found = true,
                _ => unknown = true,
            }
        }
    }
    if found && !unknown { Some(false) } else { None }
}
pub fn inspect() -> State {
    let external_power = power(Path::new("/sys/class/power_supply"));
    let output = crate::process::capture(
        Command::new("nmcli").env("LC_ALL", "C").args([
            "-t",
            "-f",
            "GENERAL.STATE,GENERAL.METERED",
            "device",
            "show",
        ]),
        Duration::from_secs(3),
        &AtomicBool::new(false),
    );
    State {
        external_power,
        metered: output.ok().and_then(|s| metered(&s)),
    }
}
#[derive(Default)]
pub struct Monitor {
    state: State,
    checked: Option<Instant>,
    pending: Option<mpsc::Receiver<State>>,
}
impl Monitor {
    pub fn invalidate(&mut self) {
        self.checked = None;
        self.state = State::default();
        // A probe started before preflight detected the change cannot release the hold.
        self.pending = None;
    }
    pub fn state(&self) -> State {
        if self
            .checked
            .is_some_and(|t| t.elapsed() < Duration::from_secs(15))
        {
            self.state
        } else {
            State::default()
        }
    }
    pub fn poll(&mut self, enabled: bool) {
        if let Some(rx) = &self.pending {
            match rx.try_recv() {
                Ok(state) => {
                    self.pending = None;
                    self.state = state;
                    self.checked = Some(Instant::now());
                }
                Err(mpsc::TryRecvError::Disconnected) => {
                    self.pending = None;
                    self.state = State::default();
                    self.checked = Some(Instant::now());
                }
                Err(mpsc::TryRecvError::Empty) => {}
            }
        }
        if enabled
            && self.pending.is_none()
            && self
                .checked
                .is_none_or(|t| t.elapsed() > Duration::from_secs(5))
        {
            let (tx, rx) = mpsc::channel();
            self.pending = Some(rx);
            std::thread::spawn(move || {
                let _ = tx.send(inspect());
            });
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn preflight_change_discards_cached_readiness_and_an_older_probe() {
        let ready = State {
            external_power: Some(true),
            metered: Some(false),
        };
        let (tx, rx) = mpsc::channel();
        tx.send(ready).unwrap();
        let mut monitor = Monitor {
            state: ready,
            checked: Some(Instant::now()),
            pending: Some(rx),
        };
        let policy = Policy {
            ac_only: true,
            ..Default::default()
        };
        assert!(policy.waiting(monitor.state(), true).is_none());
        monitor.invalidate();
        monitor.poll(false);
        assert!(policy.waiting(monitor.state(), true).is_some());
        assert!(monitor.pending.is_none());
    }
    #[test]
    fn policy_waits_on_unknown_conditions_and_ignores_metering_for_local_backups() {
        let p = Policy {
            ac_only: true,
            avoid_metered: true,
            upload_kib: 512,
            download_kib: 1024,
        };
        assert!(p.waiting(State::default(), true).is_some());
        assert!(
            p.waiting(
                State {
                    external_power: Some(false),
                    metered: Some(false)
                },
                true
            )
            .is_some()
        );
        assert!(
            p.waiting(
                State {
                    external_power: Some(true),
                    metered: Some(true)
                },
                true
            )
            .is_some()
        );
        assert!(
            p.waiting(
                State {
                    external_power: Some(true),
                    metered: None
                },
                false
            )
            .is_none()
        );
        assert!(Policy::default().waiting(State::default(), true).is_none());
        let mut command = Command::new("restic");
        p.apply_limits(&mut command);
        assert_eq!(
            command.get_args().collect::<Vec<_>>(),
            ["--limit-upload", "512", "--limit-download", "1024"]
        );
    }
    #[test]
    fn local_readings_distinguish_connected_metered_and_external_power() {
        assert_eq!(
            metered(
                "GENERAL.STATE:30 (disconnected)\nGENERAL.METERED:unknown\nGENERAL.STATE:100 (connected)\nGENERAL.METERED:no"
            ),
            Some(false)
        );
        assert_eq!(
            metered("GENERAL.STATE:100 (connected)\nGENERAL.METERED:guess-yes"),
            Some(true)
        );
        assert_eq!(
            metered("GENERAL.STATE:100 (connected)\nGENERAL.METERED:unknown"),
            None
        );
        let root = tempfile::tempdir().unwrap();
        assert_eq!(power(root.path()), Some(true));
        fs::create_dir(root.path().join("BAT0")).unwrap();
        fs::write(root.path().join("BAT0/type"), "Battery").unwrap();
        assert_eq!(power(root.path()), Some(false));
        fs::create_dir(root.path().join("AC")).unwrap();
        fs::write(root.path().join("AC/type"), "Mains").unwrap();
        fs::write(root.path().join("AC/online"), "1").unwrap();
        assert_eq!(power(root.path()), Some(true));
    }
}
