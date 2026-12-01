//! XDG desktop-session autostart; never edits compositor startup configuration.
use anyhow::{Context, Result, ensure};
use std::{
    fs,
    io::Write,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
};
#[derive(Clone)]
pub struct Setup {
    pub path: PathBuf,
    pub executable: PathBuf,
    pub config: PathBuf,
}
impl Setup {
    /// A missing host integration must not prevent the desktop from opening.
    pub fn available(config: PathBuf) -> Result<Option<Self>> {
        if vaultbox::sandbox::flatpak() {
            Ok(None)
        } else {
            Self::for_user(config).map(Some)
        }
    }
    pub fn for_user(config: PathBuf) -> Result<Self> {
        vaultbox::sandbox::require_native(vaultbox::sandbox::STARTUP)?;
        let home = PathBuf::from(std::env::var_os("HOME").context("HOME is unset")?);
        let config_home = std::env::var_os("XDG_CONFIG_HOME")
            .map(PathBuf::from)
            .unwrap_or_else(|| home.join(".config"));
        let installed = home.join(".local/bin/vaultbox");
        let executable = if installed.is_file() {
            installed
        } else {
            std::env::current_exe()?
        };
        let config = if config.is_absolute() {
            config
        } else {
            std::env::current_dir()?.join(config)
        };
        Ok(Self {
            path: config_home.join("autostart/vaultbox-background.desktop"),
            executable,
            config,
        })
    }
    pub fn render(&self, enabled: bool) -> Result<String> {
        ensure!(
            self.executable.is_absolute() && self.config.is_absolute(),
            "Startup paths must be absolute"
        );
        ensure!(
            !self.executable.to_string_lossy().contains('%'),
            "Login startup requires an executable path without percent signs"
        );
        ensure!(
            !self.executable.to_string_lossy().contains('='),
            "Desktop startup executable paths cannot contain ="
        );
        Ok(format!(
            "[Desktop Entry]\nType=Application\nName=Vaultbox Background\nComment=Run scheduled backups and keep Vaultbox available in the tray\nExec={} --config {} background\nIcon=vaultbox\nTerminal=false\nHidden={}\nX-Vaultbox-Managed=1\n",
            quote(&self.executable)?,
            quote(&self.config)?,
            !enabled
        ))
    }
    pub fn read(&self) -> Result<Option<String>> {
        match fs::symlink_metadata(&self.path) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(e.into()),
            Ok(m) => {
                ensure!(
                    m.is_file() && !m.file_type().is_symlink(),
                    "Login startup entry is not a regular file; it was not changed"
                );
                ensure!(m.len() < 16384, "Login startup entry is unexpectedly large");
            }
        }
        Ok(Some(fs::read_to_string(&self.path)?))
    }
    pub fn inspect(&self) -> Result<(bool, Option<String>)> {
        let text = self.read()?;
        let enabled = match &text {
            None => false,
            Some(text) if *text == self.render(true)? => true,
            Some(text) if *text == self.render(false)? => false,
            Some(_) => anyhow::bail!(
                "The login startup entry is customized or belongs to another Vaultbox configuration. It has not been changed: {}",
                self.path.display()
            ),
        };
        Ok((enabled, text))
    }
    pub fn apply(&self, enabled: bool, expected: Option<&str>) -> Result<()> {
        vaultbox::sandbox::require_native(vaultbox::sandbox::STARTUP)?;
        let (_, current) = self.inspect()?;
        ensure!(
            current.as_deref() == expected,
            "Login startup was changed outside Vaultbox. Refresh its status before trying again"
        );
        if enabled {
            let config_home = self
                .path
                .parent()
                .and_then(Path::parent)
                .context("Startup configuration directory is missing")?;
            crate::worker_service::check_desktop_startup(config_home)?;
            let m = fs::metadata(&self.executable)
                .context("Install Vaultbox before enabling login startup")?;
            ensure!(
                m.is_file() && m.permissions().mode() & 0o111 != 0,
                "Startup executable is not executable"
            );
        }
        let parent = self
            .path
            .parent()
            .context("Startup entry has no parent directory")?;
        fs::create_dir_all(parent)?;
        let mut temp = tempfile::NamedTempFile::new_in(parent)?;
        temp.as_file()
            .set_permissions(fs::Permissions::from_mode(0o600))?;
        temp.write_all(self.render(enabled)?.as_bytes())?;
        temp.as_file().sync_all()?;
        ensure!(
            self.read()?.as_deref() == expected,
            "Startup entry changed while it was being saved"
        );
        temp.persist(&self.path)?;
        fs::File::open(parent)?.sync_all()?;
        Ok(())
    }
}
fn quote(path: &Path) -> Result<String> {
    let text = path.to_str().context("Startup paths must be valid UTF-8")?;
    ensure!(
        !text.chars().any(char::is_control),
        "Startup paths cannot contain control characters"
    );
    // First quote the Exec argument, then escape backslashes for the desktop-entry string layer.
    let escaped = text
        .chars()
        .flat_map(|c| match c {
            '%' => vec!['%', '%'],
            '"' | '`' | '$' | '\\' => vec!['\\', c],
            _ => vec![c],
        })
        .collect::<String>();
    Ok(format!("\"{}\"", escaped.replace('\\', "\\\\")))
}
#[cfg(test)]
mod tests {
    use super::*;
    fn fixture(d: &Path) -> Setup {
        let executable = d.join("vaultbox");
        fs::write(&executable, "fixture").unwrap();
        fs::set_permissions(&executable, fs::Permissions::from_mode(0o700)).unwrap();
        Setup {
            path: d.join("autostart/vaultbox-background.desktop"),
            executable,
            config: d.join("profile with spaces.toml"),
        }
    }
    #[test]
    fn enable_disable_preserves_other_entries_and_detects_conflicts() {
        let d = tempfile::tempdir().unwrap();
        let s = fixture(d.path());
        s.apply(true, None).unwrap();
        let (enabled, revision) = s.inspect().unwrap();
        assert!(enabled);
        let other = d.path().join("autostart/other.desktop");
        fs::write(&other, "keep").unwrap();
        assert!(s.apply(false, None).is_err());
        s.apply(false, revision.as_deref()).unwrap();
        assert!(!s.inspect().unwrap().0);
        assert_eq!(fs::read_to_string(other).unwrap(), "keep");
        fs::write(&s.path, "custom").unwrap();
        assert!(s.apply(true, Some("custom")).is_err());
        assert_eq!(fs::read_to_string(&s.path).unwrap(), "custom");
    }
    #[test]
    fn rejects_symlink_and_escapes_exec_arguments() {
        let d = tempfile::tempdir().unwrap();
        let s = fixture(d.path());
        fs::create_dir_all(s.path.parent().unwrap()).unwrap();
        std::os::unix::fs::symlink(&s.executable, &s.path).unwrap();
        assert!(s.apply(true, None).is_err());
        assert_eq!(quote(Path::new("/a b/$x%y")).unwrap(), "\"/a b/\\\\$x%%y\"");
        assert!(quote(Path::new("/bad\npath")).is_err());
    }
    #[test]
    fn desktop_launcher_preserves_literal_paths() {
        let d = tempfile::tempdir().unwrap();
        let executable = d.path().join("fixture $literal\\name");
        let output = d.path().join("received");
        let done = d.path().join("done");
        fs::write(
            &executable,
            format!(
                "#!/bin/sh\nset -e\n: > '{0}'\nsleep 0.1\nprintf '%s\\n' \"$@\" > '{0}'\n: > '{1}'\n",
                output.display(),
                done.display()
            ),
        )
        .unwrap();
        fs::set_permissions(&executable, fs::Permissions::from_mode(0o700)).unwrap();
        let setup = Setup {
            path: d.path().join("entry.desktop"),
            executable,
            config: d.path().join("profile $literal% with spaces.toml"),
        };
        setup.apply(true, None).unwrap();
        let status = std::process::Command::new("gio")
            .arg("launch")
            .arg(&setup.path)
            .status()
            .unwrap();
        assert!(status.success());
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
        // gio launches asynchronously; an existing output file can still be empty.
        while !done.exists() && std::time::Instant::now() < deadline {
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        assert!(done.exists(), "desktop launcher fixture did not finish");
        assert_eq!(
            fs::read_to_string(output).unwrap(),
            format!("--config\n{}\nbackground\n", setup.config.display())
        );
    }
}
