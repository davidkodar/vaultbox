# Recovering access to your storage

[Back to README](../README.md)

A successful backup is useful only if you can restore it after losing this
computer. Vaultbox does not hold a recovery copy of your passwords. Prepare the
following while your current setup works; keep the recovery material outside the
computer and outside a backup that requires those same secrets to unlock.

## Keep the right secrets

| Workflow | Preserve |
| --- | --- |
| Managed cloud connections | The entire Vaultbox `cloud` directory, including **both** `rclone.conf` and `store.json`, plus its recovery passphrase stored separately |
| Local / USB backups | The drive containing the existing repository, its folder location and repository password saved separately; old Vaultbox history is not required |
| Restic backups | Repository address, repository password (or protected copy of its password file), and the credentials needed to reach that repository |
| Encrypted live drive | Rclone crypt configuration and secrets, its underlying provider connection, and the correct remote path; the managed cloud-store copy includes these if they were imported |
| SSH/SFTP storage | Host, port, username, trusted host-key verification information, and a protected copy of the SSH private key and its passphrase, or another provider-supported way to regain access |
| Plans and exclusions | Vaultbox configuration and exclusion files if you want to recreate the same source selection and schedules |

By default the cloud directory is `~/.config/vaultbox/cloud`; an alternate XDG
configuration directory changes this. Preserve a consistent copy while Vaultbox
and any processes writing that configuration are stopped. Never paste its contents
or passwords into an issue, screenshot or support chat. A desktop wallet entry
alone is not a portable recovery plan. Confirm that you know the recovery
passphrase without relying on the current computer's automatic unlock.

The cloud-store recovery passphrase, the restic repository password and an SSH
key passphrase serve different purposes. Your provider account password cannot
substitute for missing restic or rclone crypt secrets. Creating a new cloud store
or authorizing the cloud account again does not recreate lost crypt secrets.

## Check a replacement setup

1. Install Vaultbox and the tools needed by your provider. Keep automatic plans
   paused until you have checked the recovered configuration and source paths.
2. Restore your protected configuration copies to the intended locations, retaining
   private file permissions. Restore the complete cloud directory together and
   unlock it with its recovery passphrase; do not overwrite the only surviving copy.
3. Restore SSH access where needed and verify the server's identity through a trusted
   provider source. Reauthorize expired provider access when requested.
4. In **Backups**, load the existing repository's saved backups. An existing CLI
   backup can appear here even if Vaultbox has no local record of running it.
   Do not initialize a replacement repository over the existing one.
5. In **Saved backups**, enable **Guide me through a restore test**. Choose a familiar
   small file and restore into a new destination. Open it in its normal application,
   check its contents, then record the restore test in Vaultbox.
6. Check source folders, exclusions and destinations before enabling plans. Run an
   intentional backup and confirm that a new snapshot appears.

A small restore proves that the selected file can be recovered with those
credentials. It does not verify every snapshot; use repository integrity checks
as well. Keep original recovery copies until the replacement setup is verified.

## Recover from a local or USB drive

Mount the drive through your desktop, then choose **Add storage → Local or USB
drive… → Connect existing backup**. Select the repository folder, check its drive
identity and enter the original repository password. Add the verified destination
and browse **Backups → Saved backups**. Do not choose new-repository creation.

This works after reinstalling without the old Vaultbox catalog or cloud credential
store. The new profile records the current mount location and filesystem identity.
Review source paths and schedules on the replacement computer before enabling
backups; use **Check my backup** and restore into a new folder first.

## Recover from a NAS share

In the development version, reconnect the share in Linux and choose **Add storage
→ NAS or network storage… → Connect existing backup**. Select the original restic
repository, check the share and enter the original backup encryption password.
The Linux NAS login and the restic password are separate. After adding the destination,
browse saved backups and restore into a new folder first. You do not need the old
Vaultbox catalog. Review paths and schedules before enabling backups on the new
computer. See the [NAS guide](USER_GUIDE.md#nas-and-network-backup-shares) for mount
requirements and testing limits. This flow is not in the v0.3.3 download packages.

## After a power cut or interrupted operation

Open Activity and inspect interrupted work before retrying. Vaultbox does not
blindly replay interrupted writes or remove repository locks. Refresh saved
backups: a snapshot may have completed before the local success record was saved.
A new backup may reuse already uploaded data, but this is not exact-position resume.
Only a completed snapshot is a restore point.

Inspect partial transfers and restores, and use a fresh destination for a retry.
For a lock error, establish that no other backup, mount or maintenance process is
using the repository before considering lock cleanup. Do not run rewrite, forget
or prune as a recovery shortcut. See [Troubleshooting](TROUBLESHOOTING.md).
