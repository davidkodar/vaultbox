//! Read-only connection diagnostics shared by desktop and CLI adapters.
use crate::{history, process};
use anyhow::{Result, ensure};
use std::{
    fs,
    path::{Path, PathBuf},
    process::Command,
    sync::atomic::{AtomicBool, Ordering},
    time::Duration,
};
use vaultbox::{
    CapacitySource, Config,
    capacity::{CapacityBytes, format_bytes, parse_df_k, parse_rclone},
    mounted,
};
#[derive(Default)]
pub struct Status {
    pub capacity: Option<CapacityBytes>,
    pub vault: Option<bool>,
    pub backup: Option<bool>,
    pub service: Option<String>,
    pub service_details: Option<crate::service_status::ServiceStatus>,
    pub mount_cache: Option<crate::mount_monitor::Stats>,
    pub mount_cache_error: Option<String>,
    pub checked: u64,
    pub checks: Vec<(bool, String)>,
    pub tool_checks: Vec<(bool, String)>,
    pub identity_checks: Vec<(bool, String)>,
    pub vault_checks: Vec<(bool, String)>,
    pub backup_checks: Vec<(bool, String)>,
    pub errors: Vec<String>,
}
impl Status {
    pub fn healthy(&self) -> bool {
        self.checked != 0 && self.errors.is_empty() && self.checks.iter().all(|(ok, _)| *ok)
    }
    pub fn json_report(&self, provider: &str) -> serde_json::Value {
        serde_json::json!({
            "schema_version":1,"provider":provider,"healthy":self.healthy(),
            "capacity_bytes":self.capacity,"checked_at":self.checked,
            "vault_mounted":self.vault,"backup_mounted":self.backup,"vault_service":self.service,
            "service_details":self.service_details,"mount_cache":self.mount_cache,
            "mount_monitor_unavailable":self.mount_cache_error,
            "errors":self.errors,"checks":self.checks,
            "failed_checks":self.checks.iter().filter(|(ok,_)|!*ok).map(|(_,text)|text).collect::<Vec<_>>()
        })
    }
}
fn capture(cmd: &mut Command, cancel: &AtomicBool) -> Result<String> {
    ensure!(!cancel.load(Ordering::Relaxed), "Operation cancelled");
    // Quota JSON and other machine-readable responses must exclude stderr notices.
    // capture still includes diagnostics when the command fails.
    process::capture(cmd, Duration::from_secs(20), cancel)
}
pub fn status(c: &Config, cancel: &AtomicBool) -> Status {
    let mut s = Status {
        checked: history::now(),
        ..Default::default()
    };
    s.checks.extend(crate::tool_checks::inspect(c, cancel));
    s.tool_checks = std::mem::take(&mut s.checks);
    let capacity = match c.capacity_source {
        CapacitySource::Local => crate::local_backup::capacity(c, cancel),
        CapacitySource::Ssh => capture(
            Command::new("ssh").args([
                "-o",
                "BatchMode=yes",
                "-o",
                "StrictHostKeyChecking=yes",
                "-o",
                "ConnectTimeout=8",
                "-o",
                "ServerAliveInterval=5",
                "-o",
                "ServerAliveCountMax=2",
                &c.ssh_alias,
                "df",
                "-k",
            ]),
            cancel,
        )
        .and_then(|text| parse_df_k(&text)),
        CapacitySource::Rclone => capture(
            Command::new("rclone").args([
                "about",
                &c.quota_remote,
                "--json",
                "--contimeout",
                "8s",
                "--timeout",
                "12s",
            ]),
            cancel,
        )
        .and_then(|text| parse_rclone(&text)),
    };
    match capacity {
        Ok(c) => s.capacity = Some(c),
        Err(e) => s.errors.push(format!("Capacity: {e:#}")),
    }
    if let Some(drive) = &c.destination_drive {
        s.checks.push((
            s.capacity.is_some(),
            format!(
                "{} identity and capacity · {} · {} · {}",
                if drive.is_network() {
                    "Network share"
                } else {
                    "Local drive"
                },
                drive.fstype,
                drive.target.display(),
                drive.label()
            ),
        ));
    }
    for (path, name, slot) in [
        (&c.vault_mount, "Live vault", &mut s.vault),
        (&c.backup_mount, "Snapshot browser", &mut s.backup),
    ] {
        if (name == "Live vault" && !c.vault_enabled)
            || (name == "Snapshot browser" && !c.backup_enabled)
        {
            continue;
        }
        match mounted(path) {
            Ok(v) => *slot = Some(v),
            Err(e) => s.errors.push(format!("{name} mount status: {e}")),
        }
    }
    if c.vault_enabled && !vaultbox::sandbox::flatpak() {
        match crate::mount_monitor::read(&c.vault_service, cancel) {
            Ok(stats) => s.mount_cache = Some(stats),
            Err(e) => s.mount_cache_error = Some(format!("{e:#}")),
        }
        match crate::service_status::ServiceStatus::read(&c.vault_service, cancel) {
            Ok(details) => {
                if !details.installed() || details.active == "failed" {
                    s.errors.push(format!(
                        "Mount service {}: {} ({})",
                        c.vault_service,
                        details.label(),
                        details.result
                    ));
                }
                if details.installed() {
                    s.checks.push((details.core_limit.as_deref() == Some("0"),
                        "Mount service crash protection: set LimitCORE=0 in its [Service] section. Existing services are not changed automatically; restart only after cached uploads finish.".into()));
                }
                s.service = Some(details.label().into());
                s.service_details = Some(details);
            }
            Err(e) => s.errors.push(format!("Mount service: {e:#}")),
        }
    }
    if c.capacity_source == CapacitySource::Ssh {
        match capture(Command::new("ssh").args(["-G", &c.ssh_alias]), cancel) {
            Ok(text) => {
                let values: Vec<_> = text
                    .lines()
                    .filter(|l| {
                        [
                            "hostname ",
                            "user ",
                            "port ",
                            "identityfile ",
                            "identitiesonly ",
                        ]
                        .iter()
                        .any(|k| l.starts_with(k))
                    })
                    .collect();
                s.checks
                    .push((true, format!("SSH configuration\n{}", values.join("\n"))));
                for value in text.lines().filter_map(|l| l.strip_prefix("identityfile ")) {
                    let path = if let Some(p) = value.strip_prefix("~/") {
                        PathBuf::from(std::env::var_os("HOME").unwrap_or_default()).join(p)
                    } else {
                        PathBuf::from(value)
                    };
                    if let Ok(m) = fs::metadata(&path) {
                        use std::os::unix::fs::PermissionsExt;
                        s.checks.push((
                            m.permissions().mode() & 0o077 == 0,
                            format!("Private permissions on SSH identity {}", path.display()),
                        ));
                    }
                }
            }
            Err(e) => s.checks.push((false, format!("SSH configuration: {e:#}"))),
        }
    }
    s.identity_checks = std::mem::take(&mut s.checks);
    if c.vault_enabled && !vaultbox::sandbox::flatpak() {
        if let Ok(location) = capture(Command::new("rclone").args(["config", "file"]), cancel)
            && let Some(path) = location.lines().last()
        {
            s.checks.extend(crate::security::audit_rclone(
                Path::new(path),
                &c.vault_remote,
                &c.quota_remote,
            ));
        } else {
            s.checks.push((false,"Cannot inspect rclone configuration. Run the rclone configuration tool to set up your existing remote.".into()));
        }
    }
    s.vault_checks = std::mem::take(&mut s.checks);
    if c.backup_enabled {
        s.checks.push((
            c.excludes.is_file(),
            format!("Backup exclusions: {}", c.excludes.display()),
        ));
        if let Some(path) = &c.password_file
            && path.exists()
        {
            use std::os::unix::fs::PermissionsExt;
            match fs::metadata(path) {
                Ok(m) => s.checks.push((
                    m.permissions().mode() & 0o077 == 0,
                    format!(
                        "Private permissions on repository password file {}",
                        path.display()
                    ),
                )),
                Err(e) => s
                    .checks
                    .push((false, format!("Password file metadata: {e}"))),
            }
        } else {
            s.checks.push((
            true,
            "Repository password is requested when needed (or read from your restic environment)."
                .into(),
        ));
        }
    }
    s.backup_checks = std::mem::take(&mut s.checks);
    s.checks = [
        &s.tool_checks,
        &s.identity_checks,
        &s.vault_checks,
        &s.backup_checks,
    ]
    .into_iter()
    .flatten()
    .cloned()
    .collect();
    s
}
pub fn print_status(c: &Config, json: bool) -> Result<()> {
    let s = status(c, &AtomicBool::new(false));
    if json {
        println!("{}", serde_json::to_string_pretty(&s.json_report(&c.name))?);
    } else {
        println!("{}", c.name);
        if let Some(capacity) = &s.capacity {
            println!(
                "{} total / {} used / {} available (decimal units)",
                format_bytes(capacity.total, false),
                format_bytes(capacity.used, false),
                format_bytes(capacity.free, false)
            );
        }
        println!(
            "Vault: {} | Backup browser: {} | Service: {}",
            mount_label(s.vault),
            mount_label(s.backup),
            s.service.as_deref().unwrap_or("Unavailable")
        );
        for error in &s.errors {
            eprintln!("{error}");
        }
        for (_, detail) in s.checks.iter().filter(|(ok, _)| !*ok) {
            eprintln!("Check failed: {detail}");
        }
    }
    ensure!(
        s.healthy(),
        "One or more connection, security or tool checks failed; see the status report"
    );
    Ok(())
}
fn mount_label(m: Option<bool>) -> &'static str {
    match m {
        Some(true) => "Mounted",
        Some(false) => "Not mounted",
        None => "Mount status unavailable",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quota_capture_keeps_connector_diagnostics_out_of_json() {
        let text = capture(
            Command::new("sh").args(["-c", "printf '{\"total\":100,\"used\":25,\"free\":75}\\n'; printf 'NOTICE: shared client warning\\n' >&2"]),
            &AtomicBool::new(false),
        ).unwrap();
        let quota = parse_rclone(&text).expect("quota JSON must not include stderr diagnostics");
        assert_eq!(quota.total, Some(100));
        assert_eq!(quota.free, Some(75));
    }

    #[test]
    fn quota_capture_preserves_failures_and_rejects_invalid_data() {
        let error = capture(
            Command::new("sh").args(["-c", "printf 'Access denied\\n' >&2; exit 3"]),
            &AtomicBool::new(false),
        )
        .unwrap_err();
        assert!(error.to_string().contains("Access denied"));
        let text = capture(
            Command::new("sh").args(["-c", "printf '{\"used\":25}\\ninvalid-data\\n'"]),
            &AtomicBool::new(false),
        )
        .unwrap();
        assert!(parse_rclone(&text).is_err());
    }
}
