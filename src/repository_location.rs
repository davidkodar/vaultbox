//! Repository identifiers are persisted as ordinary metadata: never accept secrets.
use anyhow::{Result, ensure};
use std::path::Path;

pub fn validate(value: &str) -> Result<()> {
    const HELP: &str = "Repository addresses must not contain passwords, URL credentials, query tokens or inline backend options. Reconnect using a credential-free address and protected credentials. Existing records were not modified; see docs/SECURITY_MIGRATION.md for legacy records.";
    ensure!(!value.chars().any(char::is_control), "{HELP}");
    if value.is_empty() || Path::new(value).is_absolute() {
        return Ok(());
    }
    ensure!(
        !value.contains(['?', '#', '=']) && !value.starts_with(':'),
        "{HELP}"
    );
    // Restic prefixes the actual URL with its backend name. Parse the inner URL,
    // never an opaque `s3:https:...` URL whose user-info would be invisible.
    let address = value
        .strip_prefix("rest:")
        .or_else(|| value.strip_prefix("s3:"))
        .unwrap_or(value);
    if address.contains("://") {
        let url = url::Url::parse(address).map_err(|_| anyhow::anyhow!("{HELP}"))?;
        ensure!(
            url.host().is_some()
                && url.username().is_empty()
                && url.password().is_none()
                && url.query().is_none()
                && url.fragment().is_none(),
            "{HELP}"
        );
    } else {
        ensure!(
            !value.contains(['?', '#', '=']) && !value.starts_with(':'),
            "{HELP}"
        );
        if let Some(remote) = value.strip_prefix("rclone:") {
            let (name, _) = remote
                .split_once(':')
                .ok_or_else(|| anyhow::anyhow!("{HELP}"))?;
            ensure!(
                !name.is_empty()
                    && name
                        .bytes()
                        .all(|c| c.is_ascii_alphanumeric() || b"-_.".contains(&c)),
                "{HELP}"
            );
        }
        if let Some(ssh) = value.strip_prefix("sftp:") {
            let authority = ssh.split_once(':').map_or(ssh, |(host, _)| host);
            ensure!(
                !authority.is_empty()
                    && !authority.starts_with('-')
                    && !authority.chars().any(char::is_whitespace),
                "{HELP}"
            );
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn identifiers_never_accept_embedded_authentication_or_inline_options() {
        for value in [
            "rest:https://user:SECRET@host/repo",
            "s3:https://user:SECRET@host/bucket",
            "rclone::s3,secret_access_key=SECRET,endpoint=https://host:bucket",
            "rest:https://user@host/repo",
            "rest:https://host/repo?token=SECRET",
            "rclone::s3,secret_access_key=SECRET:bucket",
            "rclone:box,pass=SECRET:path",
        ] {
            let error = validate(value).unwrap_err().to_string();
            assert!(!error.contains("SECRET"));
        }
        for value in [
            "sftp:hetzner-box:backups/restic-repo",
            "sftp:user@host:path",
            "rclone:my-drive:backups",
            "rest:https://host/repo",
            "/mnt/USB/a?b",
            "test-repo",
        ] {
            validate(value).unwrap();
        }
    }
}
