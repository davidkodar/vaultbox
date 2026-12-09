use std::{
    fs,
    io::Write,
    os::unix::fs::PermissionsExt,
    process::{Command, Stdio},
};
use vaultbox::Config;

fn cleanup_case(unmount_fails: bool, rewrite_fails: bool, confirm: bool) -> String {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path();
    let bin = home.join("bin");
    fs::create_dir(&bin).unwrap();
    let script = r#"#!/bin/sh
name=${0##*/}
printf '%s %s\n' "$name" "$*" >> "$HOME/calls"
case "$name" in
mountpoint) if test -f "$HOME/mounted"; then exit 0; else exit 32; fi ;;
fusermount) if test "$FAIL_UNMOUNT" = 1; then exit 1; fi; /usr/bin/rm "$HOME/mounted" ;;
restic) case " $* " in *' rewrite '*) if test "$FAIL_REWRITE" = 1; then exit 1; fi ;; esac ;;
esac
"#;
    for tool in ["restic", "mountpoint", "fusermount"] {
        let p = bin.join(tool);
        fs::write(&p, script).unwrap();
        fs::set_permissions(p, fs::Permissions::from_mode(0o700)).unwrap();
    }
    let mut config = Config::defaults(home);
    config.excludes = home.join("excludes");
    config.password_file = Some(home.join("password"));
    fs::write(home.join("password"), "fixture").unwrap();
    fs::set_permissions(home.join("password"), fs::Permissions::from_mode(0o600)).unwrap();
    fs::write(&config.excludes, "target\n").unwrap();
    // A mounted folder always exists; the fake mountpoint reads the marker.
    fs::create_dir_all(&config.backup_mount).unwrap();
    fs::write(home.join("mounted"), "").unwrap();
    let path = home.join("config.toml");
    fs::write(&path, toml::to_string(&config).unwrap()).unwrap();
    let mut child = Command::new(env!("CARGO_BIN_EXE_vaultbox"))
        .arg("--config")
        .arg(path)
        .arg("tui")
        .env("HOME", home)
        .env("XDG_STATE_HOME", home.join("state"))
        .env("PATH", &bin)
        .env("FAIL_UNMOUNT", if unmount_fails { "1" } else { "0" })
        .env("FAIL_REWRITE", if rewrite_fails { "1" } else { "0" })
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(if confirm {
            b"8\nREWRITE AND PRUNE\nq\n"
        } else {
            b"8\nno\nq\n"
        })
        .unwrap();
    let output = child.wait_with_output().unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    fs::read_to_string(home.join("calls")).unwrap_or_default()
}
#[test]
fn unmount_before_rewrite_before_prune() {
    let calls = cleanup_case(false, false, true);
    assert!(calls.find("fusermount").unwrap() < calls.find(" rewrite ").unwrap());
    assert!(calls.find(" rewrite ").unwrap() < calls.find(" prune").unwrap());
    assert!(calls.contains("--forget"));
}
#[test]
fn failed_unmount_blocks_all_cleanup() {
    let calls = cleanup_case(true, false, true);
    assert!(calls.contains("fusermount"));
    assert!(!calls.contains("restic"));
}
#[test]
fn failed_rewrite_blocks_prune() {
    let calls = cleanup_case(false, true, true);
    assert!(calls.contains(" rewrite "));
    assert!(!calls.contains(" prune"));
}
#[test]
fn cleanup_requires_exact_confirmation() {
    assert!(cleanup_case(false, false, false).is_empty());
}
