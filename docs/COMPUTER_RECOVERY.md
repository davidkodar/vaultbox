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
   This does not monitor disconnections during a backup, nested mounts within sources,
   or prove the filesystem's contents. Inspect backup results and test restoration.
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

The restore guide does not automatically apply settings or install packages.
A verified restore proves file recovery, not complete desktop compatibility.

## References

- [Freedesktop: desktop folder locations](https://wiki.freedesktop.org/Software/xdg-user-dirs/)

- [Mozilla: Firefox profile data](https://support.mozilla.org/en-US/kb/profiles-where-firefox-stores-user-data)
- [Mozilla: important profile files](https://support.mozilla.org/en-US/kb/about-your-important-data-and-their-files)
- [GNOME Keyring security FAQ](https://wiki.gnome.org/Projects/GnomeKeyring/SecurityFAQ)

Actual cross-distribution desktop restoration still requires acceptance testing.

## Keeping the recovery inventory current

Run **Protect this computer** again when you want a fresh setup backup. Creating a
regular recurring plan from a tagged setup snapshot is disabled: it would reuse
an old package inventory and omit the one-time backup's additional exclusions.
Ordinary folder backup plans remain available separately. Automated refresh of
the recovery inventory is not implemented yet.

## Conflicts when applying recovered settings

Restoring a snapshot and applying settings are different steps. Vaultbox restores
into a new directory, refuses an existing destination and verifies restored data.
It does not overwrite the current desktop as part of recovery.

Before manually applying a component, check:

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

An automated compare/merge/apply flow with undo copies is not implemented. The
current guide does not claim to resolve these conflicts or roll back the OS.

## Full and incremental backups

Each successful run creates a restic snapshot of the included files and metadata.
Unchanged data is reused; only additional data needs storing. Choose a saved date
to restore, without manually assembling a full-plus-incremental chain. Keep the
repository intact: individual snapshots are not standalone archive files.
Exclusions and unreadable or changing source files still affect what is recoverable.

See [restic's backup documentation](https://restic.readthedocs.io/en/stable/040_backup.html).
