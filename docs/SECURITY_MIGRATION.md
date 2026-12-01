# Credential and transport compatibility

These safeguards are included in Vaultbox 0.3.7. They do not change repository
passwords, remove stored data, or modify existing systemd mounts automatically.

## Backup password delivery

Vaultbox sends a validated backup password through a sealed, anonymous memory
file and restic's password-command interface. The child environment contains only
a descriptor address. This avoids placing the password in crash-report environment
metadata. The descriptor remains available until the child exits; captured tool
errors still redact the password.

Restic trims surrounding whitespace in password-command output. Vaultbox therefore
refuses passwords beginning or ending with whitespace rather than sending a changed
password. If an existing repository uses such a password, use the restic CLI with
its existing authentication method to add a new repository key/password without
surrounding whitespace. Verify access with the new key before considering removal
of the old one. Vaultbox never changes keys automatically. Internal spaces and
internal line breaks are not trimmed by Vaultbox.

Do not launch Vaultbox with secrets in its inherited environment if crash-metadata
privacy is important. Vaultbox can control the environments it constructs for its
storage children; it cannot erase secrets already supplied to its own startup
process, your shell, unrelated helpers, or external services. Prefer the app prompt,
keyring, or a validated private password file.

## Legacy repository addresses with credentials

Repository locations are ordinary metadata, not a credential store. URL passwords,
URL user-info, query tokens and inline rclone backend options are rejected before
execution and when loading/saving profiles, plans, job records or wallet references.
The error deliberately does not print the unsafe address. Existing files are left
intact so a connection or recovery history cannot be destroyed by an automatic
migration.

If this affects an existing installation:

1. Fully quit Vaultbox and finish any running backups. Keep the original repository
   password and access credentials in a separate password manager.
2. Reconnect using a named rclone connection protected by Vaultbox's cloud credential
   store, or a supported credential-free repository location. Never initialize a new
   repository over an existing one to solve this warning.
3. Review the affected local metadata privately: configuration/catalog under the
   Vaultbox configuration directory, and plans/jobs under its state directory.
   Replace the credential-bearing location consistently with the verified new
   location. Do not remove recovery receipts or overwrite a queued job's intent.
   Saved wallet references need a fresh association with the safe location.
4. Check existing snapshots and perform a small restore before resuming schedules.
   Retire exposed backend credentials through their provider after verifying the
   replacement. Old metadata copies, backups and previously exported logs may still
   contain them; removing a file is not secure erasure.

Do not paste affected metadata into a public issue. If uncertain, preserve it
privately and request help with a credential-free description. Safe repository
examples: `sftp:storage-alias:backups/restic`, `rclone:my-drive:backups`, or an
absolute local repository path.

## Secure endpoints and runtime versions

Configurable S3 endpoints/download URLs and supported HTTP backend endpoints must
use explicit HTTPS. Numeric loopback HTTP remains available for local fixtures and
local services. FTP requires explicit or implicit TLS with certificate verification;
plain FTP is refused. Command-line overrides of inspected endpoint/TLS fields are
refused; store those settings in the named connection. Environment overrides are
included in inspection. This does not certify every rclone backend or remote server.

Guided sign-in and managed RC-enabled mounts require the reviewed rclone security
baseline before launching their RC server. Existing external mount services remain
under their owner's control; update and restart those only after uploads finish.

## Optional cloud auto-lock

Settings → Credentials offers an optional 15-minute timeout without cloud credential
use. It applies for the current app session and is off by default, preserving
background scheduling behavior. After expiry, new cloud work waits for unlock;
running operations and independent mounts retain their own channels. Background
credential use resets the timer. This is not a desktop lock-screen integration.

## Native update verification

In-app native downloads require both the published SHA-256 and a signed GitHub
attestation matching Vaultbox's release workflow and exact release tag. Install
GitHub CLI (`github-cli` on Arch) and ensure its GitHub access works to use this
verification. Missing tools, failed verification or unavailable attestations do not
produce an approved download. Installation remains manual. Website install commands
continue to verify the published checksum; Flatpak uses its signed repository.

Provenance verification strengthens release-origin checks; it does not protect
against a compromised authorized release workflow or replace independent key-based
release signing. No guarantee is made against root or malware running as your user.
