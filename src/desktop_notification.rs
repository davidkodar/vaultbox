//! Desktop notifications through notify-send. Callers keep paths and
//! detailed errors out of the text: notifications can show on a locked
//! screen.
use anyhow::Result;
use std::{sync::atomic::AtomicBool, time::Duration};

/// Shows one notification. Blocks for up to ten seconds: call it from a
/// background thread.
pub fn send(title: &str, body: &str) -> Result<()> {
    let mut cmd = std::process::Command::new("notify-send");
    cmd.args(["--app-name=Vaultbox", "--icon=vaultbox", "--", title, body]);
    crate::process::run(
        &mut cmd,
        Duration::from_secs(10),
        &AtomicBool::new(false),
        |_| {},
    )?;
    Ok(())
}
