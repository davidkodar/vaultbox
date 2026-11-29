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
}

/// Launch once with the command's selected repository/configuration. Preparation
/// may install a pre-exec drive pin, so callers must build a fresh command for each
/// launch. Tool-specific command builders retain their fail-closed guard metadata.
pub fn spawn(command: &mut Command, cancel: &AtomicBool) -> Result<Child> {
    ensure!(
        !cancel.load(Ordering::Relaxed),
        "Operation cancelled before starting"
    );
    prepare_password(command)?;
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
    })
}

fn prepare_password(command: &mut Command) -> Result<()> {
    if std::path::Path::new(command.get_program())
        .file_name()
        .is_none_or(|p| p != "restic")
    {
        return Ok(());
    }
    let guard = command
        .get_envs()
        .find(|(k, _)| *k == "VAULTBOX_PASSWORD_FILE")
        .and_then(|(_, v)| v)
        .map(std::path::PathBuf::from);
    let explicit_password = command
        .get_envs()
        .any(|(k, v)| k == "RESTIC_PASSWORD" && v.is_some());
    if explicit_password {
        command.env_remove("VAULTBOX_PASSWORD_FILE");
        return Ok(());
    }
    let inherited = match command
        .get_envs()
        .find(|(k, _)| *k == "RESTIC_PASSWORD_FILE")
    {
        Some((_, v)) => v.map(std::path::PathBuf::from),
        None => std::env::var_os("RESTIC_PASSWORD_FILE").map(std::path::PathBuf::from),
    };
    if let Some(path) = guard.or(inherited) {
        let secret = vaultbox::password_file::read(&path)?;
        command
            .env_remove("VAULTBOX_PASSWORD_FILE")
            .env_remove("RESTIC_PASSWORD_FILE")
            .env_remove("RESTIC_PASSWORD_COMMAND")
            .env("RESTIC_PASSWORD", secret.as_str());
    }
    Ok(())
}

impl Child {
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
    fn private_password_is_validated_before_launch_and_redacted_after_reading() {
        let d = tempfile::tempdir().unwrap();
        let file = d.path().join("password");
        fs::write(&file, "private-fixture-secret\n").unwrap();
        let helper = d.path().join("restic");
        fs::write(
            &helper,
            "#!/bin/sh\necho \"$RESTIC_PASSWORD\" >&2\nexit 7\n",
        )
        .unwrap();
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
