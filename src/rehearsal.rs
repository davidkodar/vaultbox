//! A bounded recovery exercise using the same repository credentials and verifier as restore.
use crate::{
    operations::{Runtime, SnapshotItem, validate_snapshot_path},
    process,
};
use anyhow::{Context, Result, ensure};
use std::{
    ffi::CString, fs, os::unix::ffi::OsStrExt, path::Path, sync::atomic::AtomicBool, time::Duration,
};

pub const MAX_BYTES: u64 = 100 * 1024 * 1024;

fn selected_file(text: &str, path: &str) -> Result<SnapshotItem> {
    let mut found = None;
    for line in text.lines() {
        let value: serde_json::Value = serde_json::from_str(line)?;
        if value.get("struct_type").and_then(|v| v.as_str()) == Some("node") {
            let item: SnapshotItem = serde_json::from_value(value)?;
            if item.path == path {
                ensure!(found.is_none(), "Ambiguous snapshot file listing");
                found = Some(item);
            }
        }
    }
    let item = found.context("The selected file is no longer available in this snapshot")?;
    ensure!(
        item.kind == "file" && item.size <= MAX_BYTES,
        "Select one regular file no larger than 100 MiB for the rehearsal"
    );
    Ok(item)
}

pub fn check(
    runtime: &Runtime<'_>,
    snapshot: &str,
    paths: &[String],
    destination: &Path,
    cancel: &AtomicBool,
) -> Result<()> {
    ensure!(
        paths.len() == 1,
        "A recovery rehearsal requires exactly one small file"
    );
    validate_snapshot_path(&paths[0])?;
    let text = process::capture(
        runtime.restic().args(["--json", "ls", snapshot, &paths[0]]),
        Duration::from_secs(180),
        cancel,
    )
    .context("Repository access/readiness failed; no test files were restored")?;
    let item = selected_file(&text, &paths[0])?;
    let parent = destination.parent().context("Select a test destination")?;
    let path = CString::new(parent.as_os_str().as_bytes())?;
    let mut stat: libc::statvfs = unsafe { std::mem::zeroed() };
    ensure!(
        unsafe { libc::statvfs(path.as_ptr(), &mut stat) } == 0,
        "Cannot check available destination space: {}",
        std::io::Error::last_os_error()
    );
    let free = (stat.f_bavail as u128) * (stat.f_frsize as u128);
    // Headroom for filesystem metadata and a small test; not a reservation or a quota guarantee.
    ensure!(
        free >= u128::from(item.size) + 16 * 1024 * 1024,
        "Insufficient destination space for the selected file plus 16 MiB headroom"
    );
    Ok(())
}

pub fn verify_output(destination: &Path, paths: &[String]) -> Result<()> {
    ensure!(paths.len() == 1, "Expected one rehearsal file");
    let path = destination.join(paths[0].trim_start_matches('/'));
    ensure!(
        fs::symlink_metadata(path)?.is_file(),
        "The rehearsal did not produce the selected regular file; it was not recorded as passed"
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn only_the_exact_small_regular_file_qualifies() {
        let data = |kind: &str, size: u64| {
            serde_json::json!({"struct_type":"node","path":"/example/file","type":kind,"size":size})
                .to_string()
        };
        assert!(selected_file(&data("file", MAX_BYTES), "/example/file").is_ok());
        for (kind, size) in [("dir", 0), ("symlink", 10), ("file", MAX_BYTES + 1)] {
            assert!(selected_file(&data(kind, size), "/example/file").is_err());
        }
        assert!(selected_file(&data("file", 1), "/other/file").is_err());
    }
}
