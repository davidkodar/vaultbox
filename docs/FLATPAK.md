# Self-hosted Flatpak preview

Vaultbox's Flatpak packaging is in development. No public Flatpak remote is
enabled yet. Use the native packages for production backups until the sandbox
acceptance checks below are complete. This does not change the existing Arch,
OmaStore or portable downloads.

## Distribution

The intended remote is `https://davidkodar.github.io/vaultbox/flatpak/`, hosted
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
The keyring helper comes from the matching SDK. These tools are maintained as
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
Flatpak backup schedules against the same repository during preview testing.

Host systemd mount management, FUSE mounts, login startup, host package inventory,
app reinstallation and computer-settings recovery are NOT validated in Flatpak.
The current UI is not yet adapted to disable every unavailable host operation.
That is a blocker for general publication, not a claim of native feature parity.

## Before enabling public downloads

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
