//! A lightweight starting point that routes into the existing setup workflows.
use eframe::egui;

#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub enum Goal {
    #[default]
    Files,
    Backups,
    Existing,
    Computer,
    Recover,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    Credentials,
    Connect,
    Import,
    Security,
    ReviewBackup,
    CheckBackup,
    Encryption,
    Restore,
    Dismiss,
    Computer,
    RecoverComputer,
    ReconnectBackup,
    FindComputer,
}

#[derive(Default)]
pub struct Evidence {
    pub provider: String,
    pub repository_configured: bool,
    pub successful_backup: Option<String>,
    pub confirmed_restore: Option<String>,
    pub verified_recovery: Option<String>,
    pub verified_recovery_confirmed: bool,
}

pub const RECOVERY_CHECKLIST: &str = "Vaultbox recovery checklist

Keep this information somewhere you can access without this computer:

1. Storage provider and the original backup repository address or folder (Connection & security).
2. The restic backup password, stored securely outside this computer. Cloud sign-in cannot replace it.
3. Provider account recovery and two-factor recovery codes; SSH key access if required.
4. If keeping Vaultbox's encrypted connection store: its recovery passphrase and both store.json and rclone.conf files. A desktop keyring alone is not a recovery plan. You can instead reconnect supported cloud accounts.
5. The date and snapshot of a successful recovery check, and which file you verified.

After reinstalling: choose Getting started → Recover after reinstall, reconnect the original repository, unlock it, and restore into a separate folder first. Do not create a replacement repository over your existing backup.

This checklist contains no passwords or account configuration. Fill it in and store secrets securely; do not post them in support reports.";

pub fn next_backup_action(evidence: &Evidence) -> Option<(&'static str, &'static str, Action)> {
    if !evidence.repository_configured {
        Some((
            "Set up a backup destination",
            "Connect storage, then create an encrypted backup repository or import your existing one.",
            Action::Encryption,
        ))
    } else if evidence.successful_backup.is_none() {
        Some((
            "Review first backup…",
            "Review selected folders and saved exclusions before starting. Nothing runs until you confirm.",
            Action::ReviewBackup,
        ))
    } else if evidence.verified_recovery.is_none() {
        Some((
            "Check my backup…",
            "A backup completed. Now restore and verify one familiar file in a separate folder.",
            Action::CheckBackup,
        ))
    } else if !evidence.verified_recovery_confirmed {
        Some((
            "Confirm recovered contents…",
            "Automatic verification passed. Open the recovered file and confirm its contents in the recovery guide.",
            Action::CheckBackup,
        ))
    } else {
        None
    }
}

pub fn show(
    ui: &mut egui::Ui,
    goal: &mut Goal,
    protected: bool,
    evidence: &Evidence,
) -> Option<Action> {
    let mut action = None;
    if vaultbox::sandbox::flatpak() {
        ui.label("Flatpak preview: reconnect your storage here. Native Vaultbox settings and schedules are kept separate; do not run duplicate schedules in both installations.");
        if matches!(goal, Goal::Computer | Goal::Recover) {
            ui.label(vaultbox::sandbox::COMPUTER);
        }
    }
    ui.label("Choose what you want to do. You can return here at any time; opening this guide changes no files or accounts.");
    ui.add_space(10.);
    if ui.button("Skip guide and open overview").clicked() {
        action = Some(Action::Dismiss);
    }
    ui.add_space(16.);
    ui.horizontal_wrapped(|ui| {
        ui.selectable_value(goal, Goal::Recover, "Recover after reinstall");
        ui.selectable_value(goal, Goal::Files, "Browse cloud files");
        ui.selectable_value(goal, Goal::Backups, "Protect my folders");
        ui.selectable_value(goal, Goal::Existing, "Use an existing setup");
        ui.add_enabled_ui(!vaultbox::sandbox::flatpak(), |ui| {
            ui.selectable_value(goal, Goal::Computer, "Protect this computer");
        })
        .response
        .on_disabled_hover_text(vaultbox::sandbox::COMPUTER);
    });
    ui.add_space(16.);
    if matches!(goal, Goal::Backups | Goal::Computer | Goal::Existing) {
        egui::Frame::group(ui.style()).inner_margin(14.).show(ui, |ui| {
            ui.strong(format!("Your progress · {}", evidence.provider));
            ui.horizontal_wrapped(|ui| {
                for (title, value) in [
                    ("Backup destination", if evidence.repository_configured { "Configured · access still needs checking".to_owned() } else { "Not configured".to_owned() }),
                    ("Successful backup", evidence.successful_backup.clone().unwrap_or_else(|| "Not recorded in Vaultbox".into())),
                    ("Restore test", evidence.confirmed_restore.clone().unwrap_or_else(|| "Not yet confirmed".into())),
                ] {
                    ui.vertical(|ui| { ui.strong(title); ui.label(value); });
                    ui.add_space(12.);
                }
            });
            ui.small("Evidence is for this provider's current settings and retained Vaultbox history. Imported snapshots can still be browsed; they do not automatically count as a tested restore.");
        });
        ui.add_space(12.);
    }
    if *goal == Goal::Backups {
        egui::Frame::group(ui.style()).inner_margin(16.).show(ui, |ui| {
            ui.heading("Your next step");
            if let Some((label, description, next)) = next_backup_action(evidence) {
                ui.label(description);
                if crate::design::primary(ui, label).clicked() { action = Some(next); }
            } else {
                ui.strong("Backup and recovery evidence recorded");
                ui.label("Your test covers the selected file and snapshot. Keep checking recovery periodically and retain the information below outside this computer.");
            }
            ui.collapsing("Keep a recovery checklist", |ui| {
                ui.label(RECOVERY_CHECKLIST);
                if ui.button("Copy recovery checklist").clicked() {
                    ui.output_mut(|output| output.copied_text = RECOVERY_CHECKLIST.into());
                }
            });
        });
        ui.add_space(12.);
    }
    if *goal == Goal::Recover {
        ui.heading("Bring your files and setup to this installation");
        ui.label("Recover your backed-up files and settings from a saved date. Your installed OS stays in place; apps may need reinstalling.");
        ui.label("You do not need the old Vaultbox history. Your recovery points live in your backup repository. Reconnect its storage and provide the original backup password to read them.");
        ui.small("Vaultbox cannot search disconnected accounts or guess a repository address. If SSH access depended on a key lost with the old installation, recover that key separately or arrange new access with your provider first.");
        crate::computer_recovery::recovery_scope(ui, false);
        ui.add_space(12.);
    }
    let steps: Vec<(&str, &str, &str, Action)> = match goal {
        Goal::Recover => vec![
            (
                "1. Reconnect the backup you already have",
                "Sign in to the original storage account if needed, then connect the existing restic repository at its original address or folder. This opens existing-backup settings; it does not create a repository. Your cloud login and backup password are different secrets.",
                "Connect existing backup",
                Action::ReconnectBackup,
            ),
            (
                "2. Find your computer's recovery points",
                "Select the connected backup storage in the sidebar, then search it. Vaultbox asks for the backup password when needed and looks for setup-tagged snapshots. Older or CLI backups remain available under All backups. Nothing is restored yet.",
                "Find setup backups",
                Action::FindComputer,
            ),
            (
                "3. Recover into a separate folder",
                "Choose the original computer and date. Restore the recovery kit and folders into a new staging folder; then use the guide to review app installation and settings one component at a time. Verify a small restore before applying settings.",
                "Open recovery guide",
                Action::RecoverComputer,
            ),
        ],
        Goal::Computer => vec![
            (
                "1. Choose an encrypted destination",
                "Connect storage and configure a restic backup repository. Keep its password somewhere you can reach after losing this computer.",
                "Manage destinations",
                Action::Encryption,
            ),
            (
                "2. Review your computer's components",
                "Choose settings, app data, browser profiles and optional private keys. Review cache exclusions and prepare an app inventory and recovery guide.",
                "Protect this computer",
                Action::Computer,
            ),
            (
                "3. Test recovery before you need it",
                "Restore a small selection into a new folder and check it. For a reinstall, follow the staged computer recovery guide; settings are never automatically applied over your live desktop.",
                "Computer recovery guide",
                Action::RecoverComputer,
            ),
        ],
        Goal::Files => vec![
            (
                "1. Protect your connection secrets",
                "Set this up once for your cloud connections. It encrypts connection tokens and secrets saved on this computer. Keep the recovery passphrase in your password manager; remembering the unlock key in your desktop keyring avoids typing it each time. Google sign-in still happens with Google.",
                "Credential protection",
                Action::Credentials,
            ),
            (
                "2. Connect your storage",
                "Choose your provider. Google, Microsoft and Dropbox authorize in your browser. Other providers explain their own authentication requirements before you continue.",
                "Connect storage",
                Action::Connect,
            ),
            (
                "3. Check your connection",
                "Review connection health, then open Files in the sidebar. Connecting an account does not automatically encrypt the files already stored there.",
                "Review connection",
                Action::Security,
            ),
        ],
        Goal::Backups => vec![
            (
                "1. Connect a backup destination",
                "Start with credential protection and connect your storage. Already connected? You can go straight to Backups. An existing restic repository can be imported instead of creating another one.",
                "Connect storage",
                Action::Connect,
            ),
            (
                "2. Set up backup encryption",
                "In Manage providers, choose Add encrypted workflow for your destination, then Versioned encrypted backups. Save the backup password separately. If you already have a repository, import it instead.",
                "Manage providers",
                Action::Encryption,
            ),
            (
                "3. Back up your folders",
                "Select your configured backup provider in the sidebar. In Backups, choose source folders, review exclusions and run your first backup. Scheduling is optional.",
                "Review folders and exclusions…",
                Action::ReviewBackup,
            ),
            (
                "4. Try restoring a file",
                "Use Check my backup to verify one small file in a private temporary folder. Then open it and confirm its contents. This does not verify all snapshots or whole-computer recovery.",
                "Open recovery check…",
                Action::CheckBackup,
            ),
        ],
        Goal::Existing => vec![
            (
                "1. Import your configuration",
                "Bring in an existing rclone connection or configure your existing restic repository. Importing does not move remote files or create another backup repository.",
                "Import existing setup",
                Action::Import,
            ),
            (
                "2. Review access and protection",
                "Check credentials, encryption and required tools. Existing CLI schedules and mount services remain separate; importing storage does not adopt those jobs automatically.",
                "Review connection",
                Action::Security,
            ),
            (
                "3. Find your existing backups",
                "Open saved backups to load snapshots from the configured restic repository, including snapshots created through the command line. You may need its backup password.",
                "Browse saved backups",
                Action::Restore,
            ),
        ],
    };
    for (title, description, label, next) in steps {
        egui::Frame::group(ui.style())
            .rounding(10.)
            .inner_margin(16.)
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.strong(title);
                ui.add_space(6.);
                ui.label(description);
                ui.add_space(10.);
                if ui.button(label).clicked() {
                    action = Some(next);
                }
            });
        ui.add_space(10.);
    }
    if *goal == Goal::Backups {
        ui.label("Automatic backups are optional. They need Vaultbox running, this computer awake, and access to the destination and credentials. A successful backup is not a substitute for a restore test.");
    }
    ui.horizontal_wrapped(|ui| {
        ui.label(if protected {
            "Local cloud credential protection is enabled. Open its settings to review access; this does not verify your connection or backup."
        } else {
            "New cloud connections need local credential protection first."
        });
        if ui.link("Open credential protection").clicked() {
            action = Some(Action::Credentials);
        }
    });
    action
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn next_step_requires_backup_verification_and_matching_confirmation() {
        let mut evidence = Evidence::default();
        assert_eq!(next_backup_action(&evidence).unwrap().2, Action::Encryption);
        evidence.repository_configured = true;
        assert_eq!(
            next_backup_action(&evidence).unwrap().2,
            Action::ReviewBackup
        );
        evidence.successful_backup = Some("yesterday".into());
        assert_eq!(
            next_backup_action(&evidence).unwrap().2,
            Action::CheckBackup
        );
        evidence.verified_recovery = Some("today".into());
        evidence.confirmed_restore = Some("an older restore".into());
        assert_eq!(
            next_backup_action(&evidence).unwrap().0,
            "Confirm recovered contents…"
        );
        evidence.verified_recovery_confirmed = true;
        assert!(next_backup_action(&evidence).is_none());
        assert!(RECOVERY_CHECKLIST.contains("Cloud sign-in cannot replace it"));
    }
}
