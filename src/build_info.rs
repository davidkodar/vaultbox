//! Build identity shared by CLI and support information. Contains no user data.
pub fn version() -> String {
    format!(
        "{} ({}; {})",
        env!("CARGO_PKG_VERSION"),
        env!("VAULTBOX_REVISION"),
        env!("VAULTBOX_SOURCE_STATE")
    )
}
