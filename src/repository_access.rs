//! One authentication protocol for queued and legacy repository operations.
use crate::credentials::{Credentials, Retention};
use anyhow::Result;
use std::{process::Command, sync::atomic::AtomicBool};
use vaultbox::Config;
use zeroize::Zeroizing;

pub struct Access {
    credentials: Credentials,
    repository: String,
    password: Zeroizing<String>,
    retention: Retention,
    generation: u64,
}

pub struct Completed<T> {
    pub value: T,
    pub warning: Option<String>,
}
impl Access {
    // Prepare before spawning: a later Lock must win over this operation.
    pub fn prepare(
        credentials: &Credentials,
        repository: &str,
        password: String,
        retention: Retention,
    ) -> Self {
        Self {
            credentials: credentials.clone(),
            repository: repository.into(),
            password: Zeroizing::new(password),
            retention,
            generation: credentials.generation(repository),
        }
    }
    /// Run off the UI thread; resolving or storing may unlock the desktop wallet.
    pub fn run<T>(
        mut self,
        cancel: &AtomicBool,
        operation: impl FnOnce(&str) -> Result<T>,
    ) -> Result<Completed<T>> {
        let result = (|| {
            if self.password.is_empty() && self.credentials.available(&self.repository) {
                self.password = self.credentials.resolve(&self.repository, cancel)?;
            }
            operation(&self.password)
        })();
        match result {
            Ok(value) => {
                let warning = self
                    .credentials
                    .validated(
                        &self.repository,
                        &self.password,
                        self.retention,
                        self.generation,
                        cancel,
                    )
                    .err()
                    .map(|e| {
                        format!(
                            "The operation succeeded, but the password could not be remembered: {e}"
                        )
                    });
                Ok(Completed { value, warning })
            }
            Err(error) => {
                // Only a typed restic authentication failure invalidates a credential.
                // Network errors, cancellation and local filesystem failures do not.
                if error
                    .downcast_ref::<crate::process::Failure>()
                    .is_some_and(|failure| {
                        std::path::Path::new(&failure.program)
                            .file_name()
                            .is_some_and(|p| p == "restic")
                            && failure.code == Some(12)
                    })
                {
                    self.credentials.reject(&self.repository);
                }
                Err(error)
            }
        }
    }
}

pub fn needs_prompt(config: &Config, credentials: &Credentials) -> bool {
    needs_prompt_with_file(
        config,
        credentials,
        config
            .password_file
            .as_ref()
            .is_some_and(|path| path.is_file()),
    )
}
/// UI callers pass background-inspected file availability; never probe disk here.
pub fn needs_prompt_with_file(
    config: &Config,
    credentials: &Credentials,
    file_available: bool,
) -> bool {
    !credentials.available(&config.repository)
        && !file_available
        && [
            "RESTIC_PASSWORD",
            "RESTIC_PASSWORD_FILE",
            "RESTIC_PASSWORD_COMMAND",
        ]
        .iter()
        .all(|key| std::env::var_os(key).is_none_or(|value| value.is_empty()))
}

pub fn command(config: &Config, password: &str) -> Command {
    let mut config = config.clone();
    if !password.is_empty() {
        config.password_file = None;
    }
    let mut command = config.restic();
    crate::worker::constrain(&mut command, &config);
    if !password.is_empty() {
        command
            .env_remove("RESTIC_PASSWORD_FILE")
            .env_remove("RESTIC_PASSWORD_COMMAND")
            .env("RESTIC_PASSWORD", password);
    }
    command
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn operation_protocol_reuses_success_rejects_failure_and_respects_lock() {
        let d = tempfile::tempdir().unwrap();
        let credentials = Credentials::new(d.path().join("credentials.json"));
        let cancel = AtomicBool::new(false);
        Access::prepare(&credentials, "repo", "secret".into(), Retention::Session)
            .run(&cancel, |secret| {
                assert_eq!(secret, "secret");
                Ok(())
            })
            .unwrap();
        assert!(credentials.unlocked("repo"));
        let access = Access::prepare(&credentials, "repo", String::new(), Retention::Session);
        access
            .run(&cancel, |secret| {
                assert_eq!(secret, "secret");
                credentials.lock("repo");
                Ok(())
            })
            .unwrap();
        assert!(!credentials.unlocked("repo"));
        credentials.allow_unlock("repo");
        let error = Access::prepare(&credentials, "repo", "wrong".into(), Retention::Session)
            .run::<()>(&cancel, |_| anyhow::bail!("repository access failed"));
        assert!(error.is_err());
        assert!(!credentials.available("repo"));
        Access::prepare(&credentials, "repo", "secret".into(), Retention::Once)
            .run(&cancel, |_| Ok(()))
            .unwrap();
        assert!(!credentials.unlocked("repo"));
    }
    #[test]
    fn unrelated_failures_preserve_credentials_but_authentication_rejection_does_not() {
        let d = tempfile::tempdir().unwrap();
        let credentials = Credentials::new(d.path().join("credentials.json"));
        let cancel = AtomicBool::new(false);
        Access::prepare(&credentials, "repo", "secret".into(), Retention::Session)
            .run(&cancel, |_| Ok(()))
            .unwrap();
        for code in [1, 3, 10, 11, 130] {
            let error = Access::prepare(&credentials, "repo", String::new(), Retention::Session)
                .run::<()>(&cancel, |_| {
                    Err(crate::process::Failure {
                        program: "restic".into(),
                        code: Some(code),
                        detail: "operation failed".into(),
                    }
                    .into())
                });
            assert!(error.is_err());
            assert!(credentials.available("repo"));
        }
        let error = Access::prepare(&credentials, "repo", String::new(), Retention::Session)
            .run::<()>(&cancel, |_| {
                Err(crate::process::Failure {
                    program: "restic".into(),
                    code: Some(12),
                    detail: "wrong password".into(),
                }
                .into())
            });
        assert!(error.is_err());
        assert!(!credentials.available("repo"));
    }
    #[test]
    fn typed_password_overrides_configured_sources_without_entering_argv() {
        let d = tempfile::tempdir().unwrap();
        let mut config = Config::defaults(d.path());
        config.password_file = Some(d.path().join("password"));
        let cmd = command(&config, "private-value");
        let args: Vec<_> = cmd.get_args().collect();
        assert!(
            !args
                .iter()
                .any(|a| a.to_string_lossy().contains("private-value") || *a == "--password-file")
        );
        let env: std::collections::BTreeMap<_, _> = cmd.get_envs().collect();
        assert_eq!(
            env[std::ffi::OsStr::new("RESTIC_PASSWORD")],
            Some(std::ffi::OsStr::new("private-value"))
        );
        assert_eq!(env[std::ffi::OsStr::new("RESTIC_PASSWORD_COMMAND")], None);
        assert_eq!(env[std::ffi::OsStr::new("RESTIC_PASSWORD_FILE")], None);
    }
}
