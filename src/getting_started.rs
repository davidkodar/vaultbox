//! A lightweight starting point that routes into the existing setup workflows.
use eframe::egui;

#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub enum Goal {
    #[default]
    Files,
    Backups,
    Existing,
}

#[derive(Clone, Copy)]
pub enum Action {
    Credentials,
    Connect,
    Import,
    Security,
    Backups,
    Encryption,
    Restore,
    Dismiss,
}

pub fn show(ui: &mut egui::Ui, goal: &mut Goal, protected: bool) -> Option<Action> {
    let mut action = None;
    ui.label("Choose what you want to do. You can return here at any time; opening this guide changes no files or accounts.");
    ui.add_space(10.);
    if ui.button("Skip guide and open overview").clicked() {
        action = Some(Action::Dismiss);
    }
    ui.add_space(16.);
    ui.horizontal_wrapped(|ui| {
        ui.selectable_value(goal, Goal::Files, "Browse cloud files");
        ui.selectable_value(goal, Goal::Backups, "Protect my folders");
        ui.selectable_value(goal, Goal::Existing, "Use an existing setup");
    });
    ui.add_space(16.);
    let steps: Vec<(&str, &str, &str, Action)> = match goal {
        Goal::Files => vec![
            (
                "1. Protect your connection secrets",
                "Create a local encrypted credential store and save its recovery passphrase in your password manager. This passphrase is separate from your cloud account password.",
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
                "In Manage providers, choose Set up encryption for your destination, then Versioned encrypted backups. Save the backup password separately. If you already have a repository, import it instead.",
                "Manage providers",
                Action::Encryption,
            ),
            (
                "3. Back up your folders",
                "Select your configured backup provider in the sidebar. In Backups, choose source folders, review exclusions and run your first backup. Scheduling is optional.",
                "Open backups",
                Action::Backups,
            ),
            (
                "4. Try restoring a file",
                "After the backup succeeds, choose a saved snapshot and restore a small file to a new location. Open it to check the contents before relying on your backup.",
                "Browse saved backups",
                Action::Restore,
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
