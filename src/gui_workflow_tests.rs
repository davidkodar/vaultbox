//! Actual Gui::draw + pointer/keyboard workflows with an isolated tool boundary.
//! No real accounts, desktop wallet, network, file picker, or GPU is required.
use super::*;
use std::{os::unix::fs::PermissionsExt, path::Path, process::Command};

const RESTIC: &str = r#"#!/bin/sh
[ -z "${RESTIC_PASSWORD+x}" ] || exit 91
fixture_password=$($RESTIC_PASSWORD_COMMAND)
case " $* " in
  *" diff "*)
    [ "$fixture_password" = 'fixture-only-secret' ] || exit 12
    /bin/cat "$VAULTBOX_UI_ROOT/diff.json"; exit 0;;
  *" restore "*)
    [ "$fixture_password" = 'fixture-only-secret' ] || exit 12
    while [ "$#" -gt 0 ]; do
      if [ "$1" = '--target' ]; then shift; destination=$1; break; fi
      shift
    done
    [ -n "$destination" ] || exit 1
    /bin/cp -a "$VAULTBOX_UI_ROOT/staging-fixture/." "$destination/"; exit $?;;
  *" version "*) echo 'restic 0.18.1 compiled with go1.24.0 on linux/amd64'; exit 0;;
  *" backup "*)
    [ "$fixture_password" = 'fixture-only-secret' ] || { echo 'wrong password or no key found' >&2; exit 12; }
    printf '%s\n' "$@" > "$VAULTBOX_UI_ROOT/backup-args"
    echo '{"message_type":"status","bytes_done":50,"total_bytes":100,"files_done":1,"total_files":2,"seconds_remaining":1,"current_files":["Documents/note.txt"]}'
    attempts=0
    while [ ! -f "$VAULTBOX_UI_ROOT/finish" ]; do
      attempts=$((attempts + 1))
      [ "$attempts" -lt 1000 ] || { echo 'UI fixture completion timed out' >&2; exit 124; }
      /bin/sleep 0.01
    done
    if [ -f "$VAULTBOX_UI_ROOT/fail" ]; then echo 'some files were not backed up: fixture permission denied' >&2; exit 3; fi
    echo '{"message_type":"summary","snapshot_id":"fixture-snapshot","total_files_processed":2,"files_new":2,"files_changed":0,"files_unmodified":0,"total_bytes_processed":100,"data_added":100}'
    exit 0;;
  *" ls "*)
    [ "$fixture_password" = 'fixture-only-secret' ] || exit 12
    /bin/cat "$VAULTBOX_UI_ROOT/nodes.json"; exit 0;;
  *" snapshots "*)
    [ "$fixture_password" = 'fixture-only-secret' ] || { echo 'wrong password or no key found' >&2; exit 12; }
    /bin/cat "$VAULTBOX_UI_ROOT/snapshots.json"; exit 0;;
esac
# Fail closed: never delegate an unexpected operation to a real storage tool.
echo 'Unsupported UI fixture operation' >&2
exit 1
"#;

/// How long a test waits for something it expects to happen. Every wait
/// returns as soon as the condition holds, so this only matters on a slow
/// machine. Background checks have their own limits of up to 10 s (for
/// example findmnt); 8 s here made CI fail when one of them ran slow.
const UI_WAIT: Duration = Duration::from_secs(30);

fn isolated(name: &str, body: impl FnOnce(&Path)) {
    if let Some(root) = std::env::var_os("VAULTBOX_UI_ROOT") {
        assert_eq!(
            fs::read_to_string(Path::new(&root).join("UI_TEST_ONLY")).unwrap(),
            "Vaultbox GUI workflow fixture"
        );
        body(Path::new(&root));
        return;
    }
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    fs::write(root.join("UI_TEST_ONLY"), "Vaultbox GUI workflow fixture").unwrap();
    let bin = root.join("bin");
    fs::create_dir(&bin).unwrap();
    fs::create_dir(root.join("runtime")).unwrap();
    fs::set_permissions(root.join("runtime"), fs::Permissions::from_mode(0o700)).unwrap();
    for tool in [
        "restic",
        "findmnt",
        "rclone",
        "ssh",
        "systemctl",
        "mountpoint",
        "fusermount",
        "fusermount3",
        "gdbus",
        "secret-tool",
        "notify-send",
    ] {
        let script = match tool {
            "restic" => RESTIC,
            "findmnt" => {
                r#"#!/bin/sh
if [ -f "$VAULTBOX_UI_ROOT/findmnt-fail" ]; then echo 'fixture filesystem unavailable' >&2; exit 1; fi
uuid=fixture-root
if [ -f "$VAULTBOX_UI_ROOT/wrong-drive" ]; then uuid=fixture-other; fi
printf '{"filesystems":[{"target":"/","uuid":"%s","fstype":"ext4","fsroot":"/"}]}\n' "$uuid"
"#
            }
            "rclone" => {
                "#!/bin/sh\ncase \" $* \" in *' about '*) echo '{\"total\":1000,\"used\":100,\"free\":900}' ;; *' version '*) echo 'rclone v1.75.2' ;; *) exit 1 ;; esac\n"
            }
            _ => "#!/bin/sh\nexit 1\n",
        };
        fs::write(bin.join(tool), script).unwrap();
        fs::set_permissions(bin.join(tool), fs::Permissions::from_mode(0o700)).unwrap();
    }
    let output = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", name, "--nocapture"])
        .env_clear()
        .env("VAULTBOX_UI_ROOT", root)
        .env("HOME", root)
        .env("PATH", bin)
        .env("XDG_CONFIG_HOME", root.join("config"))
        .env("XDG_STATE_HOME", root.join("state"))
        .env("XDG_DATA_HOME", root.join("data"))
        // Inside a Flatpak (the Flatpak SDK test run) Vaultbox uses the
        // host's folders for the status file and protected folders.
        .env("HOST_XDG_CONFIG_HOME", root.join("config"))
        .env("HOST_XDG_STATE_HOME", root.join("state"))
        .env("HOST_XDG_DATA_HOME", root.join("data"))
        .env("XDG_RUNTIME_DIR", root.join("runtime"))
        .env(
            "DBUS_SESSION_BUS_ADDRESS",
            "unix:path=/nonexistent/vaultbox-ui-test",
        )
        .env("LC_ALL", "C")
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}

struct Harness {
    app: Gui,
    ctx: egui::Context,
    root: PathBuf,
    size: egui::Vec2,
}
impl Harness {
    fn catalog(root: &Path) -> Catalog {
        let mut config = Config::defaults(root);
        config.name = "UI fixture storage".into();
        config.vault_enabled = false;
        config.capacity_source = vaultbox::CapacitySource::Rclone;
        config.quota_remote = "fixture:".into();
        config.repository = root.join("repository").display().to_string();
        config.password_file = None;
        config.excludes = root.join("excludes");
        fs::write(&config.excludes, "target\n").unwrap();
        let source = root.join("Documents with spaces");
        fs::create_dir_all(&source).unwrap();
        config.folders = vec![source.clone()];
        fs::write(root.join("snapshots.json"), serde_json::json!([{"id":"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa", "short_id":"aaaaaaaa", "time":"2026-01-01T12:00:00Z", "hostname":"fixture-computer", "paths":[source]}]).to_string()).unwrap();
        let mut catalog = Catalog::initial(config);
        catalog.settings.appearance = vaultbox::catalog::Appearance::Dark;
        catalog.settings.guide_dismissed = true;
        catalog.settings.notifications = false;
        catalog
    }
    fn new(root: &Path, size: egui::Vec2) -> Self {
        let catalog = Self::catalog(root);
        let ctx = egui::Context::default();
        let app = Gui::new(catalog, root.join("config/app.toml"), None, &ctx);
        Self {
            app,
            ctx,
            root: root.into(),
            size,
        }
    }
    fn frame(&mut self, events: Vec<egui::Event>) -> egui::FullOutput {
        self.app.poll(&self.ctx);
        self.ctx.run(
            egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, self.size)),
                events,
                ..Default::default()
            },
            |ctx| self.app.draw(ctx),
        )
    }
    fn labels(output: &egui::FullOutput) -> Vec<String> {
        output
            .shapes
            .iter()
            .filter_map(|s| match &s.shape {
                egui::epaint::Shape::Text(t)
                    if s.clip_rect
                        .intersects(egui::Rect::from_min_size(t.pos, t.galley.size())) =>
                {
                    Some(t.galley.text().into())
                }
                _ => None,
            })
            .collect()
    }
    fn wait_for(&mut self, text: &str) {
        let deadline = Instant::now() + UI_WAIT;
        loop {
            let labels = Self::labels(&self.frame(vec![]));
            if labels.iter().any(|s| s.contains(text)) {
                return;
            }
            assert!(
                Instant::now() < deadline,
                "Missing visible {text:?}; rendered: {labels:?}"
            );
            thread::sleep(Duration::from_millis(10));
        }
    }
    fn click(&mut self, label: &str) {
        // Hit the actual rendered control, allowing layout to settle and scrolling
        // content into view. No callbacks or task-enqueue helpers are called here.
        for _ in 0..3 {
            self.frame(vec![]);
        }
        for attempt in 0..30 {
            let output = self.frame(vec![]);
            let found = output.shapes.iter().find_map(|s| match &s.shape {
                egui::epaint::Shape::Text(t) if t.galley.text() == label => {
                    Some((t.pos + t.galley.size() * 0.5, s.clip_rect))
                }
                _ => None,
            });
            if let Some((pos, clip)) = found {
                if clip.contains(pos)
                    && egui::Rect::from_min_size(egui::Pos2::ZERO, self.size).contains(pos)
                {
                    self.frame(vec![
                        egui::Event::PointerMoved(pos),
                        egui::Event::PointerButton {
                            pos,
                            button: egui::PointerButton::Primary,
                            pressed: true,
                            modifiers: egui::Modifiers::NONE,
                        },
                    ]);
                    self.frame(vec![egui::Event::PointerButton {
                        pos,
                        button: egui::PointerButton::Primary,
                        pressed: false,
                        modifiers: egui::Modifiers::NONE,
                    }]);
                    return;
                }
                let delta = if pos.y < clip.min.y { 220. } else { -220. };
                self.frame(vec![
                    egui::Event::PointerMoved(egui::pos2(self.size.x * 0.65, self.size.y * 0.6)),
                    egui::Event::MouseWheel {
                        unit: egui::MouseWheelUnit::Point,
                        delta: egui::vec2(0., delta),
                        modifiers: egui::Modifiers::NONE,
                    },
                ]);
            } else {
                // egui can cull fully off-screen text. First reach the top,
                // then scan down, rather than assuming every label is painted.
                self.frame(vec![
                    egui::Event::PointerMoved(egui::pos2(self.size.x * 0.65, self.size.y * 0.6)),
                    egui::Event::MouseWheel {
                        unit: egui::MouseWheelUnit::Point,
                        delta: egui::vec2(0., if attempt < 5 { 500. } else { -180. }),
                        modifiers: egui::Modifiers::NONE,
                    },
                ]);
            }
        }
        panic!(
            "Control not visible: {label}; {:?}",
            Self::labels(&self.frame(vec![]))
        );
    }
    fn jobs(&self) -> Vec<crate::jobs::Job> {
        let path = self.root.join("state/vaultbox/jobs.json");
        if !path.exists() {
            return vec![];
        }
        serde_json::from_str::<crate::jobs::Journal>(&fs::read_to_string(path).unwrap())
            .unwrap()
            .jobs
    }
    fn wait_state(&mut self, expected: crate::jobs::State) {
        self.wait_saved_state(expected);
        self.wait_idle();
    }
    fn wait_idle(&mut self) {
        let deadline = Instant::now() + UI_WAIT;
        while self.app.workbench.active() || self.app.legacy_permit.is_some() {
            self.frame(vec![]);
            assert!(
                Instant::now() < deadline,
                "UI did not adopt durable completion"
            );
            thread::sleep(Duration::from_millis(10));
        }
    }
    // Deliberately separate disk observation from UI completion for tests that
    // hold the persistence worker and inspect admission while it is still busy.
    fn wait_saved_state(&mut self, expected: crate::jobs::State) {
        let deadline = Instant::now() + UI_WAIT;
        loop {
            self.frame(vec![]);
            if self.jobs().last().is_some_and(|j| j.state == expected) {
                return;
            }
            assert!(Instant::now() < deadline, "Expected {expected:?}");
            thread::sleep(Duration::from_millis(10));
        }
    }
    fn start_review(&mut self) {
        self.click("Back up now…");
        self.wait_for("Review backup");
        assert!(
            self.app.backup_review.is_some(),
            "Top-level Backup must open the review"
        );
    }
    fn unlock(&mut self) {
        self.wait_for("Enter your backup password");
        self.frame(vec![egui::Event::Text("fixture-only-secret".into())]);
        self.click("Use for this operation only");
        self.click("Unlock and continue");
    }
}
impl Drop for Harness {
    fn drop(&mut self) {
        self.app.status_cancel.store(true, Ordering::Relaxed);
        self.app.execution.stop();
        let _ = fs::write(self.root.join("finish"), "finish");
    }
}

#[test]
fn recovery_essentials_are_reviewable_without_unlocking_or_starting_jobs() {
    isolated(
        "gui::workflow_tests::recovery_essentials_are_reviewable_without_unlocking_or_starting_jobs",
        |root| {
            let mut h = Harness::new(root, egui::vec2(1200., 900.));
            h.app.navigation.go(Page::Backups);
            h.wait_idle();
            h.click("Recovery essentials…");
            h.wait_for("Be ready for a replacement computer");
            assert!(h.app.recovery_bundle.is_some());
            assert!(h.jobs().is_empty());
            h.click("Close");
            assert!(h.app.recovery_bundle.is_none());
        },
    );
}

#[test]
fn support_report_requires_review_and_never_queues_storage_work() {
    isolated(
        "gui::workflow_tests::support_report_requires_review_and_never_queues_storage_work",
        |root| {
            let mut h = Harness::new(root, egui::vec2(1400., 1500.));
            h.app.navigation.preferences(Preferences::About);
            h.wait_idle();
            h.click("Prepare private support report…");
            h.wait_for("Review before sharing");
            assert!(h.app.support_report.is_some());
            assert!(h.jobs().is_empty());
            h.click("Close");
            assert!(h.app.support_report.is_none());
        },
    );
}

#[test]
fn redraws_do_not_consume_lifecycle_events() {
    isolated(
        "gui::workflow_tests::redraws_do_not_consume_lifecycle_events",
        |root| {
            let mut h = Harness::new(root, egui::vec2(1200., 800.));
            let (tx, rx) = mpsc::channel();
            h.app.rx = rx;
            tx.send(Event::Warning("Lifecycle probe".into())).unwrap();
            for _ in 0..8 {
                let _ = h.ctx.run(egui::RawInput::default(), |ctx| h.app.draw(ctx));
                assert_ne!(h.app.error.as_deref(), Some("Lifecycle probe"));
            }
            h.app.poll(&h.ctx);
            assert_eq!(h.app.error.as_deref(), Some("Lifecycle probe"));
        },
    );
}

#[test]
fn backup_success_runs_through_real_controls_and_loads_snapshots() {
    isolated(
        "gui::workflow_tests::backup_success_runs_through_real_controls_and_loads_snapshots",
        |root| {
            let mut h = Harness::new(root, egui::vec2(1440., 1000.));
            h.click("Backups");
            h.start_review();
            assert!(h.jobs().is_empty());
            h.click("Start backup");
            h.wait_for("Enter your backup password");
            assert!(
                !root.join("backup-args").exists(),
                "Backup must wait for credentials"
            );
            h.unlock();
            h.wait_for("Reading: Documents/note.txt");
            h.wait_for("50%");
            let args = fs::read_to_string(root.join("backup-args")).unwrap();
            assert!(
                args.lines()
                    .any(|s| s == root.join("Documents with spaces").to_str().unwrap())
            );
            assert!(!args.contains("fixture-only-secret"));
            fs::write(root.join("finish"), "success").unwrap();
            h.wait_state(crate::jobs::State::Succeeded);
            h.click("Last backup details");
            h.wait_for("fixture-snapshot");
            h.app.navigation.go(Page::Guide);
            h.app.guide_goal = crate::getting_started::Goal::Backups;
            h.click("Check my backup…");
            h.wait_for("Check my backup");
            h.click("Load saved backups");
            h.unlock();
            h.wait_state(crate::jobs::State::Succeeded);
            h.wait_for("fixture-computer");
            let journal = fs::read_to_string(root.join("state/vaultbox/jobs.json")).unwrap();
            assert!(!journal.contains("fixture-only-secret"));
            let history = fs::read_to_string(root.join("state/vaultbox/history.jsonl")).unwrap();
            assert!(!history.contains("fixture-only-secret"));
        },
    );
}

#[test]
fn backup_cancel_empty_selection_and_failure_are_visible() {
    isolated(
        "gui::workflow_tests::backup_cancel_empty_selection_and_failure_are_visible",
        |root| {
            let mut h = Harness::new(root, egui::vec2(1100., 800.));
            h.click("Backups");
            h.start_review();
            h.click("Cancel");
            assert!(h.jobs().is_empty());
            h.start_review();
            h.click("Choose folders");
            h.click(root.join("Documents with spaces").to_str().unwrap());
            h.click("Back up selected folders…");
            h.wait_for("Choose at least one folder");
            h.click("Start backup");
            assert!(h.jobs().is_empty());
            h.click("Choose folders");
            h.click(root.join("Documents with spaces").to_str().unwrap());
            h.click("Back up selected folders…");
            h.click("Start backup");
            h.wait_for("Enter your backup password");
            h.click("Cancel operation");
            h.wait_state(crate::jobs::State::Cancelled);
            assert!(!root.join("backup-args").exists());
            h.start_review();
            h.click("Start backup");
            h.unlock();
            h.wait_for("Reading: Documents/note.txt");
            fs::write(root.join("fail"), "partial backup").unwrap();
            fs::write(root.join("finish"), "finish").unwrap();
            h.wait_state(crate::jobs::State::Failed);
            h.wait_for("The backup may be incomplete");
        },
    );
}

#[test]
fn compact_backup_navigation_and_dialog_cancellation() {
    isolated(
        "gui::workflow_tests::compact_backup_navigation_and_dialog_cancellation",
        |root| {
            let mut h = Harness::new(root, egui::vec2(780., 600.));
            h.click("Backups");
            h.start_review();
            h.frame(vec![egui::Event::Key {
                key: egui::Key::Escape,
                physical_key: None,
                pressed: true,
                repeat: false,
                modifiers: egui::Modifiers::NONE,
            }]);
            assert!(h.app.backup_review.is_none());
            assert!(h.jobs().is_empty());
            h.click("More");
            h.click("Repository maintenance");
            assert_eq!(h.app.navigation.backup_section(), Backup::Maintenance);
            h.click("Browse and restore files");
            assert_eq!(h.app.navigation.backup_section(), Backup::Snapshots);
            h.start_review();
            h.click("Start backup");
            h.wait_for("Enter your backup password");
            h.click("Cancel operation");
            h.wait_state(crate::jobs::State::Cancelled);
            assert!(!root.join("backup-args").exists());
        },
    );
}

#[test]
fn settings_changes_remain_reviewable_across_tabs_and_discard_restores_preview() {
    isolated(
        "gui::workflow_tests::settings_changes_remain_reviewable_across_tabs_and_discard_restores_preview",
        |root| {
            let mut h = Harness::new(root, egui::vec2(780., 600.));
            h.app.navigation.go(Page::Settings);
            h.wait_for("Storage display");
            h.app.settings.binary_units = !h.app.catalog.settings.binary_units;
            h.app.settings.background_opacity = 0.8;
            h.wait_for("Unsaved preferences");
            h.click("About");
            h.wait_for("Unsaved preferences");
            h.click("Discard changes");
            let labels = Harness::labels(&h.frame(vec![]));
            assert!(
                !labels
                    .iter()
                    .any(|label| label == "Save settings" || label == "Preferences saved")
            );
            h.click("Credentials");
            let labels = Harness::labels(&h.frame(vec![]));
            assert!(!labels.iter().any(|label| label == "Save settings"));
            h.click("General");
            h.wait_for("Storage display");
            assert_eq!(h.app.settings, h.app.catalog.settings);
            h.app.settings.notifications = !h.app.catalog.settings.notifications;
            h.app.excludes.push_str("unsaved-pattern\n");
            h.wait_for("Save or discard your exclusion edits");
            h.click("Save settings");
            assert_ne!(h.app.settings, h.app.catalog.settings);
            assert!(h.app.legacy_permit.is_none());
            assert!(h.jobs().is_empty());
        },
    );
}

#[test]
fn overview_distinguishes_provider_files_and_opens_backup_setup_without_jobs() {
    isolated(
        "gui::workflow_tests::overview_distinguishes_provider_files_and_opens_backup_setup_without_jobs",
        |root| {
            let mut h = Harness::new(root, egui::vec2(1100., 900.));
            h.app.navigation.go(Page::Overview);
            h.app.c.backup_enabled = false;
            h.wait_for("Provider files · Optional encrypted vault not enabled");
            h.wait_for("Backups are not set up for this storage.");
            h.click("Set up backups");
            let wizard = h.app.provision.as_ref().expect("Backup setup opened");
            assert!(wizard.kind == crate::provision::Kind::Backups);
            assert_eq!(wizard.step, 0);
            assert!(h.jobs().is_empty());
        },
    );
}

#[test]
fn computer_recovery_requires_review_and_queues_selected_components_with_exclusions() {
    isolated(
        "gui::workflow_tests::computer_recovery_requires_review_and_queues_selected_components_with_exclusions",
        |root| {
            fs::create_dir_all(root.join(".config/omarchy")).unwrap();
            fs::create_dir_all(root.join(".mozilla/firefox")).unwrap();
            fs::create_dir_all(root.join(".ssh")).unwrap();
            let mut h = Harness::new(root, egui::vec2(1440., 1100.));
            fs::create_dir_all(root.join("Dokument")).unwrap();
            fs::create_dir_all(root.join("Hämtningar")).unwrap();
            fs::create_dir_all(root.join("config")).unwrap();
            fs::write(root.join("config/user-dirs.dirs"), "XDG_DOCUMENTS_DIR=\"$HOME/Dokument\"\nXDG_DOWNLOAD_DIR=\"$HOME/Hämtningar\"\nXDG_VIDEOS_DIR=\"$HOME/Disconnected\"\n").unwrap();
            h.click("Backups");
            h.click("More");
            h.click("Recover computer setup…");
            h.wait_for("Bring your setup back");
            assert!(h.jobs().is_empty());
            h.click("Browse saved backups");
            assert!(h.app.computer_recovery.is_none());
            assert_eq!(h.app.navigation.backup_section(), Backup::Snapshots);
            h.wait_for("Your saved computer setups");
            assert!(h.jobs().is_empty());
            h.click("More");
            h.click("Protect this computer…");
            h.wait_for("Step 1 of 2");
            h.wait_for("Review folder locations");
            h.click("Prepare recovery kit");
            assert!(h.jobs().is_empty());
            h.wait_for("Step 1 of 2");
            h.click(
                "I have closed the apps being backed up and saved my recovery passwords separately",
            );
            fs::write(root.join("findmnt-fail"), "fixture").unwrap();
            h.click("Prepare recovery kit");
            h.wait_for("Cannot remember source drives");
            assert!(h.jobs().is_empty());
            fs::remove_file(root.join("findmnt-fail")).unwrap();
            h.click("Prepare recovery kit");
            h.wait_for("Step 2 of 2");
            assert!(h.jobs().is_empty(), "Preparation must not start a backup");
            h.click("Start encrypted computer backup");
            h.wait_for("Enter your backup password");
            let jobs = h.jobs();
            assert_eq!(jobs.len(), 1);
            let crate::jobs::Task::Backup {
                folders,
                extra_excludes,
                source_mounts,
                tag,
                ..
            } = &jobs[0].task
            else {
                panic!("Expected backup")
            };
            assert!(folders.contains(&root.join(".config")));
            assert!(folders.contains(&root.join(".mozilla")));
            assert!(folders.contains(&root.join("Dokument")));
            assert!(!folders.contains(&root.join("Documents")));
            assert!(
                !folders.contains(&root.join("Hämtningar")),
                "Downloads require opt-in"
            );
            assert!(!folders.contains(&root.to_path_buf()));
            let inventory: crate::computer_recovery::Inventory = serde_json::from_slice(
                &fs::read(folders.last().unwrap().join("inventory.json")).unwrap(),
            )
            .unwrap();
            assert!(
                inventory
                    .notes
                    .iter()
                    .any(|note| note.contains("Disconnected"))
            );
            assert!(!folders.contains(&root.join(".ssh")), "Keys require opt-in");
            assert!(!extra_excludes.is_empty());
            let guards = source_mounts
                .as_ref()
                .expect("Drive protection defaults on");
            crate::source_mounts::coverage(guards, folders).unwrap();
            assert!(guards.iter().all(|guard| guard.uuid == "fixture-root"));
            assert_eq!(tag.as_deref(), Some("vaultbox-computer-recovery"));
            assert!(folders.last().unwrap().join("inventory.json").is_file());
            assert!(folders.last().unwrap().join("RECOVERY.md").is_file());
            assert!(!root.join("backup-args").exists());
            assert_eq!(inventory.source_mounts.as_ref(), Some(guards));
            fs::write(root.join("wrong-drive"), "fixture").unwrap();
            let runtime = crate::operations::Runtime {
                config: &jobs[0].config,
                password: "fixture-only-secret",
                rclone_config: None,
            };
            let error = crate::operations::execute(
                &jobs[0].task,
                &runtime,
                &std::sync::atomic::AtomicBool::new(false),
                |_| {},
            )
            .unwrap_err();
            assert!(error.to_string().contains("Storage unavailable or changed"));
            assert!(
                !root.join("backup-args").exists(),
                "Wrong drive must prevent restic from starting"
            );
        },
    );
}

#[test]
fn setup_backup_requires_explicit_opt_out_for_unsupported_source_filesystems() {
    isolated(
        "gui::workflow_tests::setup_backup_requires_explicit_opt_out_for_unsupported_source_filesystems",
        |root| {
            fs::create_dir_all(root.join(".config")).unwrap();
            fs::write(root.join("findmnt-fail"), "fixture").unwrap();
            let mut h = Harness::new(root, egui::vec2(1440., 1100.));
            h.click("Backups");
            h.click("More");
            h.click("Protect this computer…");
            h.click("Check source drives before backup");
            h.wait_for("Drive checks are off");
            h.click(
                "I have closed the apps being backed up and saved my recovery passwords separately",
            );
            h.click("Prepare recovery kit");
            h.wait_for("Step 2 of 2");
            h.wait_for("Drive checks off");
            assert!(h.jobs().is_empty());
            h.click("Start encrypted computer backup");
            h.wait_for("Enter your backup password");
            let jobs = h.jobs();
            let crate::jobs::Task::Backup {
                source_mounts,
                folders,
                ..
            } = &jobs[0].task
            else {
                panic!("Expected backup");
            };
            assert!(source_mounts.is_none());
            let inventory: crate::computer_recovery::Inventory = serde_json::from_slice(
                &fs::read(folders.last().unwrap().join("inventory.json")).unwrap(),
            )
            .unwrap();
            assert!(inventory.source_mounts.is_none());
            assert!(
                inventory
                    .notes
                    .iter()
                    .any(|n| n.contains("explicitly turned off"))
            );
            assert!(!root.join("backup-args").exists());
        },
    );
}

#[test]
fn fresh_install_recovery_finds_repository_snapshots_without_old_history_or_writes() {
    isolated(
        "gui::workflow_tests::fresh_install_recovery_finds_repository_snapshots_without_old_history_or_writes",
        |root| {
            let mut h = Harness::new(root, egui::vec2(1440., 1100.));
            let mut snapshots: serde_json::Value =
                serde_json::from_slice(&fs::read(root.join("snapshots.json")).unwrap()).unwrap();
            snapshots[0]["tags"] = serde_json::json!([crate::computer_recovery::SNAPSHOT_TAG]);
            fs::write(root.join("snapshots.json"), snapshots.to_string()).unwrap();
            assert!(h.jobs().is_empty());
            h.click("Getting started");
            h.click("Recover after reinstall");
            h.wait_for("Bring your files and setup to this installation");
            h.click("Connect existing backup");
            let editor = h.app.editor.as_ref().unwrap();
            assert!(editor.new && editor.profile.config.backup_enabled);
            assert_eq!(editor.section, 2);
            assert!(editor.profile.config.repository.is_empty());
            assert!(
                h.app.provision.is_none(),
                "Recovery must not open repository creation"
            );
            assert!(h.jobs().is_empty());
            h.click("Cancel");
            h.click("Find setup backups");
            assert_eq!(h.app.navigation.backup_section(), Backup::Snapshots);
            h.unlock();
            h.wait_state(crate::jobs::State::Succeeded);
            h.wait_for("Saved computer setups found: 1");
            assert!(
                h.jobs()
                    .iter()
                    .all(|job| matches!(job.task, crate::jobs::Task::Snapshots))
            );
            assert!(!root.join("backup-args").exists());
        },
    );
}

#[test]
fn recovered_settings_compare_apply_and_undo_through_real_controls() {
    isolated(
        "gui::workflow_tests::recovered_settings_compare_apply_and_undo_through_real_controls",
        |root| {
            let mut h = Harness::new(root, egui::vec2(1440., 1100.));
            let staged = root.join("staging-fixture/home/old");
            let kit = staged.join(".local/state/vaultbox/recovery-kits/computer-fixture");
            fs::create_dir_all(&kit).unwrap();
            fs::create_dir_all(staged.join(".config/demo-app")).unwrap();
            fs::write(
                staged.join(".config/demo-app/preferences.json"),
                "backed-up preferences",
            )
            .unwrap();
            fs::write(staged.join(".config/demo-app/extra.txt"), "recovered extra").unwrap();
            fs::create_dir_all(root.join("config/demo-app")).unwrap();
            fs::write(
                root.join("config/demo-app/preferences.json"),
                "current preferences",
            )
            .unwrap();
            fs::write(
                kit.join("inventory.json"),
                serde_json::json!({
                    "format_version":1, "created":0, "original_home":"/home/old",
                    "os_release":"ID=fixture", "desktop":"Fixture", "omarchy_detected":false,
                    "sources":["/home/old/.config"], "extra_excludes":[], "configured_excludes":"",
                    "shell_configuration":false, "packages":[], "notes":[]
                })
                .to_string(),
            )
            .unwrap();
            let profile = h.app.catalog.profiles[0].clone();
            let destination = root.join("Restored-setup");
            assert!(h.app.workbench.enqueue(
                &profile,
                crate::jobs::Task::Restore {
                    snapshot: "a".repeat(64),
                    paths: vec![],
                    destination: destination.clone(),
                }
            ));
            h.unlock();
            h.wait_state(crate::jobs::State::Succeeded);
            h.click("Backups");
            h.click("Review and apply recovered setup…");
            h.wait_for("1. Choose what to recover");
            h.click("demo-app");
            h.click("Compare with this computer");
            h.wait_for("2. Review exactly what will change");
            assert_eq!(
                fs::read_to_string(root.join("config/demo-app/preferences.json")).unwrap(),
                "current preferences"
            );
            h.click("Apply selected files");
            assert_eq!(
                h.jobs().len(),
                1,
                "Apply requires explicit review and closed-app acknowledgement"
            );
            h.click("Conflict · replace only if selected");
            h.click("I have closed the affected apps and paused their synchronization");
            h.click("I reviewed the destination, compatibility and selected replacements");
            h.click("Apply selected files");
            h.wait_state(crate::jobs::State::Succeeded);
            assert_eq!(
                fs::read_to_string(root.join("config/demo-app/preferences.json")).unwrap(),
                "backed-up preferences"
            );
            assert!(root.join("config/demo-app/extra.txt").is_file());
            let apply = h.jobs().last().unwrap().clone();
            assert!(!crate::job_runtime::uses_cloud(&apply));
            let crate::jobs::Task::RecoveryHistory { summary } = &apply.task else {
                panic!("Expected non-executable recovery history");
            };
            assert_eq!(summary.files, 2);
            assert!(summary.transaction().join("manifest.json").is_file());
            h.click("Backups");
            h.click("More");
            h.click("Manage recovery copies");
            h.wait_for("Applied · undo copies retained");
            h.click("Review undo…");
            h.click("Undo recovered files");
            h.wait_state(crate::jobs::State::Succeeded);
            assert_eq!(
                fs::read_to_string(root.join("config/demo-app/preferences.json")).unwrap(),
                "current preferences"
            );
            assert!(!root.join("config/demo-app/extra.txt").exists());
            assert!(summary.transaction().join("manifest.json").is_file());
            h.click("Refresh recovery copies");
            h.wait_for("Undone · copies retained");
            // Refresh retains the previous inventory while its worker runs.
            // Seeing an old row does not mean the review controls are enabled.
            let deadline = Instant::now() + UI_WAIT;
            loop {
                let labels = Harness::labels(&h.frame(vec![]));
                if !h.app.workbench.active()
                    && !labels.iter().any(|s| s.contains("Reading local receipts"))
                {
                    break;
                }
                assert!(
                    Instant::now() < deadline,
                    "Recovery-copy refresh did not finish"
                );
                thread::sleep(Duration::from_millis(10));
            }
            h.click("Review deleting copies…");
            h.click("Delete undo copies");
            assert!(
                summary.transaction().exists(),
                "Cleanup must require its explicit typed confirmation"
            );
            h.click("DELETE UNDO COPIES");
            h.frame(vec![egui::Event::Text("DELETE UNDO COPIES".into())]);
            h.click("Delete undo copies");
            h.wait_state(crate::jobs::State::Succeeded);
            assert!(!summary.transaction().exists());
            assert_eq!(
                fs::read_to_string(root.join("config/demo-app/preferences.json")).unwrap(),
                "current preferences"
            );
        },
    );
}

#[test]
fn rehearsal_runs_from_guide_and_records_snapshot_scoped_evidence() {
    isolated(
        "gui::workflow_tests::rehearsal_runs_from_guide_and_records_snapshot_scoped_evidence",
        |root| {
            let mut h = Harness::new(root, egui::vec2(1440., 1100.));
            fs::create_dir_all(root.join("staging-fixture")).unwrap();
            fs::write(root.join("staging-fixture/sample.txt"), "sample content").unwrap();
            fs::write(root.join("nodes.json"), serde_json::json!({"struct_type":"node","path":"/sample.txt","type":"file","size":14}).to_string()).unwrap();
            h.click("Backups");
            h.wait_for("Not tested yet");
            h.click("Check my backup…");
            h.wait_for("Check my backup");
            h.click("Load saved backups");
            h.unlock();
            h.wait_state(crate::jobs::State::Succeeded);
            h.click(&format!(
                "{} · fixture-computer · aaaaaaaa",
                crate::design::timestamp("2026-01-01T12:00:00Z")
            ));
            h.unlock();
            h.wait_state(crate::jobs::State::Succeeded);
            h.click("/sample.txt");
            h.click("Review backup check…");
            assert!(
                !h.jobs()
                    .iter()
                    .any(|j| matches!(j.task, crate::jobs::Task::RehearseRestore { .. }))
            );
            h.click("Check this file");
            h.unlock();
            h.wait_state(crate::jobs::State::Succeeded);
            let job = h.jobs().last().unwrap().clone();
            assert!(
                job.detail.contains("Recovery rehearsal passed")
                    && job.detail.contains("Not tested:")
            );
            assert!(job.restore_confirmed.is_none());
            let (_, paths, destination) = job.task.restored_selection().unwrap();
            assert_eq!(paths, &["/sample.txt"]);
            assert_eq!(
                fs::read_to_string(destination.join("files/sample.txt")).unwrap(),
                "sample content"
            );
            h.click("I opened the restored file and its contents look correct");
            h.click("Record my restore test");
            h.wait_for("You confirmed the contents on");
            assert!(h.jobs().last().unwrap().restore_confirmed.is_some());
            h.click("Back to backup summary");
            h.wait_for("Your backup protection");
            h.wait_for("Last verified test restore");
            let profile = h.app.catalog.profiles[0].clone();
            let jobs = h.jobs();
            assert!(crate::backup_health::latest_rehearsal(&jobs, &profile).is_some());
            let mut changed = profile;
            changed.config.repository = "other".into();
            assert!(crate::backup_health::latest_rehearsal(&jobs, &changed).is_none());
            fs::remove_dir_all(destination).unwrap();
        },
    );
}

#[test]
fn recurring_computer_plan_requires_review_and_saves_a_recipe_not_a_stale_kit() {
    isolated(
        "gui::workflow_tests::recurring_computer_plan_requires_review_and_saves_a_recipe_not_a_stale_kit",
        |root| {
            fs::create_dir_all(root.join(".config/omarchy")).unwrap();
            let mut h = Harness::new(root, egui::vec2(1440., 1300.));
            h.click("Backups");
            h.click("More");
            h.click("Protect this computer…");
            h.wait_for("Step 1 of 2");
            h.click(
                "I have closed the apps being backed up and saved my recovery passwords separately",
            );
            h.click("Prepare recovery kit");
            h.wait_for("Step 2 of 2");
            h.click("Create recurring computer backup plan…");
            h.wait_for("Create computer backup plan");
            assert!(h.jobs().is_empty());
            let path = root.join("state/vaultbox/plans.json");
            assert!(
                !path.exists(),
                "Draft is not an enabled or persisted schedule"
            );
            h.click("Save plan");
            h.wait_idle();
            let plans = crate::plans::Plans::load(&path).unwrap();
            assert_eq!(plans.items.len(), 1);
            let plan = &plans.items[0];
            assert!(!plan.enabled);
            let recipe = plan
                .computer
                .as_ref()
                .expect("A refresh recipe must be saved");
            assert!(
                plan.folders
                    .iter()
                    .all(|folder| !folder.starts_with(&recipe.kit_root))
            );
            crate::source_mounts::coverage(plan.source_mounts.as_ref().unwrap(), &plan.folders)
                .unwrap();
            assert_eq!(recipe.kit_guard.as_ref().unwrap().folder, recipe.kit_root);
            assert!(
                h.jobs().is_empty(),
                "Saving a disabled plan must not queue a backup"
            );
        },
    );
}

fn adopt_live_backup(root: &Path) -> Harness {
    let catalog = Harness::catalog(root);
    let profile = catalog.profiles[0].clone();
    let path = root.join("state/vaultbox/jobs.json");
    let mut runtime = crate::job_runtime::Runtime::new(path.clone());
    let guards = crate::source_mounts::capture(&profile.config.folders).unwrap();
    runtime.watch_sources(guards.clone());
    let deadline = Instant::now() + Duration::from_secs(5);
    while runtime.source_problem(&guards).is_some() {
        assert!(Instant::now() < deadline);
        runtime.poll();
        thread::sleep(Duration::from_millis(10));
    }
    assert!(runtime.enqueue_fixture(
        &profile,
        crate::jobs::Task::Backup {
            hooks: Default::default(),
            computer: None,
            extra_excludes: vec![],
            expected_excludes: None,
            source_mounts: Some(guards),
            wait_for_network: false,
            conditions: Default::default(),
            folders: profile.config.folders.clone(),
            tag: None,
        },
        false
    ));
    let id = runtime.jobs()[0].id.clone();
    runtime.launch(
        &id,
        "fixture-only-secret".into(),
        &crate::credentials::Credentials::ephemeral(),
        crate::credentials::Retention::Once,
        || {},
    );
    while runtime.jobs()[0].progress.is_none() {
        assert!(Instant::now() < deadline);
        runtime.poll();
        thread::sleep(Duration::from_millis(10));
    }
    fs::write(
        path.with_file_name("credentials.json"),
        serde_json::to_vec(&vec![profile.config.repository.clone()]).unwrap(),
    )
    .unwrap();
    let ctx = egui::Context::default();
    let app = Gui::with_runtime(
        catalog,
        root.join("config/app.toml"),
        None,
        &ctx,
        Some(runtime),
    );
    assert!(
        app.workbench
            .credentials
            .remembered(&profile.config.repository)
    );
    assert!(
        app.execution
            .acquire(Arc::new(AtomicBool::new(false)), false)
            .is_none(),
        "Legacy mutations must share the live backup's permit"
    );
    Harness {
        app,
        ctx,
        root: root.into(),
        size: egui::vec2(1440., 1000.),
    }
}

#[test]
fn full_gui_adopts_live_backup_and_window_failure_does_not_cancel_it() {
    isolated(
        "gui::workflow_tests::full_gui_adopts_live_backup_and_window_failure_does_not_cancel_it",
        |root| {
            let mut h = adopt_live_backup(root);
            assert_eq!(h.jobs()[0].state, crate::jobs::State::Running);
            h.click("Backups");
            h.app.window_unavailable("fixture rendering failure");
            assert!(h.app.hidden);
            assert!(!h.app.execution.stopping());
            fs::write(root.join("finish"), "done").unwrap();
            let deadline = Instant::now() + Duration::from_secs(5);
            while h.jobs()[0].state == crate::jobs::State::Running {
                assert!(Instant::now() < deadline);
                h.app.poll(&h.ctx);
                thread::sleep(Duration::from_millis(10));
            }
            assert_eq!(h.jobs()[0].state, crate::jobs::State::Succeeded);
            h.app.hidden = false;
            h.wait_for("Backups");
            assert!(!h.app.execution.stopping());
        },
    );
}
#[test]
fn source_drive_loss_during_backup_is_failed_not_success_or_user_cancelled() {
    isolated(
        "gui::workflow_tests::source_drive_loss_during_backup_is_failed_not_success_or_user_cancelled",
        |root| {
            // Exercise the slow shutdown path deterministically: a backup
            // process may ignore SIGINT until the process runner kills it.
            fs::write(
                root.join("bin/restic"),
                RESTIC.replacen("#!/bin/sh\n", "#!/bin/sh\ntrap '' INT\n", 1),
            )
            .unwrap();
            let mut h = adopt_live_backup(root);
            fs::write(root.join("wrong-drive"), "disconnected fixture").unwrap();
            // Allow the one-second drive probe plus process::run's eight-second
            // SIGINT grace period and scheduling overhead before forced cleanup.
            let deadline = Instant::now() + Duration::from_secs(20);
            while h.jobs()[0].state == crate::jobs::State::Running {
                assert!(Instant::now() < deadline);
                h.app.poll(&h.ctx);
                thread::sleep(Duration::from_millis(20));
            }
            assert_eq!(h.jobs()[0].state, crate::jobs::State::Failed);
            assert!(
                h.jobs()[0]
                    .detail
                    .contains("must not be treated as complete")
            );
            let saved: serde_json::Value =
                serde_json::from_slice(&fs::read(root.join("state/vaultbox/jobs.json")).unwrap())
                    .unwrap();
            assert_eq!(saved["jobs"][0]["state"], "Failed");
            assert!(
                h.app.workbench.credentials.remembered(&h.app.c.repository),
                "Drive failure must not invalidate repository credentials"
            );
        },
    );
}

#[test]
fn cloud_protection_setup_preserves_the_selected_connection() {
    isolated(
        "gui::workflow_tests::cloud_protection_setup_preserves_the_selected_connection",
        |root| {
            crate::cloud_store::configure(root.join("cloud-credentials"));
            let mut h = Harness::new(root, egui::vec2(1100., 900.));
            let mut wizard = crate::onboarding::Wizard::new("my-google-drive".into());
            wizard.name = "Personal Google Drive".into();
            h.app.wizard = Some(wizard);
            h.click("Set up protection");
            assert!(
                h.app.wizard.is_some(),
                "Required protection setup must retain the account wizard instead of discarding it"
            );
            h.wait_for("One-time protection, everyday convenience");
            h.click("Back to connection");
            assert_eq!(h.app.wizard.as_ref().unwrap().remote, "my-google-drive");
            h.click("Set up protection");
            h.click("Enter your credential-store passphrase");
            h.frame(vec![egui::Event::Text(
                "fixture recovery phrase only".into(),
            )]);
            h.click("Enter the same passphrase again");
            h.frame(vec![egui::Event::Text(
                "fixture recovery phrase only".into(),
            )]);
            h.click("I saved this recovery passphrase in a separate password manager");
            h.click("Copy existing rclone connections into encrypted storage");
            // Fail-closed fixture: unavailable keyring must not create plaintext fallback.
            h.click("Enable encrypted storage");
            assert!(
                h.app.cloud_credentials.busy(),
                "Real setup control must start the operation"
            );
            let deadline = Instant::now() + UI_WAIT;
            while h.app.cloud_credentials.busy() {
                h.frame(vec![]);
                assert!(Instant::now() < deadline);
                thread::sleep(Duration::from_millis(10));
            }
            // The helper can exit before or after stdin is written, producing
            // different valid diagnostics. Assert the rendered failure guidance
            // and fail-closed state instead of one timing-dependent message.
            h.wait_for("Vaultbox never falls back to unencrypted storage.");
            assert!(!crate::cloud_store::enabled());
            assert!(!crate::cloud_store::unlocked());
            assert!(h.app.wizard.is_some());
            // Retry with explicit session-only access; passwords are cleared after submission.
            h.click("Enter your credential-store passphrase");
            h.frame(vec![egui::Event::Text(
                "fixture recovery phrase only".into(),
            )]);
            h.click("Enter the same passphrase again");
            h.frame(vec![egui::Event::Text(
                "fixture recovery phrase only".into(),
            )]);
            h.click("Remember unlock key in the desktop keyring (recommended)");
            h.click("Enable encrypted storage");
            h.wait_for("Protection is ready for this session");
            assert!(crate::cloud_store::unlocked());
            h.click("Continue to connection");
            h.wait_for("Continue with Google");
            assert_eq!(h.app.wizard.as_ref().unwrap().name, "Personal Google Drive");
            assert_eq!(
                h.app.wizard.as_ref().unwrap().phase(),
                crate::onboarding::Phase::Choose
            );
            // Visiting again within the session never asks for another passphrase.
            h.app.credential_guide = true;
            h.wait_for("Protection is ready");
            let labels = Harness::labels(&h.frame(vec![]));
            assert!(
                !labels
                    .iter()
                    .any(|s| s == "Create a unique recovery passphrase · at least 16 characters")
            );
        },
    );
}

#[test]
fn cloud_wallet_unlocks_after_restart_without_recovery_input() {
    const NAME: &str =
        "gui::workflow_tests::cloud_wallet_unlocks_after_restart_without_recovery_input";
    isolated(NAME, |root| {
        crate::cloud_store::configure(root.join("cloud-credentials"));
        if std::env::var_os("VAULTBOX_TEST_CLOUD_REOPEN").is_some() {
            assert!(
                !crate::cloud_store::unlocked(),
                "New process has no session key"
            );
            let mut h = Harness::new(root, egui::vec2(820., 760.));
            h.app.wizard = Some(crate::onboarding::Wizard::new("google-fixture".into()));
            h.click("Unlock connection credentials");
            h.wait_for("Unlocked using your desktop keyring");
            assert!(crate::cloud_store::unlocked());
            h.click("Continue to connection");
            h.wait_for("Continue with Google");
            // Deliberate locking must not be silently undone by opening the guide.
            crate::cloud_store::lock();
            h.click("Unlock connection credentials");
            h.wait_for("Encrypted · locked");
            assert!(!crate::cloud_store::unlocked());
            h.click("Back to connection");
            return;
        }
        // Fixture-only keyring, never the user's wallet.
        fs::write(
            root.join("bin/secret-tool"),
            r#"#!/bin/sh
case "$1" in
store) /bin/cat > "$VAULTBOX_UI_ROOT/fake-wallet";;
lookup) /bin/cat "$VAULTBOX_UI_ROOT/fake-wallet";;
*) exit 1;;
esac
"#,
        )
        .unwrap();
        crate::cloud_store::setup(
            "fixture recovery phrase only",
            true,
            None,
            &AtomicBool::new(false),
        )
        .unwrap();
        let output = Command::new(std::env::current_exe().unwrap())
            .args(["--exact", NAME, "--nocapture"])
            .env("VAULTBOX_TEST_CLOUD_REOPEN", "1")
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
    });
}

#[test]
fn expired_cloud_access_opens_reconnection_without_changing_the_profile() {
    isolated(
        "gui::workflow_tests::expired_cloud_access_opens_reconnection_without_changing_the_profile",
        |root| {
            let mut h = Harness::new(root, egui::vec2(1440., 1100.));
            // Do not inject a failure while the startup check can still replace
            // it with a successful quota result between pointer press/release.
            let deadline = Instant::now() + UI_WAIT;
            while h.app.status_refresh.is_some() {
                h.frame(vec![]);
                assert!(Instant::now() < deadline, "Startup status did not finish");
                thread::sleep(Duration::from_millis(10));
            }
            let profile = h.app.catalog.profiles[0].clone();
            let remote = profile
                .config
                .quota_remote
                .split(':')
                .next()
                .unwrap()
                .to_owned();
            h.app.account_types = Some([(remote.clone(), "drive".into())].into_iter().collect());
            h.app.status.errors = vec!["Capacity: oauth2 invalid_grant".into()];
            h.click("Connection & security");
            h.wait_for("Cloud authorization may have expired");
            h.click(&format!("Reconnect {}…", profile.config.name));
            let wizard = h.app.wizard.as_ref().expect("Reconnect wizard");
            assert!(wizard.renewal);
            assert_eq!(wizard.remote, remote);
            assert_eq!(
                crate::onboarding::PROVIDERS[wizard.provider].backend,
                "drive"
            );
            assert_eq!(h.app.catalog.profiles[0].config, profile.config);
            assert!(h.jobs().is_empty());
        },
    );
}

#[test]
fn reconnection_discards_inflight_status_and_preserves_configuration() {
    isolated(
        "gui::workflow_tests::reconnection_discards_inflight_status_and_preserves_configuration",
        |root| {
            let mut h = Harness::new(root, egui::vec2(1440., 1100.));
            let original = h.app.catalog.profiles[0].clone();
            let (tx, rx) = std::sync::mpsc::channel();
            h.app.status_refresh = Some(rx);
            let old_cancel = h.app.status_cancel.clone();
            h.app.status.checked = 123;
            h.app.status.errors = vec!["invalid_grant".into()];
            h.app.recheck_after_reconnection();
            assert!(old_cancel.load(std::sync::atomic::Ordering::Relaxed));
            assert_eq!(h.app.status.checked, 0);
            assert!(h.app.status_refresh.is_some());
            assert!(
                tx.send((
                    original.id.clone(),
                    original.config.clone(),
                    Status::default()
                ))
                .is_err()
            );
            assert_eq!(h.app.catalog.profiles[0].config, original.config);
            assert!(h.jobs().is_empty());
        },
    );
}

#[test]
fn first_backup_guide_reviews_exclusions_and_blocks_changed_patterns() {
    isolated(
        "gui::workflow_tests::first_backup_guide_reviews_exclusions_and_blocks_changed_patterns",
        |root| {
            let mut h = Harness::new(root, egui::vec2(1440., 1100.));
            h.app.navigation.go(Page::Guide);
            h.app.guide_goal = crate::getting_started::Goal::Backups;
            h.click("Review first backup…");
            h.wait_for("Review backup");
            h.click("Saved exclusion patterns");
            assert!(h.jobs().is_empty());
            fs::write(&h.app.c.excludes, "unexpected-new-rule\n").unwrap();
            h.click("Start backup");
            // Hold Activity persistence after the journal is saved, exposing the
            // gap between an on-disk terminal state and UI completion delivery.
            use std::os::fd::AsRawFd;
            let lock = fs::File::create(root.join("state/vaultbox/history.history-lock")).unwrap();
            assert_eq!(unsafe { libc::flock(lock.as_raw_fd(), libc::LOCK_EX) }, 0);
            h.unlock();
            h.wait_saved_state(crate::jobs::State::Failed);
            assert!(!root.join("backup-args").exists());
            let job = h.jobs().last().unwrap().clone();
            assert!(job.detail.contains("exclusions"), "{}", job.detail);
            assert!(
                h.app.workbench.active(),
                "completion must still own admission"
            );
            drop(lock);
            // The saved journal can lead the GUI: wait for completion delivery
            // and admission release before interacting with the next action.
            let deadline = Instant::now() + UI_WAIT;
            while h.app.workbench.active() {
                h.frame(Vec::new());
                assert!(
                    Instant::now() < deadline,
                    "UI did not finish processing completion"
                );
                thread::sleep(Duration::from_millis(10));
            }
            h.app.navigation.go(Page::Exclusions);
            h.click("Reload saved patterns");
            let deadline = Instant::now() + UI_WAIT;
            loop {
                h.frame(Vec::new());
                if h.app.original == "unexpected-new-rule\n" {
                    break;
                }
                assert!(
                    Instant::now() < deadline,
                    "Reload did not deliver saved patterns"
                );
                thread::sleep(Duration::from_millis(10));
            }
            assert_eq!(h.app.original, "unexpected-new-rule\n");
            assert_eq!(h.app.excludes, h.app.original);
        },
    );
}

#[test]
fn local_backup_import_uses_drive_checks_without_cloud_setup() {
    isolated(
        "gui::workflow_tests::local_backup_import_uses_drive_checks_without_cloud_setup",
        |root| {
            let mut h = Harness::new(root, egui::vec2(1440., 1100.));
            fs::write(
                root.join("bin/mountpoint"),
                "#!/bin/sh\n[ \"$1\" = '-q' ] && exit 32\nexit 1\n",
            )
            .unwrap();
            fs::create_dir(root.join("local-repository")).unwrap();
            h.click("Add storage");
            h.click("Local or USB drive…");
            h.wait_for("Local or USB backup drive");
            let wizard = h.app.local_backup.as_mut().unwrap();
            wizard.existing = true;
            wizard.name = "USB fixture".into();
            wizard.path = root.join("local-repository").display().to_string();
            wizard.password = "fixture-only-secret".into();
            h.click("Check this drive");
            h.wait_for("Drive identified");
            h.click("Verify existing backup");
            h.wait_for("Encrypted local backup ready");
            h.app.quit = true;
            h.wait_for("Close Vaultbox?");
            assert!(h.app.local_backup.as_ref().unwrap().created.is_some());
            h.click("Keep Vaultbox open");
            h.wait_for("Encrypted local backup ready");
            h.wait_idle();
            h.click("Add backup destination");
            h.wait_for("USB fixture");
            h.wait_for("Your backup protection");
            assert_eq!(h.app.c.name, "USB fixture");
            assert_eq!(
                h.app.c.destination_drive.as_ref().unwrap().uuid,
                "fixture-root"
            );
            assert_eq!(
                h.app.c.repository,
                root.join("local-repository").display().to_string()
            );
            assert!(!root.join("config/vaultbox/cloud.enabled").exists());
            h.click("Files");
            h.wait_for("Encrypted local backups");
            assert!(
                h.jobs().is_empty(),
                "Raw repository browsing must not enqueue rclone file operations"
            );
        },
    );
}

#[test]
fn nas_backup_import_guides_users_without_cloud_or_nas_passwords() {
    isolated(
        "gui::workflow_tests::nas_backup_import_guides_users_without_cloud_or_nas_passwords",
        |root| {
            fs::write(
                root.join("bin/findmnt"),
                "#!/bin/sh\n/bin/cat \"$VAULTBOX_UI_ROOT/network-mount.json\"\n",
            )
            .unwrap();
            fs::write(root.join("network-mount.json"), serde_json::json!({"filesystems":[{"target":root,"source":"nas:/backups","fstype":"nfs4","fsroot":"/"}]}).to_string()).unwrap();
            let mut h = Harness::new(root, egui::vec2(1440., 1100.));
            fs::write(
                root.join("bin/mountpoint"),
                "#!/bin/sh\n[ \"$1\" = '-q' ] && exit 32\nexit 1\n",
            )
            .unwrap();
            fs::create_dir(root.join("local-repository")).unwrap();
            h.click("Add storage");
            h.click("NAS or network storage…");
            h.wait_for("NAS or network storage");
            let wizard = h.app.local_backup.as_mut().unwrap();
            wizard.existing = true;
            wizard.name = "NAS fixture".into();
            wizard.path = root.join("local-repository").display().to_string();
            wizard.password = "fixture-only-secret".into();
            h.click("Check this share");
            h.wait_for("Network share identified");
            h.click("Continue to backup protection");
            h.click("Verify existing backup");
            h.wait_for("Encrypted NAS backup ready");
            h.app.quit = true;
            h.wait_for("Close Vaultbox?");
            assert!(h.app.local_backup.as_ref().unwrap().created.is_some());
            h.click("Keep Vaultbox open");
            h.wait_for("Encrypted NAS backup ready");
            h.wait_idle();
            h.click("Add backup destination");
            h.wait_for("NAS fixture");
            h.wait_for("Your backup protection");
            assert_eq!(h.app.c.name, "NAS fixture");
            assert_eq!(
                h.app
                    .c
                    .destination_drive
                    .as_ref()
                    .unwrap()
                    .network_source
                    .as_deref(),
                Some("nas:/backups")
            );
            assert_eq!(
                h.app.c.repository,
                root.join("local-repository").display().to_string()
            );
            assert!(!root.join("config/vaultbox/cloud.enabled").exists());
            h.click("Files");
            h.wait_for("Encrypted NAS backups");
            assert!(
                h.jobs().is_empty(),
                "Raw repository browsing must not enqueue rclone file operations"
            );
        },
    );
}

#[test]
fn slow_periodic_provider_checks_do_not_block_ui_or_overlap() {
    isolated(
        "gui::workflow_tests::slow_periodic_provider_checks_do_not_block_ui_or_overlap",
        |root| {
            fs::write(
                root.join("bin/rclone"),
                r#"#!/bin/sh
case " $* " in
  *' version '*) echo 'rclone v1.75.2';;
  *' about '*)
    echo started >> "$VAULTBOX_UI_ROOT/quota-started"
    attempts=0
    while [ ! -f "$VAULTBOX_UI_ROOT/quota-release" ]; do
      attempts=$((attempts + 1))
      [ "$attempts" -lt 500 ] || exit 124
      /bin/sleep 0.01
    done
    echo '{"total":1000,"used":100,"free":900}';;
  *) exit 1;;
esac
"#,
            )
            .unwrap();
            let mut h = Harness::new(root, egui::vec2(1180., 820.));
            let deadline = Instant::now() + Duration::from_secs(5);
            while !root.join("quota-started").exists() {
                h.app.poll(&h.ctx);
                assert!(Instant::now() < deadline, "quota probe did not start");
                thread::sleep(Duration::from_millis(10));
            }
            h.frame(vec![]); // warm fonts/layout before measuring
            for _ in 0..10 {
                // Make the periodic refresh due while the previous check is
                // deliberately stuck at the real subprocess boundary.
                h.app.last_refresh = Instant::now() - Duration::from_secs(86400);
                let started = Instant::now();
                h.app.poll(&h.ctx);
                h.frame(vec![]);
                assert!(
                    started.elapsed() < Duration::from_millis(300),
                    "slow provider check blocked UI polling/rendering"
                );
                assert!(h.app.status_refresh.is_some());
            }
            assert_eq!(
                fs::read_to_string(root.join("quota-started"))
                    .unwrap()
                    .lines()
                    .count(),
                1,
                "periodic checks must not accumulate overlapping workers"
            );
            // Prevent a new automatic refresh while collecting this result.
            h.app.last_refresh = Instant::now();
            fs::write(root.join("quota-release"), "").unwrap();
            let deadline = Instant::now() + Duration::from_secs(5);
            while h.app.status_refresh.is_some() {
                h.app.poll(&h.ctx);
                assert!(Instant::now() < deadline, "quota result was not delivered");
                thread::sleep(Duration::from_millis(10));
            }
            assert!(h.app.status.capacity.is_some());
        },
    );
}

#[test]
fn snapshot_comparison_selects_removed_file_from_original_snapshot() {
    isolated(
        "gui::workflow_tests::snapshot_comparison_selects_removed_file_from_original_snapshot",
        |root| {
            let mut h = Harness::new(root, egui::vec2(1440., 1200.));
            let before = "a".repeat(64);
            let after = "b".repeat(64);
            fs::write(root.join("snapshots.json"), serde_json::json!([
            {"id": &before, "time":"2026-01-01T12:00:00Z","hostname":"fixture-computer","paths":["/Documents"]},
            {"id": &after, "time":"2026-01-02T12:00:00Z","hostname":"fixture-computer","paths":["/Documents"]}
        ]).to_string()).unwrap();
            fs::write(root.join("diff.json"), format!("{}\n{}\n",
            serde_json::json!({"message_type":"change","path":"/Documents/lost [draft].txt","modifier":"-"}),
            serde_json::json!({"message_type":"statistics","source_snapshot":before,"target_snapshot":after})
        )).unwrap();
            fs::write(root.join("nodes.json"), serde_json::json!({"struct_type":"node","path":"/Documents/lost [draft].txt","type":"file","size":12}).to_string()).unwrap();
            h.click("Backups");
            h.click("Load saved backups");
            h.unlock();
            h.wait_for("fixture-computer");
            h.click("Restore & inspection tools");
            h.click("What changed between backups?");
            h.click("Compare snapshots");
            h.unlock();
            h.wait_for("1 removed");
            // The comparison result can extend below the viewport after opening tools.
            // click() scrolls to the result action just as a user would.
            h.click("Select From snapshot");
            h.unlock();
            h.wait_state(crate::jobs::State::Succeeded);
            let jobs = h.jobs();
            assert!(jobs.iter().any(|j| matches!(&j.task, crate::jobs::Task::CompareSnapshots { before: a, after: b } if a == &before && b == &after)));
            assert!(
                matches!(&jobs.last().unwrap().task, crate::jobs::Task::SnapshotFiles { snapshot, directory } if snapshot == &before && directory == "/Documents")
            );
            assert!(
                !jobs
                    .iter()
                    .any(|j| matches!(j.task, crate::jobs::Task::Restore { .. })),
                "Selecting a version must not start a restore without review"
            );
            assert!(!root.join("backup-args").exists());
        },
    );
}

#[test]
fn overview_capacity_failure_preserves_only_matching_last_known_readings() {
    isolated(
        "gui::workflow_tests::overview_capacity_failure_preserves_only_matching_last_known_readings",
        |root| {
            let mut h = Harness::new(root, egui::vec2(1100., 1000.));
            h.app.navigation.go(Page::Overview);
            h.wait_for("1.00 kB");
            h.app.accept_status(Status {
                checked: history::now(),
                errors: vec!["Capacity: connection timed out".into()],
                ..Default::default()
            });
            let labels = Harness::labels(&h.frame(vec![]));
            assert!(labels.iter().any(|s| s.contains("Last known capacity")));
            assert!(labels.iter().any(|s| s == "1.00 kB"));
            assert!(
                h.app.status.capacity.is_none(),
                "Cached UI values must never become current status data"
            );
            assert!(
                !labels.iter().any(|s| s.contains("status check")),
                "Capacity errors belong in the capacity card"
            );

            h.app.c.quota_remote = "different-provider:".into();
            let labels = Harness::labels(&h.frame(vec![]));
            assert!(
                !labels
                    .iter()
                    .any(|s| s.contains("Last known capacity") || s == "1.00 kB")
            );
            assert!(
                labels
                    .iter()
                    .any(|s| s == "Storage capacity couldn't be checked")
            );
            assert!(!labels.iter().any(|s| s == "Unavailable" || s == "TOTAL"));
            h.app.accept_status(Status {
                checked: history::now(),
                errors: vec![
                    "Capacity: backend doesn't support about".into(),
                    "Mount service: unavailable".into(),
                ],
                ..Default::default()
            });
            let labels = Harness::labels(&h.frame(vec![]));
            assert!(
                labels
                    .iter()
                    .any(|s| s == "Capacity reporting isn't supported")
            );
            assert!(labels.iter().any(|s| s == "1 status check needs attention"));
            assert!(h.jobs().is_empty());
        },
    );
}

#[test]
fn overview_cards_share_height_and_action_baseline_after_text_wrapping() {
    isolated(
        "gui::workflow_tests::overview_cards_share_height_and_action_baseline_after_text_wrapping",
        |root| {
            let mut h = Harness::new(root, egui::vec2(1100., 900.));
            h.app.c.vault_enabled = true;
            for width in [800., 1600.] {
                for backups_enabled in [false, true] {
                    h.app.c.backup_enabled = backups_enabled;
                    let mut rects = [egui::Rect::NOTHING; 2];
                    let output = h.ctx.run(
                        egui::RawInput {
                            screen_rect: Some(egui::Rect::from_min_size(
                                egui::Pos2::ZERO,
                                egui::vec2(width, 1000.),
                            )),
                            ..Default::default()
                        },
                        |ctx| {
                            egui::CentralPanel::default().show(ctx, |ui| {
                                ui.columns(2, |cols| {
                                    rects = h.app.overview_workflow_pair(cols);
                                });
                            });
                        },
                    );
                    assert!((rects[0].top() - rects[1].top()).abs() < 0.1);
                    assert!(
                        (rects[0].bottom() - rects[1].bottom()).abs() < 0.1,
                        "Card bottoms must align: {rects:?}"
                    );
                    assert!((rects[0].width() - rects[1].width()).abs() < 0.1);
                    let action_y = |label: &str| {
                        output
                            .shapes
                            .iter()
                            .find_map(|shape| {
                                if let egui::epaint::Shape::Text(text) = &shape.shape {
                                    (text.galley.text() == label).then_some(text.pos.y)
                                } else {
                                    None
                                }
                            })
                            .expect("Action must be visible")
                    };
                    let backup_label = if backups_enabled {
                        "Browse saved backups"
                    } else {
                        "Set up backups"
                    };
                    assert!((action_y("Browse files") - action_y(backup_label)).abs() < 0.1);
                }
            }
        },
    );
}

#[test]
fn security_cards_explain_check_scope_and_open_specific_details() {
    isolated(
        "gui::workflow_tests::security_cards_explain_check_scope_and_open_specific_details",
        |root| {
            let mut h = Harness::new(root, egui::vec2(1440., 1200.));
            let deadline = Instant::now() + UI_WAIT;
            while h.app.status_refresh.is_some() {
                h.frame(vec![]);
                assert!(Instant::now() < deadline);
                thread::sleep(Duration::from_millis(10));
            }
            h.app.status = Status::default();
            h.click("Connection & security");
            h.wait_for("Not checked");
            h.wait_for("Configuration checks do not verify backup recovery");
            h.app.status.checked = history::now();
            h.app.status.identity_checks = vec![(true, "Fixture identity inspected".into())];
            h.app.status.checks = h.app.status.identity_checks.clone();
            h.wait_for("Passed");
            h.wait_for("Provider access was not confirmed");
            h.click("Connection details");
            assert!(h.app.security_detail == Some(SecuritySection::Connection));
            h.app.status.identity_checks = vec![(false, "Fixture identity needs review".into())];
            h.app.status.checks = h.app.status.identity_checks.clone();
            h.wait_for("Needs attention");
            h.click("Encryption details");
            assert!(h.app.security_detail == Some(SecuritySection::Vault));
            h.click("Backup protection details");
            assert!(h.app.security_detail == Some(SecuritySection::Backups));
            h.click("Check requirements");
            assert!(h.app.security_detail == Some(SecuritySection::Tools));
            h.size = egui::vec2(680., 1000.);
            h.click("Manage storage accounts");
            assert_eq!(h.app.navigation.page(), Page::Providers as usize);
        },
    );
}

#[test]
fn switching_settings_tabs_keeps_clean_and_dirty_navigation_stable() {
    isolated(
        "gui::workflow_tests::switching_settings_tabs_keeps_clean_and_dirty_navigation_stable",
        |root| {
            for size in [egui::vec2(780., 600.), egui::vec2(1440., 1000.)] {
                let mut h = Harness::new(root, size);
                h.app.navigation.preferences(Preferences::General);
                for dirty in [false, true] {
                    if dirty {
                        h.app.settings.binary_units = !h.app.catalog.settings.binary_units;
                    }
                    let mut baseline: Option<f32> = None;
                    for tab in [
                        "General",
                        "Appearance",
                        "Background",
                        "Notifications",
                        "Credentials",
                        "About",
                        "General",
                    ] {
                        h.click(tab);
                        for _ in 0..3 {
                            h.frame(vec![]);
                        }
                        let output = h.frame(vec![]);
                        let labels = Harness::labels(&output);
                        assert!(
                            !labels.iter().any(|label| label == "Preferences saved"),
                            "Clean status must not occupy space merely because a tab contains preferences"
                        );
                        assert_eq!(labels.iter().any(|label| label == "Save settings"), dirty);
                        assert_eq!(
                            labels.iter().any(|label| label == "Unsaved preferences"),
                            dirty
                        );
                        let y = output
                            .shapes
                            .iter()
                            .find_map(|shape| match &shape.shape {
                                egui::epaint::Shape::Text(text)
                                    if text.galley.text() == "General" =>
                                {
                                    Some(text.pos.y)
                                }
                                _ => None,
                            })
                            .expect("Settings tabs visible");
                        if let Some(previous) = baseline {
                            assert!(
                                (y - previous).abs() < 0.1,
                                "Tab {tab} moved navigation from {previous} to {y} at {size:?}, dirty={dirty}"
                            );
                        } else {
                            baseline = Some(y);
                        }
                        assert_eq!(
                            h.app.settings.binary_units != h.app.catalog.settings.binary_units,
                            dirty
                        );
                    }
                }
            }
        },
    );
}

#[test]
fn unsaved_preferences_require_a_decision_before_leaving_settings() {
    isolated(
        "gui::workflow_tests::unsaved_preferences_require_a_decision_before_leaving_settings",
        |root| {
            let mut h = Harness::new(root, egui::vec2(1100., 900.));
            h.app.navigation.preferences(Preferences::General);
            let saved = h.app.catalog.settings.clone();
            h.app.settings.binary_units = !saved.binary_units;
            h.click("Activity");
            h.wait_for("Save your preference changes?");
            assert_eq!(h.app.navigation.page(), Page::Settings as usize);
            h.click("Keep editing");
            assert!(h.app.preference_exit.is_none());
            assert_ne!(h.app.settings, saved);
            h.click("Activity");
            h.wait_for("Save your preference changes?");
            // Choose the dialog's button, not the disabled save strip underneath.
            for _ in 0..3 {
                h.frame(vec![]);
            }
            let output = h.frame(vec![]);
            let position = output
                .shapes
                .iter()
                .rev()
                .find_map(|shape| match &shape.shape {
                    egui::epaint::Shape::Text(text) if text.galley.text() == "Discard changes" => {
                        Some(text.pos + text.galley.size() * 0.5)
                    }
                    _ => None,
                })
                .unwrap();
            for pressed in [true, false] {
                h.frame(vec![
                    egui::Event::PointerMoved(position),
                    egui::Event::PointerButton {
                        pos: position,
                        button: egui::PointerButton::Primary,
                        pressed,
                        modifiers: egui::Modifiers::NONE,
                    },
                ]);
            }
            assert_eq!(h.app.settings, saved);
            assert_eq!(h.app.navigation.page(), Page::Activity as usize);
            h.click("Settings");
            h.app.settings.binary_units = !saved.binary_units;
            h.click("Activity");
            h.wait_for("Save your preference changes?");
            h.click("Save changes");
            let deadline = Instant::now() + UI_WAIT;
            while h.app.navigation.page() != Page::Activity as usize {
                h.frame(vec![]);
                assert!(
                    Instant::now() < deadline,
                    "Save did not complete: {:?}",
                    h.app.error
                );
                thread::sleep(Duration::from_millis(10));
            }
            assert_eq!(h.app.settings, h.app.catalog.settings);
            assert_ne!(h.app.catalog.settings.binary_units, saved.binary_units);
            let persisted = Catalog::load(&h.app.path, h.app.c.clone()).unwrap().0;
            assert_eq!(persisted.settings, h.app.settings);
        },
    );
}

#[test]
fn every_navigation_route_guards_dirty_preferences_and_quit_is_page_independent() {
    isolated(
        "gui::workflow_tests::every_navigation_route_guards_dirty_preferences_and_quit_is_page_independent",
        |root| {
            let mut h = Harness::new(root, egui::vec2(1440., 1000.));
            h.wait_idle();
            h.app.navigation.preferences(Preferences::General);
            h.app.settings.binary_units = !h.app.catalog.settings.binary_units;
            for route in [
                Route::Open("backups".into()),
                Route::Open("jobs".into()),
                Route::Backup(Backup::Plans),
                Route::Page(Page::Security),
                Route::Focus(Focus::Sources),
                Route::Open("add-provider".into()),
                Route::Open("edit-provider".into()),
            ] {
                h.app.navigate(route);
                assert!(h.app.preference_exit.is_some());
                assert_eq!(h.app.navigation.page(), Page::Settings as usize);
                assert!(h.app.editor.is_none());
                h.app.preference_exit = None;
            }
            h.app.navigate(Route::Preferences(Preferences::Appearance));
            assert!(h.app.preference_exit.is_none());
            assert_eq!(
                h.app.navigation.settings(),
                Preferences::Appearance as usize
            );
            // A dirty draft can also exist outside Settings (e.g. keyboard scale reset).
            h.app.navigation.go(Page::Overview);
            h.app.quit = true;
            h.frame(vec![]);
            assert!(!h.app.quit);
            assert!(matches!(h.app.preference_exit, Some(PreferenceExit::Quit)));
            h.app.preference_exit = None;
            h.app.settings = h.app.catalog.settings.clone();
        },
    );
}

#[test]
fn blocked_exclusion_inspection_keeps_navigation_responsive() {
    isolated(
        "gui::workflow_tests::blocked_exclusion_inspection_keeps_navigation_responsive",
        |root| {
            let mut h = Harness::new(root, egui::vec2(1440., 1000.));
            h.wait_idle();
            let (tx, rx) = mpsc::channel();
            let rx = std::sync::Mutex::new(rx);
            h.app.exclude_inspection =
                crate::inspection::Cache::new(Duration::from_secs(60), move |_| {
                    rx.lock().unwrap().recv().unwrap();
                    Ok("fixture-exclusion".to_owned())
                });
            h.app.excludes_loading = true;
            h.app.navigation.go(Page::Exclusions);
            let output = h.frame(vec![]);
            assert!(
                Harness::labels(&output)
                    .iter()
                    .any(|label| label == "Loading exclusions…")
            );
            h.click("Settings");
            h.click("Appearance");
            assert_eq!(
                h.app.navigation.settings(),
                Preferences::Appearance as usize
            );
            assert!(h.app.excludes_loading);
            tx.send(()).unwrap();
            let deadline = Instant::now() + Duration::from_secs(5);
            while h.app.excludes_loading {
                h.frame(vec![]);
                assert!(Instant::now() < deadline);
                thread::sleep(Duration::from_millis(1));
            }
            assert_eq!(h.app.original, "fixture-exclusion");
        },
    );
}

#[test]
fn synced_folders_page_requires_a_reviewed_first_sync_and_reports_failures() {
    isolated(
        "gui::workflow_tests::synced_folders_page_requires_a_reviewed_first_sync_and_reports_failures",
        |root| {
            let notes = root.join("Notes");
            fs::create_dir_all(&notes).unwrap();
            fs::write(notes.join("a.md"), "a").unwrap();
            let profile = Harness::catalog(root).profiles[0].clone();
            let mut pair = crate::sync_pairs::tests::pair(root, "notes", &notes, "Notes");
            pair.name = "Fixture notes".into();
            pair.provider_id = profile.id.clone();
            pair.config = profile.config.clone();
            let path = root.join("state/vaultbox/sync-pairs.json");
            let mut pairs = crate::sync_pairs::Pairs::load(&path).unwrap();
            pairs.items.push(pair);
            pairs.save(&path).unwrap();

            let mut h = Harness::new(root, egui::vec2(1400., 1100.));
            h.wait_idle();
            h.click("Synced folders");
            h.wait_for("Fixture notes");
            h.wait_for("Review the first sync to start syncing this folder.");
            // The fixture rclone refuses listings: the preview reports it and
            // nothing is synced or recorded as established.
            h.click("Preview first sync");
            h.wait_for("Try again");
            assert!(h.app.sync.pairs()[0].needs_first_sync());
            assert!(h.jobs().is_empty(), "sync never uses the backup job queue");
            let status: serde_json::Value = {
                let deadline = Instant::now() + UI_WAIT;
                loop {
                    h.frame(vec![]);
                    if let Ok(text) =
                        fs::read_to_string(root.join("state/vaultbox/sync-status.json"))
                        && let Ok(value) = serde_json::from_str::<serde_json::Value>(&text)
                    {
                        break value;
                    }
                    assert!(Instant::now() < deadline, "status file not written");
                    thread::sleep(Duration::from_millis(10));
                }
            };
            assert_eq!(status["pairs"][0]["state"], "needs_review");
            h.click("Pause");
            h.wait_for("Resume");
            assert!(!h.app.sync.pairs()[0].enabled);
            h.click("Resume");
            h.wait_for("Pause");
        },
    );
}
