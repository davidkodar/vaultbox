use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use std::{
    fs,
    io::Write,
    os::unix::fs::PermissionsExt,
    path::Path,
    time::{SystemTime, UNIX_EPOCH},
};
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Entry {
    pub time: u64,
    pub provider_id: String,
    pub provider_name: String,
    pub action: String,
    pub source: String,
    pub outcome: String,
    pub seconds: f64,
    pub detail: String,
}
pub fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}
pub fn load(path: &Path) -> Result<Vec<Entry>> {
    let text = match crate::inspection::read_text(path, 8 * 1024 * 1024) {
        Ok(s) => s,
        Err(e)
            if e.downcast_ref::<std::io::Error>()
                .is_some_and(|e| e.kind() == std::io::ErrorKind::NotFound) =>
        {
            return Ok(Vec::new());
        }
        Err(e) => return Err(e),
    };
    ensure!(
        text.len() < 8 * 1024 * 1024,
        "Activity history exceeds 8 MB; archive it before continuing"
    );
    text.lines()
        .filter(|l| !l.trim().is_empty())
        .map(|line| {
            serde_json::from_str(line)
                .context("Activity history is damaged; it has not been overwritten")
        })
        .collect()
}
pub fn append(path: &Path, entry: &Entry) -> Result<()> {
    // Workers and account wizards can finish together; serialize the read/replace cycle.
    use std::os::{fd::AsRawFd, unix::fs::OpenOptionsExt};
    let parent = path.parent().context("Missing activity directory")?;
    fs::create_dir_all(parent)?;
    let lock = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW)
        .open(path.with_extension("history-lock"))?;
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
    loop {
        if unsafe { libc::flock(lock.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } == 0 {
            break;
        }
        let error = std::io::Error::last_os_error();
        ensure!(
            error.kind() == std::io::ErrorKind::WouldBlock,
            "Cannot lock activity history: {error}"
        );
        ensure!(
            std::time::Instant::now() < deadline,
            "Activity history is busy; this event could not be saved"
        );
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    let mut entries = load(path)?;
    entries.push(entry.clone());
    if entries.len() > 500 {
        entries.drain(..entries.len() - 500);
    }
    let parent = path.parent().context("Missing activity directory")?;
    fs::create_dir_all(parent)?;
    if let Ok(meta) = fs::symlink_metadata(path) {
        ensure!(
            !meta.file_type().is_symlink(),
            "Refusing to replace history symlink"
        );
    }
    let mut temp = tempfile::NamedTempFile::new_in(parent)?;
    temp.as_file()
        .set_permissions(fs::Permissions::from_mode(0o600))?;
    for entry in entries {
        serde_json::to_writer(&mut temp, &entry)?;
        writeln!(temp)?;
    }
    temp.as_file().sync_all()?;
    temp.persist(path)?;
    fs::File::open(parent)?.sync_all()?;
    Ok(())
}
pub fn timestamp(epoch: u64) -> String {
    let time = epoch as libc::time_t;
    // gmtime_r writes to our owned buffer and does not use process-global timezone state.
    unsafe {
        let mut result: libc::tm = std::mem::zeroed();
        if libc::gmtime_r(&time, &mut result).is_null() {
            return epoch.to_string();
        }
        format!(
            "{:04}-{:02}-{:02} {:02}:{:02}:{:02} UTC",
            result.tm_year + 1900,
            result.tm_mon + 1,
            result.tm_mday,
            result.tm_hour,
            result.tm_min,
            result.tm_sec
        )
    }
}
/// User-facing schedule time in the desktop process's local timezone.
pub fn local_timestamp(epoch: u64) -> String {
    let time = epoch as libc::time_t;
    unsafe {
        let mut result: libc::tm = std::mem::zeroed();
        if libc::localtime_r(&time, &mut result).is_null() {
            return timestamp(epoch);
        }
        let mut buffer = [0 as libc::c_char; 80];
        if libc::strftime(
            buffer.as_mut_ptr(),
            buffer.len(),
            c"%Y-%m-%d %H:%M %Z".as_ptr(),
            &result,
        ) == 0
        {
            return timestamp(epoch);
        }
        std::ffi::CStr::from_ptr(buffer.as_ptr())
            .to_string_lossy()
            .into_owned()
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn simultaneous_writers_preserve_all_events() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("history");
        std::thread::scope(|scope| {
            for i in 0..24 {
                let p = &p;
                scope.spawn(move || {
                    append(
                        p,
                        &Entry {
                            time: i,
                            provider_id: "fixture".into(),
                            provider_name: "Fixture".into(),
                            action: format!("event-{i}"),
                            source: "Manual".into(),
                            outcome: "Succeeded".into(),
                            seconds: 0.,
                            detail: String::new(),
                        },
                    )
                    .unwrap();
                });
            }
        });
        let entries = load(&p).unwrap();
        assert_eq!(entries.len(), 24);
        let unique: std::collections::HashSet<_> = entries.iter().map(|e| &e.action).collect();
        assert_eq!(unique.len(), 24);
    }
    #[test]
    fn private_roundtrip_and_corruption() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("history");
        let e = Entry {
            time: 0,
            provider_id: "one".into(),
            provider_name: "Test".into(),
            action: "Backup".into(),
            source: "Manual".into(),
            outcome: "Succeeded".into(),
            seconds: 1.,
            detail: String::new(),
        };
        append(&p, &e).unwrap();
        assert_eq!(load(&p).unwrap()[0].action, "Backup");
        assert_eq!(
            fs::metadata(&p).unwrap().permissions().mode() & 0o777,
            0o600
        );
        fs::write(&p, "broken").unwrap();
        assert!(append(&p, &e).is_err());
        assert_eq!(timestamp(0), "1970-01-01 00:00:00 UTC");
    }
}
