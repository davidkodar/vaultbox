//! Installation capabilities shared by the desktop, CLI and storage boundaries.
use anyhow::{Result, ensure};
use std::{path::Path, sync::OnceLock};

pub fn flatpak() -> bool {
    static DETECTED: OnceLock<bool> = OnceLock::new();
    *DETECTED.get_or_init(|| Path::new("/.flatpak-info").is_file())
}

pub const MOUNTS: &str = "Drive mounts are managed by the native Vaultbox package. In Flatpak, browse live files and saved backups inside Vaultbox, or restore files to open them in your file manager.";
pub const COMPUTER: &str = "Computer setup backup and applying recovered settings require the native Vaultbox package. Flatpak can back up selected folders and restore saved files into a separate folder.";
pub const STARTUP: &str = "Login startup is not available in this Flatpak preview. Open Vaultbox after signing in; closing its window can keep scheduled backups running in the tray.";

pub fn require_native(message: &str) -> Result<()> {
    ensure!(!flatpak(), "{message}");
    Ok(())
}
