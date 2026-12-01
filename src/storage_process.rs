//! Shared launch policy and resource lifetime for storage tools.
//!
//! Bounded jobs, mounts and sign-in sessions choose their own I/O and shutdown
//! policy. They all launch here, so drive pins and credential channels cannot be
//! omitted or dropped while the child still needs them.
use anyhow::{Context, Result, ensure};
use std::{
    fs::File,
    process::{Child as OsChild, ChildStderr, ChildStdout, Command, ExitStatus},
    sync::atomic::{AtomicBool, Ordering},
};

pub struct Child {
    process: OsChild,
    _destination: Option<File>,
    _cloud_key: Option<crate::cloud_store::KeyPipe>,
    password: Option<PasswordChannel>,
}

/// Launch once with the command's selected repository/configuration. Preparation
/// may install a pre-exec drive pin, so callers must build a fresh command for each
/// launch. Tool-specific command builders retain their fail-closed guard metadata.
pub fn spawn(command: &mut Command, cancel: &AtomicBool) -> Result<Child> {
    ensure!(
        !cancel.load(Ordering::Relaxed),
        "Operation cancelled before starting"
    );
    if std::path::Path::new(command.get_program())
        .file_name()
        .is_some_and(|p| p == "restic")
    {
        let args: Vec<_> = command.get_args().collect();
        for pair in args.windows(2) {
            if pair[0] == "-r" || pair[0] == "--repo" {
                vaultbox::repository_location::validate(&pair[1].to_string_lossy())?;
            }
        }
        for arg in &args {
            if let Some(repo) = arg.to_str().and_then(|a| a.strip_prefix("--repo=")) {
                vaultbox::repository_location::validate(repo)?;
            }
        }
    }
    let password = prepare_password(command)?;
    let destination = crate::local_backup::prepare(command, cancel)?;
    let cloud_key = crate::cloud_store::prepare(command, cancel)?;
    crate::transport_security::prepare(command, cancel)?;
    command.env("RCLONE_ALLOW_HTTPS_DOWNGRADE", "false");
    ensure!(
        !cancel.load(Ordering::Relaxed),
        "Operation cancelled before starting"
    );
    let process = command.spawn().with_context(|| {
        format!(
            "Cannot start {}. Check that it is installed and executable.",
            command.get_program().to_string_lossy()
        )
    })?;
    Ok(Child {
        process,
        _destination: destination,
        _cloud_key: cloud_key,
        password,
    })
}

struct PasswordChannel {
    _pipe: crate::cloud_store::KeyPipe,
    secret: zeroize::Zeroizing<String>,
}

fn prepare_password(command: &mut Command) -> Result<Option<PasswordChannel>> {
    if std::path::Path::new(command.get_program())
        .file_name()
        .is_none_or(|p| p != "restic")
    {
        return Ok(None);
    }
    let value = |key: &str| match command.get_envs().find(|(k, _)| *k == key) {
        Some((_, value)) => value.map(std::ffi::OsStr::to_owned),
        None => std::env::var_os(key),
    };
    let explicit = command
        .get_envs()
        .any(|(k, v)| k == "RESTIC_PASSWORD" && v.is_some());
    let guard = value("VAULTBOX_PASSWORD_FILE").map(std::path::PathBuf::from);
    let file = value("RESTIC_PASSWORD_FILE").map(std::path::PathBuf::from);
    let supplied = value("RESTIC_PASSWORD");
    let secret = if explicit {
        supplied
            .map(|s| {
                s.into_string()
                    .map(zeroize::Zeroizing::new)
                    .map_err(|_| anyhow::anyhow!("Backup password must be valid UTF-8"))
            })
            .transpose()?
    } else if let Some(path) = guard.or(file) {
        Some(vaultbox::password_file::read(&path)?)
    } else {
        supplied
            .map(|s| {
                s.into_string()
                    .map(zeroize::Zeroizing::new)
                    .map_err(|_| anyhow::anyhow!("Backup password must be valid UTF-8"))
            })
            .transpose()?
    };
    // RLIMIT_CORE=0 prevents memory dumps, but systemd can still journal the
    // crashing process's environment. Only a descriptor location may cross exec.
    command
        .env_remove("VAULTBOX_PASSWORD_FILE")
        .env_remove("RESTIC_PASSWORD");
    let Some(secret) = secret else {
        return Ok(None);
    };
    ensure!(
        !secret.is_empty() && secret.trim() == secret.as_str(),
        "This backup password starts or ends with whitespace. Restic's private password-command protocol trims that whitespace, so Vaultbox refuses to change your password silently. Use restic directly to add a new repository key with a password without surrounding whitespace, then unlock Vaultbox with that password. Existing backups and keys were not changed."
    );
    let pipe = crate::cloud_store::KeyPipe::new(&secret)?;
    command
        .env_remove("RESTIC_PASSWORD_FILE")
        .env("RESTIC_PASSWORD_COMMAND", pipe.command());
    Ok(Some(PasswordChannel {
        _pipe: pipe,
        secret,
    }))
}

impl Child {
    pub fn diagnostic_secret(&self) -> Option<zeroize::Zeroizing<String>> {
        self.password
            .as_ref()
            .map(|p| zeroize::Zeroizing::new(p.secret.to_string()))
    }
    pub fn id(&self) -> u32 {
        self.process.id()
    }
    pub fn take_stdout(&mut self) -> Option<ChildStdout> {
        self.process.stdout.take()
    }
    pub fn take_stderr(&mut self) -> Option<ChildStderr> {
        self.process.stderr.take()
    }
    pub fn try_wait(&mut self) -> std::io::Result<Option<ExitStatus>> {
        self.process.try_wait()
    }
    pub fn wait(&mut self) -> std::io::Result<ExitStatus> {
        self.process.wait()
    }
    pub fn kill(&mut self) -> std::io::Result<()> {
        self.process.kill()
    }
}
impl Drop for Child {
    fn drop(&mut self) {
        // Adapters normally stop and reap explicitly. On an early error, never
        // leave a child running after destroying its private credential channel.
        if !matches!(self.process.try_wait(), Ok(Some(_))) {
            let _ = self.process.kill();
            let _ = self.process.wait();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{fs, io::Read, os::unix::fs::PermissionsExt, path::PathBuf, process::Stdio};

    #[test]
    #[ignore = "Deliberately crashes a synthetic child to inspect systemd journal metadata"]
    fn crash_metadata_fixture() {
        const MARKER: &str = "VAULTBOX_CRASH_FIXTURE";
        if let Some(pid_file) = std::env::var_os(MARKER) {
            assert!(std::env::var_os("RESTIC_PASSWORD").is_none());
            fs::write(pid_file, std::process::id().to_string()).unwrap();
            unsafe {
                let limit = libc::rlimit {
                    rlim_cur: 0,
                    rlim_max: 0,
                };
                assert_eq!(libc::setrlimit(libc::RLIMIT_CORE, &limit), 0);
                libc::abort();
            }
        }
        let root = tempfile::tempdir().unwrap();
        let helper = root.path().join("restic");
        std::os::unix::fs::symlink(std::env::current_exe().unwrap(), &helper).unwrap();
        let pid = root.path().join("pid");
        let mut command = Command::new(helper);
        command
            .env_clear()
            .env("PATH", "/usr/bin:/bin")
            .env(MARKER, &pid)
            .env("RESTIC_PASSWORD", "SYNTHETIC_FIXED_CHANNEL_AUDIT_ONLY")
            .args([
                "--ignored",
                "--exact",
                "storage_process::tests::crash_metadata_fixture",
            ]);
        assert!(
            crate::process::run(
                &mut command,
                std::time::Duration::from_secs(10),
                &AtomicBool::new(false),
                |_| {}
            )
            .is_err()
        );
        let pid = fs::read_to_string(pid).unwrap().parse::<u32>().unwrap();
        println!("Synthetic child PID: {pid}");
    }

    #[test]
    fn password_channel_is_private_repeatable_and_kept_until_child_exit() {
        let d = tempfile::tempdir().unwrap();
        let helper = d.path().join("restic");
        fs::write(
            &helper,
            r#"#!/bin/sh
[ -z "${RESTIC_PASSWORD+x}" ] || exit 91
[ -z "${RESTIC_PASSWORD_FILE+x}" ] || exit 92
first=$($RESTIC_PASSWORD_COMMAND)
second=$($RESTIC_PASSWORD_COMMAND)
[ "$first" = "$second" ] || exit 93
[ "$first" = "fixture-private-value" ] || exit 94
printf 'channel verified'
"#,
        )
        .unwrap();
        fs::set_permissions(&helper, fs::Permissions::from_mode(0o700)).unwrap();
        let mut command = Command::new(&helper);
        command.env("RESTIC_PASSWORD", "fixture-private-value");
        let output = crate::process::capture(
            &mut command,
            std::time::Duration::from_secs(3),
            &AtomicBool::new(false),
        )
        .unwrap();
        assert_eq!(output.trim(), "channel verified");
        assert!(command.get_envs().all(|(_, v)| {
            v.is_none_or(|v| !v.to_string_lossy().contains("fixture-private-value"))
        }));
        let channel = command
            .get_envs()
            .find(|(k, _)| *k == "RESTIC_PASSWORD_COMMAND")
            .unwrap()
            .1
            .unwrap()
            .to_string_lossy();
        assert!(!std::path::Path::new(channel.strip_prefix("/usr/bin/cat ").unwrap()).exists());
    }

    #[test]
    fn password_channel_never_silently_trims_existing_passwords() {
        for password in [" leading", "trailing\n", ""] {
            let mut command = Command::new("restic");
            command.env("RESTIC_PASSWORD", password);
            assert!(prepare_password(&mut command).is_err());
        }
    }

    #[test]
    fn private_password_is_validated_before_launch_and_redacted_after_reading() {
        let d = tempfile::tempdir().unwrap();
        let file = d.path().join("password");
        fs::write(&file, "private-fixture-secret\n").unwrap();
        let helper = d.path().join("restic");
        fs::write(&helper, "#!/bin/sh\n$RESTIC_PASSWORD_COMMAND >&2\nexit 7\n").unwrap();
        fs::set_permissions(&helper, fs::Permissions::from_mode(0o700)).unwrap();
        let command = || {
            let mut c = Command::new(&helper);
            c.env("VAULTBOX_PASSWORD_FILE", &file);
            c
        };
        fs::set_permissions(&file, fs::Permissions::from_mode(0o644)).unwrap();
        assert!(
            spawn(&mut command(), &AtomicBool::new(false))
                .err()
                .unwrap()
                .to_string()
                .contains("0600")
        );
        fs::set_permissions(&file, fs::Permissions::from_mode(0o600)).unwrap();
        let error = crate::process::run(
            &mut command(),
            std::time::Duration::from_secs(2),
            &AtomicBool::new(false),
            |_| {},
        )
        .unwrap_err()
        .to_string();
        assert!(error.contains("[redacted]"));
        assert!(!error.contains("private-fixture-secret"));
    }
    #[test]
    fn insecure_imported_webdav_never_starts_the_storage_child() {
        let d = tempfile::tempdir().unwrap();
        let config = d.path().join("rclone.conf");
        let marker = d.path().join("started");
        let helper = d.path().join("rclone");
        fs::write(&config,"[dav]\ntype=webdav\nurl=http://example.org/dav\n[wrapped]\ntype=crypt\nremote=dav:files\n").unwrap();
        fs::write(&helper, "#!/bin/sh\ntouch \"$MARKER\"\n").unwrap();
        fs::set_permissions(&helper, fs::Permissions::from_mode(0o700)).unwrap();
        let mut command = Command::new(&helper);
        command
            .args(["lsjson", "wrapped:", "--config"])
            .arg(&config)
            .env("MARKER", &marker);
        assert!(spawn(&mut command, &AtomicBool::new(false)).is_err());
        assert!(!marker.exists());
    }
    #[test]
    fn https_webdav_waits_for_patched_rclone_before_accessing_the_server() {
        let d = tempfile::tempdir().unwrap();
        let config = d.path().join("rclone.conf");
        let marker = d.path().join("started");
        let helper = d.path().join("rclone");
        fs::write(
            &config,
            "[dav]\ntype=webdav\nurl=https://example.invalid/dav\n",
        )
        .unwrap();
        let write_tool = |version: &str| {
            fs::write(&helper,format!("#!/bin/sh\nif [ \"$1\" = version ]; then echo 'rclone v{version}'; else /usr/bin/touch \"$MARKER\"; fi\n")).unwrap();
            fs::set_permissions(&helper, fs::Permissions::from_mode(0o700)).unwrap();
        };
        let command = || {
            let mut c = Command::new(&helper);
            c.args(["lsjson", "dav:", "--config"])
                .arg(&config)
                .env("MARKER", &marker);
            c
        };
        write_tool("1.75.2");
        let error = spawn(&mut command(), &AtomicBool::new(false))
            .err()
            .unwrap();
        assert!(error.to_string().contains("1.76.0"));
        assert!(!marker.exists());
        write_tool("1.76.0");
        let mut child = spawn(&mut command(), &AtomicBool::new(false)).unwrap();
        assert!(child.wait().unwrap().success());
        assert!(marker.exists());
    }
    #[test]
    fn cloud_channel_lives_with_child_and_failed_launches_release_it() {
        const MARKER: &str = "VAULTBOX_STORAGE_LAUNCH_FIXTURE";
        if std::env::var_os(MARKER).is_none() {
            let root = tempfile::tempdir().unwrap();
            let output = Command::new(std::env::current_exe().unwrap())
                .args(["--exact", "storage_process::tests::cloud_channel_lives_with_child_and_failed_launches_release_it"])
                .env_clear().env("HOME", root.path()).env("PATH", "/usr/bin:/bin")
                .env(MARKER, root.path()).output().unwrap();
            assert!(
                output.status.success(),
                "{}",
                String::from_utf8_lossy(&output.stderr)
            );
            return;
        }
        let root = PathBuf::from(std::env::var_os(MARKER).unwrap());
        let cancel = AtomicBool::new(false);
        crate::cloud_store::configure(root.join("credentials"));
        crate::cloud_store::setup("disposable recovery fixture password", false, None, &cancel)
            .unwrap();
        let expected = crate::cloud_store::key(&cancel).unwrap();
        let helper = root.join("rclone");
        fs::write(&helper, "#!/bin/sh\n/usr/bin/touch \"$STARTED\"\nwhile [ ! -f \"$RELEASE\" ]; do /bin/sleep 0.01; done\nexec /bin/sh -c \"$RCLONE_PASSWORD_COMMAND\"\n").unwrap();
        fs::set_permissions(&helper, fs::Permissions::from_mode(0o700)).unwrap();
        let channel = |command: &Command| -> PathBuf {
            command
                .get_envs()
                .find(|(k, _)| *k == "RCLONE_PASSWORD_COMMAND")
                .unwrap()
                .1
                .unwrap()
                .to_str()
                .unwrap()
                .strip_prefix("/usr/bin/cat ")
                .unwrap()
                .into()
        };
        let mut command = Command::new(&helper);
        command
            .env("STARTED", root.join("started"))
            .env("RELEASE", root.join("release"))
            .stdout(Stdio::piped());
        let mut child = spawn(&mut command, &cancel).unwrap();
        let descriptor = channel(&command);
        assert!(descriptor.exists());
        assert!(
            command
                .get_args()
                .all(|v| !v.to_string_lossy().contains(expected.as_str()))
        );
        assert!(
            command
                .get_envs()
                .all(|(_, v)| v.is_none_or(|v| !v.to_string_lossy().contains(expected.as_str())))
        );
        drop(command);
        crate::cloud_store::lock();
        // Existing operations retain their channel; Lock prevents new launches.
        let mut locked = Command::new(&helper);
        locked.env("STARTED", root.join("must-not-start"));
        assert!(spawn(&mut locked, &cancel).is_err());
        assert!(!root.join("must-not-start").exists());
        fs::write(root.join("release"), "").unwrap();
        let mut output = zeroize::Zeroizing::new(String::new());
        child
            .take_stdout()
            .unwrap()
            .read_to_string(&mut output)
            .unwrap();
        assert!(child.wait().unwrap().success());
        assert_eq!(output.trim(), expected.as_str());
        drop(child);
        assert!(!descriptor.exists());

        crate::cloud_store::unlock("disposable recovery fixture password", false, &cancel).unwrap();
        let mut missing = Command::new(root.join("missing/rclone"));
        assert!(spawn(&mut missing, &cancel).is_err());
        assert!(
            !channel(&missing).exists(),
            "Spawn failure must close its credential channel"
        );
        let mut cancelled = Command::new(&helper);
        cancelled.env("STARTED", root.join("must-not-start"));
        assert!(spawn(&mut cancelled, &AtomicBool::new(true)).is_err());
        assert!(!root.join("must-not-start").exists());
    }

    #[test]
    fn dropping_a_live_child_reaps_it_before_releasing_resources() {
        let mut command = Command::new("sleep");
        command.arg("30");
        let child = spawn(&mut command, &AtomicBool::new(false)).unwrap();
        let pid = child.id();
        drop(child);
        assert!(!PathBuf::from(format!("/proc/{pid}")).exists());
    }
}
