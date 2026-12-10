# Self-hosted Flatpak preview

The **0.4.0 Flatpak preview** is available for Linux **x86_64** from Vaultbox's
own signed repository. It includes rclone, restic and the wallet helper.
Version 0.4.0 adds [synced folders](USER_GUIDE.md#synced-folders-since-040);
they sync while Vaultbox is open or in the tray.
Version 0.3.4 adds encrypted backups to Linux-mounted NFS/SMB shares visible
inside the sandbox. Linux manages the NAS login; Vaultbox uses the separate
backup encryption password. See the [NAS guide](USER_GUIDE.md#nas-and-network-backup-shares).
Use the native package for host drive mounts and computer-settings recovery;
those features are disabled in Flatpak. See [permissions and current limits](#permissions-and-current-limits).

## Install and update

Install Flatpak **1.14 or newer** using your distribution's software manager.
Then run:

```sh
flatpak remote-add --user --if-not-exists flathub https://dl.flathub.org/repo/flathub.flatpakrepo
flatpak remote-add --user --if-not-exists vaultbox https://davidkodar.github.io/vaultbox/flatpak/vaultbox.flatpakrepo
flatpak install --user vaultbox io.github.davidkodar.Vaultbox//preview
```

Flathub supplies the Freedesktop runtime dependency; Vaultbox itself comes from
our repository. Review Flatpak's permissions prompt, then open **Vaultbox
(Flatpak preview)** from your launcher, or run:

```sh
flatpak run io.github.davidkodar.Vaultbox
```

Update through your software manager or:

```sh
flatpak update --user io.github.davidkodar.Vaultbox
```

A [downloadable Flatpak bundle](https://github.com/davidkodar/vaultbox/releases/tag/flatpak-v0.4.0-preview.1)
is also available. The repository method is recommended for updates. Keep GPG
verification enabled; the signing fingerprint is listed below.

The native app's accounts and schedules are not automatically imported. Pause
its schedules before configuring the same repositories in Flatpak. Connect an
existing repository to browse and restore it; do not initialise it again.

To uninstall the application without deleting its saved settings:

```sh
flatpak uninstall --user io.github.davidkodar.Vaultbox
```

## Distribution

The remote is `https://davidkodar.github.io/vaultbox/flatpak/`, hosted
beside the website in the existing repository's GitHub Pages deployment.
Vaultbox does not need to be submitted to Flathub. The Freedesktop runtime and
SDK currently come from Flathub; they are dependencies, not a Vaultbox listing.

Source and build configuration belong in Git. Generated OSTree objects, bundles
and signing private keys do not. A reviewed, signed repository archive is stored
as a GitHub Release asset. `packaging/flatpak/published.json` pins its URL and
SHA-256. Every website deployment includes that same archive, so rebuilding the
website cannot accidentally erase the enabled Flatpak remote. A missing or
invalid archive fails deployment rather than dropping an existing remote.

GitHub Pages currently limits the published site to 1 GB and has a soft bandwidth
limit of 100 GB/month. The assembly script imposes an 850 MB repository limit
and a 950 MB total site limit. Do not include SDKs, runtimes or debug extensions
in this repository. Reassess hosting if downloads approach these limits.

## Build a local preview

Install Flatpak, flatpak-builder, Cargo and the Freedesktop 26.08 SDK/runtime,
including `org.freedesktop.Sdk.Extension.rust-stable//26.08`. The initial target
is x86_64. From the source checkout:

```sh
python3 bin/prepare-flatpak.py /tmp/vaultbox-flatpak-source
flatpak-builder --arch=x86_64 --state-dir=/tmp/vaultbox-flatpak-state \
  --repo=/tmp/vaultbox-flatpak-repo /tmp/vaultbox-flatpak-build \
  /tmp/vaultbox-flatpak-source/io.github.davidkodar.Vaultbox.json
flatpak build-bundle /tmp/vaultbox-flatpak-repo /tmp/vaultbox-preview.flatpak \
  io.github.davidkodar.Vaultbox preview \
  --runtime-repo=https://dl.flathub.org/repo/flathub.flatpakrepo
```

The preparation step downloads Cargo.lock dependencies; compilation inside the
sandbox is offline. rclone 1.76.0 and restic 0.19.1 downloads are checksum-pinned.
libsecret 0.21.7 (the wallet helper) is built from checksum-pinned source.
Preparation also downloads a pinned Go toolchain to collect backend licence
notices. Cargo and backend notices and libsecret corresponding source are
installed under `/app/share/doc/vaultbox`. These tools are maintained as
part of the Flatpak; updating host packages does not update bundled tools.

## Permissions and current limits

The preview grants network access for providers, home and common removable-drive
paths for backups/restores, graphics/display access, SSH-agent access, Secret
Service access for the wallet and the StatusNotifier watcher for the tray.
Home access includes sensitive files such as SSH keys and browser profiles. This
is a backup application with broad file access, not a tightly isolated viewer.
There is no unrestricted session bus, system bus or host-command escape grant.

Flatpak gives the app its own XDG configuration/data directories. Existing
native configurations are not automatically migrated. Do not run native and
Flatpak backup schedules against the same repository during preview testing,
and do not sync the same folder from both. Synced folders refuse the native
app's settings, credential and sync folders, and the Flatpak writes the sync
status file to the host's `~/.local/state/vaultbox/` so other apps can read it.

The preview supports in-app cloud-file browsing/transfers, encrypted folder
backups, snapshot inspection, folder restores and schedules while Vaultbox is
running. Closing to the tray keeps it running where the desktop supports a
StatusNotifier tray. Quitting the app or logging out stops this scheduling;
Flatpak does not install a host background service.

Host systemd/FUSE mount management, login startup, package inventory,
app reinstallation and computer-settings recovery are disabled. Use the native
package for Protect this computer and guided computer setup recovery. Existing
computer snapshots can still be browsed and their files restored to a separate
folder. File-manager opening uses the desktop portal, and updates are managed
by Flatpak rather than the native package downloader.

Drive identity checks read `/run/udev` metadata without granting block-device
access. Missing, ambiguous or changed identities block the backup. Some removable
mounts become visible only after restarting the Flatpak; reconnect the drive and
restart before retrying. If a filesystem has no usable UUID, drive protection
cannot be enabled for it. Never remove protection merely to bypass a missing disk.

Settings live under `~/.var/app/io.github.davidkodar.Vaultbox/`. Reconnect accounts
through Add storage and select the existing backup repository; do not initialise
an existing repository again. Re-enter its backup password or save it in the
wallet. Native Vaultbox's encrypted credential store is not automatically copied.
Pause the old installation's schedules before enabling the new ones. Other apps'
private Flatpak directories may require explicit file permissions; selected
inaccessible files must be reviewed rather than assumed backed up.

For diagnostics, `flatpak run io.github.davidkodar.Vaultbox installation-info`
reports the capabilities of the installed build. `drive-identity /absolute/path`
reports the filesystem identity that drive protection will use. Neither command
reads cloud credentials.

## Maintaining signed releases

The permanent release-signing identity is **David Bolin (Vaultbox release signing)**,
with fingerprint `46439A29171F94EAAF57E642D6738559F63FFA5E`, expiring on
2028-11-29. Its public key is in
[`packaging/flatpak/signing-key.asc`](../packaging/flatpak/signing-key.asc).
The packaging helper defaults to that fingerprint and the local keyring at
`~/.local/share/vaultbox-signing`; it rejects a different signing identity.
The private key and its passphrase are not included in this repository or CI.
Renew the expiry before it is reached, retaining the signing identity and
updating the distributed public key. Keep an encrypted offline backup of the
private key and its revocation certificate.

To sign a reviewed repository locally (GnuPG may prompt for the passphrase):

```sh
python3 bin/package-flatpak-repo.py /path/to/repository /path/to/new-output
```

This prepares signed files only; it does not enable or upload public downloads.

1. Verify local backup, snapshot listing, restore and restored-file comparisons
   in a disposable sandbox using synthetic data.
2. Verify cloud OAuth, SFTP host-key checks, wallet unlock, USB reconnect,
   cancellation, offline recovery and background/tray behavior.
3. Adapt unsupported host operations to clear capability-aware UI states;
   verify file-picker and file-manager portals and configuration migration.
4. Include third-party notices and complete desktop/AppStream metadata.
5. Retain an offline recovery copy of the configured signing key and verify local
   release signing. Never commit or print private keys.
6. Sign app commits and the OSTree summary, verify a fresh installation with
   GPG verification enabled, and test an update from an earlier signed build.
   `python3 bin/package-flatpak-repo.py INPUT_REPOSITORY NEW_OUTPUT_DIRECTORY
   --key FULL_SIGNING_FINGERPRINT --keyring DEDICATED_GNUPG_DIRECTORY` signs a
   copy and creates the public descriptor and checksum-pinned archive. It never
   exports the private key or uploads anything. Keep the same signing identity
   across releases; replacing it without a migration breaks update trust.
7. Export the public key into `vaultbox.flatpakrepo` as `GPGKey`; publish this
   descriptor inside the signed repository archive. Set its URL to the intended
   remote above. Never instruct users to disable GPG verification.
8. Upload the reviewed archive to a versioned release and set `published.json`
   to `{"url": "https://github.com/davidkodar/vaultbox/releases/download/<tag>/flatpak-repository.tar.gz", "sha256": "<64 hex characters>"}`.
   The archive must contain `flatpak/config`, `flatpak/summary`,
   `flatpak/summary.sig`, `flatpak/vaultbox.flatpakrepo` and the repository objects.
9. Run the local push gate and website assembly, publish through the shared Pages
   workflow, then verify the public remote before adding installation links.

References: [Flatpak hosting](https://docs.flatpak.org/en/latest/hosting-a-repository.html),
[sandbox permissions](https://docs.flatpak.org/en/latest/sandbox-permissions.html),
[GitHub Pages limits](https://docs.github.com/en/pages/getting-started-with-github-pages/github-pages-limits).

The preview intentionally has broad access to home/media files, networking and the
desktop Secret Service. Treat Vaultbox and its bundled tools as trusted backup
software: this sandbox is not a barrier against a compromised backup application.
These permissions are retained for the documented backup and recovery workflows.
