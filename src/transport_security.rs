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
    // Share the remaining endpoint checks (query/fragment/control characters)
    // with every other backend so onboarding and admission can never disagree.
    endpoint_url(value)?;
    Ok(())
}
fn env(command: &Command, key: &str) -> Option<String> {
    match command.get_envs().find(|(k, _)| *k == key) {
        Some((_, value)) => value.map(|v| v.to_string_lossy().into_owned()),
        None => std::env::var(key).ok(),
    }
}
/// Resolve an option exactly the way rclone v1.76 resolves it at runtime:
/// backend-wide environment (`RCLONE_<BACKEND>_<KEY>`) beats per-remote
/// environment (`RCLONE_CONFIG_<NAME>_<KEY>`), which beats the config file.
/// Verified against rclone v1.76.0: with conflicting values the backend-wide
/// value is the one the backend actually uses (an empty backend-wide value is
/// an error there, not "unset"), so admission must evaluate the same winner —
/// otherwise Vaultbox can approve an HTTPS endpoint while rclone dials HTTP.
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
            "RCLONE_{}_{}",
            backend.to_ascii_uppercase(),
            key.to_ascii_uppercase()
        ),
    )
    .or_else(|| {
        env(
            command,
            &format!(
                "RCLONE_CONFIG_{}_{}",
                name.to_ascii_uppercase(),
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
// SFTP can bypass rclone's host-key callback through `ssh`, or override
// pinned keys with known_hosts_file=none. Keep admission and diagnostics on
// this same policy; configured keys alone are not evidence of verification.
fn sftp_identity(
    command: &Command,
    document: &crate::rclone_document::Document<'_>,
    name: &str,
) -> Result<()> {
    for key in ["ssh", "known_hosts_file", "host_keys", "pin_host_key"] {
        let flag = format!("--sftp-{}", key.replace('_', "-"));
        ensure!(
            !command.get_args().any(|arg| {
                let arg = arg.to_string_lossy();
                arg == flag || arg.starts_with(&format!("{flag}="))
            }) && env(
                command,
                &format!("RCLONE_SFTP_{}", key.to_ascii_uppercase())
            )
            .is_none(),
            "SFTP server verification cannot use command-line or global environment overrides. Store verified host keys or a known-hosts file in the named connection instead"
        );
    }
    ensure!(
        option(command, document, name, "ssh", "sftp")
            .trim()
            .is_empty(),
        "External SSH commands have their own server-verification rules which Vaultbox cannot inspect. Use rclone's built-in SFTP connection with verified host keys or a known-hosts file"
    );
    ensure!(
        disabled(&option(command, document, name, "pin_host_key", "sftp")),
        "Automatic SFTP host-key acceptance is not allowed. Verify the server's public key through a trusted source and save it as a pinned host key before connecting"
    );
    let known_hosts = option(command, document, name, "known_hosts_file", "sftp");
    ensure!(
        !known_hosts.trim().eq_ignore_ascii_case("none"),
        "SFTP server verification is disabled (known_hosts_file=none), even if pinned keys are present. Remove this setting and configure verified pinned host keys or a known-hosts file before connecting"
    );
    ensure!(
        !known_hosts.trim().is_empty()
            || !option(command, document, name, "host_keys", "sftp")
                .trim()
                .is_empty(),
        "SFTP server verification is missing. Configure verified pinned host keys or a known-hosts file before connecting"
    );
    Ok(())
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
/// Shared endpoint validator for configurable backend URLs: HTTPS only (numeric
/// loopback HTTP excepted), no URL credentials, query tokens or fragments.
/// Used identically by guided setup and by process admission.
pub(crate) fn endpoint_url(value: &str) -> Result<()> {
    let url = url::Url::parse(value)
        .map_err(|_| anyhow::anyhow!("Use an explicit HTTPS endpoint address"))?;
    let local = matches!(url.host(), Some(url::Host::Ipv4(ip)) if ip.is_loopback())
        || matches!(url.host(), Some(url::Host::Ipv6(ip)) if ip.is_loopback());
    ensure!(
        url.host().is_some()
            && (url.scheme() == "https" || (url.scheme() == "http" && local))
            && url.username().is_empty()
            && url.password().is_none()
            && url.query().is_none()
            && url.fragment().is_none()
            && !value.chars().any(char::is_control),
        "Storage endpoints require HTTPS and cannot contain URL credentials or query tokens. Plain HTTP is allowed only on numeric loopback addresses."
    );
    Ok(())
}

fn backend_transport(
    command: &Command,
    document: &crate::rclone_document::Document<'_>,
    name: &str,
    kind: &str,
) -> Result<()> {
    let keys: &[&str] = match kind {
        "s3" => &["endpoint", "download_url", "sts_endpoint"],
        "b2" => &["endpoint", "download_url"],
        "azureblob" => &["endpoint"],
        "swift" => &["auth", "storage_url"],
        "seafile" | "webdav" => &["url"],
        "ftp" => &["tls", "explicit_tls", "no_check_certificate"],
        _ => &[],
    };
    for key in keys {
        let flag = format!("--{kind}-{}", key.replace('_', "-"));
        ensure!(!command.get_args().take_while(|a| *a != "--").any(|a| a == flag.as_str() || a.to_string_lossy().starts_with(&format!("{flag}="))),
            "Store transport settings in the named connection so they can be inspected; command-line endpoint/TLS overrides are not supported");
        if kind != "ftp" {
            let value = option(command, document, name, key, kind);
            if !value.is_empty() {
                endpoint_url(&value)?;
            }
        }
    }
    if kind == "ftp" {
        let enabled = |key| {
            matches!(
                option(command, document, name, key, kind)
                    .to_ascii_lowercase()
                    .as_str(),
                "true" | "1" | "yes" | "on"
            )
        };
        ensure!(
            enabled("tls") ^ enabled("explicit_tls"),
            "FTP requires either implicit or explicit TLS. Plain FTP is not supported; configure FTPS or SFTP instead."
        );
        ensure!(
            disabled(&option(
                command,
                document,
                name,
                "no_check_certificate",
                kind
            )),
            "FTPS requires server certificate verification"
        );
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
        backend_transport(command, &document, name, &kind)?;
        if kind == "sftp" {
            sftp_identity(command, &document, name)?;
            needs_baseline = true;
        }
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
        && !args.first().is_some_and(|a| a == "version")
        && (args.first().is_some_and(|a| a == "rcd")
            || args
                .iter()
                .take_while(|a| a.as_str() != "--")
                .any(|a| a == "--rc" || a == "--rc=true")
            || env(command, "RCLONE_RC").is_some_and(|v| !disabled(&v)))
    {
        crate::tool_checks::require_rclone_security(Path::new(command.get_program()), cancel)?;
    }
    if program == "rclone"
        && args
            .first()
            .is_some_and(|a| matches!(a.as_str(), "version" | "rc" | "config" | "obscure"))
    {
        return Ok(());
    }
    if program == "restic" && !args.iter().any(|a| a.starts_with("rclone:")) {
        let repo = args
            .windows(2)
            .find(|a| a[0] == "-r" || a[0] == "--repo")
            .map(|a| a[1].as_str())
            .or_else(|| args.iter().find_map(|arg| arg.strip_prefix("--repo=")));
        if let Some(repo) = repo {
            let address = repo
                .strip_prefix("rest:")
                .or_else(|| repo.strip_prefix("s3:"));
            if let Some(address) = address.filter(|a| a.contains("://")) {
                endpoint_url(address)?;
            }
        }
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
        .or_else(|| {
            args.iter()
                .find_map(|a| a.strip_prefix("--config=").map(PathBuf::from))
        })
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
    fn configurable_endpoints_and_ftps_must_be_secure_including_overrides() {
        let command = Command::new("rclone");
        for document in [
            "[box]\ntype=s3\nendpoint=http://example.invalid\n",
            "[box]\ntype=ftp\n",
            "[box]\ntype=ftp\ntls=true\nno_check_certificate=true\n",
            "[box]\ntype=s3\ndownload_url=http://example.invalid\n",
        ] {
            assert!(check_document(document, &["box:".into()], &command).is_err());
        }
        let s3 = "[box]\ntype=s3\nendpoint=https://example.invalid\n[wrapped]\ntype=crypt\nremote=box:files\n";
        assert!(check_document(s3, &["wrapped:".into()], &command).is_ok());
        let mut override_command = Command::new("rclone");
        override_command.env("RCLONE_CONFIG_BOX_ENDPOINT", "http://example.invalid");
        assert!(check_document(s3, &["wrapped:".into()], &override_command).is_err());
        assert!(
            check_document(
                "[box]\ntype=ftp\nexplicit_tls=true\n",
                &["box:".into()],
                &command
            )
            .is_ok()
        );
    }

    #[test]
    fn conflicting_env_overrides_resolve_like_rclone_backend_wide_first() {
        // rclone v1.76 runtime precedence (verified against the binary): the
        // backend-wide RCLONE_<BACKEND>_<KEY> wins over the per-remote
        // RCLONE_CONFIG_<NAME>_<KEY>, which wins over the config file.
        let document = "[dav]\ntype=webdav\nurl=https://document.invalid/dav\n[wrapped]\ntype=crypt\nremote=dav:files\n";
        // Backend-wide HTTP must be rejected even when the per-remote override is HTTPS.
        let mut cmd = Command::new("rclone");
        cmd.env("RCLONE_CONFIG_DAV_URL", "https://per-remote.invalid/dav")
            .env("RCLONE_WEBDAV_URL", "http://backend-wide.invalid/dav");
        assert!(check_document(document, &["dav:".into()], &cmd).is_err());
        assert!(check_document(document, &["wrapped:".into()], &cmd).is_err());
        // Reverse conflict: backend-wide HTTPS wins, the per-remote HTTP is shadowed.
        let mut cmd = Command::new("rclone");
        cmd.env("RCLONE_CONFIG_DAV_URL", "http://per-remote.invalid/dav")
            .env("RCLONE_WEBDAV_URL", "https://backend-wide.invalid/dav");
        assert!(check_document(document, &["dav:".into()], &cmd).is_ok());
        // Agreement on HTTPS passes; either single HTTP source fails.
        let mut cmd = Command::new("rclone");
        cmd.env("RCLONE_CONFIG_DAV_URL", "https://per-remote.invalid/dav")
            .env("RCLONE_WEBDAV_URL", "https://backend-wide.invalid/dav");
        assert!(check_document(document, &["dav:".into()], &cmd).is_ok());
        for (key, value) in [
            ("RCLONE_CONFIG_DAV_URL", "http://per-remote.invalid/dav"),
            ("RCLONE_WEBDAV_URL", "http://backend-wide.invalid/dav"),
        ] {
            let mut cmd = Command::new("rclone");
            cmd.env(key, value);
            assert!(
                check_document(document, &["dav:".into()], &cmd).is_err(),
                "{key}"
            );
        }
        // S3 endpoint conflicts, direct and wrapped.
        let s3 = "[box]\ntype=s3\nendpoint=https://document.invalid\n[wrapped]\ntype=crypt\nremote=box:files\n";
        let mut cmd = Command::new("rclone");
        cmd.env("RCLONE_CONFIG_BOX_ENDPOINT", "https://per-remote.invalid")
            .env("RCLONE_S3_ENDPOINT", "http://backend-wide.invalid");
        assert!(check_document(s3, &["box:".into()], &cmd).is_err());
        assert!(check_document(s3, &["wrapped:".into()], &cmd).is_err());
    }

    #[test]
    fn conflicting_ftp_tls_env_uses_the_backend_wide_winner() {
        // Document enables implicit TLS; a backend-wide RCLONE_FTP_TLS=false wins
        // over a per-remote RCLONE_CONFIG_FTP_TLS=true, so the XOR check must fail.
        let doc = "[ftp]\ntype=ftp\ntls=true\n";
        let mut cmd = Command::new("rclone");
        cmd.env("RCLONE_CONFIG_FTP_TLS", "true")
            .env("RCLONE_FTP_TLS", "false");
        assert!(check_document(doc, &["ftp:".into()], &cmd).is_err());
        // Reverse: backend-wide true wins over per-remote false and the document.
        let mut cmd = Command::new("rclone");
        cmd.env("RCLONE_CONFIG_FTP_TLS", "false")
            .env("RCLONE_FTP_TLS", "true");
        assert!(check_document(doc, &["ftp:".into()], &cmd).is_ok());
        // Certificate-verification conflict through the same resolver: the
        // backend-wide RCLONE_FTP_NO_CHECK_CERTIFICATE=true wins and must fail.
        let doc = "[ftp]\ntype=ftp\nexplicit_tls=true\n";
        let mut cmd = Command::new("rclone");
        cmd.env("RCLONE_CONFIG_FTP_NO_CHECK_CERTIFICATE", "false")
            .env("RCLONE_FTP_NO_CHECK_CERTIFICATE", "true");
        assert!(check_document(doc, &["ftp:".into()], &cmd).is_err());
        let mut cmd = Command::new("rclone");
        cmd.env("RCLONE_CONFIG_FTP_NO_CHECK_CERTIFICATE", "true")
            .env("RCLONE_FTP_NO_CHECK_CERTIFICATE", "false");
        assert!(check_document(doc, &["ftp:".into()], &cmd).is_ok());
    }

    #[test]
    fn rc_startup_checks_version_even_without_a_remote() {
        use std::os::unix::fs::PermissionsExt;
        let root = tempfile::tempdir().unwrap();
        let tool = root.path().join("rclone");
        std::fs::write(&tool, "#!/bin/sh\necho 'rclone v1.75.2'\n").unwrap();
        std::fs::set_permissions(&tool, std::fs::Permissions::from_mode(0o700)).unwrap();
        let mut command = Command::new(&tool);
        command.args(["rcd", "--rc-addr", "unix:///tmp/fixture.sock"]);
        assert!(
            prepare(&command, &std::sync::atomic::AtomicBool::new(false))
                .unwrap_err()
                .to_string()
                .contains("1.76.0")
        );
    }

    #[test]
    fn sftp_verification_rejects_disabled_or_uninspectable_trust() {
        let safe = "[box]\ntype=sftp\nhost_keys=ssh-ed25519 fixture\n[wrapped]\ntype=crypt\nremote=box:vault\n";
        let command = Command::new("rclone");
        assert!(check_document(safe, &["wrapped:".into()], &command).unwrap());
        for extra in [
            "known_hosts_file=none",
            "ssh=ssh -o StrictHostKeyChecking=no server",
            "pin_host_key=true",
        ] {
            let config = safe.replace("type=sftp", &format!("type=sftp\n{extra}"));
            assert!(check_document(&config, &["wrapped:".into()], &command).is_err());
        }
        let missing = "[box]\ntype=sftp\n";
        assert!(check_document(missing, &["box:".into()], &command).is_err());
        assert!(
            check_document(
                &format!("{missing}known_hosts_file=/fixture/known_hosts\n"),
                &["box:".into()],
                &command
            )
            .unwrap()
        );
        // Unsafe unused accounts do not prevent unrelated connections.
        check_document(safe, &["/tmp/local".into()], &command).unwrap();
    }
    #[test]
    fn sftp_overrides_cannot_bypass_named_connection_policy() {
        let config = "[box]\ntype=sftp\nhost_keys=ssh-ed25519 fixture\n";
        for (key, value) in [
            ("KNOWN_HOSTS_FILE", "none"),
            ("SSH", "ssh -o StrictHostKeyChecking=no server"),
            ("PIN_HOST_KEY", "true"),
            ("HOST_KEYS", ""),
        ] {
            let mut command = Command::new("rclone");
            command.env(format!("RCLONE_CONFIG_BOX_{key}"), value);
            assert!(
                check_document(config, &["box:".into()], &command).is_err(),
                "{key}"
            );
            let mut command = Command::new("rclone");
            command.env(format!("RCLONE_SFTP_{key}"), value);
            assert!(
                check_document(config, &["box:".into()], &command).is_err(),
                "{key}"
            );
            for args in [
                vec![format!(
                    "--sftp-{}={value}",
                    key.to_ascii_lowercase().replace('_', "-")
                )],
                vec![
                    format!("--sftp-{}", key.to_ascii_lowercase().replace('_', "-")),
                    value.into(),
                ],
            ] {
                let mut command = Command::new("rclone");
                command.args(args);
                assert!(check_document(config, &["box:".into()], &command).is_err());
            }
        }
        let mut command = Command::new("rclone");
        command.env("RCLONE_CONFIG_BOX_KNOWN_HOSTS_FILE", "/fixture/known_hosts");
        check_document(config, &["box:".into()], &command).unwrap();
    }
    #[test]
    fn storage_launch_blocks_unverified_sftp_before_starting_process() {
        use std::{fs, os::unix::fs::PermissionsExt, sync::atomic::AtomicBool};
        let temp = tempfile::tempdir().unwrap();
        let config = temp.path().join("connection.conf");
        fs::write(
            &config,
            "[box]\ntype=sftp\nknown_hosts_file=none\nhost_keys=fixture\n",
        )
        .unwrap();
        let tool = temp.path().join("rclone");
        let marker = temp.path().join("started");
        fs::write(&tool, "#!/bin/sh\ntouch \"$MARKER\"\n").unwrap();
        fs::set_permissions(&tool, fs::Permissions::from_mode(0o700)).unwrap();
        for equals in [false, true] {
            let mut command = Command::new(&tool);
            command.arg("lsjson").arg("box:").env("MARKER", &marker);
            if equals {
                command.arg(format!("--config={}", config.display()));
            } else {
                command.arg("--config").arg(&config);
            }
            let Err(error) = crate::storage_process::spawn(&mut command, &AtomicBool::new(false))
            else {
                panic!("unverified SFTP must not launch");
            };
            assert!(
                error.to_string().contains("verification is disabled"),
                "{error}"
            );
            assert!(!marker.exists());
        }
    }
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

    #[test]
    fn endpoint_validator_rejects_query_fragments_credentials_and_plaintext() {
        // Guided setup and launch-time admission share endpoint_url, so these
        // must be rejected identically in both paths.
        for url in [
            "https://example.invalid/bucket?token=SECRET",
            "https://example.invalid/bucket#frag",
            "https://user:SECRET@example.invalid/bucket",
            "https://user@example.invalid/bucket",
            "http://example.invalid/bucket",
            "http://192.168.1.10/bucket",
            "https://",
            "ftp://example.invalid/",
            "https://exa\tmple.invalid/",
        ] {
            assert!(endpoint_url(url).is_err(), "endpoint_url accepted {url:?}");
            assert!(webdav_url(url).is_err(), "webdav_url accepted {url:?}");
        }
        for url in [
            "https://example.invalid/bucket",
            "https://example.invalid/bucket/path",
            "http://127.0.0.1:8080/dav",
            "http://[::1]:8080/dav",
        ] {
            endpoint_url(url).unwrap();
            webdav_url(url).unwrap();
        }
        // Query tokens and fragments are rejected through named remotes and wrappers.
        let text = "[dav]\ntype=webdav\nurl=https://example.invalid/dav?token=SECRET\n[wrapped]\ntype=crypt\nremote=dav:files\n";
        assert!(check_document(text, &["dav:".into()], &Command::new("rclone")).is_err());
        assert!(check_document(text, &["wrapped:".into()], &Command::new("rclone")).is_err());
        let s3 = "[box]\ntype=s3\nendpoint=https://example.invalid#frag\n";
        assert!(check_document(s3, &["box:".into()], &Command::new("rclone")).is_err());
        // Onboarding accepts exactly what admission accepts.
        assert!(endpoint_url("https://s3.example.invalid").is_ok());
        assert!(endpoint_url("https://s3.example.invalid?token=x").is_err());
    }
}
