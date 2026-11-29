//! Allowlisted diagnostic report: raw errors, credentials and personal paths never enter it.
use std::{collections::BTreeMap, fs, process::Command, sync::atomic::AtomicBool, time::Duration};
use vaultbox::catalog::Catalog;
pub struct Summary {
    providers: usize,
    backups: usize,
    vaults: usize,
    local: usize,
    jobs: BTreeMap<String, usize>,
}
impl Summary {
    pub fn new(catalog: &Catalog, jobs: BTreeMap<String, usize>) -> Self {
        Self {
            providers: catalog.profiles.len(),
            backups: catalog
                .profiles
                .iter()
                .filter(|p| p.config.backup_enabled)
                .count(),
            vaults: catalog
                .profiles
                .iter()
                .filter(|p| p.config.vault_enabled)
                .count(),
            local: catalog
                .profiles
                .iter()
                .filter(|p| p.config.destination_drive.is_some())
                .count(),
            jobs,
        }
    }
    fn render(&self, distro: &str, tools: &[(String, String)]) -> String {
        let mut text = format!(
            "VAULTBOX SUPPORT REPORT\n\nApp: {}\nArchitecture: {}\nLinux distribution: {}\n\nStorage profiles: {}\nBackup-enabled profiles: {}\nLive-drive profiles: {}\nLocal-drive profiles: {}\n\nRetained job counts:\n",
            crate::build_info::version(),
            std::env::consts::ARCH,
            distro,
            self.providers,
            self.backups,
            self.vaults,
            self.local
        );
        for (state, count) in &self.jobs {
            if matches!(
                state.as_str(),
                "Queued" | "Running" | "Succeeded" | "Failed" | "Cancelled" | "Interrupted"
            ) {
                text.push_str(&format!("{state}: {count}\n"));
            }
        }
        text.push_str("\nLocal tool versions:\n");
        for (tool, version) in tools {
            text.push_str(&format!("{tool}: {version}\n"));
        }
        text.push_str("\nPrivacy: generated from allowlisted counters and software versions. Account names, profile names, repository addresses, local paths, filenames, raw logs, configuration, tokens, passwords, private keys and wallet contents are excluded. Nothing has been uploaded. Review before sharing.\n\nDescribe the problem and steps separately, without pasting credentials or private paths.\n");
        text
    }
    pub fn prepare(&self) -> String {
        let os = fs::read_to_string("/etc/os-release").unwrap_or_default();
        let distro = os
            .lines()
            .filter_map(|line| line.split_once('='))
            .filter(|(k, _)| matches!(*k, "ID" | "VERSION_ID"))
            .filter_map(|(_, v)| {
                let v = v.trim_matches('"');
                (!v.is_empty()
                    && v.chars()
                        .all(|c| c.is_ascii_alphanumeric() || "._-".contains(c)))
                .then_some(v)
            })
            .collect::<Vec<_>>()
            .join(" ");
        let tools = ["rclone", "restic"].map(|tool| {
            let output = crate::process::capture(
                Command::new(tool).arg("version"),
                Duration::from_secs(3),
                &AtomicBool::new(false),
            );
            let value = output
                .ok()
                .and_then(|s| safe_version(&s))
                .unwrap_or_else(|| "Unavailable".into());
            (tool.into(), value)
        });
        self.render(
            if distro.is_empty() {
                "Unknown"
            } else {
                &distro
            },
            &tools,
        )
    }
}
fn safe_version(output: &str) -> Option<String> {
    output
        .lines()
        .next()?
        .split_whitespace()
        .filter_map(|word| {
            let word = word.trim_start_matches('v');
            (word.len() <= 40
                && word.starts_with(|c: char| c.is_ascii_digit())
                && word.contains('.')
                && word.chars().all(|c| c.is_ascii_digit() || c == '.'))
            .then(|| word.to_string())
        })
        .next()
}
pub fn dialog(text: String) -> crate::review_export::Dialog {
    crate::review_export::Dialog::new(
        crate::review_export::Content {
            title: "Review support report",
            heading: "Review before sharing",
            explanation: "Only app/tool versions and aggregate status counts are included. Raw logs, private paths and account details are omitted rather than guessed at by a redactor.",
            review: "I reviewed this report and choose to copy or export it",
            footer: "Nothing is uploaded. Export creates a new private folder containing SUPPORT.txt.",
            action: "Export support report",
        },
        Ok(vec![("SUPPORT.txt".into(), text.into_bytes())]),
    )
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn report_does_not_accept_personal_configuration_or_raw_tool_output() {
        let mut catalog = Catalog::initial(vaultbox::Config::defaults(std::path::Path::new(
            "/home/PRIVATE_USER",
        )));
        catalog.profiles[0].config.name = "SECRET_ACCOUNT".into();
        catalog.profiles[0].config.repository = "rest:https://PRIVATE:SECRET@host".into();
        let summary = Summary::new(
            &catalog,
            BTreeMap::from([("SECRET_STATE".into(), 1), ("Succeeded".into(), 2)]),
        );
        let report = summary.render("fixture", &[]);
        for secret in [
            "PRIVATE_USER",
            "SECRET_ACCOUNT",
            "PRIVATE:SECRET",
            "SECRET_STATE",
            "/home/",
        ] {
            assert!(!report.contains(secret));
        }
        assert!(report.contains("Succeeded: 2"));
        assert_eq!(
            safe_version("rclone v1.70.3\nsecret_token=abc"),
            Some("1.70.3".into())
        );
        assert_eq!(safe_version("password=1.2.3"), None);
    }
}
