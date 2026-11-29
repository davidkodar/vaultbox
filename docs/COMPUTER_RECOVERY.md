# Computer setup recovery

Vaultbox's computer recovery guide protects selected user settings and data in an
encrypted restic backup. It is not a disk image, OS installer, or guarantee that
all applications and credentials can be moved between computers.

## Before backing up

1. Connect an existing restic repository or create an encrypted backup destination.
2. Open **Backups → More → Protect this computer**.
3. Review the detected folders. Desktop configuration, app data, Firefox profiles,
   Flatpak app data, keys and personal files have separate choices. Only existing
   application locations are detected. Personal folders follow the desktop's
   `user-dirs.dirs` in `$XDG_CONFIG_HOME` (or `~/.config`), including localized
   names and configured absolute locations. Without a setting, an existing
   conventional folder is suggested. Downloads is a separate, unselected option.
   Current absolute XDG configuration/data roots are included when present.
   Custom browser profiles and unusual application paths need Backup settings.
   Review folder detection notices: missing or unsupported configured locations
   are skipped rather than silently replaced. Locations set to the home directory
   are disabled, never interpreted as a request to back up the entire home.
   For external locations, connect the drive and check its files first; directory
   existence does not prove a filesystem is mounted. Notices are saved in the kit.
4. Review exclusions. Known caches and trash can be skipped. Existing provider
   exclusions still apply: remove any rule that would hide data you want to keep.
   If exclusions change after review, Vaultbox refuses to start; prepare the kit again.
   Games, downloaded media and unknown app data are NOT silently discarded.
5. Close the selected applications, including browsers. Do not keep editing the
   selected settings while the backup runs. This is a file backup, not a filesystem
   snapshot of active databases. Restic may report changed/unreadable files; inspect
   every incomplete result before relying on it.
6. Keep the restic password, cloud recovery passphrase, SSH passphrases and original
   keyring/browser passwords independently of this computer and this backup.
7. Keep **Check source drives before backup** enabled. Preparation remembers the
   UUID, mount location, filesystem type and filesystem root for every selected
   source and the local kit. Connect drives and inspect their files before preparing:
   Vaultbox cannot infer that an already-empty mount folder should contain a drive.
   Missing UUIDs or failed checks stop preparation. Unsupported filesystems require
   explicitly turning off the check; that choice is recorded in the kit.
8. Prepare the kit, review inventory warnings, then start the encrypted backup.
   Filesystem identities are checked again before restic starts. Changed or missing
   drives keep the queued job waiting; reconnect the expected drive or cancel the job.
   Periodic checks during backup stop the operation if a remembered drive changes.
   They cannot catch every brief disconnect or nested mount change, or prove filesystem
   contents. Inspect backup results and test restoration.
9. Verify the snapshot and perform a small restore test.

The private local kit contains inventory.json, this guide, and copies of ordinary
shell and Git configuration files when that option is selected and the files exist. It remains under Vaultbox's state directory
in recovery-kits, even if the backup is cancelled. These local files can contain
secrets; files are mode 0600 and kit directories mode 0700. Remote protection comes
from restic encryption, not filesystem permissions. Delete unwanted local kits
only after verifying the remote copy and ensuring no queued job uses them.

Symbolic-link source folders require selecting their actual folder in Backup settings.
Links inside selected folders are preserved as links; their external targets need
separate source selection.

## What is covered

Distribution detection and desktop/app data discovery are separate. An Arch or
Omarchy install can use Firefox, Flatpak and several desktop applications; no
single distribution profile can infer every app's storage or restore requirements.

- Omarchy/Hyprland, KDE and GNOME user configuration is normally under .config.
  GNOME's dconf database is included when it is there; do not overwrite a live
  database. Prefer restoring on the same desktop with compatible versions.
- .local/share can contain themes, app databases, keyrings and locally installed
  launchers. Selecting it can include large app data. Packages in /usr are not
  copied. AppImage files or custom apps elsewhere need their own source selection.
- Firefox uses its whole detected profile root, keeping bookmarks, settings,
  extensions and password-related files together. Standard, Flatpak and Snap
  Firefox locations are detected. Modified profile paths require manual selection.
- Chromium-family data under .config may depend on a desktop keyring. Copying the
  browser directory alone does not guarantee saved-password recovery.
- SSH/GPG directories are optional because they contain private identities. A
  hardware security key's private material cannot be recovered from these files.
- Root-owned settings in /etc, boot configuration, partitions, system services,
  system-wide customizations and OS binaries are not part of this preset.

Package inventories are collected with available pacman, rpm, dpkg-query,
apt-mark and flatpak tools. They record names/versions or explicit package lists,
not binary packages. Missing or failed inventory tools produce warnings.
Inventory commands are read-only. Vaultbox never runs inventory text as a script.

## Recover after reinstalling

Start with **Getting started → Recover after reinstall**. Choose **Connect existing
backup** to enter the original repository address (not to create a new one).
Reauthorize cloud access or restore SSH access separately if needed. Once the
correct backup storage is selected, **Find setup backups** reads its snapshots,
requesting the original backup password when necessary. It does not restore files,
initialize a repository or require history from the old Vaultbox installation.

Vaultbox identifies setup backups by their saved tag and shows **Saved computer
setups found**. Choose the original computer and date. This is a recovery point for
backed-up files and settings, not an OS rollback. Untagged/older/CLI backups remain
under **All backups**. An empty result may mean a different repository is needed;
it is not proof that no backup exists anywhere. The search covers only the connected
repository and any restic environment filters, not every account or folder.

The expandable **What can I recover** guide explains selected files/settings,
app reinstallation, separately held passwords/keys and what this preset excludes.
The backup password cannot be retrieved from a kit that it is needed to decrypt.

1. Install a compatible distribution/desktop, preferably the same family and
   compatible app versions. Reinstall Vaultbox and its required tools.
2. Reconnect to the existing repository using recovery secrets stored elsewhere.
   Do not initialize a new repository over the old one.
3. Open **Backups → More → Recover computer setup**, then browse saved backups.
   This opens the **Computer setup** view, showing snapshots with the exact
   `vaultbox-computer-recovery` tag. Load or refresh the list, then choose the original
   computer and date. **All backups** includes ordinary and CLI-created snapshots.
   The tag describes purpose, not verified completeness or restore success.
4. Restore the kit and selected folders into a NEW staging directory. Vaultbox
   verifies restored files and rejects existing destination directories.
5. Read inventory.json. Compare the recorded OS, desktop and original_home with
   the new installation. Restic preserves original paths below the staging root.
6. Reinstall apps from trusted current package repositories or Flatpak remotes.
   Review package names individually: versions, dependencies, AUR packages and
   repositories may have changed. Do not paste the inventory into a shell.
7. Close each relevant application. Preserve its newly created settings before
   applying the recovered settings for that component. Do not replace the entire
   live .config directory. Different usernames/home paths and hardware-dependent
   display settings need review. Keep a working terminal/session available.
8. Restore Firefox profiles with Firefox closed. Password recovery requires its
   password database and associated key database together; the Primary Password,
   if configured, is still required. Use Firefox's profile tools for registration.
9. Desktop keyrings may require the original keyring password. Hardware-bound
   credentials, passkeys, cloud sessions and software licenses can need a fresh
   sign-in. Vaultbox does not decrypt or export their contents as plaintext.
10. Start apps one at a time. Check bookmarks, sample files and credential access.
    Confirm a restore test in Vaultbox and review backup plans for the NEW machine.

Staging does not apply settings or install packages. After a successful verified
restore, **Backups → Review and apply recovered setup** opens a separate review.
A verified restore proves file recovery, not complete desktop compatibility.

## References

- [Freedesktop: desktop folder locations](https://wiki.freedesktop.org/Software/xdg-user-dirs/)

- [Mozilla: Firefox profile data](https://support.mozilla.org/en-US/kb/profiles-where-firefox-stores-user-data)
- [Mozilla: important profile files](https://support.mozilla.org/en-US/kb/about-your-important-data-and-their-files)
- [GNOME Keyring security FAQ](https://wiki.gnome.org/Projects/GnomeKeyring/SecurityFAQ)

Actual cross-distribution desktop restoration still requires acceptance testing.

## Keeping the recovery inventory current

In **Protect this computer**, prepare and review the recovery kit, then choose
**Create recurring computer backup plan…**. Review the sources, interval and
exclusions in the plan editor. New plans start with automatic backups disabled;
explicitly enable the schedule and save when ready. **Run now** also creates a
fresh inventory without enabling the schedule.

Each run collects the current package inventory, OS information and selected
shell files into a new private kit, then backs it up with the selected folders.
Snapshots carry both the plan tag and the computer-recovery tag, so they appear
in computer recovery and plan history. Kits remain locally for inspection and
can contain sensitive settings. They are not automatically removed.

The plan preserves its reviewed exclusion text and extra exclusion patterns.
Changed provider exclusions block the run; review the current file in the plan
editor and save before retrying. Reviewed rules are copied into a private
per-run file so an edit during backup cannot silently change that run's rules.
Off-thread preflight shows **Needs attention** for missing selected folders or
changed exclusions and holds the scheduled run without advancing its due time.
Previously selected missing folders are not silently removed. Remembered source
drives are checked before preparing the new kit; reconnect the intended drive
rather than recapturing a different filesystem as the expected source.

Applications are not closed automatically for scheduled runs. Schedule a quiet
time, use application-specific exports where needed, and test recovery. Existing
plans do not automatically add newly discovered folders or applications outside
selected directories: review your selection after changing locations.

Creating an ordinary folder plan directly from a tagged setup snapshot remains
disabled because that would reuse its old kit. Use the guide's recurring-plan
option instead. Scheduling still requires Vaultbox to be running; independent
headless scheduling is not implemented yet.

## Conflicts when applying recovered settings

Restoring a snapshot and applying settings are different steps. Vaultbox restores
into a new directory, refuses an existing destination and verifies restored data.
Applying to your current home is a separate, explicit action.

Before applying a component, check:

- **Current changes:** preserve the current app configuration first. Replacing it
  with an older version can discard newer preferences, bookmarks or account changes.
- **Compatibility:** compare distribution, desktop and app versions. Newer databases
  may not work with older apps; configuration formats can change.
- **Paths and hardware:** review usernames, absolute paths, monitor names, GPU/display
  settings and mount locations. Avoid replacing all desktop settings at once.
- **Active applications:** close the app before changing its files. Running apps
  may overwrite restored settings or leave databases inconsistent.
- **Credentials and synchronization:** old keyring passwords may still be required;
  cloud sync can overwrite local changes or propagate them elsewhere. Review the
  application's own recovery/sync process before reconnecting it.

### Review and apply

After a successful verified restore, open **Review and apply recovered setup** in
Backups. Restore the kit and source folders together. Vaultbox finds the kit's
inventory and proposes individual components. It maps conventional configuration
and data roots to current XDG locations inside your home, and uses available
user-directory mappings for personal folders. Review every destination: custom old
XDG roots, renamed paths and external disks may need manual recovery.

1. Choose a component and compare it with your current files. Comparison runs in
   the background. Missing files are selected; existing files are kept unless you
   explicitly select replacements. Identical contents need no replacement.
2. Review compatibility, close affected apps and pause synchronization. Confirm
   both acknowledgments, then **Apply selected files**. Progress identifies the
   checking, copy preparation and application phases.
3. Before any live file changes, Vaultbox saves durable private copies of both
   selected recovered files and files being replaced, plus an undo receipt under
   `~/.local/state/vaultbox/recovery-undo/`. Recovered files get owner-only permissions.
4. In **Activity**, expand the apply operation and choose **Review undo recovery**.
   Undo restores previous contents or removes newly added files, but refuses if
   those files have changed since recovery. Preserve later edits separately first.

Writes are atomic per file, not across an entire component. Cancellation or power
loss can leave a partial application; jobs become interrupted and are never
replayed automatically. Durable receipts support reviewed undo after restart.
An interruption during copy preparation, before a receipt exists, has not applied
live files. Undo copies and empty directories are retained; package installation
and subsequent application changes are not undone. Keep sufficient disk space
for staging, incoming copies and originals. Private undo files are plaintext
protected by filesystem permissions, not protection against a compromised account.

The assistant handles regular files inside the current home, skips symbolic links
and special files, and refuses destination symlinks and Vaultbox's own state.
Components are limited to 20,000 entries; split larger restores. It does not merge
configuration databases, migrate schemas, restore ownership/ACLs/xattrs, or roll
back the operating system. A file comparison cannot prove desktop compatibility.

### Firefox and app reinstallation

Firefox profiles are proposed as new `~/.mozilla/firefox/vaultbox-recovered-*`
folders. The current default profile remains unchanged. Close Firefox before
applying. From the completed Activity operation, review **Open recovered Firefox
offline** to launch native Firefox with the separate profile and offline option.
No downgrade bypass is used. Firefox may reject incompatible profiles; saved
passwords can still need the original Primary Password. Opening a profile changes
files and can prevent a later undo. Check the contents before enabling sync.

The **Reinstall apps** tab offers individual compatible system packages through
`xdg-terminal-exec` and the system package manager (`pacman`, `apt-get` or `dnf`).
The package manager handles administrator authentication and confirmation;
Vaultbox never executes inventory text as shell code. Current repositories and
versions are used. Opening the installer is recorded as a launch request, not
proof that installation succeeded. AUR/foreign packages, Flatpak and different
Linux distributions remain manual checklists. Package changes have no file undo.

## Full and incremental backups

Each successful run creates a restic snapshot of the included files and metadata.
Unchanged data is reused; only additional data needs storing. Choose a saved date
to restore, without manually assembling a full-plus-incremental chain. Keep the
repository intact: individual snapshots are not standalone archive files.
Exclusions and unreadable or changing source files still affect what is recoverable.

See [restic's backup documentation](https://restic.readthedocs.io/en/stable/040_backup.html).

## Rehearse and manage recovery copies

Use **Backups → Check my backup** to test repository access and
restore/verify one selected small file without applying settings. The result and
user content confirmation are separate and tied to the specific snapshot. This
is not a full computer recovery acceptance test.

**Backups → More → Manage recovery copies** reads durable local receipts, shows
disk usage and offers reviewed undo or explicit irreversible cleanup. Current
files and remote backups are never deleted by undo-copy cleanup. See the
[User guide](USER_GUIDE.md#guided-recovery-rehearsal) for checks, limits and handling
interrupted cleanup.

## Keep recovery essentials separately

Open **Backups → Recovery essentials…** to preview and export a recovery sheet,
a printable `PRINT.html`, and a machine-readable `recovery.json`. Choose a folder
on separate storage and keep your original backup password and storage-access
credentials separately. Open `PRINT.html` in a browser to print or save as PDF.

This export contains instructions and reviewed storage locations, not your backed-up
files or a copy of your computer setup. It never reads password files, SSH keys,
rclone configuration or the desktop keyring. Connection URLs that could contain
credentials are omitted; record a credential-free location separately when prompted.
The export is a new private folder and never replaces an existing bundle. Test a
small restore before relying on any recovery instructions.
