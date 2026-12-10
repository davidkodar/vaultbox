# Vaultbox

Back up your files and restore them when you need them, encrypted and
versioned, to your cloud storage, a local disk, USB drive or mounted NAS share.
Vaultbox also keeps chosen folders the same on your computer and your storage,
lets you browse your cloud files, and moves your settings to a new or
reinstalled computer. It is a native Rust desktop app powered by **rclone**, **rclone crypt**
and **restic**, with Wayland/X11 support and your choice of file manager.

[Website](https://davidkodar.github.io/vaultbox/) · [User guide](docs/USER_GUIDE.md)

## One-line install

<!-- published-release:start -->
**Arch Linux, Omarchy and CachyOS · x86_64 and arm64 (aarch64)**

Copy this line into your terminal to install the **0.4.0 preview**:

```sh
(vaultbox_tmp=$(mktemp -d) && trap 'rm -rf "$vaultbox_tmp"' EXIT && cd "$vaultbox_tmp" && arch=$(uname -m) && case $arch in x86_64) sum=7e8088ddc438baf98bb904c560b64fc097e690f39e5ceb814efd8c1c0450d3db;; aarch64) sum=de63cd8b14bcc731cb1ed8ce773ed8d9435e8f2f231f7b044305fcd50e5ce105;; *) echo "No Vaultbox package for $arch"; exit 1;; esac && file=vaultbox-0.4.0-1-$arch.pkg.tar.zst && curl -fLO https://github.com/davidkodar/vaultbox/releases/download/v0.4.0/$file && echo "$sum  $file" | sha256sum -c - && sudo pacman -U ./$file)
```

It picks the package for your computer, checks the download before installing,
and pacman shows the package and required dependencies for confirmation. Then
open **Vaultbox** from your app launcher.

[Installation options and upgrades](docs/INSTALLATION.md)
<!-- published-release:end -->

**Flatpak preview · Linux x86_64:** [Install from our signed repository](docs/FLATPAK.md#install-and-update).
Includes rclone and restic; supports cloud files and folder backups/restores.
Host drive mounts and computer-settings recovery use the native package.

**Native installation requires:** rclone 1.76.0 or newer. If your
distribution has not packaged it yet, see the [Arch installation guide](docs/INSTALLATION.md#arch-linux-omarchy-and-cachyos).

## Screenshots

Actual Vaultbox 0.3.7 interface at 80% UI scale with fictional demo data and simulated offline provider
responses. No real cloud accounts are connected in these screenshots.

**Storage overview** — capacity, mounted drives, backup plans and recent activity.

[![Vaultbox — storage overview](docs/images/01-overview-v0.3.7.png)](docs/images/01-overview-v0.3.7.png)

Click any screenshot to view it at full size.

<table>
  <tr>
    <td width="33%" align="center">
      <a href="docs/images/02-files-v0.3.7.png"><img src="docs/images/02-files-v0.3.7.png" width="280" alt="Vaultbox — files"></a><br>
      <strong>Files</strong>
    </td>
    <td width="33%" align="center">
      <a href="docs/images/03-backups-v0.3.7.png"><img src="docs/images/03-backups-v0.3.7.png" width="280" alt="Vaultbox — backups"></a><br>
      <strong>Backups</strong>
    </td>
    <td width="33%" align="center">
      <a href="docs/images/04-activity-v0.3.7.png"><img src="docs/images/04-activity-v0.3.7.png" width="280" alt="Vaultbox — activity"></a><br>
      <strong>Activity</strong>
    </td>
  </tr>
  <tr>
    <td width="33%" align="center">
      <a href="docs/images/05-connect-v0.3.7.png"><img src="docs/images/05-connect-v0.3.7.png" width="280" alt="Vaultbox — connect your storage"></a><br>
      <strong>Connect your storage</strong>
    </td>
    <td width="33%" align="center">
      <a href="docs/images/06-credentials-v0.3.7.png"><img src="docs/images/06-credentials-v0.3.7.png" width="280" alt="Vaultbox — credential protection"></a><br>
      <strong>Credential protection</strong>
    </td>
    <td width="33%" align="center">
      <a href="docs/images/07-restore-review-v0.3.7.png"><img src="docs/images/07-restore-review-v0.3.7.png" width="280" alt="Vaultbox — restore review"></a><br>
      <strong>Restore review</strong>
    </td>
  </tr>
</table>

<a id="first-use"></a>

## Get started in three steps

1. **Connect your storage.** Choose **Add storage** and follow the guide for your cloud account, mounted drive or NAS share.
2. **Make a small backup.** Select a folder, review exclusions and configure an encrypted repository. Keep its password somewhere safe; scheduling starts off.
3. **Test the way back.** Open **Backups → Check my backup**, restore a file and check its contents before relying on your backups.

Already have backups? Connect the existing repository instead of creating a new
one. The **Getting started** sidebar guide also covers recovery after reinstalling Linux.

[First-backup walkthrough](https://davidkodar.github.io/vaultbox/#walkthrough) · [Detailed setup guide](docs/USER_GUIDE.md)

<a id="features"></a>

## Highlights

- **Your choice of storage:** cloud accounts, local/USB drives and Linux-mounted NFS/SMB shares.
- **Synced folders (new):** keep a folder the same on this computer and your storage, and on your other computers, with a review before anything big and conflict copies instead of lost edits.
- **Everyday file browsing:** multi-file and folder uploads, drag-and-drop, downloads and temporary copies.
- **Encrypted backups:** complete recovery points with incremental, deduplicated storage through restic.
- **Flexible plans:** optional schedules, a guided second destination, reviewed retention and trusted backup scripts.
- **Find and restore:** browse snapshots, search filenames, compare versions and restore into a new folder.
- **Computer recovery:** save settings and app inventories, stage a restore and review changes with local undo copies.
- **Credential protection:** encrypted cloud configuration and optional desktop-wallet access for saved secrets.
- **Clear job status:** live progress, cancellation, action history and guidance when something needs attention.
- **A native Linux desktop:** Omarchy/system colors, UI scaling, tray support and your preferred file manager.
- **Quick navigation:** Ctrl+K command search, guided onboarding and optional release notifications.

See the [User guide](docs/USER_GUIDE.md) for all features and the
[provider matrix](docs/PROVIDER_SUPPORT.md) for supported and tested capabilities.

## Common workflows

| I want to… | Where to start |
| --- | --- |
| Back up to a local or USB drive | **Add storage → Local or USB drive…** |
| Back up to an already-mounted NAS share | **Add storage → NAS or network storage…** |
| Connect another storage account | **Add storage** → guided provider setup |
| Keep a folder the same on my computers | **Synced folders → Add synced folder** |
| Continue an ordinary existing backup | **Backups → Saved backups → Create plan from this backup** |
| Save this computer's settings and app inventory | **Backups → More → Protect this computer** |
| Recover after reinstalling Linux | **Getting started → Recover after reinstall** |
| Apply staged settings with reviewed replacements | **Backups → Review and apply recovered setup**, after a verified restore |
| Test a small restore | **Backups → Check my backup** |
| Undo applied settings or remove preserved copies | **Backups → More → Manage recovery copies** |

<a id="data-safety"></a>

## Before you rely on a backup

- **Backups are not live sync.** A scheduled run captures files at that time; a successful backup is not proof that every file can be restored.
- **Scheduling needs an available worker and destination.** Keep Vaultbox running, including in the background, or deliberately configure the supported native [background service](docs/HEADLESS_WORKER.md). No backups run while the computer is off.
- **Keep recovery secrets separately.** Losing your encryption password can make backups inaccessible. Connecting a cloud account alone does not encrypt its existing files.
- **Recovery is not a whole-system rollback.** Review settings before applying them; active databases may need an application export or a closed app for a consistent copy.

<details>
<summary><strong>More about data safety and interrupted operations</strong></summary>

This is file and settings recovery, not an OS image, automatic configuration/database
migration, or whole-system rollback. Recurring setup plans refresh inventories but
do not close applications or guarantee consistent copies of active databases. A rehearsal verifies its selected file,
not the entire backup. See [Computer recovery](docs/COMPUTER_RECOVERY.md).

Automatic remote backup plans can wait for a network connection and catch up once
after reconnecting. Detection is local; provider reachability is still checked by
the storage tool, and partially completed operations are not replayed automatically.

Backup source preflight reports unavailable folders and unreadable exclusions before
starting restic, with path-specific errors. Saved plans offer opt-in source-drive
protection: remember connected filesystem UUIDs and wait when a drive is missing
or replaced. Protected runs continue checking during backup; detected source loss
stops the job and marks it failed for review. Polling cannot catch every brief
disconnect or nested mount change. All saved plans hold missing selected folders
for attention without silently omitting them or consuming a due run.
Ordinary **Back up now** jobs do not enable source-drive identity protection;
computer-setup backups have their own default-enabled drive checks. In all cases,
connect the expected drives and inspect their contents before recording identities.
Local/USB destinations created through the guide check their destination identity
for both manual and scheduled repository jobs. This is separate from source-drive
protection and does not authenticate a disk against deliberate identity cloning.

Mutating operations are reviewed. Existing restore/download destinations are
rejected, interrupted jobs are not replayed automatically, and destructive backup
maintenance requires explicit confirmation. External writers can still race with
operations; Vaultbox cannot provide distributed transactions across providers.

</details>

## Status and limitations

**Early preview—not yet a production-proven backup product.** Local workflows
have integration, package and native GUI coverage. Google Drive and OneDrive have
user-confirmed basic operation; broader real-account testing, Apple sign-in,
physical USB hot-unplug and GNOME/KDE integration remain validation gaps.

Synced folders are new in 0.4.0 and have been tested with one storage and two
computers; the arm64 package has been tested on Asahi Linux. Provider
capabilities depend on rclone; tray visibility depends on the desktop.
After-logout operation needs the right credentials, mounts and session setup;
it is not enabled automatically. Stored-secret encryption cannot protect an
unlocked computer from malware running as your user or administrator.

[Security and known limits](SECURITY.md) · [Provider validation](docs/PROVIDER_SUPPORT.md)

<a id="what-changed-in-036"></a>

<details>
<summary><strong>What changed in 0.4.0</strong></summary>

Version **0.4.0** adds **Synced folders**: choose a folder, and Vaultbox keeps
it the same on this computer and in your storage, in both directions. Edit on
one computer and the change appears on your others. Vaultbox shows you what
will happen before the first sync, stops and asks before large deletions, and
when the same file was changed in two places it keeps both copies, so nothing
is lost. Overwritten and deleted files are kept for 30 days in a safety folder.
Sync is not a backup: keep your backups running too.

Vaultbox now also runs on **arm64** Linux computers, such as Asahi Linux on
Apple silicon, with the same one-line install. Your backups, plans and settings
stay exactly as they are.

[0.4.0 release notes](https://github.com/davidkodar/vaultbox/releases/tag/v0.4.0) ·
[0.3.8 release notes](https://github.com/davidkodar/vaultbox/releases/tag/v0.3.8).

</details>

## Documentation

The [Flatpak preview guide](docs/FLATPAK.md) covers installation from our signed
repository, updates, sandbox permissions and the differences from native packages.

| Guide | Contents |
| --- | --- |
| [Installation](docs/INSTALLATION.md) | Requirements, build, update, launch and uninstall |
| [User guide](docs/USER_GUIDE.md) | Providers, SSH, encryption, backups, restores, jobs, settings and background operation |
| [Provider support](docs/PROVIDER_SUPPORT.md) | Verified protocols, real-account gaps and repeatable acceptance checks |
| [Troubleshooting](docs/TROUBLESHOOTING.md) | Connection, mount, quota, portal and recovery errors |
| [Headless worker](docs/HEADLESS_WORKER.md) | Optional unattended execution, credentials and lifecycle limits |
| [Architecture](docs/ARCHITECTURE.md) | Modules, storage formats, workers and safety boundaries |
| [Contributing](CONTRIBUTING.md) | Development commands and test requirements |
| [Privacy](docs/PRIVACY.md) | Data flows, local records, credentials and disconnecting accounts |
| [Computer recovery](docs/COMPUTER_RECOVERY.md) | Setup backups, reinstall guidance, reviewed application, undo and limitations |
| [Recovery](docs/RECOVERY.md) | What to preserve and how to test recovery on a replacement computer |
| [Security](SECURITY.md) | Credentials, reporting vulnerabilities and known limitations |

## Build and contribute

For source builds and prerequisites, follow the
[installation guide](docs/INSTALLATION.md#build-and-install-for-your-user).
For development checks, test environments and contribution guidelines, see
[Contributing](CONTRIBUTING.md).

## License

Copyright © 2026 David Bolin. Licensed under the
[GNU General Public License version 3 only (GPL-3.0-only)](LICENSE).
Third-party dependencies and provider artwork retain their own licenses.
See [third-party notices](packaging/licenses/README.md).
