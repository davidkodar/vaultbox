//! Bounded descriptor-based reads for local credential documents.
use anyhow::{Result, ensure};
use std::{
    fs,
    io::Read,
    os::unix::fs::{MetadataExt, OpenOptionsExt},
    path::Path,
};
use zeroize::Zeroizing;

pub fn read(path: &Path, limit: u64, private: bool) -> Result<Zeroizing<String>> {
    let mut file = fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)?;
    let meta = file.metadata()?;
    ensure!(
        meta.is_file()
            && meta.uid() == unsafe { libc::geteuid() }
            && meta.mode() & if private { 0o077 } else { 0o022 } == 0,
        "Credential document must be a regular file owned by you with safe permissions, not a symlink"
    );
    ensure!(
        meta.len() <= limit,
        "Credential document exceeds its size limit"
    );
    let mut text = Zeroizing::new(String::new());
    (&mut file).take(limit + 1).read_to_string(&mut text)?;
    ensure!(
        text.len() as u64 <= limit,
        "Credential document exceeds its size limit"
    );
    Ok(text)
}
#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;
    #[test]
    fn bounds_and_private_permissions_are_checked_on_open_descriptor() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("config");
        fs::write(&p, "fixture").unwrap();
        fs::set_permissions(&p, fs::Permissions::from_mode(0o600)).unwrap();
        assert_eq!(&*read(&p, 7, true).unwrap(), "fixture");
        assert!(read(&p, 6, true).is_err());
        let link = d.path().join("link");
        std::os::unix::fs::symlink(&p, &link).unwrap();
        assert!(read(&link, 20, true).is_err());
        assert!(read(d.path(), 20, true).is_err());
        fs::set_permissions(&p, fs::Permissions::from_mode(0o644)).unwrap();
        assert!(read(&p, 20, true).is_err());
    }
}
