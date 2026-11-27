use anyhow::{Context, Result, bail, ensure};
use std::{
    collections::VecDeque,
    fmt,
    io::{BufRead, BufReader, Read},
    os::unix::process::CommandExt,
    process::{Command, Stdio},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::{Duration, Instant},
};

const MAX_CAPTURE: usize = 32 * 1024 * 1024;
#[derive(Debug)]
pub struct Failure {
    pub program: String,
    pub code: Option<i32>,
    pub detail: String,
}
impl fmt::Display for Failure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.code {
            Some(code) => write!(
                f,
                "{} exited with code {code}. {}",
                self.program, self.detail
            ),
            None => write!(
                f,
                "{} terminated without an exit code. {}",
                self.program, self.detail
            ),
        }
    }
}
impl std::error::Error for Failure {}

// A descendant may detach from the process group while retaining stdout.
// Polling the pipe keeps reader shutdown bounded even in that case.
struct Pipe<R> {
    inner: R,
    finished: Arc<AtomicBool>,
    draining: Option<Instant>,
}
impl<R: Read + std::os::fd::AsRawFd> Read for Pipe<R> {
    fn read(&mut self, buffer: &mut [u8]) -> std::io::Result<usize> {
        loop {
            if self.finished.load(Ordering::Relaxed) {
                let start = self.draining.get_or_insert_with(Instant::now);
                if start.elapsed() > Duration::from_secs(1) {
                    return Err(std::io::Error::other(
                        "A tool helper retained its output pipe after exit",
                    ));
                }
            }
            let mut fd = libc::pollfd {
                fd: self.inner.as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            };
            let ready = unsafe { libc::poll(&mut fd, 1, 50) };
            if ready > 0 {
                return self.inner.read(buffer);
            }
            if ready < 0 {
                let error = std::io::Error::last_os_error();
                if error.kind() != std::io::ErrorKind::Interrupted {
                    return Err(error);
                }
            }
            if ready == 0 && self.finished.load(Ordering::Relaxed) {
                return Ok(0);
            }
        }
    }
}
pub fn run(
    cmd: &mut Command,
    timeout: Duration,
    cancel: &AtomicBool,
    output: impl Fn(String) + Send + Sync + 'static,
) -> Result<String> {
    execute(cmd, timeout, cancel, false, output)
}
/// Captures complete stdout separately from stderr, with an explicit size limit.
/// Structured output is never silently truncated or mixed with diagnostic messages.
pub fn capture(cmd: &mut Command, timeout: Duration, cancel: &AtomicBool) -> Result<String> {
    execute(cmd, timeout, cancel, true, |_| {})
}
fn diagnostic_password(
    cmd: &Command,
    inherited: Option<std::ffi::OsString>,
) -> Option<zeroize::Zeroizing<String>> {
    // Command::get_envs reports explicit overrides only. An inherited password
    // needs redaction too, but env_remove must not fall back to the parent value.
    let value = match cmd.get_envs().find(|(key, _)| *key == "RESTIC_PASSWORD") {
        Some((_, value)) => value.map(std::ffi::OsStr::to_owned),
        None => inherited,
    };
    value.map(|value| zeroize::Zeroizing::new(value.to_string_lossy().into_owned()))
}
fn execute(
    cmd: &mut Command,
    timeout: Duration,
    cancel: &AtomicBool,
    full: bool,
    output: impl Fn(String) + Send + Sync + 'static,
) -> Result<String> {
    ensure!(
        !cancel.load(Ordering::Relaxed),
        "Operation cancelled before starting"
    );
    let _destination = crate::local_backup::prepare(cmd, cancel)?;
    let _cloud_key = crate::cloud_store::prepare(cmd, cancel)?;
    let program = cmd.get_program().to_string_lossy().into_owned();
    let secret = diagnostic_password(cmd, std::env::var_os("RESTIC_PASSWORD"));
    cmd.process_group(0)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = cmd.spawn().with_context(|| {
        format!("Cannot start {program}. Check that it is installed and executable.")
    })?;
    let output = Arc::new(output);
    let finished = Arc::new(AtomicBool::new(false));
    let out = reader(
        Pipe {
            inner: child.stdout.take().unwrap(),
            finished: finished.clone(),
            draining: None,
        },
        full,
        !full,
        output.clone(),
        secret.clone(),
    );
    let err = reader(
        Pipe {
            inner: child.stderr.take().unwrap(),
            finished: finished.clone(),
            draining: None,
        },
        false,
        true,
        output,
        secret,
    );
    let started = Instant::now();
    let mut stopping = None;
    let status = (|| -> Result<std::process::ExitStatus> {
        Ok(loop {
            if let Some(status) = child.try_wait()? {
                break status;
            }
            if stopping.is_none()
                && (cancel.load(Ordering::Relaxed) || started.elapsed() >= timeout)
            {
                stopping = Some((Instant::now(), cancel.load(Ordering::Relaxed)));
                unsafe {
                    libc::kill(-(child.id() as i32), libc::SIGINT);
                }
            }
            if stopping
                .as_ref()
                .is_some_and(|(when, _)| when.elapsed() >= Duration::from_secs(8))
            {
                unsafe {
                    libc::kill(-(child.id() as i32), libc::SIGKILL);
                }
                break child.wait()?;
            }
            thread::sleep(Duration::from_millis(40));
        })
    })();
    // All commands run in a dedicated group. Reap leftover helpers so output readers cannot hang.
    unsafe {
        libc::kill(-(child.id() as i32), libc::SIGKILL);
    }
    let _ = child.wait();
    finished.store(true, Ordering::Relaxed);
    let out = out
        .join()
        .map_err(|_| anyhow::anyhow!("Command output reader stopped unexpectedly"))?;
    let err = err
        .join()
        .map_err(|_| anyhow::anyhow!("Command error reader stopped unexpectedly"))?;
    let status = status?;
    if let Some((_, cancelled)) = stopping {
        bail!(
            "{program}: {}. Partial output may remain; review the job before retrying. Repository locks are never forcibly removed.",
            if cancelled {
                "cancelled by you"
            } else {
                "operation timed out"
            }
        );
    }
    if !status.success() {
        let hint = if program == "restic" && status.code() == Some(3) {
            "Some files were not backed up; review the file errors and retry."
        } else {
            "Review the tool message below and correct the connection or configuration before retrying."
        };
        let detail = format!(
            "{hint}\n{}\n{}",
            out.tail.into_iter().collect::<Vec<_>>().join("\n"),
            err.tail.into_iter().collect::<Vec<_>>().join("\n")
        );
        return Err(Failure {
            program,
            code: status.code(),
            detail,
        }
        .into());
    }
    if let Some(e) = out.error.or(err.error) {
        bail!("Command completed but its output could not be read: {e}");
    }
    ensure!(
        !out.overflow,
        "Command output exceeds 32 MiB. Narrow the folder or snapshot selection; no partial listing is displayed."
    );
    if full {
        String::from_utf8(out.full).context("Command output is not valid UTF-8")
    } else {
        Ok(out
            .tail
            .into_iter()
            .chain(err.tail)
            .collect::<Vec<_>>()
            .join("\n"))
    }
}
#[derive(Default)]
struct Output {
    full: Vec<u8>,
    tail: VecDeque<String>,
    error: Option<String>,
    overflow: bool,
}
fn reader(
    reader: impl Read + Send + 'static,
    full: bool,
    emit: bool,
    callback: Arc<impl Fn(String) + Send + Sync + 'static>,
    secret: Option<zeroize::Zeroizing<String>>,
) -> thread::JoinHandle<Output> {
    thread::spawn(move || {
        let mut result = Output::default();
        let mut reader = BufReader::new(reader);
        let mut buffer = Vec::new();
        let mut oversized_line = false;
        loop {
            buffer.clear();
            match reader.by_ref().take(65_536).read_until(b'\n', &mut buffer) {
                Ok(0) => break,
                Ok(_) => {}
                Err(e) => {
                    result.error = Some(e.to_string());
                    break;
                }
            }
            if full {
                if result.full.len() + buffer.len() <= MAX_CAPTURE {
                    result.full.extend_from_slice(&buffer);
                } else {
                    result.overflow = true;
                }
            }
            // Never expose fragments of an oversized line: a credential can span
            // chunk boundaries, defeating per-chunk replacement. Raw structured
            // capture remains exact, while diagnostics omit the entire line.
            let continues = buffer.len() == 65_536 && !buffer.ends_with(b"\n");
            if continues {
                if !oversized_line {
                    let notice = "[Oversized tool-output line omitted from diagnostics]".to_owned();
                    result.tail.push_back(notice.clone());
                    if result.tail.len() > 200 {
                        result.tail.pop_front();
                    }
                    if emit {
                        callback(notice);
                    }
                }
                oversized_line = true;
                continue;
            }
            if oversized_line {
                oversized_line = false;
                continue;
            }
            let mut line = String::from_utf8_lossy(&buffer).into_owned();
            if let Some(s) = &secret
                && !s.is_empty()
            {
                line = if s.contains(['\n', '\r']) {
                    "[Tool output omitted because the password contains a line break]".into()
                } else {
                    line.replace(s.as_str(), "[redacted]")
                };
            }
            let line = line.trim_end().to_owned();
            result.tail.push_back(line.clone());
            while result.tail.len() > 200 {
                result.tail.pop_front();
            }
            if emit {
                callback(line);
            }
        }
        result
    })
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn detached_helper_cannot_hold_command_output_open_forever() {
        let d = tempfile::tempdir().unwrap();
        let pid_file = d.path().join("pid");
        let start = Instant::now();
        let result=run(Command::new("sh").args(["-c", "setsid sh -c 'echo $$ > \"$PID_FILE\"; exec sleep 30' & while [ ! -s \"$PID_FILE\" ]; do sleep 0.01; done"]).env("PID_FILE",&pid_file),Duration::from_secs(2),&AtomicBool::new(false),|_| {});
        if let Ok(pid) = std::fs::read_to_string(&pid_file) {
            unsafe {
                libc::kill(pid.trim().parse().unwrap(), libc::SIGKILL);
            }
        }
        assert!(result.is_ok(), "{result:?}");
        assert!(start.elapsed() < Duration::from_secs(3));
    }
    #[test]
    fn inherited_password_is_redacted_by_actual_command_runner() {
        const MARKER: &str = "VAULTBOX_TEST_INHERITED_PASSWORD_CHILD";
        if std::env::var_os(MARKER).is_some() {
            let error = run(
                Command::new("sh").args(["-c", "printf '%s' \"$RESTIC_PASSWORD\" >&2; exit 7"]),
                Duration::from_secs(2),
                &AtomicBool::new(false),
                |_| {},
            )
            .unwrap_err()
            .to_string();
            assert!(error.contains("[redacted]"));
            assert!(!error.contains("inherited-test-value"));
            return;
        }
        let output = Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "process::tests::inherited_password_is_redacted_by_actual_command_runner",
            ])
            .env(MARKER, "1")
            .env("RESTIC_PASSWORD", "inherited-test-value")
            .output()
            .unwrap();
        assert!(output.status.success(), "Child redaction regression failed");
    }
    #[test]
    fn diagnostic_redaction_respects_inherited_overridden_and_removed_passwords() {
        let mut command = Command::new("restic");
        let inherited = || Some(std::ffi::OsString::from("inherited-fixture-secret"));
        assert_eq!(
            diagnostic_password(&command, inherited())
                .as_deref()
                .map(String::as_str),
            Some("inherited-fixture-secret")
        );
        command.env("RESTIC_PASSWORD", "override-fixture-secret");
        assert_eq!(
            diagnostic_password(&command, inherited())
                .as_deref()
                .map(String::as_str),
            Some("override-fixture-secret")
        );
        command.env_remove("RESTIC_PASSWORD");
        assert!(diagnostic_password(&command, inherited()).is_none());
        let command = Command::new("restic");
        let output = reader(
            std::io::Cursor::new(b"failure: inherited-fixture-secret\n".to_vec()),
            false,
            false,
            Arc::new(|_| {}),
            diagnostic_password(&command, inherited()),
        )
        .join()
        .unwrap();
        assert_eq!(output.tail.front().unwrap(), "failure: [redacted]");
    }
    #[test]
    fn oversized_diagnostics_never_expose_password_fragments() {
        let secret = "private-recovery-password";
        let mut bytes = vec![b'x'; 65_530];
        bytes.extend_from_slice(secret.as_bytes());
        bytes.extend_from_slice(b"\nnormal status\n");
        let emitted = Arc::new(std::sync::Mutex::new(Vec::new()));
        let sink = emitted.clone();
        let output = reader(
            std::io::Cursor::new(bytes.clone()),
            true,
            true,
            Arc::new(move |line| sink.lock().unwrap().push(line)),
            Some(zeroize::Zeroizing::new(secret.into())),
        )
        .join()
        .unwrap();
        assert_eq!(output.full, bytes, "Structured capture must remain exact");
        let diagnostics = output.tail.into_iter().collect::<Vec<_>>();
        assert_eq!(
            diagnostics,
            vec![
                "[Oversized tool-output line omitted from diagnostics]",
                "normal status"
            ]
        );
        assert_eq!(*emitted.lock().unwrap(), diagnostics);
        let output = reader(
            std::io::Cursor::new(b"first-part\nsecond-part\n".to_vec()),
            false,
            true,
            Arc::new(|_| {}),
            Some(zeroize::Zeroizing::new("first-part\nsecond-part".into())),
        )
        .join()
        .unwrap();
        assert!(
            output
                .tail
                .iter()
                .all(|line| !line.contains("first-part") && !line.contains("second-part"))
        );
    }
    #[test]
    fn captures_failures_and_redacts_passwords() {
        let mut c = Command::new("sh");
        c.args(["-c", "printf '%s' \"$RESTIC_PASSWORD\"; exit 7"])
            .env("RESTIC_PASSWORD", "hidden-secret ");
        let e = run(
            &mut c,
            Duration::from_secs(2),
            &AtomicBool::new(false),
            |_| {},
        )
        .unwrap_err();
        assert_eq!(e.downcast_ref::<Failure>().unwrap().code, Some(7));
        assert!(e.to_string().contains("[redacted]"));
        assert!(!e.to_string().contains("hidden-secret"));
    }
    #[test]
    fn captures_more_than_old_line_limit_without_stderr() {
        let mut c = Command::new("sh");
        c.args(["-c", "seq 1 1500; echo diagnostic >&2"]);
        let out = capture(&mut c, Duration::from_secs(2), &AtomicBool::new(false)).unwrap();
        assert_eq!(out.lines().count(), 1500);
        assert!(out.starts_with("1\n"));
        assert!(!out.contains("diagnostic"));
    }
    #[test]
    fn times_out_process_group() {
        let mut c = Command::new("sh");
        c.args(["-c", "sleep 30"]);
        let t = Instant::now();
        assert!(
            run(
                &mut c,
                Duration::from_millis(100),
                &AtomicBool::new(false),
                |_| {}
            )
            .unwrap_err()
            .to_string()
            .contains("timed out")
        );
        assert!(t.elapsed() < Duration::from_secs(12));
    }
    #[test]
    fn missing_tool_is_actionable() {
        assert!(
            capture(
                &mut Command::new("/does-not-exist-vaultbox"),
                Duration::from_secs(1),
                &AtomicBool::new(false)
            )
            .unwrap_err()
            .to_string()
            .contains("installed")
        );
    }
}
