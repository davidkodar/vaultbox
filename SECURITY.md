# Security

For practical explanations, see [Privacy](docs/PRIVACY.md) and
[Recovery](docs/RECOVERY.md). These describe current behavior; no independent
security audit or certification is claimed.

## Report a vulnerability

Use GitHub’s [private vulnerability reporting form](https://github.com/davidkodar/vaultbox/security/advisories/new).
If the form is unavailable, email [David Bolin](mailto:fds.bolin@gmail.com)
with the subject “Vaultbox security report”. Do not disclose credentials or an
exploitable issue in a public issue, public paste, or unredacted log. Include
the affected version/commit, steps using dummy data, impact and a redacted
diagnostic excerpt. Never send real passwords, private keys or backup contents.

There is no guaranteed response time or formal supported-release policy yet.

## Credentials and encryption

Vaultbox delegates file and backup encryption to rclone crypt and restic. SSH credentials do not
replace crypt/restic recovery secrets. Keep those secrets in a separate password
manager and test recovery independently.

Rclone stores crypt secrets using reversible obscuring, not a secure credential
vault. Optional backup password files are plaintext. Desktop and worker reads require an
absolute, non-symlink regular file owned by the current user, with no group/other
permissions, bounded size and one nonempty line. Vaultbox reads from the validated
file descriptor and supplies the secret in memory; it does not silently change
permissions or let the child reopen that path. Vaultbox can
retain a validated restic password in zeroizing memory for a 15-minute idle
session, or optionally in the desktop Secret Service keyring using secret-tool.
Only repository addresses are persisted in credential preferences. Keyring values
use a versioned byte encoding inside the wallet to preserve exact password bytes;
that encoding is not itself encryption. Wallet protection comes from the desktop
keyring. Session locking clears memory and prevents automatic keyring reuse until
explicit unlock; it does not unmount existing backup mounts. Protect the local
user account and disk; VFS caches may hold decrypted file contents.

Backup passwords resolved by Vaultbox are passed through sealed anonymous memory
files via restic password-command, not in the launched child environment or argv.
They remain redacted from captured diagnostics and excluded from persisted jobs/history.
A zero core limit alone does not prevent systemd from recording environment metadata.
See [credential and transport compatibility](docs/SECURITY_MIGRATION.md) for existing
whitespace passwords, legacy credential-bearing repository URLs and inherited secrets.
This does not defend against a compromised same-user process, root, or every possible
secret embedded in arbitrary provider/tool output. Review copied reports before sharing.

Guided setup uses a private temporary configuration and Unix socket, tests read
access, and saves after user confirmation. Cancel discards staged local configuration;
revoke any already-granted provider access through that provider's account settings.
Host keys must be verified through a trusted provider source; never bypass host checks.

## Operational limits

No automatic replay of interrupted writes, no automatic force-unlock, and no
transaction guarantee against concurrent external writers. Partial transfers or
restores remain for inspection. Backup rewrite, forget and prune can permanently
remove history and require deliberate review.

Treat successful configuration checks as configuration evidence, not proof of
recoverability. Keep independent backups and periodically verify a restore.

## Encrypted cloud credential store

New guided cloud connections require **Settings → Credentials** setup. Local/USB
repositories use their separate restic password and do not require a cloud store. Vaultbox stores
its managed configuration in `$XDG_CONFIG_HOME/vaultbox/cloud/rclone.conf` (default
`~/.config/vaultbox/cloud/rclone.conf`), encrypted in rclone's native SecretBox
format with XSalsa20-Poly1305 authenticated encryption and fresh 192-bit nonces.
RustCrypto supplies the cryptographic implementations; Vaultbox does not implement
cipher primitives. A recovery passphrase is transformed with Argon2id v1.3
(64 MiB, 3 iterations, one lane, 128-bit random salt, 256-bit output). The derived
ASCII key is fed to rclone's native SHA-256 key formatting. The public salt and
version live in `store.json`; both files are needed for recovery.

The derived unlock key lives in zeroizing process memory until Lock or exit. An
optional session-only 15-minute idle lock is available in Credentials; it defaults
to off and does not revoke channels already held by running operations.
Optional retention stores it in the desktop Secret Service wallet under a separate
cloud-store identifier. Wallet protection depends on the desktop wallet's own
configuration. Vaultbox never silently substitutes a plaintext key file if the
wallet is unavailable. Session-only stores require their recovery passphrase after
restart. Existing saved wallet entries must be explicitly forgotten to remove them.

Rclone receives the unlock key through an anonymous sealed memory file read by its
password-command helper. Command arguments and environment contain only the file
descriptor location, not the key. New managed systemd mounts use a password-command
helper that obtains the key from the wallet; those independent processes require
remembered access and do not share the GUI's session-only unlock. Locking the GUI
does not terminate an already-running mount. Vaultbox requires a successful zero core-size limit at startup; its children inherit
that limit. Newly generated mount services explicitly set `LimitCORE=0`, and
service diagnostics flag missing protection on existing services. Reviewed edits
of stopped, unchanged legacy Vaultbox services add the limit; custom services are
not rewritten. Restart a changed service only after pending uploads finish.
Systemd's collector honors the limit; alternative piped core collectors must be
checked because the kernel itself does not enforce RLIMIT_CORE for piped dumps. This is not protection against live process inspection by the
same user/root, a keylogger, swap/hibernation exposure, or a compromised wallet.
Full-disk/swap encryption and a trustworthy OS remain separate requirements.

Setup staging and configuration updates remain encrypted. Queue preflight resolves
cloud credentials before starting an operation; a locked store keeps the job
queued for explicit unlock, without retrying partially completed operations.
Missing or corrupt managed configuration never falls back to the old plaintext
configuration. Independent mounts report a startup error if wallet access fails.

Migration copies existing rclone entries into the encrypted store without changing
CLI configuration or existing mount services. The original remains less protected
until removed. Settings offers removal only after user acknowledgement and checks
that the original is unchanged and its entries are preserved in the encrypted
copy. Deletion is not secure erasure: snapshots, backups and previous copies may
remain. Concurrent external writers still require coordination.

Google Drive, OneDrive and Dropbox use browser authorization. iCloud uses Apple
Account credentials and two-factor verification through local rclone, with consent
before setup. Rclone can reuse valid cookies but needs the password when it
must establish a new session; Vaultbox therefore retains it inside the encrypted
configuration rather than promising password-free reconnects. Removing a Vaultbox
profile does not revoke provider access. Existing externally managed rclone
configurations are not automatically upgraded by installing Vaultbox.

## Local and USB destination protection

Local setup creates an encrypted restic repository, not whole-disk encryption.
Other files on the drive and restored output remain outside that protection.
Vaultbox remembers the filesystem UUID, mount location and filesystem details,
verifies them before access, and pins an open directory for the restic process.
This prevents ordinary mount disappearance or path replacement from redirecting
repository access into an empty mountpoint. It is not hardware authentication or
a defense against a privileged attacker cloning identities or changing mounts.

The drive must already be mounted. Missing or changed identities hold jobs;
Vaultbox does not format disks or initialize replacement repositories automatically.
Physical hot-unplug and hardware/filesystem failures still require real-device
validation. Keep the repository password outside the computer and drive.

## Synced folders (0.4.0)

Synced folders run `rclone bisync` between a local folder and a storage path,
talking to the storage directly, never through a FUSE mount. Folders inside
mounts, folders containing a mount, symbolic links, the home folder, Vaultbox's
own settings, credential, state and safety folders, rclone's configuration and
folders holding a backup password file are refused, also when reached through
links. Two synced folders may not overlap locally or at the same storage
location, including storages whose roots nest on the same remote.

Nothing changes before the user reviews a dry-run preview of the first sync.
Bisync's default limit (no more than half of the files deleted per run) and
`--resilient --recover` stay on; a stop asks for review, and continuing re-runs
the dry run and proceeds only if it matches exactly what was reviewed.
Conflicts keep both versions (`--conflict-resolve newer`, numbered
`.conflictN` copies); overwritten and deleted files go to dated safety folders
on both sides, kept for 30 days.

The settings file is written atomically, mode 0600, with a concurrent-edit
check. The status file for other programs
(`$XDG_STATE_HOME/vaultbox/sync-status.json`, mode 0600) holds folder names,
paths, states and times, never credentials, file names or rclone error text.
Sync is not a backup: a deletion or bad edit syncs too, and the safety folders
are a short-term net, not versioned history.

## Headless worker preview

The optional worker currently supports local/SFTP backup plans with explicitly
configured private password files. It does not export keyring entries or unlock
encrypted cloud credentials. Files are checked for ownership, private permissions,
regular-file type, size and a single nonempty line; symlinks are rejected. Private
password files remain plaintext and readable by same-user malware/root. Passwords
are passed in process memory/environments, never worker IPC or argv.

Worker control uses a private Unix socket with same-UID peer checks in both directions,
version/configuration/instance checks, bounded messages and I/O timeouts. It is not a
security boundary against another process running as the same user. The desktop
app's own control socket applies the same same-UID peer check. The worker holds
the existing application and journal locks; the monitoring window cannot mutate
storage. A graphical-session worker can open the full GUI in its own process,
retaining its live runtime and locks. Normal interactive credential access then
resumes locally; IPC carries no secrets. Existing unattended jobs retain their
transport restrictions. No systemd service or logout persistence is enabled automatically. See
[worker limits](docs/HEADLESS_WORKER.md).

## Transport and dependency policy

WebDAV requires HTTPS with certificate verification. Numeric loopback HTTP addresses
(127.0.0.0/8 and ::1) are permitted for services on this computer; ordinary LAN or
Internet HTTP addresses are rejected before credentials are submitted. Imported
named connections are checked at process launch, including crypt/alias wrappers.
Inline remote overrides are rejected where transport policy cannot be inspected.
Existing independently managed mounts are not intercepted; inspect and restart
those deliberately after correcting their configuration.

Imported connections are checked through their named wrapper and composite
upstreams, including environment-defined accounts. Vaultbox rejects per-remote
`global`/`override` options that disable certificate checks or permit HTTPS
downgrades. Inline backend overrides and composite quoting that cannot be safely
inspected are rejected; use simple named upstream connections instead.

The reviewed rclone baseline is **1.76.0**. Diagnostics warn for older/unrecognized
versions; HTTPS WebDAV and the redirect-sensitive Swift, NetStorage, Seafile and
Ulozto backends require that baseline before new operations. Vaultbox disables
HTTPS downgrades for its storage children. This does not upgrade the system package
or interrupt an existing mount. Distributions backporting fixes require explicit
maintainer review; a version string alone is not evidence of a backport.

Repository keyring writes and Forget operations are serialized. Forget revokes old
requests before clearing the wallet, and stale lookup results cannot unlock or
invalidate a newer session. Lock still does not terminate already-authorized jobs.

Dependency advisories are checked on pushes, pull requests and weekly, including
unsoundness notices. See [dependency security policy](docs/SECURITY_MAINTENANCE.md)
for narrowly scoped, expiring maintenance notices; vulnerabilities are not ignored.

Repository identifiers must be credential-free. Configurable endpoint checks reject
plaintext remote S3/WebDAV URLs and unencrypted FTP. Cloud credential documents use
bounded, descriptor-based reads. Native in-app downloads additionally require signed
release-workflow provenance; see the compatibility guide above for scope and limits.
Environment overrides are resolved in rclone 1.76's own order (backend-wide
variables, then per-remote variables, then the configuration file), so an
environment variable cannot swap an approved HTTPS endpoint for plain HTTP.
