//! Translate recorded paths into explicit per-component proposals, never commands.
use super::*;
use crate::computer_recovery::Inventory;
#[derive(Clone)]
pub struct Candidate {
    pub label: String,
    pub source: PathBuf,
    pub destination: PathBuf,
    pub caution: String,
    pub firefox: bool,
}
pub struct Catalog {
    pub inventory: Inventory,
    pub candidates: Vec<Candidate>,
    pub notices: Vec<String>,
    pub compatible_os: bool,
}
pub fn inventories(staging: &Path, cancel: &AtomicBool) -> Result<Vec<PathBuf>> {
    let root = Dir::absolute(staging)?;
    let mut pending = vec![(PathBuf::new(), root, 0)];
    let mut found = vec![];
    let mut visited = 0;
    while let Some((path, dir, depth)) = pending.pop() {
        cancelled(cancel)?;
        visited += 1;
        ensure!(
            visited <= 10_000,
            "Too many folders to search automatically. Enter the restored inventory.json path"
        );
        if depth > 24 {
            continue;
        }
        for leaf in dir.list()? {
            if leaf == Path::new("inventory.json")
                && path
                    .file_name()
                    .is_some_and(|p| p.to_string_lossy().starts_with("computer-"))
            {
                found.push(staging.join(&path).join(&leaf));
            } else if let Ok(child) = dir.child(&leaf, false) {
                pending.push((path.join(leaf), child, depth + 1));
            }
        }
    }
    Ok(found)
}
fn read_inventory(path: &Path) -> Result<Inventory> {
    let parent = Dir::absolute(path.parent().context("Missing inventory parent")?)?;
    let mut bytes = vec![];
    parent
        .file(
            Path::new(path.file_name().context("Missing inventory filename")?),
            false,
        )?
        .take(2 * 1024 * 1024 + 1)
        .read_to_end(&mut bytes)?;
    ensure!(bytes.len() <= 2 * 1024 * 1024, "Inventory is too large");
    let inventory: Inventory = serde_json::from_slice(&bytes)?;
    ensure!(
        inventory.format_version == 1 && inventory.original_home.is_absolute(),
        "Unsupported recovery inventory"
    );
    ensure!(
        inventory.sources.len() <= 1000,
        "Too many recorded source folders"
    );
    Ok(inventory)
}
fn os_value(text: &str, key: &str) -> String {
    text.lines()
        .find_map(|line| {
            line.strip_prefix(&format!("{key}="))
                .map(|s| s.trim_matches('"').trim_matches('\'').to_owned())
        })
        .unwrap_or_default()
}
pub fn load(
    staging: &Path,
    inventory_path: &Path,
    current_os: &str,
    home: &Path,
    cancel: &AtomicBool,
) -> Result<Catalog> {
    ensure!(
        inventory_path.starts_with(staging),
        "Inventory must be inside the verified restore folder"
    );
    let inventory = read_inventory(inventory_path)?;
    let mut candidates = vec![];
    let mut notices = inventory.notes.clone();
    let old_id = os_value(&inventory.os_release, "ID");
    let old_version = os_value(&inventory.os_release, "VERSION_ID");
    let compatible_os = !old_id.is_empty()
        && old_id == os_value(current_os, "ID")
        && old_version == os_value(current_os, "VERSION_ID");
    if !compatible_os {
        notices.push("The recorded OS/version differs or is unknown. Review compatibility before applying settings; no automatic configuration migration is performed.".into());
    }
    let current_config = std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .unwrap_or_else(|| home.join(".config"));
    let current_data = std::env::var_os("XDG_DATA_HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .unwrap_or_else(|| home.join(".local/share"));
    let old_config = staging
        .join(inventory.original_home.strip_prefix("/")?)
        .join(".config");
    let old_text = (|| -> Result<String> {
        let dir = Dir::absolute(&old_config)?;
        let mut text = String::new();
        dir.file(Path::new("user-dirs.dirs"), false)?
            .take(65537)
            .read_to_string(&mut text)?;
        ensure!(text.len() <= 65536, "Folder mapping is too large");
        Ok(text)
    })()
    .unwrap_or_default();
    let old_personal =
        crate::user_directories::configured_locations_text(&inventory.original_home, &old_text);
    let current_personal = crate::user_directories::configured_locations(home, &current_config);
    for original in &inventory.sources {
        cancelled(cancel)?;
        let Ok(rel) = original.strip_prefix(&inventory.original_home) else {
            notices.push(format!("External source needs a manual destination: {}. Its staged files remain available.", original.display()));
            continue;
        };
        if rel.as_os_str().is_empty() {
            notices.push("A whole home folder cannot be applied as one component; choose individual staged folders.".into());
            continue;
        }
        relative(rel)?;
        let staged = staging.join(original.strip_prefix("/")?);
        let Ok(dir) = Dir::absolute(&staged) else {
            notices.push(format!(
                "Not present as a regular restored folder: {}",
                original.display()
            ));
            continue;
        };
        let mapped = if rel == Path::new(".config") {
            current_config.strip_prefix(home).ok().map(PathBuf::from)
        } else if rel == Path::new(".local/share") {
            current_data.strip_prefix(home).ok().map(PathBuf::from)
        } else if let Some((key, _)) = old_personal.iter().find(|(_, path)| *path == original) {
            current_personal
                .get(key)
                .and_then(|p| p.strip_prefix(home).ok())
                .map(PathBuf::from)
        } else {
            Some(rel.to_path_buf())
        };
        let Some(mapped) = mapped.filter(|p| !p.as_os_str().is_empty()) else {
            notices.push(format!("{} maps outside this home or is disabled. Its files remain staged; choose a manual destination outside this assistant.", original.display()));
            continue;
        };
        if [
            Path::new(".config"),
            Path::new(".local/share"),
            Path::new(".var/app"),
        ]
        .contains(&rel)
        {
            for child in dir.list()? {
                let dest = mapped.join(&child);
                if dest.starts_with(".config/vaultbox") || dest.starts_with(".local/share/vaultbox")
                {
                    continue;
                }
                let firefox = dest.to_string_lossy().contains("org.mozilla.firefox");
                if firefox {
                    add_firefox(
                        &staged.join(child).join(".mozilla/firefox"),
                        &mut candidates,
                    )?;
                    continue;
                }
                candidates.push(Candidate { label: child.display().to_string(), source: staged.join(&child), destination: if dir.child(&child, false).is_ok() { dest.clone() } else { mapped.clone() }, caution: if dest.to_string_lossy().contains("keyring") { "Sensitive credential store: keep its original password. Close the session/keyring service before replacement; prefer a separate login session.".into() } else { "App or desktop settings: close the affected app. Review versions, paths, autostart entries and hardware-specific settings.".into() }, firefox: false });
            }
        } else if rel.file_name().is_some_and(|name| name == ".mozilla") {
            add_firefox(&staged.join("firefox"), &mut candidates)?;
        } else {
            candidates.push(Candidate { label: rel.display().to_string(), source: staged, destination: mapped, caution: if rel.starts_with(".ssh") || rel.starts_with(".gnupg") { "Private identities: review carefully and keep key passphrases. This does not recover hardware-held private keys.".into() } else { "Files are mapped from the old home into your current home. Check renamed/localized folders and edit the destination if needed.".into() }, firefox: false });
        }
    }
    let shell = inventory_path.parent().unwrap().join("shell-files");
    if let Ok(dir) = Dir::absolute(&shell) {
        for leaf in dir.list()? {
            if [
                ".bashrc",
                ".bash_profile",
                ".profile",
                ".zshrc",
                ".zprofile",
                ".gitconfig",
            ]
            .iter()
            .any(|n| leaf == Path::new(n))
            {
                candidates.push(Candidate { label: format!("Shell / Git: {}", leaf.display()), source: shell.join(leaf), destination: ".".into(), caution: "Shell startup files can execute commands. Review trusted contents and machine-specific paths before replacing a current file.".into(), firefox: false });
            }
        }
    }
    candidates.sort_by(|a, b| a.label.cmp(&b.label));
    candidates.dedup_by(|a, b| a.source == b.source && a.destination == b.destination);
    ensure!(
        !candidates.is_empty(),
        "No supported components were found. Restore the kit and its selected source folders together first"
    );
    Ok(Catalog {
        inventory,
        candidates,
        notices,
        compatible_os,
    })
}
fn add_firefox(root: &Path, candidates: &mut Vec<Candidate>) -> Result<()> {
    let Ok(dir) = Dir::absolute(root) else {
        return Ok(());
    };
    for leaf in dir.list()? {
        if let Ok(profile) = dir.child(&leaf, false)
            && profile.file(Path::new("prefs.js"), false).is_ok()
        {
            candidates.push(Candidate { label: format!("Firefox profile: {}", leaf.display()), source: root.join(&leaf), destination: PathBuf::from(".mozilla/firefox").join(format!("vaultbox-recovered-{}", crate::jobs::id())), caution: "Recover into a NEW Firefox profile; your current profile and defaults stay intact. Close Firefox first. The original Primary Password may still be required. Review Sync before signing in.".into(), firefox: true });
        }
    }
    Ok(())
}
/// Only names from supported inventory commands; never executable text or URLs.
pub fn package_proposals(inventory: &Inventory, current_os: &str) -> Vec<(String, String)> {
    if os_value(&inventory.os_release, "ID") != os_value(current_os, "ID")
        || os_value(current_os, "ID").is_empty()
    {
        return vec![];
    }
    let foreign: std::collections::BTreeSet<_> = inventory
        .packages
        .iter()
        .filter(|p| p.tool == "pacman -Qqm")
        .flat_map(|p| p.output.lines())
        .collect();
    let mut result = vec![];
    for list in &inventory.packages {
        let manager = if list.tool == "pacman -Qqe" {
            "pacman"
        } else if list.tool == "apt-mark showmanual" {
            "apt-get"
        } else if list.tool.starts_with("rpm -qa --qf ") {
            "dnf"
        } else {
            continue;
        };
        for line in list.output.lines() {
            let Some(package) = line.split_whitespace().next() else {
                continue;
            };
            if valid_package(package) && !foreign.contains(package) {
                result.push((manager.into(), package.into()));
            }
        }
    }
    result.sort();
    result.dedup();
    result
}
fn valid_package(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 200
        && value.as_bytes()[0].is_ascii_alphanumeric()
        && !value.ends_with(['-', '+'])
        && value
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || b"-+._:".contains(&c))
}
pub fn install_command(manager: &str, package: &str) -> Result<Vec<String>> {
    ensure!(valid_package(package), "Invalid package name");
    let args: &[&str] = match manager {
        "pacman" => &["sudo", "pacman", "-S", "--needed", "--"],
        "apt-get" => &["sudo", "apt-get", "--no-remove", "install", "--"],
        "dnf" => &["sudo", "dnf", "install", "--"],
        _ => bail!("Unsupported package manager"),
    };
    Ok(args
        .iter()
        .map(|s| s.to_string())
        .chain(std::iter::once(package.into()))
        .collect())
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn catalog_maps_personal_folders_isolates_firefox_and_rejects_untrusted_inventories() {
        let temp = tempfile::tempdir().unwrap();
        let staging = temp.path().join("staging");
        let home = temp.path().join("home");
        let old = staging.join("home/previous");
        let kit = old.join("computer-demo");
        for dir in [
            old.join("Documents"),
            old.join(".mozilla/firefox/old-profile"),
            kit.join("shell-files"),
            home.clone(),
        ] {
            fs::create_dir_all(dir).unwrap();
        }
        fs::write(
            old.join(".mozilla/firefox/old-profile/prefs.js"),
            "// profile",
        )
        .unwrap();
        fs::write(kit.join("shell-files/.bashrc"), "# recovered").unwrap();
        let inventory = serde_json::json!({"format_version":1,"created":0,"original_home":"/home/previous","os_release":"ID=arch","desktop":"Hyprland","omarchy_detected":true,"sources":["/home/previous/Documents","/home/previous/.mozilla","/mnt/external"],"extra_excludes":[],"configured_excludes":"","shell_configuration":true,"packages":[],"notes":[]});
        let path = kit.join("inventory.json");
        fs::write(&path, serde_json::to_vec(&inventory).unwrap()).unwrap();
        let cancel = AtomicBool::new(false);
        let found = load(&staging, &path, "ID=fedora", &home, &cancel).unwrap();
        assert!(!found.compatible_os);
        assert!(found.notices.iter().any(|n| n.contains("External source")));
        let firefox = found.candidates.iter().find(|c| c.firefox).unwrap();
        assert!(firefox.destination.starts_with(".mozilla/firefox"));
        assert!(
            firefox
                .destination
                .file_name()
                .unwrap()
                .to_string_lossy()
                .starts_with("vaultbox-recovered-")
        );
        assert!(!home.join(&firefox.destination).exists());
        assert!(
            found
                .candidates
                .iter()
                .any(|c| c.label.contains(".bashrc") && c.destination == Path::new("."))
        );
        assert!(inventories(&staging, &cancel).unwrap().contains(&path));
        fs::remove_file(&path).unwrap();
        let outside = temp.path().join("outside.json");
        fs::write(&outside, serde_json::to_vec(&inventory).unwrap()).unwrap();
        std::os::unix::fs::symlink(&outside, &path).unwrap();
        assert!(load(&staging, &path, "ID=arch", &home, &cancel).is_err());
        assert!(load(&staging, &outside, "ID=arch", &home, &cancel).is_err());
    }
    #[test]
    fn package_commands_cannot_be_interpreted_as_shell_or_removal_options() {
        for package in [
            "--noconfirm",
            "file:///tmp/bad",
            "x;touch /tmp/bad",
            "firefox-",
            "$(bad)",
            "../bad",
            "x=1",
        ] {
            assert!(install_command("apt-get", package).is_err());
        }
        assert_eq!(
            install_command("pacman", "firefox").unwrap(),
            vec!["sudo", "pacman", "-S", "--needed", "--", "firefox"]
        );
        assert!(install_command("sh", "firefox").is_err());
    }
}
