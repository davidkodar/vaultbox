# Provider support and verification

[Back to README](../README.md) · [User guide](USER_GUIDE.md) · [Troubleshooting](TROUBLESHOOTING.md)

Vaultbox offers guided cloud configuration through rclone and local/USB backup
destinations through restic. A connector appearing in the
wizard means a setup path exists; it does not mean every account type or provider
feature has passed end-to-end acceptance testing. Provider policies and the
installed rclone version affect the available behavior.

## Current evidence

| Provider | Connection path | Verified here | Still needs real-provider acceptance |
| --- | --- | --- | --- |
| Local / USB backup drive | Mounted directory with filesystem UUID; encrypted restic repository | Real local repository create/import, wrong-password rejection, backup/verified restore, changed-identity refusal, pinned-directory replacement and guided import tests | Physical USB removal/reconnect, desktop automount differences and filesystem-specific failures |
| NAS / network backup share (development version) | Linux-mounted NFS/NFS4 or CIFS/SMB3; OS owns login, restic encrypts backups | Real restic create/import, backup/verified restore using simulated mount identities; changed/missing share refusal, pinned-directory replacement, capacity checks and guided import | Real NFS/SMB servers, permissions, network outages/reconnects, stacked automounts and Flatpak mount visibility; not yet in v0.3.3 packages |
| Hetzner Storage Box | SSH key and pinned host key | SFTP protocol suite; live existing-account read access over SSH/SFTP and rclone crypt; restricted-shell quota parsing and mount/service diagnostics | Guided account setup, live writes and restores, outage recovery, changed credentials and full workflow on a dedicated test account |
| Generic SFTP | SSH key and pinned host key | Real loopback SFTP transfers; authorized and rejected keys; changed host-key rejection | Different SSH servers, encrypted keys/agents, reconnect and server-specific permissions |
| Nextcloud / WebDAV | URL and app password | Real loopback WebDAV transfers; rejected credentials; read-only server enforcement; interrupted/cancelled downloads and runtime restart | Nextcloud-specific behavior, HTTPS certificates, app-password expiry and reconnect |
| Google Drive | Browser OAuth; read-only or file-management scope | User-confirmed basic operation; live quota check; authorization/configuration tests | Repeatable consent and permissions acceptance, account/drive variants, file lifecycle, token renewal, restart and verified restore |
| Microsoft OneDrive | Browser OAuth | User-confirmed basic operation; authorization/configuration tests | Personal and work/school variants, tenant policy, drive selection, file lifecycle, token renewal, restart and verified restore |
| Dropbox | Browser OAuth | Wizard authorization policy and configuration tests; installed connector availability | Consent, scopes, file lifecycle, token renewal and restart |
| iCloud Drive | Apple Account credentials and verification via rclone | Explicit-consent and sensitive-field handling tests; encrypted local credential-store tests; installed connector availability | Actual sign-in/verification, trusted-device approval, session renewal and file lifecycle |
| S3-compatible storage | Endpoint, region and restricted access credentials | Installed connector availability and shared local-operation safeguards | Each advertised vendor/endpoint, bucket restrictions, object operations and error behavior |
| Backblaze B2 | Restricted application key | Installed connector availability and shared local-operation safeguards | Bucket/key restrictions, file lifecycle, credential replacement and reconnect |

User confirmation records basic Google Drive and OneDrive operation, not a full
acceptance run. Google quota checks also confirmed that diagnostic warnings are
kept separate from JSON capacity data. These results do not certify every account
type, operation or recovery path.

The loopback and connector-catalog suites were exercised with **rclone v1.75.2**
on Linux. SFTP pinning tests require an rclone build exposing `host_keys`.
Older versions may lack this option or a listed connector. The tests fail rather
than silently disabling host-key verification.

Loopback tests use rclone's own SFTP/WebDAV servers. They are real protocol
exchanges, but do not represent all server implementations. WebDAV fixtures use
HTTP only on `127.0.0.1`; they do not establish HTTPS/TLS coverage. Demo screenshots
and fabricated provider responses are not provider verification.

## Existing Hetzner connection: read-only checks

Live checks on Linux with rclone v1.75.2 verified an existing SSH-key connection
with strict host-key verification, SFTP with pinned host keys, and a crypt remote.
Vaultbox's `status --json` reported healthy checks and byte counters matching
`df -k` on the restricted SSH shell. Live-vault and backup-browser mount states
were also reported successfully.

Separate rclone processes successfully inspected the SFTP root, existing restic
repository directory and decrypted vault root twice. This verifies fresh-process
read access with existing credentials. It does **not** establish outage recovery,
credential renewal, guided setup or file-content correctness. Inspecting a restic
repository directory through SFTP does not unlock its snapshots or test a restore.
No remote files were created, modified or deleted during these checks.

To inspect your own active profile without starting a job:

```sh
vaultbox status --json
```

This uses the same connection diagnostics as the desktop app and can run while
Vaultbox is open. It contacts the configured provider and observes local mounts
and services; it does not start a backup or mount. The output can contain account
identifiers, local paths and diagnostic messages. Review and redact it before
sharing; do not commit raw reports.

SSH quota counters are converted from 1024-byte blocks to bytes. Decimal TB and
binary TiB describe the same capacity using different units; Vaultbox must show
the reported counters rather than substitute a plan's advertised capacity. A
successful quota command does not independently validate billing or account limits.

## Repeatable protocol checks

Install rclone and OpenSSH's `ssh-keygen`, then run:

```sh
cargo test --locked --bin vaultbox provider_tests -- --ignored
```

These tests create temporary directories and fixture credentials, clear inherited
cloud/SSH/password environment variables in isolated child processes, and start
servers bound only to `127.0.0.1`. They do not read personal rclone configuration,
contact cloud accounts, or modify real remote files. Server processes are stopped
when their fixtures finish, including assertion failures. Local TCP sockets must
be permitted by the test environment.

The file lifecycle checks use Vaultbox's actual operation executor:

- Empty and missing-folder listings remain distinct.
- Uploads and byte-for-byte downloads preserve spaces, brackets and Unicode names.
- Upload/download conflicts do not overwrite existing data.
- File and directory moves, Vaultbox trash and recovery work across the protocol.
- Invalid credentials fail, and an untrusted SFTP host key is rejected.
- Read-only WebDAV allows listing but rejects writes.
- Throttled WebDAV downloads are interrupted after bytes reach disk, by stopping
  the server or cancelling the job. Failed/cancelled results survive runtime
  reload without replay. Existing destinations are refused; a reviewed new
  destination recovers byte-for-byte identical contents after reconnection.

The interruption fixtures limit low-level connector retries to keep checks bounded;
production retry settings are unchanged. These verify local protocol and durable
job behavior, not every cloud provider's retry or partial-file semantics. Separate
worker-process tests kill and restart a fixture worker to check interrupted-job
reporting and prevent duplicate backup runs.

CI runs the WebDAV protocol suite with its installed distro rclone. The SFTP
pinning and full connector-catalog suites require a recent rclone and are explicit
release checks; a passing WebDAV CI step does not imply they ran.

## Real-account acceptance before expanding support claims

Use a dedicated test account or a newly created, clearly named test folder with
minimal permissions. Never run a destructive test against a user's existing data.
Do not put account identifiers, credentials, raw diagnostics or screenshots into
acceptance reports committed to the repository.

1. Connect through Vaultbox's guided flow, including denied/cancelled consent.
2. Confirm the intended account and permissions; test read-only access where offered.
3. In the test folder, upload a small disposable file with a Unicode name. List it,
   download it and compare bytes. Check conflict protection, rename, trash and recovery.
4. Fully restart Vaultbox and verify credential unlock and access. Test revocation,
   expired credentials or a changed server key using the provider's supported controls.
5. Interrupt a disposable transfer, inspect the reported state and partial output,
   and recover through a reviewed new operation. Do not assume resumable transfers.
6. If using backups, create a separate test repository, back up disposable files,
   restart, browse a snapshot, restore to a new folder and compare the contents.
7. Review reported capacity against the provider's own quota display. Record
   unavailable quota as unavailable, not zero. Remove only the disposable test data.

Record the Vaultbox commit, OS, rclone/restic versions, provider/account class,
workflows actually exercised and remaining limitations. A successful sign-in is
not proof of restore reliability, and testing one S3/WebDAV endpoint does not
validate every vendor.
