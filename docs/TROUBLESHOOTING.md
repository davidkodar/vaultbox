# Troubleshooting

[Back to README](../README.md) · [User guide](USER_GUIDE.md)

Start with **Connection & security → Recheck connection**, then inspect the failed
checks. Jobs and Activity contain operation-specific outcomes. Copied diagnostics
can contain private paths and account identifiers; review them before sharing.

Common operation failures now show a short explanation and a suggested next step.
Expand **Technical details** to see and copy the original diagnostic message.
Where the failed job matches the currently selected provider and configuration,
a button opens the relevant settings or diagnostics. It does not reconnect,
change credentials, remove locks or repeat the operation automatically.

Guidance is based on recognizable message text, not exit codes alone. Unknown
errors remain available in full, and interrupted jobs retain their separate
recovery guidance. A timeout does not mean a password is wrong; a missing folder
does not mean storage is empty. Failed transfers may have partial results—inspect
them before starting another attempt.

| Symptom | What to check |
| --- | --- |
| Waiting for the local backup drive | Connect and mount the original drive at its saved location. Do not create an empty replacement folder or initialize another repository. If deliberately moving locations, connect the repository again with **Local or USB drive → Connect existing backup**. |
| Local drive cannot be identified | Check that the folder is mounted and `findmnt` can report a filesystem UUID. The guided local destination requires a UUID; no unsafe path-only fallback is used. |
| Local setup failed after creating a folder | Preserve the password and inspect the folder. If it contains a valid repository, use **Connect existing backup**. Existing folders are never reused by new-repository setup. |
| Local backup rejects selected sources | The repository must not be inside a selected source folder. Choose narrower source folders or another destination. |
| Provider cannot connect | Installed rclone backend, network access, account authorization and provider-specific prompts. Test the configured remote with rclone. |
| SSH fails | Alias, hostname, user, port, private-key permissions and ssh-agent. Verify the host key through a trusted provider source. Never disable host-key checking to bypass the error. |
| Hetzner repository not found | Use a relative SFTP path such as `sftp:hetzner-box:backups/restic-repo`, not a leading slash. The restricted shell is not a general-purpose shell. |
| Quota is unavailable | Some providers do not implement quota reporting. Missing values stay unavailable; logical folder size is not account quota. |
| Numbers differ from provider labels | Decimal GB/TB and binary GiB/TiB use different divisors. Check Settings and hover for exact bytes. Reserved capacity may prevent used + available from equalling total. |
| Password prompt appears | Check the configured regular password file or supported restic password environment option. Scheduling accepts a saved desktop-keyring password or a private password file; a locked or rejected credential requires unlocking again. |
| Restore/download rejects a destination | Choose a new absolute path with an existing parent. Existing files, directories and dangling symlinks are rejected. Partial results from a failed attempt remain for inspection. |
| Backup is incomplete | Read the tool output. Restic exit 3 is treated as failure/incomplete; do not count it as a successful backup. |
| Repository locked | Finish other repository operations and unmount snapshot browsing before exclusive maintenance. Vaultbox never force-unlocks a repository. Inspect the lock and owning process before using restic recovery tools. |
| A mount cannot be stopped/restarted | Finish uploads and close applications writing to it. Managed services recheck cache errors/pending uploads; legacy unmonitored services require manual inspection. |
| Service edits are refused | Editing requires a stopped, unchanged Vaultbox-generated service, no overrides, and an unmounted empty mount folder. Custom units are intentionally preserved. |
| No tray icon | The desktop bar needs StatusNotifier support. Reopen from the launcher; do not assume the process stopped when the window closed. |
| File picker fails | Check your desktop's FileChooser portal and backend. Manual path entry remains available. Only local paths are accepted. |
| Wrong file manager opens | Settings defaults to the desktop association; select an installed app explicitly if desired. Strata can be used without requiring Nautilus or yazi. |
| Configuration/journal save fails | Check permissions, free space and external edits. Preserve the original file. Queue errors stop new jobs; plan conflicts require resolving the conflict and reloading saved plans. |

## Interrupted operations

Vaultbox never automatically repeats interrupted jobs. Inspect partial remote/local
results before creating a new operation. For a restore, keep the partial destination
for inspection and choose a fresh one for the next attempt. For retention, regenerate
and review a preview; removed snapshots cannot be restored by retrying deletion.

## Reporting a problem

Include the application version from `Cargo.toml`, commit ID (`git rev-parse HEAD`),
desktop/session type, relevant tool versions, operation, expected result, actual
result and redacted error text. Do not attach credentials, entire rclone configs,
password files, private keys, unreviewed logs or backup contents. See
[Security](../SECURITY.md) for sensitive reports.
