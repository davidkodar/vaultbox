//! Real loopback protocol tests. Never read personal configuration or use cloud accounts.
use crate::{
    jobs::Task,
    operations::{self, Output},
};
use std::{
    fs,
    net::{TcpListener, TcpStream},
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::atomic::AtomicBool,
    thread,
    time::{Duration, Instant},
};

fn isolated(name: &str) -> bool {
    if std::env::var("VAULTBOX_PROVIDER_TEST_CHILD").as_deref() == Ok(name) {
        return false;
    }
    let home = tempfile::tempdir().unwrap();
    let output = Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            &format!("provider_tests::{name}"),
            "--ignored",
            "--nocapture",
        ])
        .env_clear()
        .env("PATH", std::env::var_os("PATH").unwrap())
        .env("HOME", home.path())
        .env("XDG_CONFIG_HOME", home.path().join("config"))
        .env("XDG_CACHE_HOME", home.path().join("cache"))
        .env("XDG_STATE_HOME", home.path().join("state"))
        .env("VAULTBOX_PROVIDER_TEST_CHILD", name)
        .env("RCLONE_LOW_LEVEL_RETRIES", "1")
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    true
}
fn command(cmd: &mut Command) -> String {
    let output = cmd.output().unwrap();
    assert!(
        output.status.success(),
        "Fixture command failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).unwrap()
}
struct Server {
    child: Child,
    address: String,
    log: PathBuf,
}
impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}
impl Server {
    fn start(root: &Path, protocol: &str, extra: &[&str]) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap().to_string();
        drop(listener);
        let log = root.join("server.log");
        let config = root.join("server.conf");
        fs::write(&config, "").unwrap();
        let child = Command::new("rclone")
            .args(["serve", protocol])
            .arg(root.join("remote"))
            .arg("--config")
            .arg(config)
            .args(["--addr", &address, "--dir-cache-time", "0s", "--log-file"])
            .arg(&log)
            .args(extra)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let mut server = Self {
            child,
            address,
            log,
        };
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            if TcpStream::connect(&server.address).is_ok() {
                break;
            }
            assert!(
                server.child.try_wait().unwrap().is_none() && Instant::now() < deadline,
                "Fixture server did not start: {}",
                fs::read_to_string(&server.log).unwrap_or_default()
            );
            thread::sleep(Duration::from_millis(25));
        }
        server
    }
}
fn run(root: &Path, task: Task) -> anyhow::Result<Output> {
    let mut config = vaultbox::Config::defaults(root);
    config.vault_remote = "fixture:".into();
    operations::execute(
        &task,
        &operations::Runtime {
            config: &config,
            password: "",
            rclone_config: Some(&root.join("client.conf")),
        },
        &AtomicBool::new(false),
        |_| {},
    )
}
fn list(root: &Path, directory: &str) -> Vec<operations::FileItem> {
    match run(
        root,
        Task::List {
            directory: directory.into(),
        },
    )
    .unwrap()
    {
        Output::Files { items, .. } => items,
        _ => panic!("Expected file listing"),
    }
}
fn lifecycle(root: &Path) {
    assert!(list(root, "").is_empty());
    assert!(
        run(
            root,
            Task::List {
                directory: "missing-folder".into()
            }
        )
        .is_err()
    );
    run(
        root,
        Task::Mkdir {
            path: "Folder [1] café".into(),
        },
    )
    .unwrap();
    let source = root.join("Photo [1] å.txt");
    fs::write(&source, "fixture contents\n").unwrap();
    run(
        root,
        Task::Upload {
            source: source.clone(),
            directory: "Folder [1] café".into(),
        },
    )
    .unwrap();
    let items = list(root, "Folder [1] café");
    assert_eq!(items.len(), 1);
    assert_eq!(items[0].name, "Photo [1] å.txt");
    assert_eq!(items[0].size, 17);
    assert!(!items[0].is_dir);
    fs::write(&source, "must not overwrite").unwrap();
    assert!(
        run(
            root,
            Task::Upload {
                source,
                directory: "Folder [1] café".into()
            }
        )
        .is_err()
    );
    let original = "Folder [1] café/Photo [1] å.txt";
    let output = root.join("download.txt");
    run(
        root,
        Task::Download {
            path: original.into(),
            destination: output.clone(),
            is_dir: false,
        },
    )
    .unwrap();
    assert_eq!(fs::read_to_string(&output).unwrap(), "fixture contents\n");
    assert!(
        run(
            root,
            Task::Download {
                path: original.into(),
                destination: output,
                is_dir: false
            }
        )
        .is_err()
    );
    run(
        root,
        Task::Rename {
            source: original.into(),
            destination: "Folder [1] café/renamed.txt".into(),
            is_dir: false,
        },
    )
    .unwrap();
    run(
        root,
        Task::Trash {
            source: "Folder [1] café/renamed.txt".into(),
            destination: ".vaultbox-trash/fixture/renamed.txt".into(),
            is_dir: false,
        },
    )
    .unwrap();
    assert!(list(root, "Folder [1] café").is_empty());
    run(
        root,
        Task::Rename {
            source: ".vaultbox-trash/fixture/renamed.txt".into(),
            destination: original.into(),
            is_dir: false,
        },
    )
    .unwrap();
    run(
        root,
        Task::Rename {
            source: "Folder [1] café".into(),
            destination: "Recovered".into(),
            is_dir: true,
        },
    )
    .unwrap();
    assert_eq!(list(root, "Recovered")[0].name, "Photo [1] å.txt");
    let restored = root.join("recovered.txt");
    run(
        root,
        Task::Download {
            path: "Recovered/Photo [1] å.txt".into(),
            destination: restored.clone(),
            is_dir: false,
        },
    )
    .unwrap();
    assert_eq!(fs::read_to_string(restored).unwrap(), "fixture contents\n");
}
fn ssh_key(path: &Path) -> String {
    command(
        Command::new("ssh-keygen")
            .args(["-q", "-t", "ed25519", "-N", "", "-f"])
            .arg(path),
    );
    fs::read_to_string(path.with_extension("pub"))
        .unwrap()
        .split_whitespace()
        .take(2)
        .collect::<Vec<_>>()
        .join(" ")
}

#[test]
#[ignore = "Real loopback SFTP server; requires rclone with host_keys support and ssh-keygen"]
fn sftp_key_auth_host_pinning_and_file_lifecycle() {
    if isolated("sftp_key_auth_host_pinning_and_file_lifecycle") {
        return;
    }
    let d = tempfile::tempdir().unwrap();
    let root = d.path();
    fs::create_dir(root.join("remote")).unwrap();
    let host = root.join("host");
    let host_public = ssh_key(&host);
    let key = root.join("client");
    ssh_key(&key);
    let authorized = key.with_extension("pub");
    let server = Server::start(
        root,
        "sftp",
        &[
            "--key",
            host.to_str().unwrap(),
            "--authorized-keys",
            authorized.to_str().unwrap(),
            "--user",
            "fixture",
        ],
    );
    let port = server.address.rsplit(':').next().unwrap();
    let config = format!(
        "[fixture]\ntype = sftp\nhost = 127.0.0.1\nport = {port}\nuser = fixture\nkey_file = {}\nknown_hosts_file =\nhost_keys = {host_public}\ndisable_hashcheck = true\n",
        key.display()
    );
    fs::write(root.join("client.conf"), &config).unwrap();
    lifecycle(root);
    for unsafe_config in [
        config.replace("known_hosts_file =", "known_hosts_file = none"),
        config.replace(&format!("host_keys = {host_public}"), "host_keys ="),
    ] {
        fs::write(root.join("client.conf"), unsafe_config).unwrap();
        let Err(error) = run(
            root,
            Task::List {
                directory: String::new(),
            },
        ) else {
            panic!("SFTP without server verification must be refused");
        };
        assert!(
            error.to_string().contains("SFTP server verification"),
            "{error}"
        );
    }
    let known_hosts = root.join("known_hosts");
    fs::write(&known_hosts, format!("[127.0.0.1]:{port} {host_public}\n")).unwrap();
    fs::write(
        root.join("client.conf"),
        config.replace(
            "known_hosts_file =",
            &format!("known_hosts_file = {}", known_hosts.display()),
        ),
    )
    .unwrap();
    run(
        root,
        Task::List {
            directory: String::new(),
        },
    )
    .unwrap();
    let wrong = ssh_key(&root.join("untrusted"));
    fs::write(
        root.join("client.conf"),
        config.replace(&host_public, &wrong),
    )
    .unwrap();
    assert!(
        run(
            root,
            Task::List {
                directory: String::new()
            }
        )
        .is_err(),
        "A changed host key must fail closed"
    );
    fs::write(
        root.join("client.conf"),
        config.replace(
            &format!("key_file = {}", key.display()),
            &format!("key_file = {}", root.join("untrusted").display()),
        ),
    )
    .unwrap();
    assert!(
        run(
            root,
            Task::List {
                directory: String::new()
            }
        )
        .is_err(),
        "An unauthorized client key must be rejected"
    );
}

#[test]
#[ignore = "Real loopback WebDAV server; requires rclone and local TCP sockets"]
fn webdav_auth_and_file_lifecycle() {
    if isolated("webdav_auth_and_file_lifecycle") {
        return;
    }
    let d = tempfile::tempdir().unwrap();
    let root = d.path();
    fs::create_dir(root.join("remote")).unwrap();
    let server = Server::start(
        root,
        "webdav",
        &["--user", "fixture", "--pass", "fixture-password"],
    );
    let obscured = command(Command::new("rclone").args(["obscure", "fixture-password"]));
    let config = format!(
        "[fixture]\ntype = webdav\nurl = http://{}/\nvendor = other\nuser = fixture\npass = {}\n",
        server.address,
        obscured.trim()
    );
    fs::write(root.join("client.conf"), &config).unwrap();
    lifecycle(root);
    let wrong = command(Command::new("rclone").args(["obscure", "wrong-fixture-password"]));
    fs::write(
        root.join("client.conf"),
        config.replace(obscured.trim(), wrong.trim()),
    )
    .unwrap();
    assert!(
        run(
            root,
            Task::List {
                directory: String::new()
            }
        )
        .is_err(),
        "Incorrect WebDAV credentials must be rejected"
    );
    let readonly = Server::start(
        root,
        "webdav",
        &[
            "--user",
            "fixture",
            "--pass",
            "fixture-password",
            "--read-only",
        ],
    );
    fs::write(
        root.join("client.conf"),
        config.replace(&server.address, &readonly.address),
    )
    .unwrap();
    assert!(!list(root, "").is_empty());
    let source = root.join("forbidden.txt");
    fs::write(&source, "must not upload").unwrap();
    assert!(
        run(
            root,
            Task::Upload {
                source,
                directory: String::new()
            }
        )
        .is_err()
    );
    assert!(!root.join("remote/forbidden.txt").exists());
}

#[test]
#[ignore = "Checks the installed rclone connector catalog; requires all advertised backends"]
fn advertised_connectors_exist_in_installed_rclone() {
    if isolated("advertised_connectors_exist_in_installed_rclone") {
        return;
    }
    let json = command(Command::new("rclone").args(["config", "providers"]));
    let providers: Vec<serde_json::Value> = serde_json::from_str(&json).unwrap();
    for provider in crate::onboarding::PROVIDERS {
        assert!(
            providers
                .iter()
                .any(|p| p["Name"].as_str() == Some(provider.backend)),
            "Installed rclone lacks {} ({})",
            provider.name,
            provider.backend
        );
    }
    let sftp = providers.iter().find(|p| p["Name"] == "sftp").unwrap();
    for required in ["key_file", "host_keys", "known_hosts_file"] {
        assert!(
            sftp["Options"]
                .as_array()
                .unwrap()
                .iter()
                .any(|o| o["Name"] == required),
            "SFTP setup requires rclone option {required}"
        );
    }
}

#[test]
#[ignore = "Real interrupted loopback WebDAV transfer; requires rclone and local TCP sockets"]
fn webdav_interruption_and_restart_preserve_partial_downloads() {
    if isolated("webdav_interruption_and_restart_preserve_partial_downloads") {
        return;
    }
    interrupted_webdav(false);
}

#[test]
#[ignore = "Real cancelled loopback WebDAV transfer; requires rclone and local TCP sockets"]
fn webdav_cancellation_and_restart_preserve_partial_downloads() {
    if isolated("webdav_cancellation_and_restart_preserve_partial_downloads") {
        return;
    }
    interrupted_webdav(true);
}

fn interrupted_webdav(cancel: bool) {
    use crate::{
        credentials::{Credentials, Retention},
        job_runtime::Runtime,
        jobs::State,
    };
    let d = tempfile::tempdir().unwrap();
    let root = d.path();
    fs::create_dir_all(root.join("remote/payload")).unwrap();
    let data = vec![0x5a; 8 * 1024 * 1024];
    fs::write(root.join("remote/payload/sample.bin"), &data).unwrap();
    let config_dir = PathBuf::from(std::env::var_os("XDG_CONFIG_HOME").unwrap()).join("rclone");
    fs::create_dir_all(&config_dir).unwrap();
    let connect = |server: &Server| {
        fs::write(
            config_dir.join("rclone.conf"),
            format!(
                "[fixture]\ntype = webdav\nurl = http://{}/\nvendor = other\n",
                server.address
            ),
        )
        .unwrap();
    };
    let mut server = Server::start(root, "webdav", &["--bwlimit", "512k"]);
    connect(&server);
    let mut config = vaultbox::Config::defaults(root);
    config.vault_enabled = false;
    config.quota_remote = "fixture:".into();
    config.name = "Local interruption fixture".into();
    config.backup_enabled = false;
    config.repository.clear();
    let profile = vaultbox::catalog::Profile {
        id: "fixture".into(),
        config,
    };
    let journal = root.join("jobs.json");
    let credentials = Credentials::new(root.join("credentials.json"));
    let task = |destination: PathBuf| Task::Download {
        path: "payload".into(),
        destination,
        is_dir: true,
    };
    let launch = |runtime: &mut Runtime, task: Task| {
        assert!(runtime.enqueue_fixture(&profile, task, false));
        let id = runtime.jobs().last().unwrap().id.clone();
        runtime.launch(&id, String::new(), &credentials, Retention::Once, || {});
        assert!(runtime.running());
    };
    let finish = |runtime: &mut Runtime| {
        let deadline = Instant::now() + Duration::from_secs(30);
        while runtime.running() {
            runtime.poll();
            assert!(
                Instant::now() < deadline,
                "Transfer did not settle: {:?}",
                runtime.jobs()
            );
            thread::sleep(Duration::from_millis(20));
        }
        assert!(!runtime.blocked());
    };
    let mut runtime = Runtime::new(journal.clone());
    let interrupted = root.join("interrupted-download");
    launch(&mut runtime, task(interrupted.clone()));
    // Observe actual bytes on disk before dropping the server; no fixed-delay race.
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        runtime.poll();
        let bytes = fs::read_dir(&interrupted)
            .ok()
            .into_iter()
            .flatten()
            .filter_map(Result::ok)
            .filter_map(|entry| entry.metadata().ok())
            .map(|meta| meta.len())
            .sum::<u64>();
        if bytes > 0 {
            break;
        }
        assert!(
            runtime.running() && Instant::now() < deadline,
            "Transfer never produced partial data"
        );
        thread::sleep(Duration::from_millis(20));
    }
    if cancel {
        runtime.request_cancel();
    } else {
        server.child.kill().unwrap();
        server.child.wait().unwrap();
    }
    finish(&mut runtime);
    let expected = if cancel {
        State::Cancelled
    } else {
        State::Failed
    };
    assert_eq!(runtime.jobs().last().unwrap().state, expected);
    assert!(interrupted.is_dir());
    drop(runtime);
    let mut restarted = Runtime::new(journal);
    assert_eq!(restarted.jobs().len(), 1);
    assert_eq!(restarted.jobs()[0].state, expected);
    assert!(!restarted.running());
    // Reusing even an empty partial destination must fail before touching it.
    fs::write(interrupted.join("keep-for-review.txt"), "preserved").unwrap();
    launch(&mut restarted, task(interrupted.clone()));
    finish(&mut restarted);
    assert_eq!(restarted.jobs().last().unwrap().state, State::Failed);
    assert!(
        restarted
            .jobs()
            .last()
            .unwrap()
            .detail
            .contains("already exists")
    );
    assert_eq!(
        fs::read_to_string(interrupted.join("keep-for-review.txt")).unwrap(),
        "preserved"
    );
    let recovered_server = Server::start(root, "webdav", &[]);
    connect(&recovered_server);
    let recovered = root.join("fresh-download");
    launch(&mut restarted, task(recovered.clone()));
    finish(&mut restarted);
    assert_eq!(
        restarted.jobs().last().unwrap().state,
        State::Succeeded,
        "{}",
        restarted.jobs().last().unwrap().detail
    );
    assert_eq!(fs::read(recovered.join("sample.bin")).unwrap(), data);
    assert_eq!(
        fs::read_to_string(interrupted.join("keep-for-review.txt")).unwrap(),
        "preserved"
    );
    assert_eq!(
        fs::read(root.join("remote/payload/sample.bin")).unwrap(),
        data
    );
}

#[test]
#[ignore = "Real loopback TLS server; requires rclone 1.76+, openssl and local TCP sockets"]
fn webdav_tls_policy_rejects_certificate_and_downgrade_overrides() {
    if isolated("webdav_tls_policy_rejects_certificate_and_downgrade_overrides") {
        return;
    }
    let d = tempfile::tempdir().unwrap();
    let root = d.path();
    fs::create_dir(root.join("remote")).unwrap();
    let cert = root.join("cert.pem");
    let key = root.join("key.pem");
    command(
        Command::new("openssl")
            .args([
                "req",
                "-x509",
                "-newkey",
                "rsa:2048",
                "-nodes",
                "-days",
                "1",
                "-subj",
                "/CN=localhost",
                "-keyout",
            ])
            .arg(&key)
            .arg("-out")
            .arg(&cert),
    );
    let server = Server::start(
        root,
        "webdav",
        &[
            "--cert",
            cert.to_str().unwrap(),
            "--key",
            key.to_str().unwrap(),
        ],
    );
    let config = format!("[fixture]\ntype=webdav\nurl=https://{}/\n", server.address);
    fs::write(root.join("client.conf"), &config).unwrap();
    let error = run(
        root,
        Task::List {
            directory: String::new(),
        },
    )
    .err()
    .unwrap();
    assert!(format!("{error:#}").contains("certificate"), "{error:#}");
    for prefix in ["override", "global"] {
        for flag in ["no_check_certificate", "allow_https_downgrade"] {
            fs::write(
                root.join("client.conf"),
                format!("{config}{prefix}.{flag}=true\n"),
            )
            .unwrap();
            let error = run(
                root,
                Task::List {
                    directory: String::new(),
                },
            )
            .err()
            .unwrap();
            assert!(
                format!("{error:#}").contains("unsafe override"),
                "{error:#}"
            );
        }
    }
    fs::write(
        root.join("client.conf"),
        "[fixture]\ntype=union\nupstreams=:webdav,url=http://example.org: /tmp/unused\n",
    )
    .unwrap();
    let error = run(
        root,
        Task::List {
            directory: String::new(),
        },
    )
    .err()
    .unwrap();
    assert!(format!("{error:#}").contains("inline backend"), "{error:#}");
}
