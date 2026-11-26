//! Read desktop folder locations as data, never as a shell script.
use std::{
    collections::HashMap,
    fs,
    io::Read,
    path::{Path, PathBuf},
};

#[derive(Default)]
pub struct Discovery {
    pub personal: Vec<PathBuf>,
    pub downloads: Vec<PathBuf>,
    pub notes: Vec<String>,
}

const LIMIT: u64 = 64 * 1024;

fn read_config(path: &Path) -> std::io::Result<String> {
    // Reject special files before opening; cap both allocation and reads.
    if !fs::metadata(path)?.is_file() {
        return Err(std::io::Error::other("not a regular file"));
    }
    let mut text = String::new();
    fs::File::open(path)?
        .take(LIMIT + 1)
        .read_to_string(&mut text)?;
    if text.len() as u64 > LIMIT {
        return Err(std::io::Error::other("larger than 64 KiB"));
    }
    Ok(text)
}

/// Accept the quoted literal syntax emitted by xdg-user-dirs, plus $HOME.
/// Unsupported shell syntax is rejected, not evaluated or silently replaced.
fn literal_path(value: &str, home: &Path) -> Option<PathBuf> {
    let mut rest = value.trim().strip_prefix('"')?;
    let mut base = None;
    for prefix in ["$HOME", "${HOME}"] {
        if let Some(suffix) = rest.strip_prefix(prefix)
            && (suffix.starts_with('/') || suffix.starts_with('"'))
        {
            base = Some(home);
            rest = suffix;
            break;
        }
    }
    let mut chars = rest.char_indices();
    let mut decoded = String::new();
    let mut closed = false;
    while let Some((index, ch)) = chars.next() {
        match ch {
            '"' => {
                let tail = rest[index + 1..].trim();
                if !tail.is_empty() && !tail.starts_with('#') {
                    return None;
                }
                closed = true;
                break;
            }
            '\\' => {
                let (_, escaped) = chars.next()?;
                if !matches!(escaped, '\\' | '"' | '$' | '`') {
                    return None;
                }
                decoded.push(escaped);
            }
            '$' | '`' => return None,
            c if c.is_control() => return None,
            c => decoded.push(c),
        }
    }
    if !closed || decoded.split('/').any(|part| matches!(part, "." | "..")) {
        return None;
    }
    let path = match base {
        Some(home) => home.join(decoded.trim_start_matches('/')),
        None => PathBuf::from(decoded),
    };
    path.is_absolute().then_some(path)
}

pub fn discover(home: &Path, config_home: &Path) -> Discovery {
    let mut result = Discovery::default();
    let path = config_home.join("user-dirs.dirs");
    let text = match read_config(&path) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(error) => {
            result.notes.push(format!("Cannot read {} ({error}). Only existing conventional personal folders are suggested; review custom locations in Backup settings.", path.display()));
            String::new()
        }
    };
    let mut values = HashMap::new();
    for line in text
        .lines()
        .map(str::trim)
        .filter(|line| !line.starts_with('#'))
    {
        if let Some((key, value)) = line.split_once('=') {
            values.insert(key.trim(), value.trim());
        }
    }
    for (key, fallback, downloads) in [
        ("XDG_DOCUMENTS_DIR", "Documents", false),
        ("XDG_PICTURES_DIR", "Pictures", false),
        ("XDG_MUSIC_DIR", "Music", false),
        ("XDG_VIDEOS_DIR", "Videos", false),
        ("XDG_DESKTOP_DIR", "Desktop", false),
        ("XDG_DOWNLOAD_DIR", "Downloads", true),
    ] {
        let configured = values.get(key);
        let folder = match configured {
            Some(value) => match literal_path(value, home) {
                Some(path) => path,
                None => {
                    result.notes.push(format!("{fallback} folder has an unsupported location. It was not selected. Add its actual folder in Backup settings."));
                    continue;
                }
            },
            None => home.join(fallback),
        };
        // XDG uses HOME to disable a folder. Never widen a category to HOME or /.
        if home.starts_with(&folder) {
            if configured.is_some() {
                result.notes.push(format!("{fallback} folder points to the home folder or its parent and was not selected. Choose specific folders in Backup settings."));
            }
            continue;
        }
        if !folder.is_dir() {
            if configured.is_some() {
                result.notes.push(format!("{fallback} folder: {} is missing or unavailable and was not selected. Connect its drive or choose its actual folder before backing up.", folder.display()));
            }
            continue;
        }
        if !folder.starts_with(home) {
            result.notes.push(format!("{fallback} folder: {} is outside your home folder. Check that its drive is connected and its expected files are present.", folder.display()));
        }
        let target = if downloads {
            &mut result.downloads
        } else {
            &mut result.personal
        };
        if !target.contains(&folder) {
            target.push(folder);
        }
    }
    // A shared location already protected as personal files needs no second choice.
    result
        .downloads
        .retain(|path| !result.personal.contains(path));
    result
}

/// Resolve named locations without requiring the old machine's folders to exist.
/// Recovery uses this only to propose mappings; missing/unsupported values are omitted.
pub fn configured_locations(
    home: &Path,
    config_home: &Path,
) -> std::collections::BTreeMap<String, PathBuf> {
    let text = read_config(&config_home.join("user-dirs.dirs")).unwrap_or_default();
    configured_locations_text(home, &text)
}

pub fn configured_locations_text(
    home: &Path,
    text: &str,
) -> std::collections::BTreeMap<String, PathBuf> {
    let values: HashMap<_, _> = text
        .lines()
        .map(str::trim)
        .filter(|line| !line.starts_with('#'))
        .filter_map(|line| {
            line.split_once('=')
                .map(|(key, value)| (key.trim(), value.trim()))
        })
        .collect();
    [
        ("XDG_DOCUMENTS_DIR", "Documents"),
        ("XDG_PICTURES_DIR", "Pictures"),
        ("XDG_MUSIC_DIR", "Music"),
        ("XDG_VIDEOS_DIR", "Videos"),
        ("XDG_DESKTOP_DIR", "Desktop"),
        ("XDG_DOWNLOAD_DIR", "Downloads"),
    ]
    .into_iter()
    .filter_map(|(key, fallback)| {
        let path = match values.get(key) {
            Some(value) => literal_path(value, home)?,
            None => home.join(fallback),
        };
        (!home.starts_with(&path)).then(|| (key.into(), path))
    })
    .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn localized_paths_override_fallbacks_and_disabled_folders_never_expand_to_home() {
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path().join("home");
        let config = temp.path().join("custom-config");
        for folder in ["Dokument", "Documents", "Bilder", "Hämtningar"] {
            fs::create_dir_all(home.join(folder)).unwrap();
        }
        fs::create_dir(&config).unwrap();
        fs::write(
            config.join("user-dirs.dirs"),
            r#"
XDG_DOCUMENTS_DIR="$HOME/Dokument"
XDG_PICTURES_DIR="${HOME}/Bilder"
XDG_MUSIC_DIR="$HOME/Bilder"
XDG_DESKTOP_DIR="$HOME/"
XDG_DOWNLOAD_DIR="$HOME/Hämtningar"
XDG_VIDEOS_DIR="$HOME/Disconnected"
"#,
        )
        .unwrap();
        let found = discover(&home, &config);
        assert_eq!(
            found.personal,
            vec![home.join("Dokument"), home.join("Bilder")]
        );
        assert_eq!(found.downloads, vec![home.join("Hämtningar")]);
        assert_eq!(found.notes.len(), 2);
        assert!(found.notes.iter().any(|n| n.contains("Disconnected")));
        fs::remove_file(config.join("user-dirs.dirs")).unwrap();
        assert_eq!(
            discover(&home, &config).personal,
            vec![home.join("Documents")]
        );
    }
    #[test]
    fn recovery_mapping_does_not_require_old_folders_and_respects_disabled_locations() {
        let paths = configured_locations_text(
            Path::new("/home/previous"),
            "XDG_DOCUMENTS_DIR=\"$HOME/Dokument\"\nXDG_DESKTOP_DIR=\"$HOME\"\nXDG_MUSIC_DIR=\"$(bad)\"",
        );
        assert_eq!(
            paths["XDG_DOCUMENTS_DIR"],
            Path::new("/home/previous/Dokument")
        );
        assert!(!paths.contains_key("XDG_DESKTOP_DIR"));
        assert!(!paths.contains_key("XDG_MUSIC_DIR"));
    }
    #[test]
    fn parser_treats_values_as_literals_without_executing_or_expanding_commands() {
        let home = Path::new("/home/test");
        assert_eq!(
            literal_path(r#""$HOME/Årsbilder" # comment"#, home),
            Some(home.join("Årsbilder"))
        );
        assert_eq!(
            literal_path(r#""/media/photos/a\"b\$c\\d""#, home),
            Some(PathBuf::from("/media/photos/a\"b$c\\d"))
        );
        for value in [
            r#""$(touch /tmp/no)""#,
            r#""$HOME/`command`""#,
            r#""$OTHER/photos""#,
            r#""$HOME/../other""#,
            r#""relative""#,
            r#""/valid"; command"#,
            r#""$HOMEunterminated"#,
            r#""$HOME/one\ntwo""#,
        ] {
            assert!(literal_path(value, home).is_none(), "{value}");
        }
    }
    #[test]
    fn unreadable_oversized_and_external_locations_are_reported() {
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path().join("home");
        let config = temp.path().join("config");
        let external = temp.path().join("external");
        for p in [&home, &config, &external] {
            fs::create_dir(p).unwrap();
        }
        let file = config.join("user-dirs.dirs");
        fs::write(
            &file,
            format!(
                "XDG_DOCUMENTS_DIR=\"{}\"\nXDG_PICTURES_DIR=\"/\"",
                external.display()
            ),
        )
        .unwrap();
        let found = discover(&home, &config);
        assert_eq!(found.personal, vec![external]);
        assert_eq!(found.notes.len(), 2);
        fs::write(&file, "x".repeat(LIMIT as usize + 1)).unwrap();
        assert!(discover(&home, &config).notes[0].contains("64 KiB"));
        fs::remove_file(&file).unwrap();
        fs::create_dir(&file).unwrap();
        assert!(discover(&home, &config).notes[0].contains("not a regular file"));
    }
}
