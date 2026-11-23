# Vaultbox

A native Rust desktop app for managing cloud storage, encrypted live drives, and
versioned backups on Linux. Vaultbox uses **rclone** for provider connections and
file operations, **rclone crypt** for encrypted live files, and **restic** for backups.

It runs on Wayland and X11, follows Omarchy colors or the desktop's light/dark
preference, and uses your chosen file manager, including Strata.

## What it does

- Provider sidebar and guided setup for Google Drive, OneDrive, iCloud Drive,
  Hetzner Storage Box, SFTP, Nextcloud/WebDAV, Dropbox, S3-compatible storage, and B2.
- File browsing, upload/download, folders, move/rename, and recoverable app trash.
- Persistent jobs with progress, cancellation, error details, and manual/automatic history.
- Named backup plans, background interval scheduling, reviewed retention, and integrity checks.
- Snapshot browsing and verified restores into a new destination.
- Guided creation of new encrypted drives and backup repositories.
- Mount-service setup, cache settings, quota reporting, and connection diagnostics.
- Close-to-background behavior, a tray menu, and opt-in login startup.

**Status:** early desktop application, not a production-proven backup product.
Local workflows have integration and native GUI coverage. Real Google/Microsoft/Apple
sign-in and GNOME/KDE integration still need validation. Provider capabilities depend
on the installed rclone version. SSH-key generation, system-keyring integration,
and scheduling after logout are not implemented.

## Build and install

This repository is private; clone it with an authorized GitHub account:

```sh
gh repo clone davidkodar/vaultbox
cd vaultbox
cargo build --release --locked
bin/install
```

You need a Rust toolchain supporting edition 2024, Linux OpenGL/EGL and desktop
build libraries, plus the runtime tools for your chosen workflows. See the
[installation guide](docs/INSTALLATION.md) for prerequisites, updating and removal.
`bin/install` installs into `~/.local`; it does not require root. Open **Vaultbox**
from your application launcher afterward.

For a checkout whose dependencies are already cached:

```sh
cargo build --release --offline
```

## First use

1. Open **Manage providers** to connect an account or import an existing setup.
   The initial defaults describe a Hetzner setup; they do not create that account.
2. Check **Connection & security** and resolve missing tools or credentials.
3. Use **Files** for the connected remote. Create a separate encrypted workflow
   with **Set up encryption**, or import your existing crypt/restic configuration.
4. Select backup folders and create a plan. Scheduling starts disabled; unattended
   backups require a configured password file. Save recovery secrets separately.
5. Perform a test restore before relying on a backup.

Closing the window normally keeps jobs and scheduling running. Use **Quit Vaultbox**
to exit. Tray visibility depends on your desktop's StatusNotifier support.

## Documentation

| Guide | Contents |
| --- | --- |
| [Installation](docs/INSTALLATION.md) | Requirements, build, update, launch and uninstall |
| [User guide](docs/USER_GUIDE.md) | Providers, SSH, encryption, backups, restores, jobs, settings and background operation |
| [Troubleshooting](docs/TROUBLESHOOTING.md) | Connection, mount, quota, portal and recovery errors |
| [Architecture](docs/ARCHITECTURE.md) | Modules, storage formats, workers and safety boundaries |
| [Contributing](CONTRIBUTING.md) | Development commands and test requirements |
| [Security](SECURITY.md) | Credentials, reporting vulnerabilities and known limitations |

## Data safety

Credentials and personal configurations belong outside this repository. Do not
commit rclone configuration, SSH keys, restic passwords, job/history files, backup
data, logs or screenshots. `.gitignore` excludes common private and generated files;
review every staged diff as well.

Mutating operations are reviewed. Existing restore/download destinations are
rejected, interrupted jobs are not replayed automatically, and destructive backup
maintenance requires explicit confirmation. External writers can still race with
operations; Vaultbox cannot provide distributed transactions across providers.

## Development checks

```sh
cargo fmt --check
cargo clippy --locked --all-targets -- -D warnings
cargo test --locked
```

The full integration suite has additional tool, socket and user-systemd requirements;
read [Contributing](CONTRIBUTING.md) before running ignored tests.

## License

[MIT](LICENSE).
