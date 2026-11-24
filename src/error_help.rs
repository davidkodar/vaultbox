//! Presentation guidance only. Never used to retry jobs, invalidate credentials,
//! classify operation success, or authorize destructive recovery.
use eframe::egui;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Destination {
    Connection,
    Backups,
    Credentials,
    Activity,
}
impl Destination {
    fn label(self) -> &'static str {
        match self {
            Self::Connection => "Open connection & security",
            Self::Backups => "Open backups",
            Self::Credentials => "Open credential settings",
            Self::Activity => "Review activity",
        }
    }
}
pub struct Advice {
    pub title: &'static str,
    pub next: &'static str,
    pub destination: Destination,
}

pub fn explain(detail: &str) -> Advice {
    // Tool text is evidence for a suggestion, not a reliable machine protocol.
    let text = detail
        .chars()
        .take(32_768)
        .collect::<String>()
        .to_lowercase();
    let has = |patterns: &[&str]| patterns.iter().any(|p| text.contains(p));
    let (title, next, destination) = if has(&[
        "backup source check failed. restic has not started.",
    ]) {
        (
            "Backup sources need attention",
            "Restic has not started. Review every path in Technical details. Reconnect the source drive if needed, correct the selected folders or exclusions file, and check your access permissions. Then run the backup again; Vaultbox does not silently skip these sources.",
            Destination::Backups,
        )
    } else if has(&["some files were not backed up"]) {
        (
            "The backup may be incomplete",
            "Some source files could not be backed up. Review the file errors and saved snapshots before relying on this run; fix the affected files and review a new backup.",
            Destination::Backups,
        )
    } else if has(&[
        "host key verification failed",
        "remote host identification has changed",
        "host key mismatch",
        "knownhosts: key mismatch",
    ]) {
        (
            "The server identity could not be verified",
            "Check the server address and verify its SSH host-key fingerprint through your provider before updating trusted keys. Do not disable host-key verification.",
            Destination::Connection,
        )
    } else if has(&[
        "waiting for cloud credential unlock",
        "cloud credentials are locked",
    ]) {
        (
            "Cloud credentials need unlocking",
            "Unlock the local credential store in Settings → Credentials. This uses the credential-store recovery passphrase, not your cloud account password.",
            Destination::Credentials,
        )
    } else if has(&[
        "wrong password or no key found",
        "no key found for password",
        "wrong repository password",
        "no password was returned by the desktop keyring",
        "no saved credential",
        "repository session is locked",
        "unlock this repository again",
    ]) {
        (
            "Backup password access needs attention",
            "Open Backups and choose Unlock backups or Password options. Use this restic repository's password; it is separate from your provider login and SSH key.",
            Destination::Backups,
        )
    } else if has(&[
        "invalid_grant",
        "token has expired",
        "token expired",
        "token has been expired or revoked",
        "invalid refresh token",
    ]) {
        (
            "Cloud authorization may have expired",
            "Review this provider's connection and reconnect through its sign-in flow where supported. Approve access on the provider's own page; do not paste tokens into error reports.",
            Destination::Connection,
        )
    } else if has(&[
        "permission denied (publickey",
        "unable to authenticate",
        "no supported authentication methods",
    ]) {
        (
            "SSH authentication was rejected",
            "Check the SSH user, port, selected key and whether its public key is authorized on the storage account. A backup password does not grant SSH access.",
            Destination::Connection,
        )
    } else if has(&[
        "repository is already locked",
        "repository is locked",
        "unable to create lock",
        "unable to acquire lock",
        "already locked exclusively",
    ]) {
        (
            "The backup repository is busy",
            "Wait for other backup or maintenance clients to finish. Check Activity and any external restic processes or browse mounts. Only investigate stale locks after confirming no client is using the repository.",
            Destination::Backups,
        )
    } else if has(&[
        "no space left on device",
        "disk quota exceeded",
        "storage quota exceeded",
        "quota exceeded",
        "insufficient storage",
    ]) {
        (
            "Storage reported insufficient space",
            "Check the affected path in Technical details: space may be exhausted locally, in the cache, or at the provider. Free or add space at that location before reviewing a new attempt.",
            Destination::Connection,
        )
    } else if has(&[
        "connection timed out",
        "operation timed out",
        "i/o timeout",
        "network is unreachable",
        "no route to host",
        "connection refused",
        "connection reset",
        "temporary failure in name resolution",
        "could not resolve host",
        "no such host",
    ]) {
        (
            "The connection did not complete",
            "Check your network, VPN and provider address, then review connection diagnostics. Transfers may have completed partly; inspect the result before starting another attempt.",
            Destination::Connection,
        )
    } else if has(&["cannot start "]) && has(&["installed and executable"]) {
        (
            "A required tool could not start",
            "Check the named tool in Technical details and install it or correct its executable permissions. Connection & security lists the required tools.",
            Destination::Connection,
        )
    } else if has(&[
        "permission denied",
        "access denied",
        "accessdenied",
        "insufficient permissions",
        "read-only file system",
    ]) {
        (
            "Access to a file or folder was denied",
            "Check the affected path and account permissions. Cloud access may be read-only, or a local folder may not be writable. Review permissions without broadening access unnecessarily.",
            Destination::Connection,
        )
    } else if has(&[
        "directory not found",
        "object not found",
        "no such file or directory",
        "path does not exist",
        "folder does not exist",
    ]) {
        (
            "A requested path could not be found",
            "Check the selected account, remote folder and local source or destination in Technical details. Refresh the parent folder. A missing path does not prove the drive is empty; avoid creating replacement backup repositories.",
            Destination::Connection,
        )
    } else if has(&[
        "destination already exists",
        "destination must not exist",
        "target already exists",
    ]) {
        (
            "The destination already exists",
            "Choose a new destination folder. Vaultbox protects existing output from being overwritten; inspect and keep any partial files before trying again.",
            Destination::Activity,
        )
    } else {
        (
            "The operation needs attention",
            "Vaultbox could not identify a specific remedy from this message. Read Technical details and the operation's recovery guidance before trying again.",
            Destination::Activity,
        )
    };
    Advice {
        title,
        next,
        destination,
    }
}

pub fn show(ui: &mut egui::Ui, detail: &str, allow_navigation: bool) -> Option<Destination> {
    let advice = explain(detail);
    let mut destination = None;
    ui.push_id(("error-help", detail), |ui| {
        ui.colored_label(
            ui.visuals().warn_fg_color,
            egui::RichText::new(advice.title).strong(),
        );
        if advice.destination == Destination::Activity
            && advice.title == "The operation needs attention"
            && detail.chars().count() <= 240
            && !detail.contains('\n')
        {
            ui.label(detail);
        }
        ui.label(advice.next);
        if allow_navigation && ui.button(advice.destination.label()).clicked() {
            destination = Some(advice.destination);
        }
        ui.collapsing("Technical details", |ui| {
            egui::ScrollArea::vertical()
                .max_height(220.)
                .show(ui, |ui| {
                    ui.add(egui::Label::new(detail).wrap());
                });
            if ui.button("Copy technical details").clicked() {
                ui.output_mut(|o| o.copied_text = detail.to_owned());
            }
            ui.small(
                "Review details before sharing; paths and account information may be included.",
            );
        });
    });
    destination
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn guidance_distinguishes_credentials_identity_paths_and_partial_backups() {
        for (message, title, destination) in [
            (
                "restic exited with code 3. Some files were not backed up; permission denied",
                "The backup may be incomplete",
                Destination::Backups,
            ),
            (
                "REMOTE HOST IDENTIFICATION HAS CHANGED! Permission denied",
                "The server identity could not be verified",
                Destination::Connection,
            ),
            (
                "wrong password or no key found",
                "Backup password access needs attention",
                Destination::Backups,
            ),
            (
                "Waiting for cloud credential unlock",
                "Cloud credentials need unlocking",
                Destination::Credentials,
            ),
            (
                "oauth2: invalid_grant",
                "Cloud authorization may have expired",
                Destination::Connection,
            ),
            (
                "Permission denied (publickey)",
                "SSH authentication was rejected",
                Destination::Connection,
            ),
            (
                "repository is already locked by PID 123",
                "The backup repository is busy",
                Destination::Backups,
            ),
            (
                "no space left on device",
                "Storage reported insufficient space",
                Destination::Connection,
            ),
            (
                "dial tcp: i/o timeout",
                "The connection did not complete",
                Destination::Connection,
            ),
            (
                "Cannot start rclone. Check that it is installed and executable.: No such file or directory",
                "A required tool could not start",
                Destination::Connection,
            ),
            (
                "permission denied",
                "Access to a file or folder was denied",
                Destination::Connection,
            ),
            (
                "rclone exited with code Some(3). ERROR: error listing: directory not found",
                "A requested path could not be found",
                Destination::Connection,
            ),
            (
                "Destination already exists",
                "The destination already exists",
                Destination::Activity,
            ),
        ] {
            let advice = explain(message);
            assert_eq!(advice.title, title, "{message}");
            assert_eq!(advice.destination, destination);
        }
        assert!(
            explain("directory not found")
                .next
                .contains("does not prove the drive is empty")
        );
        assert!(
            explain("repository is already locked")
                .next
                .contains("confirming no client")
        );
        assert!(explain("host key mismatch").next.contains("Do not disable"));
    }
    #[test]
    fn source_preflight_guidance_takes_priority_over_generic_permission_errors() {
        let advice = explain(
            "Backup source check failed. Restic has not started.\nSource /fixture: Permission denied (os error 13)",
        );
        assert_eq!(advice.title, "Backup sources need attention");
        assert_eq!(advice.destination, Destination::Backups);
        assert!(advice.next.contains("every path"));
    }
    #[test]
    fn exit_codes_alone_do_not_guess_a_cause_and_messages_are_preserved() {
        for message in [
            "rclone exited with code 3",
            "restic exited with code 12",
            "unrecognized provider response",
            "",
        ] {
            assert_eq!(explain(message).title, "The operation needs attention");
        }
        let original = "connection timed out\nprovider diagnostic: request-id 123".to_owned();
        let before = original.clone();
        explain(&original);
        assert_eq!(original, before);
    }
    #[test]
    fn error_panel_keeps_guidance_visible_and_diagnostics_collapsed() {
        let ctx = egui::Context::default();
        let detail = "ERROR: error listing: directory not found";
        let output = ctx.run(
            egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(640., 480.),
                )),
                ..Default::default()
            },
            |ctx| {
                egui::CentralPanel::default().show(ctx, |ui| {
                    assert!(show(ui, detail, true).is_none());
                });
            },
        );
        let labels: Vec<_> = output
            .shapes
            .iter()
            .filter_map(|s| match &s.shape {
                egui::epaint::Shape::Text(text) => Some(text.galley.text()),
                _ => None,
            })
            .collect();
        assert!(labels.contains(&"A requested path could not be found"));
        assert!(labels.contains(&"Open connection & security"));
        assert!(labels.contains(&"Technical details"));
        assert!(!labels.contains(&detail));
    }
}
