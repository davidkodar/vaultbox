//! Executable/version checks, with bounded execution and no installation side effects.
use crate::process;
use std::{
    path::{Path, PathBuf},
    process::Command,
    sync::atomic::{AtomicBool, Ordering},
    time::Duration,
};
use vaultbox::{CapacitySource, Config};
struct Tool {
    name: &'static str,
    arg: &'static str,
    purpose: &'static str,
}
fn probe(program: &Path, arg: &str, cancel: &AtomicBool) -> anyhow::Result<String> {
    let output = process::run(
        Command::new(program).arg(arg),
        Duration::from_secs(3),
        cancel,
        |_| {},
    )?;
    let line = output
        .lines()
        .find(|line| !line.trim().is_empty())
        .ok_or_else(|| anyhow::anyhow!("Tool returned no version information"))?;
    Ok(line.chars().filter(|c| !c.is_control()).take(300).collect())
}
fn supported_restic(version: &str) -> bool {
    let Some(version) = version
        .strip_prefix("restic ")
        .and_then(|s| s.split_whitespace().next())
    else {
        return false;
    };
    let parts: Vec<_> = version.split('.').map(str::parse::<u32>).collect();
    match parts.as_slice() {
        [Ok(major), Ok(minor), Ok(patch)] => (*major, *minor, *patch) >= (0, 17, 1),
        _ => false,
    }
}
pub(crate) fn supported_rclone(text: &str) -> bool {
    let Some(version) = text
        .strip_prefix("rclone v")
        .and_then(|v| v.split_whitespace().next())
    else {
        return false;
    };
    let parts: Vec<_> = version.split('.').map(str::parse::<u32>).collect();
    matches!(parts.as_slice(), [Ok(a), Ok(b), Ok(c)] if (*a,*b,*c) >= (1,76,0))
}
pub(crate) fn require_rclone_security(program: &Path, cancel: &AtomicBool) -> anyhow::Result<()> {
    let version = probe(program, "version", cancel)?;
    anyhow::ensure!(
        supported_rclone(&version),
        "This connection requires rclone 1.76.0 or newer to meet Vaultbox's reviewed transport-security baseline. Update rclone using your distribution's supported package source, then retry. Existing jobs and mounts were not stopped."
    );
    Ok(())
}
fn locate(name: &str) -> PathBuf {
    // Keep the same PATH resolution semantics as the commands used by operations.
    use std::os::unix::fs::PermissionsExt;
    std::env::var_os("PATH")
        .and_then(|path| {
            std::env::split_paths(&path)
                .map(|d| d.join(name))
                .find(|p| {
                    std::fs::metadata(p)
                        .is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
                })
        })
        .unwrap_or_else(|| PathBuf::from(name))
}
pub fn inspect(config: &Config, cancel: &AtomicBool) -> Vec<(bool, String)> {
    let mut tools = vec![Tool {
        name: "rclone",
        arg: "version",
        purpose: "Provider access, file transfers and encrypted drives",
    }];
    if config.destination_drive.is_some() {
        tools.clear();
        tools.push(Tool {
            name: "findmnt",
            arg: "--version",
            purpose: "Local destination drive identity",
        });
    }
    if config.backup_enabled {
        tools.extend([
            Tool {
                name: "restic",
                arg: "version",
                purpose: "Backups, restores and repository checks",
            },
            Tool {
                name: "fusermount",
                arg: "--version",
                purpose: "FUSE 2 snapshot-browser unmounts",
            },
        ]);
    }
    if config.capacity_source == CapacitySource::Ssh
        || (config.backup_enabled && config.repository.starts_with("sftp:"))
    {
        tools.push(Tool {
            name: "ssh",
            arg: "-V",
            purpose: "SSH quota and SFTP repository access",
        });
    }
    if config.vault_enabled || config.backup_enabled {
        tools.push(Tool {
            name: "mountpoint",
            arg: "--version",
            purpose: "Mount-state detection",
        });
    }
    if config.vault_enabled {
        tools.push(Tool {
            name: "systemctl",
            arg: "--version",
            purpose: "User mount-service management",
        });
    }
    if vaultbox::sandbox::flatpak() {
        tools.retain(|tool| !matches!(tool.name, "fusermount" | "fusermount3" | "systemctl"));
    }
    tools.into_iter().map(|tool|{
        if cancel.load(Ordering::Relaxed) {return(false,format!("{}: check cancelled",tool.name));}
        let path=locate(tool.name);
        match probe(&path,tool.arg,cancel) {
            Ok(version) if tool.name == "rclone" && !supported_rclone(&version) => (false,format!("{version}: security updates are required. Vaultbox's reviewed baseline is rclone 1.76.0 or newer (redirect and RC fixes). Update through your distribution; if it backports fixes, verify the listed advisories with its maintainer. Existing jobs are not stopped.")),
            Ok(version) if tool.name == "restic" && !supported_restic(&version) => (false,format!("{version}: Vaultbox requires restic 0.17.1 or newer for explicit authentication errors and supported backup/restore commands.")),
            Ok(version)=>(true,format!("{}\n{}\nExecutable: {}\n{}",tool.name,version,path.display(),tool.purpose)),
            Err(error)=>(false,format!("{}: unavailable or version check failed\n{}\n{error:#}\nInstall or repair this tool with your distribution's package manager, then refresh.",tool.name,tool.purpose)),
        }
    }).collect()
}
#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;
    #[test]
    fn rclone_security_baseline_rejects_old_unknown_and_prerelease_versions() {
        for text in ["rclone v1.75.2", "unknown", "rclone v1.76.0-beta.1"] {
            assert!(!supported_rclone(text));
        }
        for text in ["rclone v1.76.0", "rclone v1.77.1", "rclone v2.0.0"] {
            assert!(supported_rclone(text));
        }
    }
    #[test]
    fn probes_execution_and_stderr_not_just_file_presence() {
        let d = tempfile::tempdir().unwrap();
        let path = d.path().join("fixture");
        let cancel = AtomicBool::new(false);
        std::fs::write(&path, "#!/bin/sh\nprintf 'fixture 1.2\\n' >&2\n").unwrap();
        assert!(probe(&path, "--version", &cancel).is_err());
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o700)).unwrap();
        assert_eq!(probe(&path, "--version", &cancel).unwrap(), "fixture 1.2");
        std::fs::write(&path, "#!/bin/sh\necho broken >&2\nexit 7\n").unwrap();
        assert!(
            probe(&path, "--version", &cancel)
                .unwrap_err()
                .to_string()
                .contains("broken")
        );
        std::fs::write(&path, "#!/bin/sh\nexit 0\n").unwrap();
        assert!(probe(&path, "--version", &cancel).is_err());
        cancel.store(true, Ordering::Relaxed);
        assert!(probe(&path, "--version", &cancel).is_err());
    }
}
