# Vaultbox

[**Visit the Vaultbox website**](https://davidkodar.github.io/vaultbox/) · [First backup walkthrough](https://davidkodar.github.io/vaultbox/#walkthrough) · [Downloads](https://github.com/davidkodar/vaultbox/releases) · [Open in OmaStore](omastore://davidkodar/vaultbox) · [User guide](docs/USER_GUIDE.md)

A native Rust desktop app for managing cloud storage, encrypted live drives, and
versioned cloud, local and USB backups on Linux. Vaultbox uses **rclone** for provider connections and
file operations, **rclone crypt** for encrypted live files, and **restic** for backups.

It runs on Wayland and X11, follows Omarchy colors or the desktop's light/dark
preference, and uses your chosen file manager, including Strata.

## One-line install

<!-- published-release:start -->
**Arch Linux, Omarchy and CachyOS · x86_64**

Copy this line into your terminal to install the **0.3.5 preview**:

```sh
(vaultbox_tmp=$(mktemp -d) && trap 'rm -rf "$vaultbox_tmp"' EXIT && cd "$vaultbox_tmp" && curl -fLO https://github.com/davidkodar/vaultbox/releases/download/v0.3.5/vaultbox-0.3.5-1-x86_64.pkg.tar.zst && echo '6e3efd4b0f4d41d42c15286148268439a5bf63e6f7e80c58d879a142519a22aa  vaultbox-0.3.5-1-x86_64.pkg.tar.zst' | sha256sum -c - && sudo pacman -U ./vaultbox-0.3.5-1-x86_64.pkg.tar.zst)
```

The download is checksum-verified before installation. Pacman shows the package
and required dependencies for confirmation. Then open **Vaultbox** from your app launcher.

[Download the preview](https://github.com/davidkodar/vaultbox/releases/tag/v0.3.5) ·
[Other Linux distributions / build from source](docs/INSTALLATION.md#build-and-install-for-your-user) ·
[Moving from a user-level installation](docs/INSTALLATION.md#arch-linux-omarchy-and-cachyos)
<!-- published-release:end -->

**Flatpak preview · Linux x86_64:** [Install from our signed repository](docs/FLATPAK.md#install-and-update).
Includes rclone and restic; supports cloud files and folder backups/restores.
Host drive mounts and computer-settings recovery use the native package.

**Native installation requires:** rclone 1.76.0 or newer. If your
distribution has not packaged it yet, see the [Arch installation guide](docs/INSTALLATION.md#arch-linux-omarchy-and-cachyos).

## Highlights

- **Cloud, local and USB storage:** manage connected accounts and keep encrypted
  backups on an already-mounted drive. [Local-drive guide](docs/USER_GUIDE.md#local-and-usb-backup-drives).
- **NAS backups:** use Linux-mounted NFS or SMB shares, with destination checks
  and a waiting state when the share is unavailable. [NAS guide](docs/USER_GUIDE.md#nas-and-network-backup-shares).
- **Computer recovery:** save settings and app inventories, test a restore, and
  export a recovery checklist without copying credentials. Keep it outside the computer you protect.
- **Laptop-friendly plans:** optional AC-power and unmetered-network checks,
  explicit Run anyway, and per-plan upload/download limits.
- **Reviewed updates:** explicit release checks and checksum-verified Arch downloads,
  with guidance for other installation methods.
- **Private support reports:** review software versions and aggregate status counts
  before sharing; personal paths, accounts, raw logs and secrets are excluded.

## Screenshots

Actual Vaultbox interface with fictional demo data and simulated offline provider
responses. No real cloud accounts are connected in these screenshots.

**Storage overview** — capacity, mounted drives, backup plans and recent activity.

[![Vaultbox — storage overview](docs/images/01-overview.png)](docs/images/01-overview.png)

Click any screenshot to view it at full size.

<table>
  <tr>
    <td width="33%" align="center">
      <a href="docs/images/02-files.png"><img src="docs/images/02-files.png" width="280" alt="Vaultbox — files"></a><br>
      <strong>Files</strong>
    </td>
    <td width="33%" align="center">
      <a href="docs/images/03-backups.png"><img src="docs/images/03-backups.png" width="280" alt="Vaultbox — backups"></a><br>
      <strong>Backups</strong>
    </td>
    <td width="33%" align="center">
      <a href="docs/images/04-activity.png"><img src="docs/images/04-activity.png" width="280" alt="Vaultbox — activity"></a><br>
      <strong>Activity</strong>
    </td>
  </tr>
  <tr>
    <td width="33%" align="center">
      <a href="docs/images/05-connect.png"><img src="docs/images/05-connect.png" width="280" alt="Vaultbox — connect your storage"></a><br>
      <strong>Connect your storage</strong>
    </td>
    <td width="33%" align="center">
      <a href="docs/images/06-credentials.png"><img src="docs/images/06-credentials.png" width="280" alt="Vaultbox — credential protection"></a><br>
      <strong>Credential protection</strong>
    </td>
    <td></td>
  </tr>
</table>

## Common workflows

| I want to… | Where to start |
| --- | --- |
| Back up to a local or USB drive | **Add storage → Local or USB drive…** |
| Back up to an already-mounted NAS share | **Add storage → NAS or network storage…** |
| Connect another storage account | **Add storage** → guided provider setup |
| Continue an ordinary existing backup | **Backups → Saved backups → Create plan from this backup** |
| Save this computer's settings and app inventory | **Backups → More → Protect this computer** |
| Recover after reinstalling Linux | **Getting started → Recover after reinstall** |
| Apply staged settings with reviewed replacements | **Backups → Review and apply recovered setup**, after a verified restore |
| Test a small restore | **Backups → Check my backup** |
| Undo applied settings or remove preserved copies | **Backups → More → Manage recovery copies** |

## First use

The Getting started guide opens on a normal launch until you dismiss it. Choose
cloud files, backups, an existing setup, computer protection, or recovery after
reinstalling; each path links to the relevant tools.
You can skip it and reopen it from the sidebar whenever you need it. The guide
does not mark a connection or backup as verified just because you opened a page.

For a local or USB destination, follow the [local-drive guide](docs/USER_GUIDE.md#local-and-usb-backup-drives)
and then select backup folders. No cloud account is needed. For a cloud connection:

1. Use **Add storage** and choose your provider. Before the first sign-in,
   **Set up protection** guides you through protecting locally saved connection
   credentials without losing your selected provider.
2. Save the new recovery passphrase in a separate password manager. Remembering
   the unlock key in your desktop keyring is recommended, so an available wallet
   can unlock future sessions. Continue to provider sign-in afterward. Existing
   profiles can be managed separately; default settings do not create accounts
   or initialize remote storage.
3. Check **Connection & security** and resolve missing tools or credentials.
4. Use **Files** for the connected remote. Create a separate encrypted workflow
   with **Set up encryption**, or configure an existing crypt/restic workflow.
5. Select backup folders and create a plan. Scheduling starts disabled. Unattended
   backups need access to the restic password and, for rclone-backed repositories,
   unlocked cloud credentials. Save encryption/recovery secrets separately.
6. Choose **Backups → Check my backup** to verify a small restored
   file, then open it and record your content check before relying on the backup.

Closing the window asks whether to quit or keep running in the background.
Background jobs require the computer to remain on and your user session active.
Fully quit and reopen Vaultbox after installing an update. Existing independent
mount services are separate: locking cloud credentials or quitting Vaultbox does
not automatically stop those mounts.

## Features

Browse cloud files, keep encrypted backups on cloud or mounted storage, and
recover selected computer settings. Expand a category for the full feature list.

<a id="storage-connections-and-files"></a>
<details>
<summary><strong>Storage connections and files</strong></summary>

- Provider sidebar with separate overview, files, backups, and connection/security views.
- Guided connections for Google Drive, OneDrive, Dropbox, iCloud Drive, Hetzner
  Storage Box, SFTP, Nextcloud/WebDAV, S3-compatible storage, and Backblaze B2.
- Browser authorization for Google, Microsoft, and Dropbox; Google Drive offers
  read-only or file-management access. iCloud uses local rclone authentication
  with an Apple Account password and verification, with consent before setup.
- Google Drive currently uses rclone's shared OAuth client; users do not need to
  register a Google developer project or supply their own client ID.
- Actionable connection errors, guided OAuth reconnection with read-access checks,
  preserved backup plans, and fresh status checks after renewal.
- Connection checks, supported OAuth reconnection, existing-setup import, and
  links to manage provider access. Removing a profile does not revoke cloud access.
- Folder browsing, filtering and sorting, uploads/downloads, new folders,
  move/rename, and recoverable Vaultbox trash on the remote.
- Storage usage with decimal or binary units and explicit unavailable/unknown
  states where a provider cannot report capacity; folder and large-file analysis.
- Existing SSH-key connections with host-key verification and tool/connection diagnostics.

</details>

<a id="backups-and-encrypted-drives"></a>
<details>
<summary><strong>Backups and encrypted drives</strong></summary>

- Progress-aware first-backup guide with reviewed folders and exclusions, a direct
  recovery-check step, and a copyable checklist for recovery after losing a computer.

- Guided local/USB destinations: create an encrypted repository or verify an existing
  one, remember its filesystem identity, and wait when the expected drive is missing.
  No formatting or automatic mounting; cloud credential protection is not required.
- Restic backups of selected folders with live progress, current-file information
  when reported by restic, completion summaries, and editable exclusion patterns.
- Full recovery points with incremental, deduplicated storage: each successful
  restic snapshot can be selected for restore without assembling a backup chain.
- Named backup plans with opt-in interval scheduling while Vaultbox is running,
  network-aware waiting, and optional source-drive identity checks.
- Create a reviewed plan from an ordinary existing snapshot, including CLI-created
  backups. Source folders and scheduling are reviewed rather than silently importing
  external cron jobs or systemd timers.
- **What changed between backups:** compare two snapshots for added, removed, content,
  metadata and type changes. Filter paths and select either version for reviewed
  restore; comparison runs read-only in the background without mounting.
- Filename search across backup snapshots, with literal text matching, version/date
  selection and reviewed restores. Search results remain in memory; no persistent
  filename index is created.
- Backup health showing the last successful run, source folders, schedule blockers
  and plans due or overdue for success, based on retained jobs for the current setup.
- Repository snapshot history, including backups created outside Vaultbox with
  restic, and an in-app snapshot/file browser that does not require a FUSE mount.
- Restores into a new destination with verification, repository integrity checks,
  repository statistics, reviewed retention, and confirmed rewrite/prune maintenance.
- Guided creation of new rclone crypt drives and restic repositories. Connecting
  an ordinary cloud account does not automatically encrypt its files.
- Live-drive service controls, managed mount setup and cache settings, upload/cache
  monitoring, and optional read-only backup mounts. Backup mounts are unmounted
  before exclusive maintenance; other external repository users still need coordination.

### Local and USB backups

Choose **Add storage → Local or USB drive…** to create an encrypted restic backup
on an already-mounted drive or connect an existing repository. Vaultbox remembers
the filesystem identity and waits when the expected drive is unavailable. Local
backups use the same backup plans, snapshot browser and restore tools as remote
backups. See the [local-drive guide](docs/USER_GUIDE.md#local-and-usb-backup-drives).

### NAS backups (new in 0.3.4)

Version 0.3.4 adds **Add storage → NAS or network storage…** for NFS and SMB
shares already mounted by Linux. Create encrypted backups or connect an existing
restic repository, with share-identity checks and a waiting state when the NAS is
unavailable. Linux handles your NAS login; Vaultbox asks for the backup encryption
password. Available in version 0.3.4 and newer.
See the [NAS guide](docs/USER_GUIDE.md#nas-and-network-backup-shares).

</details>

<a id="computer-setup-and-recovery"></a>
<details>
<summary><strong>Computer setup and recovery</strong></summary>

- **Protect this computer:** guided selection of desktop/app settings, application
  data, Firefox profiles and personal files, with optional SSH/GPG keys and Downloads.
  Detects configured XDG locations and localized personal-folder names, and explains
  skipped or unavailable locations.
- A private recovery kit records the OS, desktop, package inventory, selected paths,
  exclusions and recovery instructions. Computer-setup backups check remembered
  source filesystems by default, with an explicit opt-out for unsupported locations.
- **Recurring computer backups:** create a reviewed plan from the recovery guide.
  Each run prepares a fresh package inventory and recovery kit with the saved
  selection and exclusions; changed exclusions require review.
- **Recover after reinstall:** reconnect an existing repository and find tagged
  computer-setup backups without needing the old Vaultbox history. Select the
  original computer and saved date; ordinary and CLI backups remain in All backups.
- Verified restore into a new staging folder, followed by per-component comparison
  and explicit application of selected files. Existing files are kept by default;
  private undo copies are saved before changes, and undo refuses to discard later edits.
- Firefox recovery into a separate profile with a reviewed offline launch. Compatible
  system packages can be reviewed individually and reinstalled through the system
  package manager in a terminal; opening the installer does not prove installation.
- **Check my backup:** check repository access, credentials and local space,
  then restore and verify one regular file up to 100 MiB in a private test folder.
  Your content confirmation is separate. Snapshot-specific results show what passed
  and what was not tested; the latest and latest successful rehearsals are retained.
- **Recovery copies:** discover local undo receipts independently of Activity history,
  inspect status and estimated disk usage, review undo, and explicitly confirm
  irreversible copy cleanup. Interrupted cleanup can be reviewed and continued.

</details>

<a id="credentials-and-recovery"></a>
<details>
<summary><strong>Credentials and recovery</strong></summary>

- **Settings → Credentials** creates a separate encrypted cloud configuration,
  including cloud passwords, tokens and crypt secrets. New guided connections
  to cloud services require this setup; local/USB backup setup does not.
- Authenticated XSalsa20-Poly1305 encryption with Argon2id recovery-passphrase
  derivation; session unlock or optional desktop Secret Service keyring retention.
- Encrypted connection staging and updates; locked credentials hold cloud jobs
  until unlock, without falling back to the old unencrypted configuration.
- Reviewed migration of existing rclone connections, with checks before optional
  removal of the original configuration. Existing CLI tools and mount services
  are not silently rewritten, and earlier credential copies may remain in backups.
- Separate restic password handling: one-operation/session access, optional
  desktop-keyring retention, or an existing private password file.
- Durable job state and interrupted-job review after a crash or power loss.
  Interrupted operations are not automatically replayed or resumed mid-transfer.

</details>

<a id="desktop-experience-and-activity"></a>
<details>
<summary><strong>Desktop experience and activity</strong></summary>

- Native Wayland/X11 GUI with Omarchy colors or system light/dark preference,
  adjustable UI scale from 0.5× to 4×, and window opacity where supported by the
  display/compositor.
- Your default or selected file manager, including Strata; no Nautilus requirement.
- Keyboard search shortcuts, visible keyboard focus, folder-navigation history,
  and centered, scrollable dialogs that fit smaller windows.
- Activity views for running jobs, items needing attention and action history,
  with provider/source/state filters and a distinction between manual and automatic work.
- Background workers for storage operations, job cancellation and error details.
- Plain-language guidance for common connection, authorization, path, permission,
  space and repository-lock errors, with expandable original technical details.
- Paused automatic jobs and jobs missing credentials wait without repeated password
  requests. Missed schedules catch up once instead of queuing every missed interval.
- Close dialog offering background operation or explicit quit, with active-job
  handling, a tray menu, optional notifications and opt-in login startup.
  The Vaultbox icon works with StatusNotifier trays, including Omarchy’s top bar
  and traditional desktop panels, with bundled icon fallbacks and shortcuts to
  Activity, Backups, Settings and schedule pause controls.
- A skippable Getting started guide for cloud files, encrypted backups, existing
  setups, computer protection and recovery after reinstalling, available again from
  the sidebar.
- Settings, provider management, and an About page with credits and repository links.
- Atomic local installation with a previous-executable rollback and a restart-needed
  notice when the installed executable changes; active jobs are not stopped.
- CLI/TUI access, including status reporting and backups through the shared job runtime.
- Optional [headless worker preview](docs/HEADLESS_WORKER.md) for saved local/SFTP
  backup plans using explicit private password files. Graphical-session workers can
  open the full desktop without restarting active jobs; display-less workers have
  live monitoring, pause/resume and safe stop/cancel controls. No service or logout persistence is
  enabled automatically; the normal desktop workflow remains the default.

</details>

## Status and limitations

**Status:** an early desktop application, not a production-proven backup product.
Local workflows have integration and native GUI coverage. Google Drive and OneDrive
have user-confirmed basic operation; full real-account acceptance, Apple sign-in,
physical USB hot-unplug and GNOME/KDE integration still need validation. Provider capabilities depend
on the installed rclone version. SSH-key generation and scheduling after logout or
while the computer is off are not implemented. Tray visibility depends on desktop
StatusNotifier support. Credential encryption protects stored files; it cannot
protect an unlocked computer from malware running as the same user or administrator.
Connection safeguards include HTTPS WebDAV checks, private password-file validation,
rclone security-version diagnostics and scheduled dependency advisory checks.
See [Security](SECURITY.md) for the precise limits and the
[provider support matrix](docs/PROVIDER_SUPPORT.md) for tested workflows and remaining gaps.

## What changed in 0.3.5

Version **0.3.5** improves selected-symlink backup safety, imported SFTP host
verification, background source checks, and durable job-history handling.
Available in the native packages and signed Flatpak preview.
[Read the release notes](https://github.com/davidkodar/vaultbox/releases/tag/v0.3.5).

> **Source builds only — not included in 0.3.5:** optional automatic update checks
> under Settings → Notifications check on startup and every 24 hours while running.
> Off by default; downloads and installation remain explicit.
> Multi-file and folder uploads are also available in source builds: select multiple
> items or drop them into Files, review the destination, then follow individual
> progress and cancellation in Activity. Existing destination names are protected.
> Plans also offer a guided second backup destination, with exclusion review,
> separate credentials and snapshot tags, and scheduling initially paused.
> Files can download private temporary copies for opening supported documents,
> images and text through the desktop portal, with explicit cleanup controls.
> A Ctrl+K command palette searches pages, storage accounts, settings and reviewed
> backup actions. The capacity bar distinguishes reported usage, available space,
> and unclassified space without guessing backup sizes.
> Plans can opt into automatic retention after successful backups, with a reviewed
> policy, protected new snapshot, separate Activity job and optional space reclamation.
> Existing and copied plans leave this off.
> Settings → Background also offers an opt-in user service with per-plan readiness
> checks for supported local/SFTP backups. Its monitor can close without stopping
> the worker; after-logout availability remains unverified. See the
> [worker guide](docs/HEADLESS_WORKER.md) before enabling it.
> Advanced plans can also run explicitly trusted local shell scripts before backup
> and after success, with content-bound local approval, time limits, restricted
> environments and clear failure outcomes. Hooks are off by default and are not
> copied to a second destination.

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

## Data safety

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

Credentials and personal configurations belong outside this repository. Do not
commit rclone configuration, SSH keys, restic passwords, job/history files, backup
data, logs or working screenshots. The approved demo images in `docs/images/` use
fictional data and are the exception. `.gitignore` excludes common private and generated files;
review every staged diff as well.

Mutating operations are reviewed. Existing restore/download destinations are
rejected, interrupted jobs are not replayed automatically, and destructive backup
maintenance requires explicit confirmation. External writers can still race with
operations; Vaultbox cannot provide distributed transactions across providers.

## Build and install

Clone the public source repository:

```sh
git clone https://github.com/davidkodar/vaultbox.git
cd vaultbox
cargo build --release --locked
bin/install
```

You need Rust 1.89 or newer, Linux OpenGL/EGL and desktop
build libraries, plus the runtime tools for your chosen workflows. See the
[installation guide](docs/INSTALLATION.md) for prerequisites, updating and removal.
`bin/install` installs into `~/.local`; it does not require root. Open **Vaultbox**
from your application launcher afterward.

For a checkout whose dependencies are already cached:

```sh
cargo build --release --locked --offline
```

For Arch Linux, Omarchy and CachyOS, see the
[Arch package instructions](docs/INSTALLATION.md#arch-linux-omarchy-and-cachyos).

## Development checks

```sh
cargo fmt --check
cargo clippy --locked --all-targets -- -D warnings
cargo test --locked
```

The full integration suite has additional tool, socket and user-systemd requirements;
read [Contributing](CONTRIBUTING.md) before running ignored tests.

## License

Copyright © 2026 David Bolin. Licensed under the
[GNU General Public License version 3 only (GPL-3.0-only)](LICENSE).
Third-party dependencies and provider artwork retain their own licenses.
See [third-party notices](packaging/licenses/README.md).
