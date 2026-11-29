use std::{fs, os::unix::fs::PermissionsExt, process::Command};
use vaultbox::{CapacitySource, Config};
#[test]
fn status_exit_code_matches_failed_tool_checks_even_when_quota_succeeds() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let bin = root.join("bin");
    fs::create_dir(&bin).unwrap();
    let tool = bin.join("rclone");
    let fixture = |version_body: &str| {
        fs::write(&tool,format!("#!/bin/sh\ncase \"$1\" in\nabout) echo '{{\"total\":1000,\"used\":100,\"free\":900}}'; echo 'NOTICE: shared client warning' >&2;;\nversion) {version_body};;\n*) exit 2;;\nesac\n")).unwrap();
        fs::set_permissions(&tool, fs::Permissions::from_mode(0o700)).unwrap();
    };
    let mut config = Config::defaults(root);
    config.vault_enabled = false;
    config.backup_enabled = false;
    config.capacity_source = CapacitySource::Rclone;
    config.quota_remote = "fixture:".into();
    let path = root.join("config.toml");
    fs::write(&path, toml::to_string(&config).unwrap()).unwrap();
    let run = || {
        Command::new(env!("CARGO_BIN_EXE_vaultbox"))
            .env_clear()
            .env("HOME", root)
            .env("XDG_STATE_HOME", root.join("state"))
            .env("PATH", &bin)
            .args(["--config"])
            .arg(&path)
            .args(["status", "--json"])
            .output()
            .unwrap()
    };
    fixture("echo 'version probe failed' >&2; exit 7");
    let failed = run();
    assert!(!failed.status.success());
    let report: serde_json::Value = serde_json::from_slice(&failed.stdout).unwrap();
    assert_eq!(report["healthy"], false);
    assert_eq!(report["capacity_bytes"]["free"], 900);
    assert_eq!(report["errors"].as_array().unwrap().len(), 0);
    assert_eq!(report["failed_checks"].as_array().unwrap().len(), 1);
    fixture("echo 'rclone v1.75.2'");
    let outdated = run();
    assert!(!outdated.status.success());
    let report: serde_json::Value = serde_json::from_slice(&outdated.stdout).unwrap();
    assert_eq!(report["healthy"], false);
    assert!(String::from_utf8_lossy(&outdated.stdout).contains("1.76.0"));
    fixture("echo 'rclone v1.76.0'");
    let lock = fs::File::open(root).unwrap();
    lock.try_lock().unwrap();
    let passed = run();
    assert!(
        passed.status.success(),
        "{}",
        String::from_utf8_lossy(&passed.stderr)
    );
    let report: serde_json::Value = serde_json::from_slice(&passed.stdout).unwrap();
    assert_eq!(report["healthy"], true);
    assert_eq!(report["schema_version"], 1);
}

#[test]
fn version_identifies_build_without_loading_configuration_or_tools() {
    let temp = tempfile::tempdir().unwrap();
    for flag in ["--version", "-V"] {
        let output = Command::new(env!("CARGO_BIN_EXE_vaultbox"))
            .env_clear()
            .env("HOME", temp.path())
            .env("PATH", "/nonexistent")
            .arg(flag)
            .output()
            .unwrap();
        assert!(output.status.success());
        assert!(output.stderr.is_empty());
        let text = String::from_utf8(output.stdout).unwrap();
        assert!(text.starts_with(concat!("vaultbox ", env!("CARGO_PKG_VERSION"), " (")));
        assert!(text.contains("; "));
        assert_eq!(std::fs::read_dir(temp.path()).unwrap().count(), 0);
    }
}
