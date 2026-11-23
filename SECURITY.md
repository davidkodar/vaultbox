# Security

## Report a vulnerability

For this private repository, contact the repository owner privately through an
approved channel. Do not disclose credentials or an exploitable issue in a public
issue, public paste, or unredacted log. Include affected commit/version, reproducible
steps using dummy data, impact and a redacted diagnostic excerpt.

There is no guaranteed response time or formal supported-release policy yet.

## Credentials and encryption

Vaultbox delegates encryption to rclone crypt and restic. SSH credentials do not
replace crypt/restic recovery secrets. Keep those secrets in a separate password
manager and test recovery independently.

Rclone stores crypt secrets using reversible obscuring, not a secure credential
vault. Optional backup password files are plaintext with mode 0600. Vaultbox can
retain a validated restic password in zeroizing memory for a 15-minute idle
session, or optionally in the desktop Secret Service keyring using secret-tool.
Only repository addresses are persisted in credential preferences. Keyring values
use a versioned byte encoding inside the wallet to preserve exact password bytes;
that encoding is not itself encryption. Wallet protection comes from the desktop
keyring. Session locking clears memory and prevents automatic keyring reuse until
explicit unlock; it does not unmount existing backup mounts. Protect the local
user account and disk; VFS caches may hold decrypted file contents.

Prompted passwords are passed to child-process environments rather than argv,
redacted from captured diagnostics, and excluded from persisted jobs/history.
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
