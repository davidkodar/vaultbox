use std::{fs, os::unix::fs::PermissionsExt, path::Path};

/// Reports only security properties; credential values never leave this function.
pub fn audit_rclone(path: &Path, vault: &str, transport: &str) -> Vec<(bool, String)> {
    let vault = vault.split(':').next().unwrap_or(vault);
    let transport = transport.split(':').next().unwrap_or(transport);
    let mut checks = Vec::new();
    let text = match crate::rclone_document::read(path)
        .and_then(|s| s.ok_or_else(|| anyhow::anyhow!("Missing rclone configuration")))
    {
        Ok(s) => s,
        Err(e) => {
            return vec![(
                false,
                format!("Cannot inspect rclone config {}: {e}", path.display()),
            )];
        }
    };
    if let Ok(meta) = fs::metadata(path) {
        let protected = crate::rclone_document::read_raw(path)
            .ok()
            .flatten()
            .is_some_and(|s| crate::cloud_store::encrypted(&s));
        checks.push((meta.permissions().mode() & 0o077 == 0,if protected {"Encrypted cloud configuration is private (mode 600); its unlock key is held separately."}else{"Rclone configuration must be private (mode 600); obscured crypt passwords are recoverable from this file."}.into()));
        if protected {
            checks.push((
                true,
                "Cloud credential configuration passed authenticated decryption.".into(),
            ));
        }
    }
    if text.starts_with("RCLONE_ENCRYPT_V") {
        checks.push((false, "Rclone configuration is encrypted. Unlock it through the existing rclone environment before starting Vaultbox; security settings cannot be inspected here.".into()));
        return checks;
    }
    let document = match crate::rclone_document::Document::parse(&text) {
        Ok(document) => document,
        Err(error) => {
            checks.push((
                false,
                format!(
                    "Cannot inspect ambiguous or unsupported rclone security settings: {error}"
                ),
            ));
            return checks;
        }
    };
    let get = |section, key| document.get(section, key);
    match crate::transport_security::check_document(
        &text,
        &[format!("{vault}:"), format!("{transport}:")],
        &std::process::Command::new("rclone"),
    ) {
        Ok(_) => checks.push((true, "Connection transport configuration passed verification-policy checks. This does not confirm a live connection.".into())),
        Err(error) => checks.push((false, error.to_string())),
    }
    if get(transport, "type") == "sftp" {
        if transport == "hetzner-sftp" {
            checks.push((
                get(transport, "port") == "23",
                "Hetzner SFTP port is 23.".into(),
            ));
            checks.push((
                get(transport, "known_hosts_file").is_empty(),
                "Hetzner rclone known_hosts_file is empty to avoid the unsupported SSH-key parser."
                    .into(),
            ));
        }
        checks.push((
            !get(transport, "key_file").is_empty() || get(transport, "key_use_agent") == "true",
            "SFTP SSH key file or agent authentication is configured.".into(),
        ));
    }
    checks.push((
        get(vault, "type") == "crypt" && !get(vault, "remote").is_empty(),
        "Live vault wraps an underlying remote with crypt.".into(),
    ));
    let crypt = get(vault, "type") == "crypt";
    let disabled = |value: &str| {
        matches!(
            value.to_ascii_lowercase().as_str(),
            "" | "false" | "f" | "0"
        )
    };
    checks.push((
        crypt && disabled(get(vault, "no_data_encryption")),
        "Crypt file-content encryption is enabled (no_data_encryption must be false).".into(),
    ));
    checks.push((crypt && disabled(get(vault, "pass_bad_blocks")),
        "Crypt rejects damaged blocks instead of substituting zeros (pass_bad_blocks must be false outside recovery).".into()));
    checks.push((
        crypt && !get(vault, "password").is_empty(),
        "Crypt content-encryption password is configured.".into(),
    ));
    checks.push((
        crypt
            && matches!(get(vault, "filename_encryption"), "" | "standard")
            && matches!(
                get(vault, "directory_name_encryption")
                    .to_ascii_lowercase()
                    .as_str(),
                "" | "true" | "t" | "1"
            ),
        "File and directory names use standard crypt encryption.".into(),
    ));
    checks.push((true, "These checks inspect the config file; environment overrides and crypt decryptability must be verified separately. Never regenerate crypt secrets for an existing vault.".into()));
    checks
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn insecure_crypt_flags_and_ambiguous_config_never_pass() {
        let d = tempfile::tempdir().unwrap();
        let path = d.path().join("rclone.conf");
        let base = "[vault]\ntype=crypt\nremote=storage:files\npassword=SECRET\n";
        for flag in [
            "no_data_encryption=true",
            "no_data_encryption=1",
            "pass_bad_blocks=TRUE",
            "directory_name_encryption=0",
        ] {
            fs::write(&path, format!("{base}{flag}\n")).unwrap();
            fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
            let checks = audit_rclone(&path, "vault:", "storage:");
            assert!(
                checks.iter().any(|(ok, _)| !ok),
                "Unsafe flag passed: {flag}"
            );
            assert!(!format!("{checks:?}").contains("SECRET"));
        }
        for suffix in ["type=sftp\n", "[vault]\ntype=crypt\n"] {
            fs::write(&path, format!("{base}{suffix}")).unwrap();
            let checks = audit_rclone(&path, "vault:", "storage:");
            assert!(
                checks
                    .iter()
                    .any(|(ok, detail)| !ok && detail.contains("ambiguous"))
            );
        }
    }

    #[test]
    fn disabled_sftp_verification_never_reports_a_pass_through_wrappers() {
        let d = tempfile::tempdir().unwrap();
        let path = d.path().join("rclone.conf");
        for extra in [
            "known_hosts_file=none",
            "pin_host_key=true",
            "ssh=ssh server",
        ] {
            fs::write(&path, format!("[storage]\ntype=sftp\nhost_keys=PRIVATE_HOST_VALUE\n{extra}\n[vault]\ntype=crypt\nremote=storage:vault\npassword=SECRET\n")).unwrap();
            let checks = audit_rclone(&path, "vault:", "vault:");
            assert!(
                checks
                    .iter()
                    .any(|(ok, msg)| !ok && (msg.contains("SFTP") || msg.contains("SSH")))
            );
            assert!(
                !checks
                    .iter()
                    .any(|(_, msg)| msg.contains("passed verification-policy"))
            );
            let rendered = format!("{checks:?}");
            assert!(!rendered.contains("PRIVATE_HOST_VALUE"));
            assert!(!rendered.contains("SECRET"));
        }
    }
    #[test]
    fn diagnostics_never_contain_secrets() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("rclone.conf");
        fs::write(&p, "[hetzner-sftp]\ntype=sftp\nport=23\nhost_keys=PRIVATE_HOST_VALUE\nkey_file=/private/key\n[hetzner-vault]\ntype=crypt\nremote=hetzner-sftp:vault\npassword=SECRET_PASSWORD\npassword2=SECRET_SALT\n").unwrap();
        fs::set_permissions(&p, fs::Permissions::from_mode(0o600)).unwrap();
        let checks = audit_rclone(&p, "hetzner-vault:", "hetzner-sftp:");
        assert!(checks.iter().all(|(ok, _)| *ok));
        let rendered = format!("{checks:?}");
        for secret in [
            "SECRET_PASSWORD",
            "SECRET_SALT",
            "PRIVATE_HOST_VALUE",
            "/private/key",
        ] {
            assert!(!rendered.contains(secret));
        }
    }
    #[test]
    fn missing_host_pin_and_plain_names_fail() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("rclone.conf");
        fs::write(
            &p,
            "[hetzner-sftp]\ntype=sftp\n[hetzner-vault]\nfilename_encryption=off\n",
        )
        .unwrap();
        let checks = audit_rclone(&p, "hetzner-vault:", "hetzner-sftp:");
        assert!(checks.iter().any(|(ok, msg)| !ok && msg.contains("pinned")));
        assert!(
            checks
                .iter()
                .any(|(ok, msg)| !ok && msg.contains("File and directory"))
        );
    }
}
