//! Explicit local trust for bounded, pinned shell scripts. This is not a sandbox.
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    fs,
    io::{Read, Write},
    os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt},
    path::{Path, PathBuf},
    process::Command,
    sync::atomic::{AtomicBool, Ordering},
    time::Duration,
};

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct Hooks {
    pub before: Option<PathBuf>,
    pub after: Option<PathBuf>,
    pub timeout_seconds: u64,
}
impl Default for Hooks {
    fn default() -> Self {
        Self {
            before: None,
            after: None,
            timeout_seconds: 60,
        }
    }
}
impl Hooks {
    pub fn enabled(&self) -> bool {
        self.before.is_some() || self.after.is_some()
    }
    pub fn validate(&self) -> Result<()> {
        ensure!(
            (1..=3600).contains(&self.timeout_seconds),
            "Hook timeout must be between 1 and 3600 seconds"
        );
        for path in self.before.iter().chain(&self.after) {
            ensure!(
                path.is_absolute()
                    && path
                        .to_str()
                        .is_some_and(|s| !s.chars().any(char::is_control)),
                "Hook paths must be absolute UTF-8 paths without control characters"
            );
        }
        Ok(())
    }
}
#[derive(Clone, Serialize, Deserialize, PartialEq)]
pub struct Request {
    pub tag: String,
    pub config: vaultbox::Config,
    pub hooks: Hooks,
}
impl Request {
    pub fn from_plan(plan: &crate::plans::Plan) -> Self {
        Self {
            tag: plan.tag(),
            config: plan.config.clone(),
            hooks: plan.hooks.clone(),
        }
    }
}
#[derive(Clone, Serialize)]
pub struct Review {
    pub digest: String,
    pub trusted: bool,
}
fn root() -> Result<PathBuf> {
    let home = PathBuf::from(std::env::var_os("HOME").context("HOME is unset")?);
    Ok(crate::terminal::jobs_path(&home).with_file_name("hook-trust"))
}
fn read_script(path: &Path) -> Result<Vec<u8>> {
    let file = fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
        .context("Cannot read hook: select a regular script, not a symbolic link")?;
    let meta = file.metadata()?;
    ensure!(
        meta.is_file() && meta.uid() == unsafe { libc::geteuid() } && meta.mode() & 0o022 == 0,
        "Hook must be a regular file owned by you and not writable by group or others"
    );
    ensure!(meta.len() <= 65536, "Hook script exceeds 64 KiB");
    let mut bytes = vec![];
    file.take(65537).read_to_end(&mut bytes)?;
    ensure!(
        bytes.len() <= 65536 && !bytes.contains(&0),
        "Hook must be a text shell script of at most 64 KiB"
    );
    std::str::from_utf8(&bytes).context("Hook script must be UTF-8")?;
    Ok(bytes)
}
struct Pinned {
    before: Option<Vec<u8>>,
    after: Option<Vec<u8>>,
    digest: String,
}
fn inspect(request: &Request) -> Result<Pinned> {
    request.hooks.validate()?;
    ensure!(
        request.tag.starts_with("vaultbox-plan-")
            && request.tag.len() > 13
            && request
                .tag
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-'),
        "Hooks require a saved backup plan"
    );
    let before = request
        .hooks
        .before
        .as_deref()
        .map(read_script)
        .transpose()?;
    let after = request
        .hooks
        .after
        .as_deref()
        .map(read_script)
        .transpose()?;
    let mut hash = Sha256::new();
    // Versioned serialization frames both scripts; trust is not part of plan JSON.
    hash.update(b"vaultbox-hooks-v1");
    hash.update(serde_json::to_vec(&(request, &before, &after))?);
    Ok(Pinned {
        before,
        after,
        digest: format!("{:x}", hash.finalize()),
    })
}
fn trusted(root: &Path, digest: &str) -> bool {
    let read = || -> Result<bool> {
        let file = fs::OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(root.join(digest))?;
        let meta = file.metadata()?;
        ensure!(
            meta.is_file()
                && meta.uid() == unsafe { libc::geteuid() }
                && meta.mode() & 0o077 == 0
                && meta.len() < 64,
            "Unsafe trust receipt"
        );
        let mut text = String::new();
        file.take(64).read_to_string(&mut text)?;
        Ok(text == "locally-approved-v1\n")
    };
    read().unwrap_or(false)
}
pub fn review(request: &Request) -> Result<Review> {
    let pinned = inspect(request)?;
    Ok(Review {
        trusted: trusted(&root()?, &pinned.digest),
        digest: pinned.digest,
    })
}
fn authorize_at(root: &Path, request: &Request, expected: &str) -> Result<Review> {
    let pinned = inspect(request)?;
    ensure!(
        pinned.digest == expected,
        "Hook settings or script contents changed. Review them again before authorizing"
    );
    fs::create_dir_all(root)?;
    let mut temp = tempfile::NamedTempFile::new_in(root)?;
    temp.as_file()
        .set_permissions(fs::Permissions::from_mode(0o600))?;
    temp.write_all(b"locally-approved-v1\n")?;
    temp.as_file().sync_all()?;
    temp.persist(root.join(&pinned.digest))?;
    fs::File::open(root)?.sync_all()?;
    Ok(Review {
        digest: pinned.digest,
        trusted: true,
    })
}
pub fn authorize(request: &Request, expected: &str) -> Result<Review> {
    vaultbox::sandbox::require_native("Backup hooks are unavailable in Flatpak")?;
    authorize_at(&root()?, request, expected)
}
pub struct Prepared {
    pinned: Pinned,
    root: PathBuf,
    timeout: Duration,
}
impl Prepared {
    pub fn new(request: &Request) -> Result<Self> {
        Self::at(request, root()?)
    }
    fn at(request: &Request, root: PathBuf) -> Result<Self> {
        vaultbox::sandbox::require_native("Backup hooks are unavailable in Flatpak")?;
        let pinned = inspect(request)?;
        ensure!(
            trusted(&root, &pinned.digest),
            "Backup hooks are not locally authorized, or their scripts/settings changed. Review them in Edit plan; no hook or backup was started"
        );
        Ok(Self {
            pinned,
            root,
            timeout: Duration::from_secs(request.hooks.timeout_seconds),
        })
    }
    pub fn run(&self, before: bool, cancel: &AtomicBool) -> Result<()> {
        let Some(script) = (if before {
            &self.pinned.before
        } else {
            &self.pinned.after
        }) else {
            return Ok(());
        };
        ensure!(
            trusted(&self.root, &self.pinned.digest),
            "Local hook authorization was removed; execution stopped"
        );
        ensure!(
            !cancel.load(Ordering::Relaxed),
            "Hook cancelled before starting"
        );
        let mut file = tempfile::NamedTempFile::new()?;
        file.as_file()
            .set_permissions(fs::Permissions::from_mode(0o600))?;
        file.write_all(script)?;
        file.flush()?;
        let home = PathBuf::from(std::env::var_os("HOME").context("HOME is unset")?);
        let mut command = Command::new("/bin/sh");
        command
            .arg("--")
            .arg(std::path::absolute(file.path())?)
            .env_clear()
            .env("HOME", &home)
            .env("PATH", "/usr/bin:/bin")
            .env("LANG", "C.UTF-8")
            .env(
                "VAULTBOX_HOOK_PHASE",
                if before { "before" } else { "after" },
            )
            .current_dir(home);
        crate::process::run(&mut command, self.timeout, cancel, |_| {}).map(|_| ()).map_err(|error| {
            // Never propagate script output: it may contain database secrets.
            if cancel.load(Ordering::Relaxed) { anyhow::anyhow!("Hook cancelled; script output is not retained") }
            else if let Some(failure) = error.downcast_ref::<crate::process::Failure>() { anyhow::anyhow!("Hook failed (exit code {:?}); script output is not retained", failure.code) }
            else { anyhow::anyhow!("Hook did not complete (timeout, launch or I/O failure); script output is not retained") }
        })
    }
}

/// CLI approval is an explicit local action, never a side effect of loading plans.
pub fn cli(home: &Path, args: &[String]) -> Result<()> {
    ensure!(
        args.len() == 2 || args.len() == 3,
        "Usage: hooks review PLAN_ID | hooks trust PLAN_ID FINGERPRINT"
    );
    let plans =
        crate::plans::Plans::load(&crate::terminal::jobs_path(home).with_file_name("plans.json"))?;
    let plan = plans
        .items
        .iter()
        .find(|p| p.id == args[1])
        .context("Backup plan not found")?;
    ensure!(plan.hooks.enabled(), "This plan has no backup hooks");
    let request = Request::from_plan(plan);
    let result = match args[0].as_str() {
        "review" if args.len() == 2 => review(&request)?,
        "trust" if args.len() == 3 => authorize(&request, &args[2])?,
        _ => anyhow::bail!("Usage: hooks review PLAN_ID | hooks trust PLAN_ID FINGERPRINT"),
    };
    println!("{}", serde_json::to_string_pretty(&result)?);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    fn fixture(root: &Path, script: &str) -> Request {
        let path = root.join("hook.sh");
        fs::write(&path, script).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
        Request {
            tag: "vaultbox-plan-fixture".into(),
            config: vaultbox::Config::defaults(root),
            hooks: Hooks {
                before: Some(path),
                after: None,
                timeout_seconds: 1,
            },
        }
    }
    #[test]
    fn backup_hooks_require_local_content_bound_trust_and_execute_pinned_bytes() {
        let d = tempfile::tempdir().unwrap();
        let output = d.path().join("output");
        let request = fixture(
            d.path(),
            &format!(
                "printf approved > '{}'\nenv > '{}.env'\n",
                output.display(),
                output.display()
            ),
        );
        let trust = d.path().join("trust");
        assert!(Prepared::at(&request, trust.clone()).is_err());
        let digest = inspect(&request).unwrap().digest;
        authorize_at(&trust, &request, &digest).unwrap();
        let prepared = Prepared::at(&request, trust.clone()).unwrap();
        fs::write(request.hooks.before.as_ref().unwrap(), "exit 42\n").unwrap();
        assert!(Prepared::at(&request, trust.clone()).is_err());
        assert!(authorize_at(&trust, &request, &digest).is_err());
        prepared.run(true, &AtomicBool::new(false)).unwrap();
        assert_eq!(fs::read_to_string(&output).unwrap(), "approved");
        for line in fs::read_to_string(output.with_extension("env"))
            .unwrap()
            .lines()
        {
            let key = line.split('=').next().unwrap();
            if key == "RCLONE_ALLOW_HTTPS_DOWNGRADE" {
                assert_eq!(line, "RCLONE_ALLOW_HTTPS_DOWNGRADE=false");
            }
            assert!(
                [
                    "HOME",
                    "PATH",
                    "LANG",
                    "VAULTBOX_HOOK_PHASE",
                    "PWD",
                    "SHLVL",
                    "_",
                    "RCLONE_ALLOW_HTTPS_DOWNGRADE"
                ]
                .contains(&key),
                "Unexpected inherited environment key {key}"
            );
        }
        fs::remove_file(trust.join(digest)).unwrap();
        assert!(prepared.run(true, &AtomicBool::new(false)).is_err());
    }
    #[test]
    fn backup_hooks_reject_symlinks_writable_scripts_and_changed_scope() {
        let d = tempfile::tempdir().unwrap();
        let mut request = fixture(d.path(), "exit 0\n");
        let trust = d.path().join("trust");
        let digest = inspect(&request).unwrap().digest;
        authorize_at(&trust, &request, &digest).unwrap();
        request.tag = "vaultbox-plan-imported".into();
        assert!(Prepared::at(&request, trust).is_err());
        let path = request.hooks.before.as_ref().unwrap();
        fs::set_permissions(path, fs::Permissions::from_mode(0o666)).unwrap();
        assert!(inspect(&request).is_err());
        fs::remove_file(path).unwrap();
        std::os::unix::fs::symlink("/etc/passwd", path).unwrap();
        assert!(inspect(&request).is_err());
    }
    #[test]
    fn backup_hooks_bound_runtime_and_suppress_output_in_errors() {
        let d = tempfile::tempdir().unwrap();
        let trust = d.path().join("trust");
        for script in ["echo secret-test-value >&2; exit 9\n", "sleep 30\n"] {
            let request = fixture(d.path(), script);
            let digest = inspect(&request).unwrap().digest;
            authorize_at(&trust, &request, &digest).unwrap();
            let prepared = Prepared::at(&request, trust.clone()).unwrap();
            let start = std::time::Instant::now();
            let error = prepared.run(true, &AtomicBool::new(false)).unwrap_err();
            assert!(!format!("{error:#}").contains("secret-test-value"));
            assert!(start.elapsed() < Duration::from_secs(8));
            assert!(prepared.run(true, &AtomicBool::new(true)).is_err());
        }
    }
}
