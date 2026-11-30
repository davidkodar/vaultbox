use anyhow::{Result, ensure};
use std::{
    collections::{HashMap, HashSet},
    fs,
    path::{Path, PathBuf},
    process::Command,
};

#[derive(Clone, Debug)]
pub struct DesktopApp {
    pub id: String,
    pub name: String,
    pub path: PathBuf,
}
pub fn installed() -> Vec<DesktopApp> {
    if crate::sandbox::flatpak() {
        return Vec::new();
    }
    let home = PathBuf::from(std::env::var_os("HOME").unwrap_or_default());
    let mut roots = vec![
        std::env::var_os("XDG_DATA_HOME")
            .map(PathBuf::from)
            .unwrap_or_else(|| home.join(".local/share"))
            .join("applications"),
    ];
    let dirs =
        std::env::var_os("XDG_DATA_DIRS").unwrap_or_else(|| "/usr/local/share:/usr/share".into());
    roots.extend(std::env::split_paths(&dirs).map(|p| p.join("applications")));
    discover(&roots)
}
fn discover(roots: &[PathBuf]) -> Vec<DesktopApp> {
    let mut seen = HashSet::new();
    let mut result = Vec::new();
    for root in roots {
        let Ok(entries) = fs::read_dir(root) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.extension().is_none_or(|e| e != "desktop") {
                continue;
            }
            let Some(id) = path.file_name().and_then(|v| v.to_str()).map(String::from) else {
                continue;
            };
            if !seen.insert(id.clone()) {
                continue;
            }
            let Ok(text) = fs::read_to_string(&path) else {
                continue;
            };
            let mut main = false;
            let mut fields = HashMap::new();
            for line in text.lines() {
                let line = line.trim();
                if line.starts_with('[') {
                    main = line == "[Desktop Entry]";
                } else if main && let Some((k, v)) = line.split_once('=') {
                    fields.insert(k.trim(), v.trim());
                }
            }
            if fields.get("Type") != Some(&"Application")
                || fields.get("Hidden") == Some(&"true")
                || fields.get("NoDisplay") == Some(&"true")
            {
                continue;
            }
            let folders = fields
                .get("MimeType")
                .is_some_and(|v| v.split(';').any(|m| m == "inode/directory"));
            let manager = fields
                .get("Categories")
                .is_some_and(|v| v.split(';').any(|m| m == "FileManager"));
            if (folders || manager)
                && let Some(name) = fields.get("Name")
            {
                result.push(DesktopApp {
                    id,
                    name: (*name).into(),
                    path,
                });
            }
        }
    }
    result.sort_by_key(|a| a.name.to_lowercase());
    result
}
pub fn valid_choice(choice: &str) -> bool {
    matches!(choice, "system" | "nautilus" | "yazi")
        || choice.strip_prefix("desktop:").is_some_and(|id| {
            !id.is_empty()
                && id.ends_with(".desktop")
                && !id.contains('/')
                && !id.contains('\\')
                && !id.chars().any(char::is_control)
        })
}
pub fn command(choice: &str, path: &Path) -> Result<Command> {
    ensure!(
        path.is_absolute(),
        "The folder to open must be an absolute path"
    );
    // xdg-open in the Flatpak runtime uses the desktop portal. Never try to
    // execute a host desktop file or a terminal from inside the sandbox.
    let choice = if crate::sandbox::flatpak() {
        "system"
    } else {
        choice
    };
    let mut cmd = match choice {
        "system" => Command::new("xdg-open"),
        "yazi" => {
            let mut c = Command::new("xdg-terminal-exec");
            c.arg("yazi");
            c
        }
        "nautilus" => {
            let mut c = Command::new("nautilus");
            c.env("GDK_BACKEND", "wayland").env("GSK_RENDERER", "cairo");
            c
        }
        _ => {
            let id = choice.strip_prefix("desktop:").ok_or_else(|| {
                anyhow::anyhow!(
                    "Unknown file manager preference; choose an installed app in Settings"
                )
            })?;
            let app=installed().into_iter().find(|app|app.id==id).ok_or_else(||anyhow::anyhow!("The selected file manager ({id}) is no longer installed. Choose another in Settings."))?;
            let mut c = Command::new("gio");
            c.arg("launch").arg(app.path);
            if id == "org.gnome.Nautilus.desktop" {
                c.env("GDK_BACKEND", "wayland").env("GSK_RENDERER", "cairo");
            }
            c
        }
    };
    cmd.arg(path);
    Ok(cmd)
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn discovers_folder_apps_and_respects_hidden_user_override() {
        let d = tempfile::tempdir().unwrap();
        let user = d.path().join("user");
        let sys = d.path().join("system");
        fs::create_dir(&user).unwrap();
        fs::create_dir(&sys).unwrap();
        fs::write(sys.join("strata.desktop"),"[Desktop Entry]\nType=Application\nName=Strata\nMimeType=inode/directory;\nExec=strata %U\n").unwrap();
        assert_eq!(discover(std::slice::from_ref(&sys))[0].name, "Strata");
        fs::write(
            user.join("strata.desktop"),
            "[Desktop Entry]\nHidden=true\n",
        )
        .unwrap();
        assert!(discover(&[user, sys]).is_empty());
    }
    #[test]
    fn default_uses_folder_association_without_shell() {
        let path = Path::new("/tmp/folder with spaces");
        let c = command("system", path).unwrap();
        assert_eq!(c.get_program(), "xdg-open");
        assert_eq!(c.get_args().collect::<Vec<_>>(), vec![path.as_os_str()]);
        assert!(!valid_choice("desktop:../../evil.desktop"));
        assert!(valid_choice("desktop:io.github.lgse.Strata.desktop"));
    }
}
