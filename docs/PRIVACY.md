# Privacy in Vaultbox

[Back to README](../README.md)

Vaultbox runs on your computer. It has no telemetry, analytics or automatic
crash-report upload, and does not operate a file relay or account service.
This describes the current application, not the privacy practices of your cloud
provider, browser, operating system or installed command-line tools.

The project website (davidkodar.github.io/vaultbox) counts page visits with
[GoatCounter](https://www.goatcounter.com/). It sets no cookies and stores no
personal data. The application itself never contacts GoatCounter.

## Connections and authorization

| Action | Where the connection goes |
| --- | --- |
| NAS backup or restore (0.3.4+) | Linux-mounted NFS/SMB share; Linux owns NAS login, restic uses the separate backup password |
| Local/USB backup or restore | Mounted filesystem through local restic; no cloud authorization is required |
| Browse, transfer, mount or back up | Your configured provider, through local rclone, restic or SSH |
| Google Drive, OneDrive or Dropbox setup | Provider authorization in your browser; rclone receives an access grant |
| iCloud setup | Local rclone handles Apple credentials and two-factor verification; credentials are retained in the encrypted managed configuration for session renewal |
| Open project/help links | Your browser opens GitHub or the linked project's website |
| Check network availability for automatic backups | Local interface state only; no third-party connectivity request |
| Check for an installed update | Local executable metadata only; no remote version check |

Provider authorization tokens permit access within the granted scope. Treat them
as secrets even when Vaultbox never asks for that provider's account password.
Review the provider's consent screen before granting access.

## What is stored locally

| Data | Location and protection |
| --- | --- |
| Managed cloud credentials, tokens and crypt secrets | `~/.config/vaultbox/cloud/rclone.conf`, encrypted; associated `store.json` contains recovery metadata |
| Remembered unlock keys and backup passwords | Optional desktop Secret Service wallet, protected according to the wallet's configuration |
| Existing external rclone configuration or restic password file | Original location and protection; migration does not automatically remove the original |
| Profiles, plans and settings | Vaultbox configuration files; may contain addresses, names, folder paths and remembered filesystem UUIDs or NAS share addresses, not encrypted by the cloud store |
| Action history and job records | `~/.local/state/vaultbox/history.jsonl` and `jobs.json`; private file permissions, not cloud-store encryption |
| Mounted-drive cache, downloads and restored files | Configured local locations; may contain decrypted file contents |

Paths above use the default home directories. `XDG_CONFIG_HOME`, `XDG_STATE_HOME`
and explicit configuration paths can change them. The history retains up to 500
actions; the job journal trims completed records toward 250 while preserving
unfinished work and records requiring recovery. These are count limits, not an
expiry date or secure deletion guarantee. Tool output and diagnostic messages
can reveal names, paths and account details. Review them before sharing.

The managed cloud store uses authenticated encryption and a passphrase-derived
key. Its protection does not extend to all local Vaultbox files. See
[Security](../SECURITY.md) for algorithms, key handling and limits. A compromised
user session or administrator can access data while it is unlocked; Vaultbox
cannot guarantee protection against that attacker. No independent security audit
is claimed.

## Locking, disconnecting and removal

Locking the GUI clears its cloud unlock state but does not stop independently
running mounts. Those mounts may still have access to decrypted files. Stop them
deliberately when you need that access to end, allowing pending uploads to finish.

Removing a storage profile or uninstalling Vaultbox does not revoke provider
access. Use the provider's connected-app or account security controls to revoke
an authorization. Delete remembered wallet entries explicitly when no longer
needed. Existing CLI configuration, caches, recovered files, backups and snapshots
may retain other copies. Removing a file is not secure erasure.

Before deleting configuration or credentials, follow the [recovery guide](RECOVERY.md).
To report a vulnerability, use the private reporting instructions in
[Security](../SECURITY.md); do not include real secrets in an issue or screenshot.
