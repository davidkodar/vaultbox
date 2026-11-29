//! Whitelisted systemd state; never reads unit environment or credential values.
use anyhow::{Context, Result, ensure};
use std::{collections::HashMap, process::Command, sync::atomic::AtomicBool, time::Duration};
#[derive(Clone, Debug, serde::Serialize)]
pub struct ServiceStatus {
    pub load: String,
    pub active: String,
    pub sub: String,
    pub startup: String,
    pub result: String,
    pub exit_code: Option<i32>,
    pub exit_status: Option<i32>,
    pub core_limit: Option<String>,
}
impl ServiceStatus {
    pub fn read(unit: &str, cancel: &AtomicBool) -> Result<Self> {
        ensure!(
            !unit.starts_with('-') && unit.ends_with(".service"),
            "Invalid mount service name"
        );
        let text=crate::process::capture(Command::new("systemctl").args(["--user", "show", "--property=LoadState,ActiveState,SubState,UnitFileState,Result,ExecMainCode,ExecMainStatus,LimitCORE", "--", unit]),Duration::from_secs(20),cancel)?;
        Self::parse(&text)
    }
    fn parse(text: &str) -> Result<Self> {
        let values: HashMap<_, _> = text.lines().filter_map(|l| l.split_once('=')).collect();
        let required = |key| -> Result<String> {
            let value = values.get(key).context("Incomplete mount service status")?;
            ensure!(!value.is_empty(), "Empty mount service status");
            Ok((*value).into())
        };
        let number = |key| -> Result<Option<i32>> {
            values
                .get(key)
                .filter(|s| !s.is_empty())
                .map(|s| s.parse().context("Invalid service exit status"))
                .transpose()
        };
        Ok(Self {
            load: required("LoadState")?,
            active: required("ActiveState")?,
            sub: required("SubState")?,
            startup: values
                .get("UnitFileState")
                .filter(|s| !s.is_empty())
                .unwrap_or(&"unknown")
                .to_string(),
            result: values
                .get("Result")
                .filter(|s| !s.is_empty())
                .unwrap_or(&"unavailable")
                .to_string(),
            exit_code: number("ExecMainCode")?,
            exit_status: number("ExecMainStatus")?,
            core_limit: values.get("LimitCORE").map(|v| v.to_string()),
        })
    }
    pub fn installed(&self) -> bool {
        self.load == "loaded"
    }
    pub fn label(&self) -> &str {
        match (self.load.as_str(), self.active.as_str()) {
            ("not-found", _) => "Service not installed",
            ("masked", _) => "Service is masked",
            ("loaded", "active") => "Running",
            ("loaded", "inactive") => "Stopped",
            ("loaded", "failed") => "Failed",
            ("loaded", "activating") => "Starting",
            ("loaded", "deactivating") => "Stopping",
            _ => "Service needs attention",
        }
    }
    pub fn report(&self) -> String {
        let termination = match self.exit_code {
            Some(0) => "No process exit recorded".into(),
            Some(1) => format!(
                "Exited with code {}",
                self.exit_status
                    .map(|n| n.to_string())
                    .unwrap_or_else(|| "unknown".into())
            ),
            Some(2 | 3) => format!(
                "Terminated by signal {}{}",
                self.exit_status
                    .map(|n| n.to_string())
                    .unwrap_or_else(|| "unknown".into()),
                if self.exit_code == Some(3) {
                    " (core dumped)"
                } else {
                    ""
                }
            ),
            Some(n) => format!("Termination kind {n}, status {:?}", self.exit_status),
            None => "Unavailable".into(),
        };
        format!(
            "Service: {}\nLoad: {}\nState: {} / {}\nLogin startup: {}\nLast result: {}\nLast process: {}\nConfigured core-dump limit: {} (restart required after changes)",
            self.label(),
            self.load,
            self.active,
            self.sub,
            self.startup,
            self.result,
            termination,
            self.core_limit.as_deref().unwrap_or("unknown")
        )
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn states_are_distinct_and_diagnostics_exclude_unrequested_fields() {
        for (load, active, label) in [
            ("not-found", "inactive", "Service not installed"),
            ("loaded", "inactive", "Stopped"),
            ("loaded", "failed", "Failed"),
            ("loaded", "active", "Running"),
            ("masked", "inactive", "Service is masked"),
        ] {
            let s=ServiceStatus::parse(&format!("LoadState={load}\nActiveState={active}\nSubState=dead\nEnvironment=SECRET=do-not-print\nExecMainCode=1\nExecMainStatus=23")).unwrap();
            assert_eq!(s.label(), label);
            assert!(!s.report().contains("do-not-print"));
            assert!(s.report().contains("23"));
        }
        assert!(ServiceStatus::parse("LoadState=loaded").is_err());
        let status = ServiceStatus::parse(
            "LoadState=loaded\nActiveState=active\nSubState=running\nLimitCORE=0",
        )
        .unwrap();
        assert_eq!(status.core_limit.as_deref(), Some("0"));
        assert!(status.report().contains("Configured core-dump limit: 0"));
    }
}
