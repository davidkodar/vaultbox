# Provider support and verification

[Back to README](../README.md) · [User guide](USER_GUIDE.md) · [Troubleshooting](TROUBLESHOOTING.md)

Vaultbox offers guided configuration through rclone. A connector appearing in the
wizard means a setup path exists; it does not mean every account type or provider
feature has passed end-to-end acceptance testing. Provider policies and the
installed rclone version affect the available behavior.

## Current evidence

| Provider | Connection path | Verified here | Still needs real-provider acceptance |
| --- | --- | --- | --- |
| Hetzner Storage Box | SSH key and pinned host key | SFTP protocol suite; existing Hetzner backup use has been reported during development | Restricted-shell behavior, quota, account setup, reconnect and full workflow on a dedicated test account |
| Generic SFTP | SSH key and pinned host key | Real loopback SFTP transfers; authorized and rejected keys; changed host-key rejection | Different SSH servers, encrypted keys/agents, reconnect and server-specific permissions |
| Nextcloud / WebDAV | URL and app password | Real loopback WebDAV transfers; rejected credentials; read-only server enforcement | Nextcloud-specific behavior, HTTPS certificates, app-password expiry and reconnect |
| Google Drive | Browser OAuth; read-only or file-management scope | Wizard authorization policy and configuration tests; installed connector availability | Browser consent, account/drive selection, permissions, file lifecycle, token renewal and restart |
| Microsoft OneDrive | Browser OAuth | Wizard authorization policy and configuration tests; installed connector availability | Personal and work/school accounts, tenant policy, drive selection, file lifecycle and token renewal |
| Dropbox | Browser OAuth | Wizard authorization policy and configuration tests; installed connector availability | Consent, scopes, file lifecycle, token renewal and restart |
| iCloud Drive | Apple Account credentials and verification via rclone | Explicit-consent and sensitive-field handling tests; encrypted local credential-store tests; installed connector availability | Actual sign-in/verification, trusted-device approval, session renewal and file lifecycle |
| S3-compatible storage | Endpoint, region and restricted access credentials | Installed connector availability and shared local-operation safeguards | Each advertised vendor/endpoint, bucket restrictions, object operations and error behavior |
| Backblaze B2 | Restricted application key | Installed connector availability and shared local-operation safeguards | Bucket/key restrictions, file lifecycle, credential replacement and reconnect |

The loopback and connector-catalog suites were exercised with **rclone v1.75.2**
on Linux. SFTP pinning tests require an rclone build exposing `host_keys`.
Older versions may lack this option or a listed connector. The tests fail rather
than silently disabling host-key verification.

Loopback tests use rclone's own SFTP/WebDAV servers. They are real protocol
exchanges, but do not represent all server implementations. WebDAV fixtures use
HTTP only on `127.0.0.1`; they do not establish HTTPS/TLS coverage. Demo screenshots
and fabricated provider responses are not provider verification.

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
