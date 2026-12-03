use anyhow::{Context, Result, bail, ensure};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    fs,
    io::{Read, Write},
    os::unix::{fs::PermissionsExt, net::UnixStream, process::CommandExt},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc::{self, Receiver, Sender},
    },
    thread,
    time::{Duration, Instant},
};
use zeroize::Zeroizing;

#[derive(Clone, Copy, PartialEq)]
pub struct Provider {
    pub name: &'static str,
    pub backend: &'static str,
    pub guide: &'static str,
    pub url: &'static str,
}
impl Provider {
    pub fn oauth(self) -> bool {
        matches!(self.backend, "drive" | "onedrive" | "dropbox")
    }
    fn parameters(self, read_only: bool, renewal: bool) -> Value {
        let mut params = json!({});
        if self.oauth() {
            params["config_is_local"] = json!(true);
            if !renewal && self.backend == "drive" {
                params["scope"] = json!(if read_only { "drive.readonly" } else { "drive" });
            }
        }
        params
    }
    pub fn authorization(self) -> &'static str {
        match self.backend {
            "drive" | "onedrive" | "dropbox" => "Browser sign-in",
            "sftp" => "SSH key",
            "webdav" => "App password",
            "iclouddrive" => "Apple Account + verification",
            _ => "Restricted access key",
        }
    }
    pub fn revoke_url(self) -> Option<&'static str> {
        match self.backend {
            "drive" => Some("https://myaccount.google.com/connections"),
            "onedrive" => Some("https://account.live.com/consent/Manage"),
            "dropbox" => Some("https://www.dropbox.com/account/connected_apps"),
            _ => None,
        }
    }
    pub fn allows_question(self, question: &Question) -> bool {
        !self.oauth()
            || !(question.is_password
                || question.sensitive
                || ["password", "token", "client_secret"]
                    .iter()
                    .any(|name| question.name.to_ascii_lowercase().contains(name)))
    }
}
pub const PROVIDERS: &[Provider] = &[
    Provider {
        name: "Google Drive",
        backend: "drive",
        guide: "Sign in with Google in your browser. Vaultbox currently uses rclone's shared Google connection, so Google's consent screen may name rclone. You do not need a developer account or your own client ID. If asked whether to continue with the shared client, choose Yes. Select the Google account and Drive you want to connect.",
        url: "https://rclone.org/drive/",
    },
    Provider {
        name: "Microsoft OneDrive",
        backend: "onedrive",
        guide: "Sign in with Microsoft in your browser, then select your personal or work/school drive. Organization policy may require administrator approval.",
        url: "https://rclone.org/onedrive/",
    },
    Provider {
        name: "iCloud Drive",
        backend: "iclouddrive",
        guide: "Use your Apple account and complete two-factor authentication. Enable Access iCloud Data on the Web. Advanced Data Protection can require approval on a trusted Apple device. Authentication may need renewing later.",
        url: "https://rclone.org/iclouddrive/",
    },
    Provider {
        name: "Hetzner Storage Box",
        backend: "sftp",
        guide: "Use the Storage Box hostname, username, SSH port 23, and an existing SSH key. Verify the server public key with Hetzner before trusting it. Encrypted private keys should be unlocked in ssh-agent.",
        url: "https://rclone.org/sftp/",
    },
    Provider {
        name: "Nextcloud / WebDAV",
        backend: "webdav",
        guide: "Use your server's HTTPS WebDAV URL and an app password if two-factor authentication is enabled. Choose Nextcloud as the vendor when asked.",
        url: "https://rclone.org/webdav/",
    },
    Provider {
        name: "Dropbox",
        backend: "dropbox",
        guide: "Authorize access in your browser. Optional client ID and secret can normally be left blank to use rclone's standard client.",
        url: "https://rclone.org/dropbox/",
    },
    Provider {
        name: "S3-compatible storage",
        backend: "s3",
        guide: "Choose the S3 vendor and supply its endpoint, region, and access credentials. Use credentials limited to the buckets you intend to manage.",
        url: "https://rclone.org/s3/",
    },
    Provider {
        name: "Backblaze B2",
        backend: "b2",
        guide: "Use a Backblaze application key ID and application key with access to the intended bucket.",
        url: "https://rclone.org/b2/",
    },
    Provider {
        name: "SFTP server",
        backend: "sftp",
        guide: "Enter your server, username, SSH key path, and a verified host public key. The wizard never blindly accepts a server fingerprint.",
        url: "https://rclone.org/sftp/",
    },
];
#[derive(Clone, Deserialize, Default)]
#[serde(default, rename_all = "PascalCase")]
pub struct Question {
    pub name: String,
    pub help: String,
    pub default: Value,
    pub default_str: String,
    pub examples: Vec<Example>,
    pub required: bool,
    pub is_password: bool,
    pub sensitive: bool,
    pub exclusive: bool,
}
#[derive(Clone, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct Example {
    pub value: String,
    pub help: String,
}
#[derive(Clone, Deserialize, Default)]
#[serde(default, rename_all = "PascalCase")]
pub struct Step {
    pub state: String,
    pub option: Option<Question>,
    pub error: String,
}
pub enum Message {
    Step(Step),
    BrowserUrl(String),
    ConfigPath(PathBuf),
    Verified,
    Saved,
    Error(String),
    History(crate::history::Entry),
    HistoryError(String),
}
enum Input {
    Answer(Zeroizing<String>),
    Verify,
    Save(PathBuf),
}
#[derive(Clone)]
pub struct Audit {
    pub path: PathBuf,
    pub provider_id: String,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Phase {
    Choose,
    Configure,
    Verify,
    Connect,
    Saved,
}
pub struct Wizard {
    pub audit: Option<Audit>,
    pub completed: Vec<crate::history::Entry>,
    pub history_error: Option<String>,
    pub renewal: bool,
    pub same_account: bool,
    pub storage_ack: bool,
    pub icloud_consent: bool,
    pub account_confirmed: bool,
    pub read_only: bool,
    pub browser_url: Option<String>,
    pub provider: usize,
    pub name: String,
    pub remote: String,
    pub host: String,
    pub user: String,
    pub key_file: String,
    pub host_key: String,
    pub port: String,
    started: bool,
    busy: bool,
    saving: bool,
    step: Option<Step>,
    pub answer: String,
    verified: bool,
    saved: bool,
    pub error: Option<String>,
    pub config_path: Option<PathBuf>,
    rx: Option<Receiver<Message>>,
    tx: Option<Sender<Input>>,
    cancel: Arc<AtomicBool>,
}
impl Wizard {
    pub fn phase(&self) -> Phase {
        if self.saved {
            Phase::Saved
        } else if !self.started {
            Phase::Choose
        } else if self.step.as_ref().is_none_or(|s| !s.state.is_empty()) {
            Phase::Configure
        } else if !self.verified {
            Phase::Verify
        } else {
            Phase::Connect
        }
    }
    pub fn cancel(&self) {
        self.cancel.store(true, Ordering::Relaxed);
    }
    pub fn busy(&self) -> bool {
        self.busy
    }
    pub fn saving(&self) -> bool {
        self.saving
    }
    pub fn step(&self) -> Option<&Step> {
        self.step.as_ref()
    }
    pub fn can_submit(&self) -> bool {
        !self.busy
            && self.phase() == Phase::Configure
            && self
                .step
                .as_ref()
                .and_then(|s| s.option.as_ref())
                .is_some_and(|q| {
                    PROVIDERS[self.provider].allows_question(q)
                        && (!q.required || !self.answer.is_empty())
                })
    }
    pub fn can_verify(&self) -> bool {
        !self.busy && matches!(self.phase(), Phase::Verify | Phase::Connect)
    }
    pub fn can_save(&self) -> bool {
        !self.busy
            && self.phase() == Phase::Connect
            && self.storage_ack
            && (!PROVIDERS[self.provider].oauth() || self.account_confirmed)
            && (!self.renewal || self.same_account)
    }
    pub fn new(remote: String) -> Self {
        let home = PathBuf::from(std::env::var_os("HOME").unwrap_or_default());
        Self {
            audit: None,
            completed: Vec::new(),
            history_error: None,
            renewal: false,
            same_account: false,
            storage_ack: false,
            icloud_consent: false,
            account_confirmed: false,
            read_only: true,
            browser_url: None,
            provider: 0,
            name: "Google Drive".into(),
            remote,
            host: String::new(),
            user: String::new(),
            key_file: home.join(".ssh/id_ed25519").display().to_string(),
            host_key: String::new(),
            port: "23".into(),
            started: false,
            busy: false,
            saving: false,
            step: None,
            answer: String::new(),
            verified: false,
            saved: false,
            error: None,
            config_path: None,
            rx: None,
            tx: None,
            cancel: Arc::new(AtomicBool::new(false)),
        }
    }
    pub fn begin(&mut self) -> Result<()> {
        ensure!(
            self.phase() == Phase::Choose && !self.busy,
            "Setup has already started"
        );
        ensure!(
            valid_name(&self.remote),
            "Remote name must contain only letters, digits, underscores or hyphens"
        );
        ensure!(
            !self.name.trim().is_empty(),
            "Give this account a display name"
        );
        let provider = PROVIDERS[self.provider];
        ensure!(
            provider.backend != "iclouddrive" || self.icloud_consent,
            "Review and accept the iCloud sign-in method before continuing"
        );
        ensure!(
            crate::cloud_store::enabled(),
            "Set up encrypted cloud credential storage in Settings → Credentials before connecting an account"
        );
        let mut params = provider.parameters(self.read_only, self.renewal);
        if !self.renewal && provider.backend == "sftp" {
            ensure!(
                !self.host.trim().is_empty() && !self.user.trim().is_empty(),
                "Server and username are required"
            );
            ensure!(
                Path::new(&self.key_file).is_absolute() && Path::new(&self.key_file).is_file(),
                "Select an existing absolute SSH private-key path"
            );
            ensure!(
                self.port.parse::<u16>().is_ok_and(|p| p > 0),
                "Invalid SSH port"
            );
            let parts: Vec<_> = self.host_key.split_whitespace().collect();
            ensure!(
                parts.len() >= 2
                    && (parts[0].starts_with("ssh-") || parts[0].starts_with("ecdsa-")),
                "Paste a verified SSH host public key (algorithm and base64 key), not only its SHA256 fingerprint"
            );
            params = json!({"host":self.host,"user":self.user,"port":self.port,"key_file":self.key_file,"host_keys":self.host_key,"known_hosts_file":""});
        }
        if provider.name == "Nextcloud / WebDAV" {
            params["vendor"] = json!("nextcloud");
        }
        let audit = self.audit.clone();
        let display_name = self.name.clone();
        let renewal = self.renewal;
        let remote = self.remote.clone();
        let cancel = self.cancel.clone();
        let (tx, rx) = mpsc::channel();
        let (events, replies) = mpsc::channel();
        self.tx = Some(tx);
        self.rx = Some(replies);
        self.busy = true;
        self.started = true;
        thread::spawn(move || {
            let started = Instant::now();
            let record = |outcome: &str| {
                if let Some(audit) = &audit {
                    let entry=crate::history::Entry{time:crate::history::now(),provider_id:audit.provider_id.clone(),provider_name:display_name.clone(),action:if renewal {"Renew provider sign-in"}else{"Connect provider account"}.into(),source:"Manual".into(),outcome:outcome.into(),seconds:started.elapsed().as_secs_f64(),detail:match outcome {"Succeeded"=>"Account configuration saved. Credentials and provider responses are excluded from history.","Failed"=>"Account setup encountered an error. Review the setup dialog for details; provider responses are excluded from history.",_=>"Account setup was cancelled."}.into()};
                    if let Err(e) = crate::history::append(&audit.path, &entry) {
                        events
                            .send(Message::HistoryError(format!(
                                "Account action finished, but Activity could not be saved: {e:#}"
                            )))
                            .ok();
                    }
                    events.send(Message::History(entry)).ok();
                }
            };
            let mut saved = false;
            let result = (|| -> Result<()> {
                let location = crate::process::run(
                    Command::new("rclone").args(["config", "file"]),
                    Duration::from_secs(10),
                    &cancel,
                    |_| {},
                )?;
                let target = PathBuf::from(
                    location
                        .lines()
                        .last()
                        .context("Rclone did not report its config path")?,
                );
                ensure!(target.is_absolute(), "Rclone config path must be absolute");
                let renewal_stage = if renewal {
                    Some(crate::account::stage(&target, &remote)?)
                } else {
                    None
                };
                if !renewal && let Some(text) = crate::rclone_document::read(&target)? {
                    let text = Zeroizing::new(text);
                    ensure!(
                        !text.contains("RCLONE_ENCRYPT_V"),
                        "Your rclone config is encrypted. Create this account using rclone and choose Import existing setup in Vaultbox; encrypted-config onboarding is not supported yet."
                    );
                    ensure!(
                        !text.lines().any(|l| l.trim() == format!("[{remote}]")),
                        "This remote name already exists. Choose another name or import the existing account."
                    );
                }
                events.send(Message::ConfigPath(target)).ok();
                let mut session = Session::seeded_with_events(
                    cancel.clone(),
                    renewal_stage
                        .as_ref()
                        .map(|(_, section)| section.as_str())
                        .unwrap_or(""),
                    Some(events.clone()),
                )?;
                let step:Step=serde_json::from_value(if renewal {session.call("config/update",json!({"name":remote,"parameters":{},"opt":{"nonInteractive":true,"all":false}}))?}else{session.call("config/create",json!({"name":remote,"type":provider.backend,"parameters":params,"opt":{"nonInteractive":true,"all":!provider.oauth() && provider.backend!="sftp","obscure":true}}))?}).context("Unexpected rclone setup response")?;
                let mut current_question = step.option.clone();
                let mut state = step.state.clone();
                let mut verified = false;
                events.send(Message::Step(step)).ok();
                loop {
                    if cancel.load(Ordering::Relaxed) {
                        break;
                    }
                    let request = match rx.recv_timeout(Duration::from_millis(200)) {
                        Ok(v) => v,
                        Err(mpsc::RecvTimeoutError::Timeout) => continue,
                        Err(_) => break,
                    };
                    let result = (|| -> Result<()> {
                        match request {
                            Input::Answer(answer) => {
                                if provider.backend == "webdav"
                                    && current_question.as_ref().is_some_and(|q| q.name == "url")
                                {
                                    crate::transport_security::webdav_url(&answer)?;
                                    if url::Url::parse(&answer)?.scheme() == "https" {
                                        crate::tool_checks::require_rclone_security(
                                            Path::new("rclone"),
                                            &cancel,
                                        )?;
                                    }
                                }
                                if provider.backend == "s3"
                                    && current_question.as_ref().is_some_and(|q| {
                                        matches!(
                                            q.name.as_str(),
                                            "endpoint" | "download_url" | "sts_endpoint"
                                        )
                                    })
                                    && !answer.is_empty()
                                {
                                    // The same endpoint validator admission uses,
                                    // so setup cannot accept a URL later rejected.
                                    crate::transport_security::endpoint_url(&answer)?;
                                }
                                ensure!(
                                    current_question
                                        .as_ref()
                                        .is_none_or(|q| provider.allows_question(q)),
                                    "This provider requested credentials that must not be entered in Vaultbox. Use browser authorization or import an existing connection."
                                );
                                verified = false;
                                let step:Step=serde_json::from_value(session.call("config/update",json!({"name":remote,"parameters":params,"opt":{"nonInteractive":true,"continue":true,"all":!renewal && !provider.oauth(),"state":state,"result":answer.as_str()}}))?)?;
                                current_question = step.option.clone();
                                state = step.state.clone();
                                events.send(Message::Step(step)).ok();
                            }
                            Input::Verify => {
                                ensure!(
                                    state.is_empty(),
                                    "Finish signing in before testing the account"
                                );
                                let staged = crate::rclone_document::read(&session.config)?
                                    .context("Missing staged connection")?;
                                if crate::transport_security::check_document(
                                    &staged,
                                    &[format!("{remote}:")],
                                    &Command::new("rclone"),
                                )? {
                                    crate::tool_checks::require_rclone_security(
                                        Path::new("rclone"),
                                        &cancel,
                                    )?;
                                }
                                session.call("operations/list",json!({"fs":format!("{remote}:"),"remote":"","opt":{"dirsOnly":true,"noModTime":true,"noMimeType":true,"recurse":false}}))?;
                                verified = true;
                                events.send(Message::Verified).ok();
                            }
                            Input::Save(target) => {
                                ensure!(
                                    state.is_empty() && verified,
                                    "Verify the completed connection before saving"
                                );
                                session.stop();
                                ensure!(
                                    !cancel.load(Ordering::Relaxed),
                                    "Setup cancelled before saving account configuration"
                                );
                                if let Some((original, _)) = &renewal_stage {
                                    crate::account::save(
                                        &session.config,
                                        &target,
                                        &remote,
                                        original,
                                    )?;
                                } else {
                                    merge_config(&session.config, &target, &remote)?;
                                }
                                saved = true;
                                record("Succeeded");
                                events.send(Message::Saved).ok();
                            }
                        }
                        Ok(())
                    })();
                    if let Err(e) = result {
                        if cancel.load(Ordering::Relaxed) {
                            break;
                        }
                        record("Failed");
                        events.send(Message::Error(format!("{e:#}"))).ok();
                    }
                }
                Ok(())
            })();
            if let Err(e) = result {
                record(if cancel.load(Ordering::Relaxed) {
                    "Cancelled"
                } else {
                    "Failed"
                });
                events.send(Message::Error(format!("{e:#}"))).ok();
            } else if !saved && cancel.load(Ordering::Relaxed) {
                record("Cancelled");
            }
        });
        Ok(())
    }
    fn request(&mut self, request: Input) {
        if self.busy || self.saved {
            return;
        }
        if matches!(&request, Input::Answer(_) | Input::Verify) {
            self.verified = false;
        }
        let saving = matches!(&request, Input::Save(_));
        match &self.tx {
            Some(tx) if tx.send(request).is_ok() => {
                self.busy = true;
                self.saving = saving;
                self.error = None;
            }
            _ => {
                self.busy = false;
                self.saving = false;
                self.error = Some(
                    "The setup worker is no longer available. Close this dialog and restart setup."
                        .into(),
                );
            }
        }
    }
    pub fn submit(&mut self) {
        if !self.can_submit() {
            return;
        }
        let answer = std::mem::take(&mut self.answer);
        self.request(Input::Answer(Zeroizing::new(answer)));
    }
    pub fn verify(&mut self) {
        if !self.can_verify() {
            return;
        }
        self.request(Input::Verify);
    }
    pub fn save(&mut self, path: PathBuf) {
        if self.renewal && !self.same_account {
            self.error =
                Some("Confirm that you signed in to the original account before saving".into());
            return;
        }
        if !self.can_save() {
            self.error = Some("Verify the completed connection before saving".into());
            return;
        }
        self.request(Input::Save(path));
    }
    pub fn poll(&mut self) {
        let mut disconnected = false;
        if let Some(rx) = &self.rx {
            loop {
                let msg = match rx.try_recv() {
                    Ok(msg) => msg,
                    Err(mpsc::TryRecvError::Empty) => break,
                    Err(mpsc::TryRecvError::Disconnected) => {
                        disconnected = true;
                        break;
                    }
                };
                match msg {
                    Message::BrowserUrl(url) => self.browser_url = Some(url),
                    Message::ConfigPath(path) => self.config_path = Some(path),
                    Message::Step(step) => {
                        self.busy = false;
                        self.answer = step
                            .option
                            .as_ref()
                            .map(|q| {
                                if !q.default_str.is_empty() {
                                    q.default_str.clone()
                                } else {
                                    match &q.default {
                                        Value::Null => String::new(),
                                        Value::String(s) => s.clone(),
                                        v => v.to_string(),
                                    }
                                }
                            })
                            .unwrap_or_default();
                        self.step = Some(step);
                    }
                    Message::Verified => {
                        self.busy = false;
                        self.verified = true;
                    }
                    Message::Saved => {
                        self.busy = false;
                        self.saving = false;
                        self.saved = true;
                    }
                    Message::Error(e) => {
                        self.busy = false;
                        self.saving = false;
                        self.error = Some(e);
                    }
                    Message::History(entry) => self.completed.push(entry),
                    Message::HistoryError(error) => self.history_error = Some(error),
                }
            }
        }
        if disconnected {
            self.busy = false;
            self.saving = false;
            self.rx = None;
            self.tx = None;
            if !self.saved && self.error.is_none() {
                self.error = Some("The setup worker stopped before completion. Close this dialog and restart setup. Check existing accounts before retrying.".into());
            }
        }
    }
}
impl Drop for Wizard {
    fn drop(&mut self) {
        use zeroize::Zeroize;
        self.answer.zeroize();
        self.cancel.store(true, Ordering::Relaxed);
    }
}
pub fn valid_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 80
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}
// Only rclone's local OAuth entry point can become a browser link. Never
// promote an arbitrary URL, redirect target or token from provider diagnostics.
fn browser_link(line: &str) -> Option<String> {
    line.split_whitespace().find_map(|word| {
        let rest = word.strip_prefix("http://127.0.0.1:")?;
        let (port, state) = rest.split_once("/auth?state=")?;
        if port.parse::<u16>().ok()? == 0
            || state.is_empty()
            || state.len() > 1024
            || !state
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"-_.%~".contains(&b))
        {
            return None;
        }
        Some(word.to_owned())
    })
}
struct Session {
    _dir: tempfile::TempDir,
    config: PathBuf,
    socket: PathBuf,
    child: crate::storage_process::Child,
    cancel: Arc<AtomicBool>,
    stopped: bool,
}
impl Session {
    fn new(cancel: Arc<AtomicBool>) -> Result<Self> {
        Self::seeded(cancel, "")
    }
    fn seeded(cancel: Arc<AtomicBool>, seed: &str) -> Result<Self> {
        Self::seeded_with_events(cancel, seed, None)
    }
    fn seeded_with_events(
        cancel: Arc<AtomicBool>,
        seed: &str,
        events: Option<Sender<Message>>,
    ) -> Result<Self> {
        let dir = tempfile::tempdir()?;
        fs::set_permissions(dir.path(), fs::Permissions::from_mode(0o700))?;
        let config = dir.path().join("rclone.conf");
        let protected = crate::cloud_store::enabled();
        let encoded = if protected {
            Some(crate::cloud_store::encode(seed)?)
        } else {
            None
        };
        fs::write(&config, encoded.as_deref().unwrap_or(seed))?;
        fs::set_permissions(&config, fs::Permissions::from_mode(0o600))?;
        let socket = dir.path().join("rc.sock");
        let mut command = Command::new("rclone");
        command
            .args(["rcd", "--rc-addr"])
            .arg(format!("unix://{}", socket.display()))
            .args(["--rc-no-auth", "--config"])
            .arg(&config)
            .process_group(0)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped());
        let mut child = crate::storage_process::spawn(&mut command, &cancel)
            .context("Cannot start the rclone setup engine")?;
        let stderr = child.take_stderr().unwrap();
        thread::spawn(move || {
            use std::io::{BufRead, BufReader};
            // Never forward general rclone output: it can contain credentials.
            let mut reader = BufReader::new(stderr);
            loop {
                let mut line = Zeroizing::new(Vec::new());
                match reader.by_ref().take(16384).read_until(b'\n', &mut line) {
                    Ok(0) | Err(_) => break,
                    Ok(_) => {
                        if line.len() < 16384
                            && let Some(url) = browser_link(&String::from_utf8_lossy(&line))
                            && let Some(events) = &events
                        {
                            let _ = events.send(Message::BrowserUrl(url));
                        }
                    }
                }
            }
        });
        let mut s = Self {
            _dir: dir,
            config,
            socket,
            child,
            cancel,
            stopped: false,
        };
        let until = Instant::now() + Duration::from_secs(5);
        while !s.socket.exists() {
            if let Some(exit) = s.child.try_wait()? {
                bail!(
                    "Rclone setup engine exited: {exit}. Verify that rclone supports Unix RC sockets."
                );
            }
            ensure!(
                Instant::now() < until,
                "Timed out starting the private setup socket"
            );
            thread::sleep(Duration::from_millis(20));
        }
        fs::set_permissions(&s.socket, fs::Permissions::from_mode(0o600))?;
        Ok(s)
    }
    fn call(&mut self, endpoint: &str, mut body: Value) -> Result<Value> {
        ensure!(
            !self.stopped,
            "Setup session has finished; restart the wizard to change this account"
        );
        let encoded = Zeroizing::new(serde_json::to_vec(&body)?);
        fn wipe(value: &mut Value) {
            use zeroize::Zeroize;
            match value {
                Value::String(s) => s.zeroize(),
                Value::Array(values) => values.iter_mut().for_each(wipe),
                Value::Object(values) => values.values_mut().for_each(wipe),
                _ => {}
            }
        }
        wipe(&mut body);
        let body = encoded;
        let mut stream = UnixStream::connect(&self.socket)?;
        stream.set_read_timeout(Some(Duration::from_secs(1)))?;
        stream.set_write_timeout(Some(Duration::from_secs(5)))?;
        write!(
            stream,
            "POST /{endpoint} HTTP/1.0\r\nHost: localhost\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            body.len()
        )?;
        stream.write_all(&body)?;
        let mut response = Zeroizing::new(Vec::new());
        let until = Instant::now() + Duration::from_secs(300);
        let mut block = Zeroizing::new([0u8; 8192]);
        loop {
            ensure!(!self.cancel.load(Ordering::Relaxed), "Setup cancelled");
            ensure!(
                Instant::now() < until,
                "Provider sign-in timed out after five minutes; retry the wizard"
            );
            match stream.read(&mut *block) {
                Ok(0) => break,
                Ok(n) => {
                    response.extend_from_slice(&block[..n]);
                    ensure!(
                        response.len() < 4 * 1024 * 1024,
                        "Provider response is too large to display safely"
                    );
                }
                Err(e)
                    if matches!(
                        e.kind(),
                        std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                    ) => {}
                Err(e) => return Err(e.into()),
            }
        }
        let split = response
            .windows(4)
            .position(|v| v == b"\r\n\r\n")
            .context("Invalid setup-engine response")?;
        let ok = response.starts_with(b"HTTP/1.0 200") || response.starts_with(b"HTTP/1.1 200");
        let value: Value =
            serde_json::from_slice(&response[split + 4..]).context("Invalid setup-engine JSON")?;
        if !ok {
            let message = value
                .get("error")
                .and_then(Value::as_str)
                .unwrap_or("Provider configuration failed");
            bail!("{message}");
        }
        Ok(value)
    }
    fn stop(&mut self) {
        if self.stopped {
            return;
        }
        unsafe {
            libc::kill(self.child.id() as i32, libc::SIGTERM);
        }
        let until = Instant::now() + Duration::from_secs(2);
        while self.child.try_wait().ok().flatten().is_none() {
            if Instant::now() > until {
                unsafe {
                    libc::kill(self.child.id() as i32, libc::SIGKILL);
                }
                break;
            }
            thread::sleep(Duration::from_millis(30));
        }
        let _ = self.child.wait();
        self.stopped = true;
    }
}
impl Drop for Session {
    fn drop(&mut self) {
        self.stop();
    }
}
pub fn merge_config(stage: &Path, target: &Path, name: &str) -> Result<()> {
    ensure!(valid_name(name), "Invalid remote name");
    let staged = crate::rclone_document::read(stage)?.context("Missing staged configuration")?;
    let document = crate::rclone_document::Document::parse(&staged)?;
    ensure!(
        document.sections.len() == 1 && document.sections.contains_key(name),
        "Staged config must contain exactly the new account"
    );
    let current = crate::rclone_document::read(target)?;
    if let Some(text) = &current {
        let document = crate::rclone_document::Document::parse(text)?;
        ensure!(
            !document.sections.contains_key(name),
            "A remote with this name already exists; it was not overwritten"
        );
    }
    let mut replacement = Zeroizing::new(String::new());
    if let Some(text) = &current {
        replacement.push_str(text);
        replacement.push('\n');
    }
    replacement.push_str(&staged);
    crate::rclone_document::replace(target, current.as_ref().map(|s| s.as_str()), &replacement)?;
    Ok(())
}
/// Configure only a new crypt wrapper through the private setup socket.
pub fn create_crypt(
    name: &str,
    remote: &str,
    password: &str,
    salt: &str,
    target: &Path,
    cancel: Arc<AtomicBool>,
) -> Result<()> {
    ensure!(valid_name(name), "Invalid encrypted remote name");
    let mut session = Session::new(cancel)?;
    let result=session.call("config/create",json!({"name":name,"type":"crypt","parameters":{"remote":remote,"password":password,"password2":salt,"filename_encryption":"standard","directory_name_encryption":true},"opt":{"nonInteractive":true,"obscure":true}}));
    let value = result.map_err(|e| {
        anyhow::anyhow!(
            e.to_string()
                .replace(password, "[redacted]")
                .replace(salt, "[redacted]")
        )
    })?;
    ensure!(
        value.get("Option").is_none_or(Value::is_null),
        "Encryption setup requires an unsupported follow-up question"
    );
    session.stop();
    merge_config(&session.config, target, name)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn oauth_policy_keeps_passwords_and_manual_tokens_out_of_the_wizard() {
        for provider in PROVIDERS.iter().copied().filter(|p| p.oauth()) {
            for name in ["password", "client_secret", "config_token", "access_token"] {
                assert!(!provider.allows_question(&Question {
                    name: name.into(),
                    ..Default::default()
                }));
            }
            assert!(!provider.allows_question(&Question {
                name: "unknown".into(),
                is_password: true,
                ..Default::default()
            }));
            assert!(provider.allows_question(&Question {
                name: "config_driveid".into(),
                ..Default::default()
            }));
            assert_eq!(provider.parameters(true, false)["config_is_local"], true);
            assert!(provider.parameters(true, false).get("password").is_none());
        }
        assert_eq!(
            PROVIDERS[0].parameters(true, false)["scope"],
            "drive.readonly"
        );
        assert_eq!(PROVIDERS[0].parameters(false, false)["scope"], "drive");
        assert!(PROVIDERS[0].parameters(false, true).get("scope").is_none());
    }
    #[test]
    fn only_local_oauth_entry_points_become_browser_links() {
        assert_eq!(
            browser_link("NOTICE: http://127.0.0.1:53682/auth?state=abc-_123"),
            Some("http://127.0.0.1:53682/auth?state=abc-_123".into())
        );
        for line in [
            "https://evil.example/auth?state=a",
            "http://127.0.0.1.evil.example:53682/auth?state=a",
            "http://127.0.0.1:53682/auth?state=x&redirect=https://evil.example",
            "http://127.0.0.1:0/auth?state=x",
            "http://127.0.0.1:53682/token?access_token=x",
        ] {
            assert!(browser_link(line).is_none());
        }
    }
    #[test]
    fn saving_oauth_requires_storage_disclosure_and_account_confirmation() {
        let mut wizard = Wizard::new("review".into());
        wizard.started = true;
        wizard.step = Some(Step::default());
        wizard.verified = true;
        assert!(!wizard.can_save());
        wizard.storage_ack = true;
        assert!(!wizard.can_save());
        wizard.account_confirmed = true;
        assert!(wizard.can_save());
        wizard.renewal = true;
        assert!(!wizard.can_save());
        wizard.same_account = true;
        assert!(wizard.can_save());
    }
    #[test]
    fn phase_guards_prevent_saving_unverified_or_incomplete_connections() {
        let mut wizard = Wizard::new("fixture".into());
        wizard.storage_ack = true;
        wizard.account_confirmed = true;
        assert_eq!(wizard.phase(), Phase::Choose);
        assert!(!wizard.can_submit() && !wizard.can_verify() && !wizard.can_save());
        wizard.started = true;
        wizard.step = Some(Step {
            state: "question".into(),
            option: Some(Question {
                required: true,
                ..Default::default()
            }),
            error: String::new(),
        });
        assert_eq!(wizard.phase(), Phase::Configure);
        assert!(!wizard.can_save());
        wizard.answer = "answer".into();
        assert!(wizard.can_submit());
        wizard.step = Some(Step::default());
        assert!(wizard.can_verify());
        wizard.verified = true;
        assert!(wizard.can_save());
        wizard.renewal = true;
        assert!(!wizard.can_save());
        wizard.same_account = true;
        assert!(wizard.can_save());
        wizard.busy = true;
        assert!(!wizard.can_save());
    }
    #[test]
    fn setup_information_does_not_unlock_pending_requests() {
        let mut wizard = Wizard::new("fixture".into());
        wizard.storage_ack = true;
        wizard.account_confirmed = true;
        wizard.started = true;
        let (events, rx) = mpsc::channel();
        let (requests, worker) = mpsc::channel();
        wizard.rx = Some(rx);
        wizard.tx = Some(requests);
        wizard.busy = true;
        wizard.answer = "pending answer".into();
        events
            .send(Message::ConfigPath("/tmp/fixture.conf".into()))
            .unwrap();
        events
            .send(Message::HistoryError("Activity unavailable".into()))
            .unwrap();
        wizard.poll();
        assert!(wizard.busy);
        wizard.submit();
        wizard.verify();
        wizard.save("/tmp/fixture.conf".into());
        assert!(worker.try_recv().is_err());
        assert_eq!(wizard.answer, "pending answer");
        events.send(Message::Step(Step::default())).unwrap();
        wizard.poll();
        assert!(!wizard.busy);
        wizard.verified = true;
        wizard.verify();
        assert!(matches!(worker.try_recv().unwrap(), Input::Verify));
        assert!(wizard.busy);
        assert!(!wizard.verified);
        events.send(Message::Verified).unwrap();
        wizard.poll();
        wizard.save("/tmp/fixture.conf".into());
        assert!(matches!(worker.try_recv().unwrap(), Input::Save(_)));
        assert!(wizard.saving);
        events
            .send(Message::HistoryError("Activity unavailable".into()))
            .unwrap();
        wizard.poll();
        assert!(wizard.saving && wizard.busy);
        events
            .send(Message::Error("Configuration changed".into()))
            .unwrap();
        wizard.poll();
        assert!(!wizard.saving && !wizard.busy);
    }
    #[test]
    fn stopped_setup_worker_is_visible_without_hiding_original_errors_or_success() {
        for (saved, error) in [
            (false, None),
            (false, Some("Provider rejected sign-in")),
            (true, None),
        ] {
            let mut wizard = Wizard::new("fixture".into());
            wizard.storage_ack = true;
            wizard.account_confirmed = true;
            let (events, rx) = mpsc::channel();
            wizard.rx = Some(rx);
            wizard.busy = true;
            wizard.saved = saved;
            wizard.error = error.map(str::to_owned);
            drop(events);
            wizard.poll();
            assert!(!wizard.busy);
            assert!(wizard.rx.is_none());
            if let Some(error) = error {
                assert_eq!(wizard.error.as_deref(), Some(error));
            } else if saved {
                assert!(wizard.error.is_none());
            } else {
                assert!(
                    wizard
                        .error
                        .as_deref()
                        .unwrap()
                        .contains("stopped before completion")
                );
            }
        }
        let mut wizard = Wizard::new("fixture".into());
        wizard.storage_ack = true;
        wizard.account_confirmed = true;
        wizard.started = true;
        wizard.step = Some(Step::default());
        let (requests, worker) = mpsc::channel();
        wizard.tx = Some(requests);
        drop(worker);
        wizard.verify();
        assert!(!wizard.busy);
        assert!(
            wizard
                .error
                .as_deref()
                .unwrap()
                .contains("no longer available")
        );
    }
    #[test]
    fn icloud_requires_explicit_sign_in_consent_before_starting() {
        let mut wizard = Wizard::new("fixture".into());
        wizard.provider = PROVIDERS
            .iter()
            .position(|p| p.backend == "iclouddrive")
            .unwrap();
        wizard.remote = "icloud-test".into();
        let error = wizard.begin().unwrap_err();
        assert!(error.to_string().contains("iCloud sign-in method"));
        assert!(!wizard.busy);
        assert!(wizard.tx.is_none());
    }
    #[test]
    fn config_merge_preserves_existing_and_rejects_collision() {
        let d = tempfile::tempdir().unwrap();
        let src = d.path().join("stage");
        let dst = d.path().join("real");
        fs::write(&src, "[new]\ntype = drive\ntoken = SECRET\n").unwrap();
        fs::write(&dst, "[old]\ntype = sftp\n").unwrap();
        merge_config(&src, &dst, "new").unwrap();
        assert!(fs::read_to_string(&dst).unwrap().contains("[old]"));
        assert_eq!(
            fs::metadata(&dst).unwrap().permissions().mode() & 0o777,
            0o600
        );
        assert!(merge_config(&src, &dst, "new").is_err());
    }
    #[test]
    fn reject_unsafe_names_and_encrypted_config() {
        assert!(!valid_name("a\n[other]"));
        assert!(!valid_name("../x"));
        let d = tempfile::tempdir().unwrap();
        let src = d.path().join("stage");
        let dst = d.path().join("real");
        fs::write(&src, "[new]\ntype = local\n").unwrap();
        fs::write(&dst, "RCLONE_ENCRYPT_V0:\nblob").unwrap();
        assert!(merge_config(&src, &dst, "new").is_err());
    }
    #[test]
    fn setup_completion_and_history_do_not_require_a_window() {
        let mut wizard = Wizard::new("fixture".into());
        wizard.storage_ack = true;
        wizard.account_confirmed = true;
        let (tx, rx) = mpsc::channel();
        wizard.rx = Some(rx);
        wizard.busy = true;
        tx.send(Message::Saved).unwrap();
        tx.send(Message::History(crate::history::Entry {
            time: 0,
            provider_id: "fixture".into(),
            provider_name: "Fixture".into(),
            action: "Connect provider account".into(),
            source: "Manual".into(),
            outcome: "Succeeded".into(),
            seconds: 0.,
            detail: String::new(),
        }))
        .unwrap();
        wizard.poll();
        assert!(wizard.saved);
        assert!(!wizard.busy);
        assert_eq!(wizard.completed.len(), 1);
        wizard.poll();
        assert_eq!(wizard.completed.len(), 1);
    }
    #[test]
    fn parse_required_secret_and_defaults() {
        let s:Step=serde_json::from_value(json!({"State":"next","Option":{"Name":"password","IsPassword":true,"Required":true,"Default":"","Examples":[]},"Error":""})).unwrap();
        assert!(s.option.unwrap().is_password);
        assert_eq!(s.state, "next");
    }
    #[test]
    #[ignore = "Requires local Unix sockets outside the restricted sandbox"]
    fn local_rclone_question_protocol() {
        let mut s = Session::new(Arc::new(AtomicBool::new(false))).unwrap();
        let q=s.call("config/create",json!({"name":"test","type":"local","parameters":{},"opt":{"all":true,"nonInteractive":true}})).unwrap();
        let step: Step = serde_json::from_value(q).unwrap();
        assert!(!step.state.is_empty());
        let q=s.call("config/update",json!({"name":"test","parameters":{},"opt":{"all":true,"nonInteractive":true,"continue":true,"state":step.state,"result":"false"}})).unwrap();
        assert!(serde_json::from_value::<Step>(q).unwrap().state.is_empty());
        let mut seeded = Session::seeded(
            Arc::new(AtomicBool::new(false)),
            "[existing]\ntype = local\n",
        )
        .unwrap();
        let response=seeded.call("config/update",json!({"name":"existing","parameters":{},"opt":{"nonInteractive":true,"all":false}})).unwrap();
        assert!(
            serde_json::from_value::<Step>(response)
                .unwrap()
                .state
                .is_empty()
        );
        assert!(
            fs::read_to_string(&seeded.config)
                .unwrap()
                .contains("[existing]")
        );
    }
}
