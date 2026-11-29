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
// Only accept syntax whose effective connection can be inspected. Do not log
// upstream expressions: inline configurations can contain credentials.
fn upstreams(value: &str, combine: bool) -> Result<Vec<String>> {
    ensure!(
        !value.contains(['\'', '"', '\\']) && !value.chars().any(|c| c.is_control()),
        "Composite connection uses unsupported quoting; use simple named upstream connections"
    );
    let mut result = Vec::new();
    for item in value.split_whitespace() {
        let mut remote = if combine {
            item.split_once('=')
                .filter(|(name, _)| !name.is_empty())
                .map(|(_, remote)| remote)
                .ok_or_else(|| {
                    anyhow::anyhow!("Combine upstreams must use folder=named-connection:path")
                })?
        } else {
            item
        };
        if !combine {
            for suffix in [":ro", ":nc", ":writeback"] {
                if let Some(path) = remote.strip_suffix(suffix) {
                    remote = path;
                    break;
                }
            }
        }
        ensure!(
            !remote.is_empty(),
            "Composite connection has an empty upstream"
        );
        result.push(remote.to_owned());
    }
    ensure!(
        !result.is_empty() && result.len() <= 128,
        "Composite connection needs between 1 and 128 upstreams"
    );
    Ok(result)
}
fn disabled(value: &str) -> bool {
    matches!(
        value.to_ascii_lowercase().as_str(),
        "" | "false" | "0" | "off" | "no"
    )
}
fn transport_options(
    command: &Command,
    document: &crate::rclone_document::Document<'_>,
    name: &str,
    kind: &str,
) -> Result<()> {
    for flag in ["no_check_certificate", "allow_https_downgrade"] {
        ensure!(
            env(command, &format!("RCLONE_{}", flag.to_ascii_uppercase()))
                .is_none_or(|v| disabled(&v)),
            "Cloud connections require certificate verification and HTTPS downgrade protection"
        );
        let cli = format!("--{}", flag.replace('_', "-"));
        ensure!(
            !command.get_args().any(|arg| {
                let arg = arg.to_string_lossy();
                arg == cli
                    || arg
                        .strip_prefix(&format!("{cli}="))
                        .is_some_and(|v| !disabled(v))
            }),
            "Cloud connections require certificate verification and HTTPS downgrade protection"
        );
        for prefix in ["override", "global"] {
            let key = format!("{prefix}.{flag}");
            ensure!(
                disabled(&option(command, document, name, &key, kind)),
                "This connection overrides certificate verification or HTTPS downgrade protection. Remove the unsafe override before connecting"
            );
        }
    }
    Ok(())
}
pub fn check_document(text: &str, remotes: &[String], command: &Command) -> Result<bool> {
    let document = crate::rclone_document::Document::parse(text)?;
    let mut needs_baseline = false;
    let mut pending: Vec<_> = remotes
        .iter()
        .map(|r| (r.clone(), Vec::<String>::new()))
        .collect();
    let mut visited = BTreeSet::new();
    while let Some((remote, mut ancestors)) = pending.pop() {
        let remote = remote.strip_prefix("rclone:").unwrap_or(&remote);
        if Path::new(remote).is_absolute() || remote.starts_with(":local:") {
            continue;
        }
        ensure!(
            !remote.starts_with(':'),
            "Use a named connection instead of an inline backend so transport security can be checked"
        );
        let Some((name, _)) = remote.split_once(':') else {
            continue;
        };
        ensure!(
            !name.contains([',', '=']),
            "Use named connections without inline overrides so transport security can be checked"
        );
        ensure!(
            !ancestors.iter().any(|parent| parent == name) && ancestors.len() < 32,
            "Connection wrappers contain a cycle or are nested too deeply"
        );
        if !visited.insert(name.to_owned()) {
            continue;
        }
        ensure!(
            visited.len() <= 128,
            "Too many nested connections to inspect safely"
        );
        ancestors.push(name.to_owned());
        let kind = env(
            command,
            &format!("RCLONE_CONFIG_{}_TYPE", name.to_ascii_uppercase()),
        )
        .unwrap_or_else(|| document.get(name, "type").to_owned());
        transport_options(command, &document, name, &kind)?;
        if kind == "webdav" {
            let address = option(command, &document, name, "url", "webdav");
            webdav_url(&address)?;
            needs_baseline |= url::Url::parse(&address)?.scheme() == "https";
        }
        needs_baseline |= matches!(kind.as_str(), "swift" | "netstorage" | "seafile" | "ulozto");
        let children = if matches!(
            kind.as_str(),
            "crypt" | "alias" | "chunker" | "compress" | "hasher" | "cache"
        ) {
            vec![option(command, &document, name, "remote", &kind)]
        } else if kind == "union" || kind == "combine" {
            upstreams(
                &option(command, &document, name, "upstreams", &kind),
                kind == "combine",
            )?
        } else {
            Vec::new()
        };
        pending.extend(children.into_iter().map(|r| (r, ancestors.clone())));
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
    fn effective_transport_rejects_overrides_and_traverses_only_used_upstreams() {
        let mut cmd = Command::new("rclone");
        for flag in ["no_check_certificate", "allow_https_downgrade"] {
            for prefix in ["global", "override"] {
                let text =
                    format!("[dav]\ntype=webdav\nurl=https://example.org\n{prefix}.{flag}=true\n");
                assert!(check_document(&text, &["dav:".into()], &cmd).is_err());
            }
        }
        let text = "[combo]\ntype=union\nupstreams=hidden: /tmp/local\n[unrelated]\ntype=webdav\nurl=http://example.org\n";
        cmd.env("RCLONE_CONFIG_HIDDEN_TYPE", "webdav");
        cmd.env("RCLONE_CONFIG_HIDDEN_URL", "http://example.org");
        assert!(check_document(text, &["combo:".into()], &cmd).is_err());
        cmd.env("RCLONE_CONFIG_HIDDEN_URL", "https://example.org");
        assert!(check_document(text, &["combo:".into()], &cmd).unwrap());
        let combined = text
            .replace("type=union", "type=combine")
            .replace("hidden: /tmp/local", "cloud=hidden: local=/tmp/local");
        assert!(check_document(&combined, &["combo:".into()], &cmd).unwrap());
        for upstream in [
            ":webdav,url=http://example.org:",
            "hidden,override.no_check_certificate=true:",
            "\"hidden:with spaces\"",
            "combo:",
        ] {
            let config = format!("[combo]\ntype=union\nupstreams={upstream} /tmp/local\n");
            assert!(
                check_document(&config, &["combo:".into()], &cmd).is_err(),
                "{upstream}"
            );
        }
    }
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
