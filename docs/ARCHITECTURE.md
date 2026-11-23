# Architecture

[Back to README](../README.md)

Vaultbox is a Rust binary with a small shared library. Its UI uses egui and a
persistent winit/glutin event loop. Storage engines remain external executables;
Vaultbox does not implement its own encryption or backup format.

| Area | Modules | Responsibility |
| --- | --- | --- |
| Native UI | `native.rs`, `gui.rs`, `theme.rs` | Window lifecycle, navigation, settings, appearance and legacy worker actions |
| Jobs and files | `workbench.rs`, `jobs.rs`, `operations.rs` | Reviewed task queue, progress, file browsing, restores, integrity and analysis |
| Processes | `process.rs` | Process groups, bounded output, cancellation, timeouts and prompted-password redaction |
| Providers | `catalog.rs`, `onboarding.rs`, `account.rs` | Profiles, private staged rclone setup and supported token renewal |
| Encryption | `provision.rs`, `security.rs` | New crypt/restic workflows, recovery acknowledgment and configuration checks |
| Backups | `plans.rs`, `retention.rs` | Saved schedules, stable plan tags and exact-ID retention decisions |
| Mounts | `mount_setup.rs`, `mount_monitor.rs`, `service_status.rs` | Generated user units, reviewed cache edits, VFS monitoring and service status |
| Desktop | `background.rs`, `startup.rs`, `file_picker.rs`, `file_manager.rs` | Tray/control socket, login startup, portals and file-manager launch |
| Supporting data | `history.rs`, `capacity.rs`, `tool_checks.rs` | Action history, exact byte counters and executable checks |

## Execution and persistence

The native event loop remains alive with no window when background mode is enabled.
Storage work runs off the UI thread. The shared queue serializes tasks; legacy mount
and rewrite/prune actions use a separate worker and are prevented from overlapping
queued jobs. Closing a window is distinct from quitting the process.

A private journal records queued/running/completed tasks. Startup converts unfinished
records to Interrupted instead of replaying them. A job-start journal save must
succeed before its worker starts. Password prompts are not serialized into jobs.

The catalog, plans and journal are private local files. Atomic replacement and
conflict checks protect applicable writes; history uses a bounded file lock. These
are local consistency safeguards, not transactions against arbitrary external editors
or distributed storage clients.

## Storage locations

| Data | Default location |
| --- | --- |
| Legacy profile | `~/.config/vaultbox/config.toml` |
| GUI catalog/settings | Sibling `config.app.toml` |
| Jobs, plans, Activity | `$XDG_STATE_HOME/vaultbox/` or `~/.local/state/vaultbox/` |
| Generated password/exclusion files | Under `~/.config/vaultbox/` for new workflows |
| Account credentials | rclone configuration, outside the Vaultbox catalog |
| SSH private keys/trust | Existing OpenSSH/rclone configuration |
| Control/monitor sockets | Private user runtime directory |
| Generated mount units | `$XDG_CONFIG_HOME/systemd/user/` or `~/.config/systemd/user/` |

The exact state and profile selection follows `--config`, XDG paths and HOME as
described in the user guide. Generated user units require the user manager to load
that configuration directory. Independently managed rclone services survive Vaultbox exit.

## Safety boundaries

Use explicit argv rather than interpolated shell commands. New provisioning refuses
existing destinations. File operations apply no-overwrite guards; restores use
immutable snapshot IDs and `--verify --overwrite never`. Retention recalculates the
reviewed decision and deletes only the full IDs confirmed by the user.

Provider configuration and remote data are distinct. Removing a profile does not
revoke cloud credentials, delete storage or remove service files. Quota, logical file
size and restic statistics are separate measurements and are labeled accordingly.
