//! Transport policy shared by guided setup and storage process admission.
use anyhow::{Result, ensure};
use std::{
    collections::BTreeSet,
    path::{Path, PathBuf},
    process::Command,
};

pub fn webdav_url(value: &str) -> Result<()> {
    let url = url::Url::parse(value)
        .map_err(|_| anyhow::anyhow!("Enter a valid HTTPS WebDAV server address"))?;
    ensure!(
        url.username().is_empty() && url.password().is_none(),
        "Enter the WebDAV username and app password in their separate fields, not in the server address"
    );
    let local = match url.host() {
        Some(url::Host::Ipv4(ip)) => ip.is_loopback(),
        Some(url::Host::Ipv6(ip)) => ip.is_loopback(),
        _ => false,
    };
    ensure!(
        url.host().is_some() && (url.scheme() == "https" || (url.scheme() == "http" && local)),
        "WebDAV requires HTTPS to protect your password and files. Ask your server administrator for its HTTPS address. Plain HTTP is allowed only for numeric loopback addresses on this computer."
    );
    ensure!(
        !value.chars().any(char::is_control),
        "Server address contains control characters"
    );
    Ok(())
}
fn env(command: &Command, key: &str) -> Option<String> {
    match command.get_envs().find(|(k, _)| *k == key) {
        Some((_, value)) => value.map(|v| v.to_string_lossy().into_owned()),
        None => std::env::var(key).ok(),
    }
}
fn option(
    command: &Command,
    document: &crate::rclone_document::Document<'_>,
    name: &str,
    key: &str,
    backend: &str,
) -> String {
    env(
        command,
        &format!(
            "RCLONE_CONFIG_{}_{}",
            name.to_ascii_uppercase(),
            key.to_ascii_uppercase()
        ),
    )
    .or_else(|| {
        env(
            command,
            &format!(
                "RCLONE_{}_{}",
                backend.to_ascii_uppercase(),
                key.to_ascii_uppercase()
            ),
        )
    })
    .unwrap_or_else(|| document.get(name, key).to_owned())
}
pub fn check_document(text: &str, remotes: &[String], command: &Command) -> Result<bool> {
    let document = crate::rclone_document::Document::parse(text)?;
    let mut needs_baseline = false;
    let mut pending = remotes.to_vec();
    let mut visited = BTreeSet::new();
    while let Some(remote) = pending.pop() {
        let remote = remote.strip_prefix("rclone:").unwrap_or(&remote);
        if Path::new(remote).is_absolute() {
            continue;
        }
        if remote.starts_with(":local:") {
            continue;
        }
        ensure!(
            !remote.starts_with(':'),
            "Use a named HTTPS WebDAV connection instead of an inline backend"
        );
        let Some((name, _)) = remote.split_once(':') else {
            continue;
        };
        ensure!(
            !name.contains([',', '=']),
            "Use named connections without inline overrides so transport security can be checked"
        );
        if !visited.insert(name.to_owned()) {
            continue;
        }
        let kind = env(
            command,
            &format!("RCLONE_CONFIG_{}_TYPE", name.to_ascii_uppercase()),
        )
        .unwrap_or_else(|| document.get(name, "type").to_owned());
        if kind == "webdav" {
            let address = option(command, &document, name, "url", "webdav");
            webdav_url(&address)?;
            needs_baseline |= url::Url::parse(&address)?.scheme() == "https";
            ensure!(
                env(command, "RCLONE_NO_CHECK_CERTIFICATE")
                    .is_none_or(|v| matches!(v.to_ascii_lowercase().as_str(), "" | "false" | "0"))
                    && !command
                        .get_args()
                        .any(|a| a.to_string_lossy().starts_with("--no-check-certificate")),
                "WebDAV certificate verification must remain enabled"
            );
        }
        needs_baseline |= matches!(kind.as_str(), "swift" | "netstorage" | "seafile" | "ulozto");
        if matches!(
            kind.as_str(),
            "crypt" | "alias" | "chunker" | "compress" | "hasher"
        ) {
            pending.push(option(command, &document, name, "remote", &kind));
        }
        if kind == "union" || kind == "combine" {
            // Composite configurations can hide further transports. Inspect all named
            // accounts rather than accepting an unparsed upstream expression.
            pending.extend(document.sections.keys().map(|n| format!("{n}:")));
        }
    }
    Ok(needs_baseline)
}
pub fn prepare(command: &Command, cancel: &std::sync::atomic::AtomicBool) -> Result<()> {
    let program = Path::new(command.get_program())
        .file_name()
        .unwrap_or_default();
    if program != "rclone" && program != "restic" {
        return Ok(());
    }
    let args: Vec<String> = command
        .get_args()
        .map(|a| a.to_string_lossy().into_owned())
        .collect();
    if program == "rclone"
        && args
            .first()
            .is_some_and(|a| matches!(a.as_str(), "version" | "rc" | "config" | "obscure"))
    {
        return Ok(());
    }
    if program == "restic" && !args.iter().any(|a| a.starts_with("rclone:")) {
        return Ok(());
    }
    let remotes: Vec<_> = args.iter().filter(|a| a.contains(':')).cloned().collect();
    if remotes.is_empty() {
        return Ok(());
    }
    let path = args
        .windows(2)
        .find(|a| a[0] == "--config")
        .map(|a| PathBuf::from(&a[1]))
        .or_else(|| env(command, "RCLONE_CONFIG").map(PathBuf::from))
        .unwrap_or_else(|| {
            let home = PathBuf::from(std::env::var_os("HOME").unwrap_or_default());
            let standard = std::env::var_os("XDG_CONFIG_HOME")
                .map(PathBuf::from)
                .unwrap_or_else(|| home.join(".config"))
                .join("rclone/rclone.conf");
            let legacy = home.join(".rclone.conf");
            if !standard.exists() && legacy.exists() {
                legacy
            } else {
                standard
            }
        });
    let text = crate::rclone_document::read(&path)?;
    if check_document(
        text.as_deref().map(|s| s.as_str()).unwrap_or(""),
        &remotes,
        command,
    )? {
        let tool = if program == "rclone" {
            Path::new(command.get_program())
        } else {
            Path::new("rclone")
        };
        crate::tool_checks::require_rclone_security(tool, cancel)?;
    }
    Ok(())
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn webdav_rejects_plain_remote_transport_and_checks_wrapped_and_overridden_accounts() {
        for url in [
            "http://example.org/dav",
            "http://127.0.0.1.example.org/",
            "https://user:secret@example.org/",
            "file:///tmp",
            "https://",
        ] {
            assert!(webdav_url(url).is_err(), "{url}");
        }
        for url in [
            "https://example.org/dav",
            "http://127.0.0.1:1234/",
            "http://[::1]:1234/",
        ] {
            webdav_url(url).unwrap();
        }
        let text = "[dav]\ntype=webdav\nurl=http://example.org\n[encrypted]\ntype=crypt\nremote=dav:files\n[drive]\ntype=drive\n";
        assert!(check_document(text, &["encrypted:".into()], &Command::new("rclone")).is_err());
        check_document(
            text,
            &["drive:".into(), "/tmp/report=a:b".into()],
            &Command::new("rclone"),
        )
        .unwrap();
        let mut cmd = Command::new("rclone");
        cmd.env("RCLONE_CONFIG_DAV_URL", "https://example.org");
        assert!(check_document(text, &["dav:".into()], &cmd).unwrap());
        assert!(check_document(text, &["dav,url=http://evil:".into()], &cmd).is_err());
        assert!(check_document(text, &[":webdav,url=http://evil:".into()], &cmd).is_err());
        cmd.env("RCLONE_NO_CHECK_CERTIFICATE", "true");
        assert!(check_document(text, &["dav:".into()], &cmd).is_err());
    }
}
