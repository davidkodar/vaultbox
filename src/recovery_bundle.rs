//! Reviewed recovery instructions. Never reads keyrings, credential files or backup data.
use anyhow::Result;
use serde::Serialize;
use vaultbox::catalog::Profile;

#[derive(Serialize)]
struct Record {
    format: u32,
    created: u64,
    provider: String,
    repository: String,
    access: String,
    drive_uuid: Option<String>,
    network_share: Option<String>,
    instructions: Vec<String>,
}
fn escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&#39;")
}
fn record(profile: &Profile) -> Record {
    let c = &profile.config;
    // URL user-info, query tokens and inline rclone connection strings are not safe to export.
    let repository = if c.repository.contains("://")
        || c.repository.starts_with(":")
        || c.repository.chars().any(char::is_control)
        || c.repository.contains(['?', '#', '='])
    {
        "Not exported: this connection may contain credentials. Keep a credential-free repository location separately.".into()
    } else {
        c.repository.clone()
    };
    Record {
        format: 1, created: crate::history::now(), provider: c.name.clone(), repository,
        access: if c.destination_drive.as_ref().is_some_and(|d| d.is_network()) { "Reconnect the original NAS share in Linux at the same mount location, then use NAS or network storage to connect the EXISTING repository. Keep the NAS login and backup encryption password separately." } else if c.destination_drive.is_some() { "Reconnect the original local drive. Do not format it." }
        else if c.repository.starts_with("sftp:") { "Recreate the SSH connection with your original host, port, account and trusted host key. Keep the SSH private key and its passphrase separately." }
        else { "Reconnect the original storage account in Add storage. Cloud sign-in may require your provider and two-factor authentication." }.into(),
        drive_uuid: c.destination_drive.as_ref().filter(|d| !d.is_network()).map(|d| d.uuid.clone()),
        network_share: c.destination_drive.as_ref().and_then(|d| d.network_source.clone()),
        instructions: [
            "Install Vaultbox on a compatible Linux system: https://davidkodar.github.io/vaultbox/",
            "Reconnect the original storage, then connect the EXISTING backup repository. Do not initialize, format or prune it.",
            "Unlock backups with the ORIGINAL restic repository password. This export contains no password, token, private key, wallet, rclone configuration or backup data. Keep your recovery credentials separately.",
            "Open Backups > Saved backups and load snapshots. Select the original computer and saved date. A snapshot tag alone does not prove a complete or successful backup.",
            "Restore a small file into a NEW staging folder and verify it. Then restore the required files and computer recovery kit. Never restore straight over your current home directory.",
            "Open the restored RECOVERY.md and inventory.json. Review compatible app installation and apply settings one component at a time, with affected apps closed. Retain the undo copies.",
            "This does not reinstall Linux, restore partitions or boot settings, recover hardware-held keys, bypass old browser/keyring passwords, or guarantee application-version compatibility. Package lists are reinstallation checklists, not copies of the apps.",
        ].into_iter().map(String::from).collect(),
    }
}
fn documents(profile: &Profile) -> Result<Vec<(String, Vec<u8>)>> {
    let record = record(profile);
    let mut text = format!(
        "VAULTBOX RECOVERY ESSENTIALS\n\nStorage: {}\nRepository: {}\n\n{}\n",
        record.provider, record.repository, record.access
    );
    if let Some(uuid) = &record.drive_uuid {
        text.push_str(&format!("Expected drive UUID: {uuid}\n"));
    }
    if let Some(share) = &record.network_share {
        text.push_str(&format!("Expected NAS share: {share}\n"));
    }
    for (i, step) in record.instructions.iter().enumerate() {
        text.push_str(&format!("\n{}. {}\n", i + 1, step));
    }
    text.push_str("\nKeep this sheet outside the computer being protected. It contains storage locations; review before sharing. Verify a restore now, before you need recovery.\n");
    let html = format!(
        "<!doctype html><html lang=\"en\"><meta charset=\"utf-8\"><title>Vaultbox recovery essentials</title><style>body{{font:16px/1.6 system-ui,sans-serif;max-width:850px;margin:40px auto;padding:24px;color:#18212c}}h1{{font-size:30px;border-bottom:3px solid #407a70;padding-bottom:18px}}pre{{white-space:pre-wrap;font:inherit}}@media print{{body{{margin:0;padding:0;font-size:11pt}}h1{{font-size:22pt}}}}</style><h1>Vaultbox · Recovery essentials</h1><pre>{}</pre></html>",
        escape(&text)
    );
    Ok(vec![
        ("RECOVERY.txt".into(), text.into_bytes()),
        ("PRINT.html".into(), html.into_bytes()),
        ("recovery.json".into(), serde_json::to_vec_pretty(&record)?),
    ])
}
pub fn dialog(profile: &Profile) -> crate::review_export::Dialog {
    crate::review_export::Dialog::new(
        crate::review_export::Content {
            title: "Recovery essentials",
            heading: "Be ready for a replacement computer",
            explanation: "A recovery sheet and connection checklist to keep outside this computer. No credentials or backup files are copied. Storage locations are included; review before sharing.",
            review: "I reviewed this sheet and will keep recovery credentials separately",
            footer: "Creates a new private folder. Open PRINT.html in your browser to print or save a PDF.",
            action: "Export recovery essentials",
        },
        documents(profile),
    )
}
#[cfg(test)]
mod tests {
    use super::*;
    use crate::review_export::export;
    use std::fs;
    use std::os::unix::fs::PermissionsExt;
    #[test]
    fn bundle_excludes_credentials_escapes_html_and_never_overwrites() {
        let root = tempfile::tempdir().unwrap();
        let mut profile = Profile {
            id: "test".into(),
            config: vaultbox::Config::defaults(root.path()),
        };
        profile.config.name = "<script>alert(1)</script>".into();
        profile.config.repository =
            "rest:https://user:SECRET@example.invalid/repo?token=OTHER".into();
        profile.config.password_file = Some(root.path().join("PASSWORD_SECRET"));
        let files = documents(&profile).unwrap();
        for (_, bytes) in &files {
            let text = String::from_utf8_lossy(bytes);
            assert!(!text.contains("SECRET"));
            assert!(!text.contains("OTHER"));
        }
        assert!(!String::from_utf8_lossy(&files[1].1).contains("<script>"));
        let first = export(root.path(), &files).unwrap();
        let second = export(root.path(), &files).unwrap();
        assert_ne!(first, second);
        assert_eq!(
            fs::metadata(&first).unwrap().permissions().mode() & 0o777,
            0o700
        );
        for (name, data) in files {
            assert_eq!(fs::read(first.join(&name)).unwrap(), data);
            assert_eq!(
                fs::metadata(first.join(name)).unwrap().permissions().mode() & 0o777,
                0o600
            );
        }
    }
}
