//! Read a private credential from the descriptor that was actually validated.
use anyhow::{Context, Result, ensure};
use std::{
    fs,
    io::Read,
    os::unix::fs::{MetadataExt, OpenOptionsExt},
    path::Path,
};
use zeroize::Zeroizing;

pub fn read(path: &Path) -> Result<Zeroizing<String>> {
    ensure!(
        path.is_absolute(),
        "Backup password file must use an absolute path"
    );
    let mut file = fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
        .context(
            "Cannot open the backup password file; select a private regular file, not a symlink",
        )?;
    let meta = file.metadata()?;
    ensure!(
        meta.is_file() && meta.uid() == unsafe { libc::geteuid() } && meta.mode() & 0o077 == 0,
        "Backup password file must be owned by you with no group or other access (0600). Review its permissions or enter your password in Vaultbox instead."
    );
    ensure!(meta.len() <= 65536, "Backup password file exceeds 64 KiB");
    let mut secret = Zeroizing::new(String::new());
    (&mut file).take(65537).read_to_string(&mut secret)?;
    ensure!(secret.len() <= 65536, "Backup password file exceeds 64 KiB");
    if secret.ends_with('\n') {
        secret.pop();
        if secret.ends_with('\r') {
            secret.pop();
        }
    }
    ensure!(
        !secret.is_empty() && !secret.contains(['\n', '\r', '\0']),
        "Backup password file must contain one nonempty line"
    );
    Ok(secret)
}
#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;
    #[test]
    fn rejects_public_links_directories_and_oversized_files_without_changing_them() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("secret");
        fs::write(&p, "fixture\n").unwrap();
        fs::set_permissions(&p, fs::Permissions::from_mode(0o644)).unwrap();
        assert!(read(&p).is_err());
        assert_eq!(fs::metadata(&p).unwrap().mode() & 0o777, 0o644);
        fs::set_permissions(&p, fs::Permissions::from_mode(0o600)).unwrap();
        assert_eq!(&*read(&p).unwrap(), "fixture");
        let link = d.path().join("link");
        std::os::unix::fs::symlink(&p, &link).unwrap();
        assert!(read(&link).is_err());
        assert!(read(d.path()).is_err());
        fs::write(&p, "x".repeat(65537)).unwrap();
        assert!(read(&p).is_err());
        fs::write(&p, "first\nsecond").unwrap();
        assert!(read(&p).is_err());
    }
}
