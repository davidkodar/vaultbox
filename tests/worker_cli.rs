//! Real worker processes with isolated HOME/runtime and fail-closed fake tools.
use serde_json::{Value, json};
use std::{
    fs,
    io::{Read, Write},
    os::unix::{fs::PermissionsExt, net::UnixStream},
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    time::{Duration, Instant},
};
use vaultbox::Config;

struct ChildGuard(Child);
impl Drop for ChildGuard {
    fn drop(&mut self) {
        if self.0.try_wait().ok().flatten().is_some() {
            return;
        }
        unsafe {
            libc::kill(self.0.id() as i32, libc::SIGTERM);
        }
        let deadline = Instant::now() + Duration::from_secs(3);
        while self.0.try_wait().ok().flatten().is_none() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(20));
        }
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}
struct Fixture {
    dir: tempfile::TempDir,
    config: PathBuf,
}
impl Fixture {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        for name in ["bin", "runtime", "state/vaultbox", "source", "config"] {
            fs::create_dir_all(root.join(name)).unwrap();
        }
        fs::set_permissions(root.join("runtime"), fs::Permissions::from_mode(0o700)).unwrap();
        fs::write(root.join("password"), "fixture-secret\n").unwrap();
        fs::set_permissions(root.join("password"), fs::Permissions::from_mode(0o600)).unwrap();
        fs::write(root.join("excludes"), "").unwrap();
        let mut config = Config::defaults(root);
        config.vault_enabled = false;
        config.name = "Fixture storage".into();
        config.repository = root.join("repository").display().to_string();
        config.password_file = Some(root.join("password"));
        config.excludes = root.join("excludes");
        config.folders = vec![root.join("source")];
        let path = root.join("profile.toml");
        fs::write(&path, toml::to_string(&config).unwrap()).unwrap();
        fs::write(root.join("state/vaultbox/plans.json"), serde_json::to_vec(&json!({"version":1,"items":[{
            "id":"fixture-plan","name":"Daily fixture","provider_id":"provider-1","config":config,"folders":[root.join("source")],
            "interval_hours":24,"enabled":true,"next_due":1,"retention":{"last":5,"daily":7,"weekly":4,"monthly":12}
        }]})).unwrap()).unwrap();
        let restic = r#"#!/bin/sh
case " $* " in
 *" backup "*)
  [ -z "${RESTIC_PASSWORD+x}" ] || exit 92
  [ "$($RESTIC_PASSWORD_COMMAND)" = 'fixture-secret' ] || exit 12
  printf 'run\n' >> "$HOME/runs"
  printf '%s\n' "$@" > "$HOME/arguments"
  echo '{"message_type":"status","bytes_done":50,"total_bytes":100,"files_done":1,"total_files":2,"current_files":["source/file"]}'
  printf 'started' > "$HOME/started"
  n=0
  while [ ! -f "$HOME/finish" ]; do n=$((n+1)); [ "$n" -lt 1500 ] || exit 93; /bin/sleep 0.01; done
  echo '{"message_type":"summary","snapshot_id":"fixture-snapshot","total_files_processed":2,"total_bytes_processed":100}'
  exit 0;;
 *) exit 94;;
esac
"#;
        fs::write(root.join("bin/restic"), restic).unwrap();
        fs::set_permissions(root.join("bin/restic"), fs::Permissions::from_mode(0o700)).unwrap();
        fs::write(
            root.join("bin/secret-tool"),
            "#!/bin/sh\nprintf unexpected > \"$HOME/keyring-used\"\nexit 1\n",
        )
        .unwrap();
        fs::set_permissions(
            root.join("bin/secret-tool"),
            fs::Permissions::from_mode(0o700),
        )
        .unwrap();
        Self { dir, config: path }
    }
    fn root(&self) -> &Path {
        self.dir.path()
    }
    fn command(&self, args: &[&str]) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_vaultbox"));
        command
            .env_clear()
            .env("HOME", self.root())
            .env("PATH", self.root().join("bin"))
            .env("XDG_RUNTIME_DIR", self.root().join("runtime"))
            .env("XDG_STATE_HOME", self.root().join("state"))
            .env("XDG_CONFIG_HOME", self.root().join("config"))
            .env("RESTIC_PASSWORD", "inherited-must-not-win")
            .env("RESTIC_PASSWORD_COMMAND", "must-not-execute")
            .arg("--config")
            .arg(&self.config)
            .args(args);
        command
    }
    fn start(&self) -> ChildGuard {
        ChildGuard(
            self.command(&["worker", "run"])
                .stdout(Stdio::null())
                .stderr(Stdio::from(
                    fs::File::create(self.root().join("worker.log")).unwrap(),
                ))
                .spawn()
                .unwrap(),
        )
    }
    fn status(&self) -> Option<Value> {
        let out = self
            .command(&["worker", "status", "--json"])
            .output()
            .unwrap();
        out.status
            .success()
            .then(|| serde_json::from_slice(&out.stdout).unwrap())
    }
    fn wait(&self, predicate: impl Fn(&Value) -> bool) -> Value {
        let deadline = Instant::now() + Duration::from_secs(8);
        loop {
            if let Some(status) = self.status()
                && predicate(&status)
            {
                return status;
            }
            assert!(
                Instant::now() < deadline,
                "Worker did not reach expected state: {}",
                fs::read_to_string(self.root().join("worker.log")).unwrap_or_default()
            );
            std::thread::sleep(Duration::from_millis(30));
        }
    }
    fn control(&self, command: &str) {
        let out = self.command(&["worker", command]).output().unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
    }
    fn stopped(&self, child: &mut ChildGuard) {
        // The process runner allows eight seconds for graceful cancellation
        // before killing an uncooperative tool; include persistence overhead.
        let deadline = Instant::now() + Duration::from_secs(15);
        loop {
            if let Some(status) = child.0.try_wait().unwrap() {
                assert!(status.success());
                break;
            }
            assert!(
                Instant::now() < deadline,
                "Worker did not stop after the cancellation grace period: {}",
                fs::read_to_string(self.root().join("worker.log")).unwrap_or_default()
            );
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(!self.root().join("runtime/vaultbox-worker.sock").exists());
    }
}

#[test]
fn headless_worker_owns_queue_streams_progress_and_drains_without_duplicate_runs() {
    let fixture = Fixture::new();
    let mut worker = fixture.start();
    let status = fixture
        .wait(|s| s["jobs"][0]["state"] == "Running" && s["jobs"][0]["progress"]["bytes"] == 50);
    assert!(
        !serde_json::to_string(&status)
            .unwrap()
            .contains("fixture-secret")
    );
    assert!(
        !fixture
            .command(&["worker", "run"])
            .output()
            .unwrap()
            .status
            .success()
    );
    // Desktop preparation without a display must leave the live owner intact.
    let mut stream =
        UnixStream::connect(fixture.root().join("runtime/vaultbox-worker.sock")).unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(3)))
        .unwrap();
    let message = serde_json::to_vec(&json!({
        "version":2,"config":fixture.config,"instance":status["instance"],
        "command":"OpenDesktop"
    }))
    .unwrap();
    stream
        .write_all(&(message.len() as u32).to_be_bytes())
        .unwrap();
    stream.write_all(&message).unwrap();
    let mut length = [0; 4];
    stream.read_exact(&mut length).unwrap();
    let mut reply = vec![0; u32::from_be_bytes(length) as usize];
    stream.read_exact(&mut reply).unwrap();
    let reply: Value = serde_json::from_slice(&reply).unwrap();
    assert!(
        reply["error"]
            .as_str()
            .unwrap()
            .contains("Running backups were not stopped")
    );
    fixture.wait(|s| s["jobs"][0]["state"] == "Running");
    // A disconnected/malformed client cannot stop a backup or take its queue lock.
    let mut stream =
        UnixStream::connect(fixture.root().join("runtime/vaultbox-worker.sock")).unwrap();
    stream.write_all(&100u32.to_be_bytes()).unwrap();
    drop(stream);
    fixture.control("pause");
    fixture.wait(|s| s["paused"] == true);
    fixture.control("resume");
    fixture.wait(|s| s["paused"] == false);
    fixture.control("stop");
    fixture.wait(|s| s["stopping"] == true && s["jobs"][0]["state"] == "Running");
    fs::write(fixture.root().join("finish"), "done").unwrap();
    fixture.stopped(&mut worker);
    let journal = fs::read_to_string(fixture.root().join("state/vaultbox/jobs.json")).unwrap();
    assert!(!journal.contains("fixture-secret"));
    let journal: Value = serde_json::from_str(&journal).unwrap();
    assert_eq!(journal["jobs"][0]["state"], "Succeeded");
    assert_eq!(
        fs::read_to_string(fixture.root().join("runs")).unwrap(),
        "run\n"
    );
    assert!(!fixture.root().join("keyring-used").exists());
    // Restart owns the same journal and does not replay the completed run.
    let mut again = fixture.start();
    fixture.wait(|s| s["jobs"][0]["state"] == "Succeeded");
    fixture.control("stop");
    fixture.stopped(&mut again);
    assert_eq!(
        fs::read_to_string(fixture.root().join("runs")).unwrap(),
        "run\n"
    );
}

#[test]
fn insecure_password_file_holds_due_time_and_wrong_instance_cannot_mutate_worker() {
    let fixture = Fixture::new();
    fs::set_permissions(
        fixture.root().join("password"),
        fs::Permissions::from_mode(0o644),
    )
    .unwrap();
    let mut worker = fixture.start();
    fixture.wait(|s| {
        s["plans"][0]["detail"]
            .as_str()
            .is_some_and(|s| s.contains("0600"))
    });
    assert!(!fixture.root().join("started").exists());
    let plans: Value = serde_json::from_slice(
        &fs::read(fixture.root().join("state/vaultbox/plans.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(plans["items"][0]["next_due"], 1);
    let mut stream =
        UnixStream::connect(fixture.root().join("runtime/vaultbox-worker.sock")).unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(2)))
        .unwrap();
    let message = serde_json::to_vec(&json!({"version":2,"config":fixture.config,"instance":"stale-instance","command":{"Pause":true}})).unwrap();
    stream
        .write_all(&(message.len() as u32).to_be_bytes())
        .unwrap();
    stream.write_all(&message).unwrap();
    let mut header = [0; 4];
    stream.read_exact(&mut header).unwrap();
    let mut bytes = vec![0; u32::from_be_bytes(header) as usize];
    stream.read_exact(&mut bytes).unwrap();
    let reply: Value = serde_json::from_slice(&bytes).unwrap();
    assert!(reply["error"].is_string());
    assert_eq!(reply["snapshot"]["paused"], false);
    fixture.control("stop");
    fixture.stopped(&mut worker);
}

#[test]
fn explicit_cancellation_records_result_before_worker_exit() {
    let fixture = Fixture::new();
    let mut worker = fixture.start();
    fixture.wait(|s| s["jobs"][0]["state"] == "Running");
    fixture.control("cancel-and-stop");
    fixture.stopped(&mut worker);
    let journal: Value =
        serde_json::from_slice(&fs::read(fixture.root().join("state/vaultbox/jobs.json")).unwrap())
            .unwrap();
    assert_eq!(journal["jobs"][0]["state"], "Cancelled");
    assert!(journal["jobs"][0]["finished"].is_number());
}

#[test]
fn termination_signal_cancels_and_persists_before_exit() {
    let fixture = Fixture::new();
    let mut worker = fixture.start();
    fixture.wait(|s| s["jobs"][0]["state"] == "Running");
    unsafe {
        libc::kill(worker.0.id() as i32, libc::SIGTERM);
    }
    fixture.stopped(&mut worker);
    let journal: Value =
        serde_json::from_slice(&fs::read(fixture.root().join("state/vaultbox/jobs.json")).unwrap())
            .unwrap();
    assert_eq!(journal["jobs"][0]["state"], "Cancelled");
}

#[test]
fn interrupted_run_is_not_replayed_and_logout_support_is_not_assumed() {
    let fixture = Fixture::new();
    let mut worker = fixture.start();
    // Running is durable before spawn. Observe tool progress before killing the
    // owner so this case exercises an interrupted command, not preflight.
    fixture.wait(|s| s["jobs"][0]["state"] == "Running" && s["jobs"][0]["progress"]["bytes"] == 50);
    // Kill only this fixture's worker. Let the fake storage command exit so it
    // cannot outlive the test. Its result remains unknown to the next owner.
    worker.0.kill().unwrap();
    worker.0.wait().unwrap();
    fs::write(fixture.root().join("finish"), "done").unwrap();
    let mut restarted = fixture.start();
    fixture.wait(|s| {
        s["jobs"][0]["state"] == "Interrupted"
            && s["plans"][0]["detail"]
                .as_str()
                .is_some_and(|s| s.contains("interrupted"))
    });
    assert_eq!(
        fs::read_to_string(fixture.root().join("runs")).unwrap(),
        "run\n"
    );
    fixture.control("stop");
    fixture.stopped(&mut restarted);
}

#[test]
fn sftp_worker_forces_batch_authentication_and_verified_host_keys() {
    let fixture = Fixture::new();
    // Exercise the full escalation path, independent of shell signal timing.
    let tool = fixture.root().join("bin/restic");
    let script =
        fs::read_to_string(&tool)
            .unwrap()
            .replacen("#!/bin/sh\n", "#!/bin/sh\ntrap '' INT\n", 1);
    fs::write(tool, script).unwrap();
    let mut config: Config = toml::from_str(&fs::read_to_string(&fixture.config).unwrap()).unwrap();
    config.repository = "sftp:fixture-host:relative/repository".into();
    fs::write(&fixture.config, toml::to_string(&config).unwrap()).unwrap();
    let path = fixture.root().join("state/vaultbox/plans.json");
    let mut plans: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    plans["items"][0]["config"] = serde_json::to_value(config).unwrap();
    plans["items"][0]["wait_for_network"] = json!(false);
    fs::write(path, serde_json::to_vec(&plans).unwrap()).unwrap();
    let mut worker = fixture.start();
    fixture.wait(|s| s["jobs"][0]["state"] == "Running" && s["jobs"][0]["progress"]["bytes"] == 50);
    let arguments = fs::read_to_string(fixture.root().join("arguments")).unwrap();
    assert!(
        arguments
            .contains("sftp.args=-oBatchMode=yes -oStrictHostKeyChecking=yes -oConnectTimeout=10")
    );
    assert!(!arguments.contains("fixture-secret"));
    assert!(arguments.contains("sftp:fixture-host:relative/repository"));
    fixture.control("cancel-and-stop");
    fixture.stopped(&mut worker);
}

#[test]
fn service_install_is_explicit_preserves_custom_units_and_never_starts_jobs() {
    let fixture = Fixture::new();
    for (name, script) in [
        (
            "systemctl",
            "#!/bin/sh\nprintf '%s\\n' \"$*\" >> \"$HOME/systemctl-calls\"\ncase \"$*\" in *LoadState*) printf 'LoadState=not-found\\nActiveState=inactive\\n';; esac\n",
        ),
        ("loginctl", "#!/bin/sh\nprintf 'yes\\n'\n"),
    ] {
        let path = fixture.root().join("bin").join(name);
        fs::write(&path, script).unwrap();
        fs::set_permissions(path, fs::Permissions::from_mode(0o700)).unwrap();
    }
    let status = fixture
        .command(&["worker", "service", "status"])
        .output()
        .unwrap();
    assert!(
        status.status.success(),
        "{}",
        String::from_utf8_lossy(&status.stderr)
    );
    assert!(String::from_utf8_lossy(&status.stdout).contains("Logout readiness is NOT verified"));
    assert!(!String::from_utf8_lossy(&status.stdout).contains("fixture-secret"));
    let unit = fixture
        .root()
        .join("config/systemd/user/vaultbox-worker.service");
    assert!(!unit.exists());
    let installed = fixture
        .command(&["worker", "service", "install"])
        .output()
        .unwrap();
    assert!(
        installed.status.success(),
        "{}",
        String::from_utf8_lossy(&installed.stderr)
    );
    let text = fs::read_to_string(&unit).unwrap();
    assert!(text.contains("worker run --supervised"));
    assert!(!text.contains("fixture-secret"));
    let calls = fs::read_to_string(fixture.root().join("systemctl-calls")).unwrap();
    assert!(calls.contains(&format!("--user enable {}", unit.display())));
    assert!(text.contains(&format!(
        "XDG_STATE_HOME={}",
        fixture.root().join("state").display()
    )));
    assert!(!calls.contains(" start ") && !calls.contains("--now"));
    assert!(!fixture.root().join("runs").exists());
    fs::write(&unit, "# user customized\n").unwrap();
    assert!(
        !fixture
            .command(&["worker", "service", "install"])
            .output()
            .unwrap()
            .status
            .success()
    );
    assert_eq!(fs::read_to_string(&unit).unwrap(), "# user customized\n");
    fs::remove_file(unit).unwrap();
    // Missing credentials cannot enable an unattended service for an enabled plan.
    fs::remove_file(fixture.root().join("password")).unwrap();
    assert!(
        !fixture
            .command(&["worker", "service", "install"])
            .output()
            .unwrap()
            .status
            .success()
    );
    assert!(!fixture.root().join("keyring-used").exists());
}

#[test]
fn supervised_worker_keeps_execution_ownership_when_desktop_is_requested() {
    let fixture = Fixture::new();
    let mut child = ChildGuard(
        fixture
            .command(&["worker", "run", "--supervised"])
            .env("WAYLAND_DISPLAY", "fake-display-must-not-be-opened")
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap(),
    );
    let status = fixture.wait(|s| s["jobs"][0]["state"] == "Running");
    let mut stream =
        UnixStream::connect(fixture.root().join("runtime/vaultbox-worker.sock")).unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(3)))
        .unwrap();
    let message = serde_json::to_vec(&json!({"version":2,"config":fixture.config,"instance":status["instance"],"command":"OpenDesktop"})).unwrap();
    stream
        .write_all(&(message.len() as u32).to_be_bytes())
        .unwrap();
    stream.write_all(&message).unwrap();
    let mut length = [0; 4];
    stream.read_exact(&mut length).unwrap();
    let mut reply = vec![0; u32::from_be_bytes(length) as usize];
    stream.read_exact(&mut reply).unwrap();
    let reply: Value = serde_json::from_slice(&reply).unwrap();
    assert!(
        reply["error"]
            .as_str()
            .unwrap()
            .contains("Service-managed worker")
    );
    assert_eq!(
        fixture.wait(|s| s["jobs"][0]["state"] == "Running")["instance"],
        status["instance"]
    );
    fixture.control("stop");
    fs::write(fixture.root().join("finish"), "").unwrap();
    fixture.stopped(&mut child);
    assert_eq!(
        fs::read_to_string(fixture.root().join("runs")).unwrap(),
        "run\n"
    );
}

#[test]
fn trusted_backup_hooks_gate_backup_and_report_saved_snapshot_on_post_failure() {
    for (phase, before_exit, backup_exit, after_exit) in [
        ("before", 5, 0, 0),
        ("backup", 0, 3, 0),
        ("after", 0, 0, 6),
        ("success", 0, 0, 0),
    ] {
        let fixture = Fixture::new();
        let before = fixture.root().join("before.sh");
        let after = fixture.root().join("after.sh");
        fs::write(&before, format!("test -z \"${{RESTIC_PASSWORD+x}}\" || exit 77\nprintf before > \"$HOME/before-ran\"\necho script-secret-output\nexit {before_exit}\n")).unwrap();
        fs::write(&after, format!("printf after > \"$HOME/after-ran\"\necho script-secret-output >&2\nexit {after_exit}\n")).unwrap();
        let path = fixture.root().join("state/vaultbox/plans.json");
        let mut plans: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        plans["items"][0]["hooks"] = json!({"before":before,"after":after,"timeout_seconds":2});
        if phase != "success" {
            plans["items"][0]["automatic_retention"] =
                json!({"policy":plans["items"][0]["retention"],"prune":true});
        }
        fs::write(path, serde_json::to_vec(&plans).unwrap()).unwrap();
        let review = fixture
            .command(&["hooks", "review", "fixture-plan"])
            .output()
            .unwrap();
        assert!(
            review.status.success(),
            "{}",
            String::from_utf8_lossy(&review.stderr)
        );
        let review: Value = serde_json::from_slice(&review.stdout).unwrap();
        assert_eq!(review["trusted"], false);
        if phase == "before" {
            let mut held = fixture.start();
            fixture.wait(|s| {
                s["plans"][0]["detail"]
                    .as_str()
                    .is_some_and(|d| d.contains("scripts"))
            });
            assert!(!fixture.root().join("before-ran").exists());
            assert!(!fixture.root().join("runs").exists());
            fixture.control("stop");
            fixture.stopped(&mut held);
        }
        let approval = fixture
            .command(&[
                "hooks",
                "trust",
                "fixture-plan",
                review["digest"].as_str().unwrap(),
            ])
            .output()
            .unwrap();
        assert!(
            approval.status.success(),
            "{}",
            String::from_utf8_lossy(&approval.stderr)
        );
        let restic_path = fixture.root().join("bin/restic");
        let restic = fs::read_to_string(&restic_path)
            .unwrap()
            .replace("exit 0;;", &format!("exit {backup_exit};;"))
            .replace("fixture-snapshot", &"a".repeat(64));
        fs::write(restic_path, restic).unwrap();
        fs::write(fixture.root().join("finish"), "").unwrap();
        let mut child = fixture.start();
        let expected = if phase == "success" {
            "Succeeded"
        } else {
            "Failed"
        };
        let status = fixture.wait(|s| s["jobs"][0]["state"] == expected);
        assert!(
            !serde_json::to_string(&status)
                .unwrap()
                .contains("script-secret-output")
        );
        assert_eq!(fixture.root().join("runs").exists(), phase != "before");
        assert_eq!(
            fixture.root().join("after-ran").exists(),
            phase == "after" || phase == "success"
        );
        if phase == "after" {
            assert!(
                status["jobs"][0]["detail"]
                    .as_str()
                    .unwrap()
                    .contains("Backup was saved")
            );
            assert!(
                status["jobs"][0]["detail"]
                    .as_str()
                    .unwrap()
                    .contains(&"a".repeat(64))
            );
        }
        assert_eq!(
            status["jobs"].as_array().unwrap().len(),
            1,
            "No retention may follow failed hooks"
        );
        fixture.control("stop");
        fixture.stopped(&mut child);
        assert!(!fixture.root().join("keyring-used").exists());
    }
}

#[test]
fn scheduled_backup_runs_authorized_retention_with_real_restic() {
    let fixture = Fixture::new();
    let restic = std::env::var_os("PATH")
        .into_iter()
        .flat_map(|path| std::env::split_paths(&path).collect::<Vec<_>>())
        .map(|path| path.join("restic"))
        .find(|path| path.is_file())
        .expect("real restic is required for worker retention coverage");
    fs::remove_file(fixture.root().join("bin/restic")).unwrap();
    std::os::unix::fs::symlink(&restic, fixture.root().join("bin/restic")).unwrap();
    let source = fixture.root().join("source/file.txt");
    fs::write(&source, "first version").unwrap();
    let run_restic = |args: &[&str]| {
        let output = Command::new(&restic)
            .env_clear()
            .env("HOME", fixture.root())
            .arg("-r")
            .arg(fixture.root().join("repository"))
            .arg("--password-file")
            .arg(fixture.root().join("password"))
            .args(args)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        output.stdout
    };
    run_restic(&["init"]);
    let folder = fixture.root().join("source");
    run_restic(&[
        "backup",
        "--tag",
        "vaultbox-plan-fixture-plan",
        folder.to_str().unwrap(),
    ]);
    run_restic(&["backup", "--tag", "external", folder.to_str().unwrap()]);
    fs::write(&source, "second version").unwrap();
    let path = fixture.root().join("state/vaultbox/plans.json");
    let mut plans: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    let policy = json!({"last":1,"daily":0,"weekly":0,"monthly":0});
    plans["items"][0]["retention"] = policy.clone();
    plans["items"][0]["automatic_retention"] = json!({"policy":policy,"prune":true});
    fs::write(&path, serde_json::to_vec(&plans).unwrap()).unwrap();
    let mut worker = fixture.start();
    fixture.wait(|s| {
        let jobs = s["jobs"].as_array().unwrap();
        jobs.len() == 2 && jobs.iter().all(|job| job["state"] == "Succeeded")
    });
    fixture.control("stop");
    fixture.stopped(&mut worker);
    let snapshots: Value = serde_json::from_slice(&run_restic(&["snapshots", "--json"])).unwrap();
    let snapshots = snapshots.as_array().unwrap();
    assert_eq!(snapshots.len(), 2);
    assert!(snapshots.iter().any(|s| s["tags"] == json!(["external"])));
    run_restic(&["check", "--read-data"]);
}
