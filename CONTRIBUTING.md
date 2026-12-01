# Contributing

[Back to README](README.md)

Use the checked-in Cargo lockfile. Keep native UI work in Rust and use existing
vector-drawn controls or verified assets; do not use font-dependent symbol glyphs
for interface icons. Heavy operations must remain off the UI thread.

## Checks

```sh
cargo fmt --check
cargo clippy --locked --all-targets -- -D warnings
cargo test --locked
python3 -m unittest discover -s tests -p 'test_install.py'
python3 -m unittest discover -s tests -p 'test_build_identity.py'
```

Tests invoke real command-line tools, including rclone, restic, SSH tooling and
`gio` and `dbus-run-session` (D-Bus daemon tools). The tray responsiveness test
starts a private bus and delays only its fixture tray; it does not contact your
desktop bus. Install the workflow prerequisites before running them. Core checks can be
run offline once dependencies are cached. Do not point fixtures at real accounts.

The complete suite includes ignored local integrations:

```sh
cargo test --locked -- --include-ignored
```

Run this in a disposable/local test environment with Unix socket access and a
running user systemd manager (`XDG_RUNTIME_DIR` required). The managed-mount test
creates and removes a uniquely named runtime unit; it never starts or enables it.
Other tests create temporary local rclone/restic data. Review the ignored test
annotations before running under containers, CI or restricted sandboxes.

The GUI workflow test `slow_periodic_provider_checks_do_not_block_ui_or_overlap`
holds an rclone quota response open while drawing and polling the real GUI. It
checks that overdue refreshes do not start overlapping probes and that the result
is delivered after the provider is released. All tool calls use isolated fixtures.

## Hidden-workspace responsiveness

Inside a Hyprland Wayland session, run the native rendering regression separately:

```sh
cargo test --release --locked --bin vaultbox --no-run
timeout -k 2s 15s cargo test --release --locked --bin vaultbox \
  native::tests::hidden_workspace_keeps_event_loop_responsive -- --ignored --exact
```

Compile first so the timeout measures the test, not compilation. This creates a
brief test window, moves only that process's window to a hidden special workspace,
and checks that background event-loop polling continues. It opens no real storage
configuration or jobs. A timeout is a failure: the old blocking buffer swap stalled
here until the window became visible again. This test requires `hyprctl`; it is
intentionally ignored on headless CI.

## Interruption and restart checks

`cargo test --locked --test worker_cli` exercises isolated worker processes,
termination, abrupt restart and non-replay of interrupted backups.
`cargo test --locked --bin vaultbox provider_tests::webdav_ -- --ignored` runs
real loopback transfers, server loss, cancellation and fresh-destination recovery.
Both are included in the CI workflow. Fixtures never use personal cloud accounts.

## Provider protocol checks

Run `cargo test --locked --bin vaultbox provider_tests -- --ignored` with local TCP
sockets allowed, rclone and ssh-keygen installed. These use isolated loopback SFTP
and WebDAV servers, generated fixture credentials and the actual operation executor.
The SFTP and connector-catalog checks require rclone with `host_keys` and all
advertised backends; WebDAV also runs in CI. See the
[provider support matrix](docs/PROVIDER_SUPPORT.md) for scope and real-account acceptance.

## Repository hygiene

Credentials and personal configurations belong outside this repository. Do not
commit rclone configuration, SSH keys, restic passwords, job/history files, backup
data, logs, working screenshots, plans, research or session notes. Keep working
material outside the repository. The approved demo images in `docs/images/` use
fictional data and are the exception. `.gitignore` excludes common private and generated files;
review `git diff --cached` before committing as well.

## Review expectations

Explain the user-visible problem, resulting behavior and meaningful validation.
Preserve existing storage, credentials and custom service files. Test failure and
interruption paths for operations that can modify data. Native visual checks should
cover relevant appearance modes and constrained layouts, in addition to unit tests.

Commits use the contributor's git identity and a sign-off:

```sh
git commit -s
```

Do not add automated co-author trailers or generated-by footers. The sign-off must
be made by someone entitled to submit the change; it is not a substitute for review.

## GUI workflow regression tests

```sh
cargo test --locked --offline --bin vaultbox gui::workflow_tests
```

These tests render the real `Gui::draw` implementation and send pointer and keyboard
input to visible controls. They cover the top-level backup button, folder review,
empty selection, review/password cancellation, password entry, live progress,
completion details, loading saved snapshots and actionable partial-backup errors.
They run at desktop and smaller window sizes and scroll to controls as needed.
Assertions include durable job states and exclusion of the fixture password from
command arguments and persisted records.

Each scenario starts a separate child process with a temporary HOME, configuration,
state directory and a PATH containing only fixture tools. The restic fixture emits
controlled protocol responses and rejects unsupported commands; it never delegates
to a real provider or system wallet. No GPU or display server is needed. The tests
run as a named CI step.

These are GUI workflow integration tests, not proof of native Wayland rendering,
portal behavior, real provider authorization or recovery of real backup data.
Keep the existing real-tool protocol and restore tests as complementary checks,
and visually verify changes to layout or desktop integration. Test fixtures and
source belong in the repository; captures and debug artifacts stay outside it.

## Project website

The GitHub Pages website lives in `website/`. Build it without npm dependencies:

```sh
python3 bin/build-website.py /tmp/vaultbox-site
python3 -m http.server 8765 --bind 127.0.0.1 --directory /tmp/vaultbox-site
```

The build copies approved demo screenshots and provider artwork and takes the
one-line installation command from README. Keep the displayed preview version
and release links in `website/index.html` aligned with the downloadable package.
The Website workflow publishes relevant changes on main to GitHub Pages. Only
the generated static directory is uploaded; configuration, job state and repository
internals are excluded. No visitor analytics or third-party scripts are included.

## Private project statistics (maintainers)

`bin/collect-project-metrics.py` archives GitHub repository traffic and release
asset download counts. This is an owner-operated tool, not app telemetry, and is
not included in the application installers. It uses the existing authenticated
`gh` CLI; the account must have access to repository traffic. It never exports the
GitHub token into its data files or prints API response bodies on failure.

```sh
python3 bin/collect-project-metrics.py --directory /absolute/private/metrics-directory
```

The directory must be owned by the current user, mode 0700, and not a symlink.
`history.json` and the offline `index.html` report are mode 0600. Keep them outside
repositories and public websites. Schedule the command daily in your user session
with a persistent systemd timer if desired; credentials must remain accessible.
A user timer does not collect while the computer is off or guarantee collection
after logout. Run it manually to check authentication after changing your wallet.

GitHub only exposes the latest 14 days of traffic, so longer collection outages
can leave unrecoverable gaps. Overlapping daily observations are updated rather
than added. Daily unique visitors are not summed into monthly unique people.
Release counts are cumulative downloads, including automation and repeat downloads,
not unique installations. Referrers are GitHub's latest rolling-window aggregates.
The tool retains daily observations locally and only generates an offline report;
it does not measure website visits, install tracking pixels, or contact storage
providers. Website analytics requires a separately configured service.
