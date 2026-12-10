# Installation and updates

[Back to README](../README.md)

## Flatpak preview

For Linux x86_64 with Flatpak 1.14 or newer, use the
[Flatpak installation guide](FLATPAK.md#install-and-update). This package includes
rclone, restic and the wallet helper. It supports cloud files, encrypted folder
backups and restores. Host mounts, login startup and computer-settings recovery
require the native installation described below.

## Native requirements

Vaultbox is a Linux desktop application. Wayland and X11 are supported through
winit/glutin and egui. A working OpenGL/EGL implementation is required; software
rendering has been checked under Xvfb. It is not currently packaged for Windows or macOS.

Build with Rust 1.89 or newer (edition 2024) and the checked-in
`Cargo.lock`. Install a C compiler/linker, pkg-config, and the development libraries
required by the Linux Wayland/X11, keyboard and OpenGL/EGL stack. Package names vary
by distribution; use compiler diagnostics to identify missing development packages.

Install the tools needed for your workflows using your distribution's package manager:

| Tool | Used for |
| --- | --- |
| `rclone` 1.76.0 or newer | Provider configuration, quota, file operations, crypt and live mounts |
| `restic` 0.17.1 or newer | Backup repositories, snapshots, verified restores, retention and checks |
| `ssh` | Existing SSH/SFTP setup and Hetzner capacity checks |
| `mountpoint` | Mount-state inspection |
| `findmnt` (util-linux), with JSON and UUID output | Required for local/USB destination identity; also source-drive protection for plans and computer setup backups |
| `fusermount` (FUSE 2) | Restic snapshot mount cleanup |
| `fusermount3` / FUSE support | Rclone mounts where required by the installed rclone build |
| `systemctl --user` | User mount services; a running user systemd manager is required |
| `xdg-open`, `gio` | Default or explicitly selected graphical file manager |
| `xdg-terminal-exec` | Optional yazi terminal launch |
| `gdbus` / XDG desktop portal | Desktop appearance and native file selection |
| `secret-tool` (libsecret) and a Secret Service wallet | Optional encrypted password retention |
| `notify-send` | Optional completion notifications |

Check **Connection & security** after installation. Tool presence alone does not
prove that a provider, FUSE mount or backup operation works. Use versions that support
the documented rclone/restic commands, including `restic restore --verify --overwrite never`.

## Build and install for your user

```sh
git clone https://github.com/davidkodar/vaultbox.git
cd vaultbox
cargo build --release --locked
bin/install
```

The first build may download dependencies. `bin/install` then rebuilds offline
and uses Python 3 to stage and atomically install these files:

- `~/.local/bin/vaultbox`
- `~/.local/share/applications/vaultbox.desktop`
- `~/.local/share/icons/hicolor/scalable/apps/vaultbox.svg`

Ensure `~/.local/bin` is on your PATH for terminal commands. The installed desktop
entry uses the absolute executable path. No storage account is created by installing.

## Launch and configuration

```sh
vaultbox open
vaultbox open settings
vaultbox open providers
vaultbox status --json
```

Default profile path: `$XDG_CONFIG_HOME/vaultbox/config.toml`, falling back to
`~/.config/vaultbox/config.toml`. The GUI catalog uses the sibling `config.app.toml`.
The initial fallback is a Hetzner template using `hetzner-box`, `hetzner-sftp:` and
`hetzner-vault:`; configure/import your own accounts before using it.

To inspect the template without replacing existing settings:

```sh
vaultbox config-example > /tmp/vaultbox-example.toml
vaultbox --config /tmp/vaultbox-example.toml open
```

Use absolute paths inside TOML; `~` is not expanded. Do not launch a second profile
while another resident instance is running: quit the first instance before changing
`--config`. The resident process owns the queue and control socket.

## Update

Update the checkout and install the new build:

```sh
git pull --ff-only
cargo build --release --locked
bin/install --no-build
```

`bin/install` without arguments also builds offline before installing. `--no-build`
uses the existing release binary. Installation stages files before replacing the
executable atomically, so it does not truncate the executable used by an existing
process. It takes an installation lock to serialize concurrent installers, and
refuses symlinked executable targets. Settings, credentials, jobs, user services
and remote storage are not edited by the installer.

The running application continues using its loaded build. Builds with update
monitoring show **Update installed — restart when ready** after detecting a changed
executable (normally within 15 seconds). The About page also reports the local
installation state. These checks do not contact GitHub or compare release versions.
Installing an identical build preserves the executable identity and rollback copy.

Let active jobs finish, choose **Quit Vaultbox**, then reopen from the launcher.
The notice's **Review quit options** button opens the existing quit/background
choice; it never restarts or cancels work automatically. Keeping the app running
in the background continues using the old build. Earlier builds without this
notice still need to be fully quit and reopened after an update.

### Roll back the executable

When replacing a different existing build, the installer keeps one previous
executable at `~/.local/bin/vaultbox.previous`. To swap it back:

```sh
bin/install --rollback
```

Rollback does not require a rebuild. Fully quit and reopen to use the restored
executable. This swaps executable files only: it does not downgrade configuration,
restore historical settings, or change remote data. An older build may reject a
newer configuration schema; keep the current build and review compatibility before
rolling back. Missing rollback files leave the current executable unchanged.

Use `vaultbox --version` to print the package version, Git revision and source
state. About and **Copy app information** include the same identity. A build from
modified or untracked source is labeled `modified source`; an archive without its
own Git metadata reports `unknown; source archive`. This identifies the source at
build time, not the current checkout, and is not a signature or authenticity check.
No build timestamp, username or local path is included. Restart detection still
compares local executable identity.

## Remove the application

Disable **Start at login** in Settings and quit Vaultbox. Inspect any live-drive
services you created and stop/disable them deliberately if you no longer want them;
removing the application does not remove or stop independently managed rclone mounts.
Remove the three installed application files listed above and, if present,
`~/.local/bin/vaultbox.previous` and `~/.local/bin/.vaultbox-install.lock`.

Configuration, password files, history, plans, caches, user mount units and remote
data remain. Keep recovery secrets and verify backups before removing any of those.


Optional desktop-keyring integration requires `secret-tool` (the libsecret tools
package on your distribution) and an active Secret Service provider, such as
GNOME Keyring or KDE Wallet with Secret Service enabled. Without it, temporary
session unlock and private password files remain available.

## Binary release packages

Generate third-party notices before packaging:

```sh
python3 bin/third-party-licenses.py --target x86_64-unknown-linux-gnu \
  --output target/THIRD_PARTY_LICENSES.txt
```

Maintainers can package a built release without including source checkouts, local
configuration or credentials:

```sh
cargo build --release --locked
python3 bin/package-release.py --version 0.3.4 --arch x86_64
```

Use the exact version reported by `target/release/vaultbox --version`, built from
a clean Git revision. Run packaging on a compatible native runner; an AArch64
executable must be runnable there so its identity can be checked. Packaging checks
the requested version, clean source revision and ELF architecture, records the
binary checksum in `release.json`, and uses an explicit product-file allowlist. Archives have
fixed metadata and deterministic gzip headers; the same inputs produce the same
archive. Each archive has an accompanying SHA256 file. Checksums detect a changed
download; they are not a substitute for trusting the release source.

After downloading a trusted package and checksum into the same directory:

```sh
sha256sum -c vaultbox-VERSION-x86_64-linux.tar.gz.sha256
tar -xzf vaultbox-VERSION-x86_64-linux.tar.gz
cd vaultbox-VERSION-x86_64-linux
./install
```

Replace VERSION with the release version. Installation uses Python 3, requires no
Rust compiler or sudo, and keeps the previous executable for `./install --rollback`.
Runtime tools such as restic/rclone and compatible graphics/system libraries must
still be installed. These are dynamically linked Linux binaries; package creation
on one distribution does not validate every other distribution. A clean build and
cross-distribution smoke testing are required before advertising broad support.
No release is published automatically by the packaging script.

## Optional computer recovery helpers

Reviewed package reinstallation uses `xdg-terminal-exec`, `sudo`, and the matching
system package manager (`pacman`, `apt-get`, or `dnf`). The terminal handles its
normal confirmation and administrator password prompt. Native `firefox` is needed
to open a recovered separate profile through Vaultbox. Staged file recovery and
reviewed file application do not require these optional launch helpers.

## OmaStore

Use the [Open in OmaStore button on our website](https://davidkodar.github.io/vaultbox/#omastore)
to launch your installed store, or search for
**Vaultbox** after refreshing the store catalog. To index it directly:

```sh
omastore index davidkodar/vaultbox
omastore install davidkodar/vaultbox
```

OmaStore installs the verified release for your computer (x86_64, or arm64
(aarch64) from 0.4.0 on) into your home directory and creates
its own launcher. It does not run the archive installer or enable Vaultbox's
optional background worker, backup schedules or storage mounts. Configure those
inside Vaultbox after installation. Keep one installation method active to avoid
conflicting launchers or an older `~/.local/bin/vaultbox` shadowing the store copy.

Runtime tools are still required, including rclone 1.76.0+ and restic. Check
`omastore deps davidkodar/vaultbox` and Vaultbox's tool checks before connecting
storage. See the Arch instructions below if your distribution still ships an older
rclone. The store selects the Vaultbox asset explicitly.

The 0.3.4 release has checksums and GitHub Actions build-provenance attestations
for both its Arch package and portable archive. Verify downloaded artifacts with
`gh attestation verify <artifact> --repo davidkodar/vaultbox`.
ARM builds are not currently provided. GitHub marks 0.3.4 as a regular release
so OmaStore can discover it; Vaultbox's documented early-product limitations
still apply.

## Arch Linux, Omarchy and CachyOS

Vaultbox provides a native pacman package recipe in `packaging/arch/PKGBUILD`.
It builds the tagged source with the locked Rust dependencies and installs
`/usr/bin/vaultbox`, its desktop launcher, icon and license notices. It does not
create accounts, modify user configuration or enable background services.

The Arch package requires **rclone 1.76.0 or newer**. Update Omarchy with
`omarchy update` (other Arch installations use their normal full-system update).
If your repository still supplies an older rclone, the
[0.3.2 release](https://github.com/davidkodar/vaultbox/releases/tag/v0.3.2) includes an
optional `rclone-1.76.0-0.1-x86_64.pkg.tar.zst` bridge package, containing the
unmodified official upstream executable, documentation and MIT license. Download
it from that 0.3.2 release, verify it against its `SHA256SUMS`, then install it with
`sudo pacman -U ./rclone-1.76.0-0.1-x86_64.pkg.tar.zst` before installing Vaultbox.
It uses the normal package name and a lower package revision, so a future official
`1.76.0-1` or newer package replaces it during normal updates. It does not alter
connection configuration or restart existing mounts. Finish pending uploads before
restarting mounts to use the patched executable. Do not install the bridge over a
newer installed rclone.

Build as your normal user with `base-devel` and Git installed:

```sh
git clone https://github.com/davidkodar/vaultbox.git
cd vaultbox/packaging/arch
makepkg -si
```

Or download the `.pkg.tar.zst` for your computer (`x86_64`, or `aarch64` for arm64
from 0.4.0 on; `uname -m` shows which) and `SHA256SUMS` from the
[release page](https://github.com/davidkodar/vaultbox/releases), check the checksum,
then install with pacman:

```sh
sha256sum --check --ignore-missing SHA256SUMS
sudo pacman -U ./vaultbox-0.4.0-1-x86_64.pkg.tar.zst
```

Packages are built and tested natively for x86_64 and, from 0.4.0 on, for arm64
(aarch64), such as Asahi Linux on Apple silicon or Arch Linux ARM. They target
current Arch-based systems; this is not an AUR submission or an official
distribution package. The Flatpak preview is x86_64 only for now.
Pacman installs declared dependencies. Optional wallet, portal, FUSE and notification
tools are described in package metadata. Install the portal backend appropriate
to your desktop. Back up and restore a disposable file before relying on a new setup.

If migrating from `bin/install`, the old `~/.local/bin/vaultbox` and user desktop
entry can shadow the system package. Fully quit Vaultbox, move those old files
out of the launcher/PATH locations, then launch `/usr/bin/vaultbox open`. Keep
your settings and credential directories. Do not use `bin/install` to update a
pacman-managed installation; use a newer package with `pacman -U`.

## Check for a published update

Open **Settings → About → Check published updates**. This explicit action contacts
the Vaultbox project on GitHub; it sends no storage configuration or credentials.
The result compares numbered releases, not individual development commits.

For a pacman-owned Vaultbox installation and a newer matching Arch release, choose
a download folder and **Download and verify package**. Vaultbox verifies SHA256
against the project's published release record and then provides an installation
command for you to review. It does not run pacman, replace the app or stop jobs.
Finish active work before upgrading and restart when convenient. Checksums verify
agreement with the project's record, not independent publisher authenticity.

User-level and unrecognized installations receive installation-specific guidance
instead of an Arch upgrade command. Keep using the user installer for source builds;
follow the documented migration before switching to pacman. Package-revision-only
changes and unreleased development commits remain available through the release
page/source workflow; the in-app check reports newer numbered releases.

### Security checks after upgrading

Run Vaultbox's connection checks after upgrading runtime tools. Older rclone versions
are flagged; connections requiring fixed redirect handling wait for 1.76.0 or newer.
Use your distribution's supported package source. Installing Vaultbox does not update
an already-running rclone mount process: let uploads finish before restarting it.

New Vaultbox mount units include `LimitCORE=0`. Existing units are inspected rather
than silently changed. For an unchanged Vaultbox-generated unit, stop it after uploads
finish and save its reviewed mount settings to add the limit. For a custom service,
add `LimitCORE=0` under `[Service]`, reload the user manager, and restart deliberately.
A reported configured limit is not proof that an already-running process inherited it.

Backup password files must be private (0600), owned by you, regular and not symlinks.
Vaultbox rejects unsafe files and keeps their permissions unchanged. You can instead
enter the password and choose session or desktop-keyring retention.
