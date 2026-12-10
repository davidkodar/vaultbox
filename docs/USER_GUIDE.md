# Vaultbox user guide

[Back to README](../README.md) · [Installation](INSTALLATION.md) · [Troubleshooting](TROUBLESHOOTING.md)

A native Rust desktop app for encrypted storage and restic backups. The GUI runs
on Wayland or X11 and manages existing SSH/rclone/restic setups. Hetzner Storage
Box is the first live-tested provider.

## Build and run

```sh
cargo build --release --locked
./target/release/vaultbox
bin/install
```

`bin/install` installs the binary, desktop entry and vector icon for the current
user. Open **Vaultbox** from the desktop launcher. No terminal is required.
Requires a recent Rust compiler, OpenGL/EGL, and the tools needed for enabled
workflows: restic, rclone, openssh, mountpoint, fuse2 (`fusermount`), systemctl,
and a file manager. System-default launching uses `xdg-open`; explicit installed
app selections use `gio launch`. Yazi uses `xdg-terminal-exec`. Desktop appearance detection uses
`gdbus` and the XDG appearance portal when available.

## Getting started

The guide opens on normal launch until you choose **Skip guide and open overview**.
You can reopen it using **Getting started** in the sidebar or `vaultbox open getting-started`.
Choose **Browse cloud files**, **Protect my folders**, or **Use an existing setup**.
Each path explains the next steps and opens the existing setup tools; it does not
connect accounts, create repositories, or start backups automatically.

**Protect my folders** highlights the next step from retained evidence for the
selected provider: configure a repository, review the first backup, run **Check my
backup**, then confirm the recovered file. Its recovery checklist can be copied
without including any account configuration or passwords. Keep the completed
checklist and required secrets securely outside this computer.

The backup path includes a restore test. Opening a step is not proof that a
connection works or that a backup is recoverable. Existing external schedules
and services are not adopted by importing a provider.

## Navigation

The left sidebar lists configured storage providers. Selecting one scopes
Overview, Files, Backups and Connection & security to that provider.
Activity, Settings, Getting started and Quit Vaultbox are grouped at the bottom. Manage accounts
from **Connection & security → Manage storage accounts**.

Backups opens on **Saved backups**, with separate tabs for Plans and Backup
settings. Repository maintenance is under **More → Repository maintenance**. Folder selection and exclusion patterns live in Backup
settings. **Back up now…** opens the folder review before you start a backup.

After loading saved backups, use **Find backup** to search their computer name,
date, source folders or snapshot ID. This filters loaded metadata locally and
preserves its displayed order. **Clear backup search** shows all loaded backups.
The **Selected backup** summary remains visible even when a search hides its row;
searching never selects a different backup or changes your restore scope. If a
refresh no longer lists the selected backup, choose an available backup before
restoring.
The restore browser separates **Files to restore** from **Restore destination on
this computer**. Restored paths are recreated inside a new local destination;
review is still required before queuing the restore. Use **Snapshot root** and
folder breadcrumbs to move through a snapshot. Folder rows show **Folder** rather
than a misleading zero-byte size; file sizes follow your selected display units.
**Review selected paths** lets you remove individual paths, including selections
from other folders. This changes only the planned restore. A selected parent
folder still includes its contents even if a separately selected child is removed.

Active backup progress appears above backup health, with preparation, scanning,
processing and finalization states. The health card links directly to restoration
and plans. Password controls are under **Encrypted backups · Password and access**.
The storage overview separates **Live files** from **Saved backups**. Ordinary provider files remain browsable without an optional encrypted vault or local mount. **Set up backups** opens the encrypted repository setup guide; connecting an account alone does not create backups. Workflow cards stack on smaller windows. Capacity identifies whether figures came from the storage server or provider quota, which may include data outside Vaultbox.

Your backup protection presents **Last successful backup**, **Next automatic backup** and **Last verified recovery** as three summaries, stacked on narrow windows. The next-run summary uses the same readiness checks as the scheduler: paused or blocked plans are not presented as upcoming runs. Other plans needing attention remain flagged even when one plan is ready. Expand **Coverage and schedule details** for source folders and individual plan status.

Saved backups distinguishes waiting for a password, queued requests, active loading and unsuccessful requests. Previously loaded recovery points remain visible during refresh. Repository-list errors and backup-folder errors have separate retry actions; retrying a folder preserves your restore selection and targets the original snapshot and path. Empty-repository and empty-folder messages appear only when the latest relevant load has not failed or been cancelled.

File-operation reviews use action-specific buttons: **Upload file**, **Start download**, **Create folder**, **Move or rename** and **Move to trash**. Reviews distinguish local destinations from provider paths. Vaultbox trash is a folder on the provider, so moving an item there does not reclaim capacity.

The restore review shows the new destination first, the selected scope and an example restored path. **Start restore** queues the reviewed restore; progress appears in Activity. The exact snapshot ID is available under **Snapshot identifier**. **Escape** or **Cancel** closes the review without starting work.

Backup plan cards put schedule readiness and the latest result first, with **Run now** and **Edit plan** together. **More** contains retention preview and plan removal. Expand **Source folders and scheduling details** for paths, network status and source-drive protection. New plans start with automatic backups off and a 24-hour interval; review and enable the schedule in Edit plan.

The connection guide shows five stages: Choose, Sign in, Check, Save and Finish. After credentials are saved, **Add storage and open overview** adds the provider to the sidebar. **Close without adding** leaves the saved connection available for later import. The selected service and account name remain visible after the initial choice.

Provider logos appear in the sidebar, account cards and guided setup. Logos are bundled locally and work offline. New service connections remember the selected brand even if the profile is renamed; encrypted workflows inherit the source provider's logo. Existing profiles use a recognized connector or exact service name where available. Generic SFTP, WebDAV and S3 connections are not assigned a vendor logo automatically. In **Account access and connection tools**, choose a logo explicitly for imported or custom-named profiles, or select **Generic storage**. This is display metadata and does not change authentication or encryption. Artwork provenance is recorded in `assets/providers/README.md`.

Manage storage accounts shows each profile's configured file and backup workflows. Routine selection, connection editing and adding encrypted workflows are separate from **Account access and connection tools**, which contains capability checks, reconnection and disconnection. **Configured locations** reveals technical remote and repository paths. A configured profile does not imply a successful live connection check.

Connection & security leads with the latest check summary. During a recheck it displays background progress and labels retained results as previous results. **Backup password and access** expands the credential controls. Empty detail panels explain whether a workflow is optional, not configured, still being checked or missing results.

Activity distinguishes an unused history from a filtered list, a quiet Running view and a Needs attention view with no matching failures. Counts show how many retained records match, and provider-specific views name the provider. **Clear history filters** restores all providers, results and sources; this changes only the view, never stored history. An empty Needs attention view is not a repository integrity check.

Keyboard navigation: **Ctrl+F** focuses and reveals search in Files or loaded Saved backups. **Escape** clears only the focused search; restore selections remain unchanged. Search shortcuts are inactive behind dialogs. Sidebar items show a visible focus outline and scroll into view when reached with the keyboard.

Files keeps previously loaded contents visible while connecting or refreshing and labels them as potentially out of date. Failed, interrupted and cancelled loads are distinct from a confirmed empty folder. **Retry folder** retries the requested location, even when the page still displays an earlier folder.

Files has clickable folder breadcrumbs and **Back / Forward** navigation
(**Alt+Left / Alt+Right**). History changes only after a successful folder load;
failed or cancelled loads leave the current location intact. **Up** opens the
parent folder. Navigation history is kept in memory for up to 100 locations and
resets when switching storage or changing its connection. Refresh preserves the
current search filter; successfully opening a different folder clears it.

In Files, narrow windows keep name and size visible
while hiding the secondary kind/date columns. Select an item to see its size,
modification time and reviewed actions above the listing. In narrow windows, hover
the selection summary for its details. Rename and trash are under **More actions**.
The action area stays
in place as selection changes. **Ctrl+F** focuses the current-folder filename
filter; **Clear search** removes it. Filtering out the selected item also clears
its selection, so hidden files cannot remain actionable. Provider indicators identify running,
waiting or attention states. Their tooltips and accessibility labels include the
status text. In short windows, the complete sidebar scrolls so all navigation
remains reachable.

Status checks run independently in the background. The Files page shows a
loading indicator and Cancel loading while connecting; navigation and appearance
controls remain available. Saving configuration waits for storage jobs to finish.

Activity combines retained jobs (including Running and Needs attention filters)
with the Action history timeline. Both use aligned rows showing operation,
storage, status, manual/automatic source, local time and duration. Expand an
operation using its name or disclosure arrow to inspect full results, copy
diagnostics, or access available recovery actions. Backup totals and live
progress remain visible in the list. Failed jobs use red, interrupted jobs
amber, running jobs blue and completed jobs green; queued/cancelled jobs remain
neutral. Status labels remain visible alongside color. The compact status strip shows current work;
**Details** expands diagnostic output when needed.

Settings groups preferences into General, Appearance, Background and
Notifications, plus **About** for the app version, credits, license and GitHub
links. **About Vaultbox** in the sidebar footer opens the same page. The project
repository is public; source and documentation can be viewed without signing in. Releases and
release notes are linked for manual updates. In builds with automatic update checks,
**Settings → Notifications → Check for Vaultbox updates automatically** is off
by default. Save settings to opt in. It checks GitHub when the app starts and
every 24 hours while it stays running, including in the background. Restarting
the app starts a new check interval. Failures wait until the next interval;
manual checks remain available in About. A newer release for this architecture
shows an indicator with **Review update**. Errors appear in About, without
interrupting storage jobs. Checks send no storage settings or credentials;
GitHub receives the connection's IP address. Nothing is downloaded or installed
automatically. Flatpak uses the software manager's existing update mechanism.
 Appearance includes UI scale presets from **0.5× to 4×**
(0.5×, 0.8×, 1×, 1.25×, 1.6×, 2×, 3×, 4×), plus a percentage slider.
**Ctrl+0** restores the 1× preview if controls become hard to reach. Scaling is
additional to the desktop's display scaling. Background opacity can be adjusted
from 70–100% on transparent window surfaces. Workspace and sidebar backgrounds
become translucent; text, cards and dialogs stay opaque. This is opt-in (100%
by default). Blur and any additional window opacity are controlled by the desktop
compositor; Vaultbox does not edit compositor configuration. Appearance previews immediately; **Save settings** persists
preferences. A fixed bar above Settings shows whether preferences have unsaved changes and keeps **Save settings** and **Discard changes** accessible while scrolling or switching tabs. Saving is disabled until active storage jobs finish; the bar explains when another operation or unsaved exclusion edits block it. Discard restores all saved preferences, including the appearance preview. Startup and the session schedule pause take effect immediately.

| Page | Behavior |
| --- | --- |
| Overview | Exact quota counters, explicit units, last-check timestamp, mount state and recent actions |
| Files | Browse provider folders, upload/download files, create folders, move/rename and recoverably trash items; scan folder sizes; open or control an existing mount |
| Backups | Select folders, run backups, browse snapshots, select paths for a verified restore to a new directory, and check repository structure |
| Activity: jobs | Persistent serial queue for file operations and restores, progress, cancellation, interrupted-job review and trash undo |
| Backup settings: exclusions | Edit/save/discard patterns; separately confirm destructive rewrite/prune |
| Activity: action history | Persistent action timeline filtered by provider, outcome and manual/automatic source |
| Connection & security | Tool checks, SSH configuration, key permissions, rclone crypt and host-verification checks |
| Manage providers | Add, edit, select or remove provider profiles |
| Settings | Appearance, interface scale, capacity units, refresh interval and file manager |

Provider profiles can enable capacity monitoring, encrypted live files, and
restic backups independently. Adding a cloud profile does not require enabling
backups. New accounts can be connected through the guided provider wizard. Live mounts
are configured separately from account authentication. Manage providers also offers
**Set up encryption**: a three-step wizard creates either a new rclone crypt
folder or a restic repository through the connected rclone provider. It requires
recovery-secret confirmation and rejects existing destinations. Backup passwords
can optionally be saved in a private local file for scheduling; live encryption
credentials are stored in rclone configuration using reversible obscuring.
New encryption passwords require at least 16 Unicode characters, with no control
characters or leading/trailing whitespace. Optional backup password files are
written atomically with mode 0600 and never replace an existing file or symlink.
New live workflows can create a mount service from Files → Set up a new mount service.
If storage creation succeeds but adding its profile fails, the completion screen
lets you retry or close and import the existing workflow later. Closing does not
delete the created remote or repository.

Removing a profile only removes its Vaultbox configuration. Remote data, keys,
rclone configuration, mount services and activity records remain intact. Active
profiles cannot be removed. Switching or editing a provider unmounts an owned
backup mount first; an externally owned backup mount blocks a switch. Running
operations cannot be switched to another provider.

## Capacity and appearance

SSH capacity uses `df -k` and converts 1024-byte block counts to exact bytes.
Cloud profiles use `rclone about --json` on the underlying provider remote.
Some providers do not implement quota reporting; missing counters are shown as
**Unavailable**, never zero. Multiple SSH filesystem rows are rejected rather
than guessed. Failed refreshes replace old capacity with an explicit error.

Decimal units are the default: GB = 10^9 bytes and TB = 10^12 bytes. Binary units
are optional: GiB = 2^30 bytes and TiB = 2^40 bytes. Labels use two decimal places,
and hovering a value shows its exact byte count. Reserved space can mean used
plus available differs from total; values are not fabricated to make them sum.

Automatic appearance follows Omarchy's active `colors.toml` palette live,
including symlink changes. On other desktops it uses the XDG portal's light/dark
preference, falling back to the window-system preference and then dark mode.
System-only, Light and Dark overrides are available. This does not copy arbitrary
GTK/Qt widget themes. Fedora, CachyOS and other desktop combinations still need
real-machine validation. The installed app has also been checked on an isolated
X11 server with software rendering: window creation, hide/reopen in the resident
process, and clean shutdown passed. This does not validate GNOME/KDE tray hosts.

## Configuration and credentials

The legacy default profile is read from `$XDG_CONFIG_HOME/vaultbox/config.toml`
(or `~/.config/vaultbox/config.toml`) when present; otherwise the initial Hetzner
profile is built from `$HOME`. GUI settings and profiles are saved to the sibling
`config.app.toml`, using an atomic replacement with mode 0600. Once saved, that
catalog's active profile is also used by CLI operations. The legacy file is not
overwritten. `--config /path/profile.toml` uses `/path/profile.app.toml` as its
separate catalog. Invalid files are reported, never replaced with defaults.

```sh
vaultbox config-example > /tmp/vaultbox-example.toml
vaultbox --config /tmp/vaultbox-example.toml
vaultbox open settings
vaultbox open providers
vaultbox open add-provider
vaultbox open activity
vaultbox status --json
vaultbox backup /absolute/folder
vaultbox tui
vaultbox file-manager
```

Paths must be absolute; `~` is not expanded. For Hetzner keep the remote restic
path relative: `sftp:hetzner-box:backups/restic-repo`. The live vault and backups
are separate encrypted workflows sharing the provider quota.

Importing a profile preserves its existing SSH and rclone configuration. Guided
account setup and encryption provisioning explicitly save new rclone sections;
supported account renewal updates the reviewed OAuth token. For an existing Hetzner
setup, retain port 23, pinned rclone `host_keys`, and an empty
`known_hosts_file` to avoid unsupported keys in rclone's parser. SSH capacity
checks enforce strict host verification. Unlock passphrase-protected SSH keys
with ssh-agent before opening the app. Host fingerprints must be verified with
the provider before accepting them.

Vaultbox checks imported rclone SFTP connections before starting operations,
including connections wrapped by crypt, alias or composite remotes. Configure
verified `host_keys` with an empty `known_hosts_file`, or use a known-hosts file
containing the server's verified key. `known_hosts_file=none` is rejected even
when pinned keys are also present: rclone gives that setting precedence over pins.
Missing or mismatched keys stop the connection; Vaultbox never automatically
accepts a new server key. These checks require the reviewed rclone 1.76.0 or newer
baseline and do not rewrite existing configuration or restart external mounts.

The named connection must contain inspectable verification settings. External
`ssh` commands, automatic `pin_host_key` acceptance, and command-line/global
environment overrides for SFTP trust settings are rejected with guidance.
Per-connection environment settings are checked too. The security screen reports
configuration-policy results; actual server identity is verified when connecting.

The GUI prompts when no usable session, keyring credential, configured password
file or restic environment option is available. Password retention is explicit:
temporary session (the default), desktop keyring, or this operation only.
Restic receives the password via its child environment, never argv. Owned
secret buffers are zeroized after use and the explicit password is redacted from
captured command output. Password-file contents are never read by Vaultbox.
Store password files privately (mode 0600). History does not persist raw command
output, but error details can contain file paths and provider identifiers.

Rclone crypt secrets and the restic password are independent. Back them up in a
separate password manager. SSH credentials alone cannot recover encrypted data.
Never create replacement crypt credentials over an existing vault. The live
drive's local VFS cache can contain plaintext; protect the local disk and let
uploads complete before stopping its mount service.

## Background operation and tray

The normal desktop workflow below remains the default. An optional
[headless worker preview](HEADLESS_WORKER.md) can run saved local/SFTP plans with
explicit private password files. Opening Vaultbox attaches the full desktop to the
same live runtime when the worker started in a graphical session; active backups
continue. Workers without a display retain a limited monitoring window instead.
No service or after-logout behavior is enabled automatically.

By default, closing the window keeps Vaultbox running: scheduled backups,
transfers and the queue retain their process and state. The native Wayland/X11
event loop stays alive without a window. Reopening from the launcher reuses the
resident instance. Closing asks whether to quit or stay in the background; explicit Quit waits
for active work and unmounts owned snapshot browsing before exit.

The StatusNotifier tray menu offers Open, Jobs, Pause scheduled backups, and Quit.
Pause affects future scheduling for this session, not transfers already queued.
A tray host must be enabled in the desktop's bar; GNOME commonly needs a
StatusNotifier/AppIndicator extension. The launcher remains available when the
bar does not display tray items. No desktop/bar configuration is rewritten.

`vaultbox background` starts without a window; `vaultbox open jobs` reopens Jobs,
and `vaultbox pause` / `vaultbox resume` control scheduling in the existing
instance. `vaultbox hide` closes only the window. `vaultbox quit` exits cleanly when idle, or opens a confirmation when there is
active work or unsaved state. Control uses a private user-runtime Unix socket. Settings provides an opt-in login-startup control. It creates a dedicated XDG
autostart entry that starts Vaultbox without a window at the next graphical login.
Disabling writes `Hidden=true` to that owned entry, preventing inherited startup
entries from re-enabling it. Custom or externally modified entries are preserved.
The control takes effect immediately, separately from Save settings. Startup
requires a desktop session that processes XDG autostart; Omarchy's active
`xdg-desktop-autostart.target` was verified. Quitting ends scheduling until the
next launch or login; it does not disable the startup preference.

## Jobs, failures and history

File browsing, transfers, trash and restores use a serialized queue saved with
mode 0600 at `$XDG_STATE_HOME/vaultbox/jobs.json`. Another window cannot own the
same queue. Queued/running work is marked **Interrupted** after a restart and is
never automatically replayed. Failed, cancelled and interrupted jobs explain
how to inspect partial results. Uploads, moves and backup cleanup offer reviewed
read-only result inspections. Download folders and restored output may contain
partial results; rclone may remove an unfinished downloaded file. Use a new
destination for recovery and inspect the original output first. Only read-only jobs offer reviewed retry; changed
provider configurations require starting a fresh operation. A journal error
blocks new jobs rather than silently losing recovery information. Job history
normally retains up to 250 records; older eligible completed records can be
trimmed earlier to keep the journal below 16 MiB. Unfinished work, unresolved
recovery records, retained recovery-test results and the latest operation/result
are protected. Records retain provider, reviewed paths, status, times and error
details, but no prompted passwords. Saved diagnostic text is limited to 32 KiB
per job, keeping its beginning and end with an explicit shortening notice. Task
instructions and recovery metadata are never shortened to fit. If protected
records alone exceed capacity, saving stops with guidance and the existing
journal is preserved. Jobs run while the app is running, including with its window closed.
Diagnostic lines longer than 64 KiB are omitted as a whole so credential
redaction cannot expose fragments across chunk boundaries. Structured command
captures remain intact up to their separate 32 MiB limit.

File actions reject existing destinations before transfers and pass
`--ignore-existing` as an additional overwrite guard. Uploads accept multiple files or folders, with a review before queueing. Each selected
item has its own progress, cancellation and result in Activity. Folders retain their
top-level name and empty subfolders; symbolic links are skipped. Existing names
are rejected rather than overwritten or merged. Choose another destination or
rename the source to resolve a conflict. Failed or cancelled uploads can leave
partial files; inspect the destination before retrying. Folder moves can finish partially when cancelled. Vaultbox
trash is a normal `.vaultbox-trash/<operation-id>/` folder inside the selected
remote and still consumes quota. Successful trash jobs offer a reviewed undo
that rejects an occupied original path. External clients can still modify the
same remote concurrently; these operations are not distributed transactions.

The restore flow selects an immutable snapshot ID and literal file/folder paths,
creates a new local directory, and runs `restic restore --verify --overwrite
never`. No selected paths means the entire snapshot, explicitly shown in the
review. Failed restores keep partial output for inspection. Mount and destructive maintenance actions still use the original worker and Activity view;
they cannot run alongside the new queue. Completed file changes and restores also appear in Activity.

GUI jobs run off the UI thread. Live output is bounded, failures include tool
messages, and unknown mount state is distinct from unmounted. Status commands
have a 20-second timeout. Backup/check/cleanup commands have a 24-hour deadline.
Cancel requests signal the command's process group, wait up to eight seconds,
then terminate it if necessary. Interrupted writes can leave a restic lock;
Vaultbox never removes locks automatically. Restic exit 3 is a failed/incomplete
backup, not a success. The legacy terminal interface remains a simpler wrapper.

Startup configuration errors have a graphical error window. File-manager errors
are shown asynchronously. Settings defaults to the desktop folder association
and discovers installed file managers, including Strata, Dolphin and Nautilus,
from desktop entries. An explicit app selection affects Vaultbox only. Nautilus is launched with `GDK_BACKEND=wayland` and
`GSK_RENDERER=cairo`; an existing Nautilus process can still use its old renderer.
Choose your working system-default file manager or another installed application
in Settings if the GTK protocol error persists.

The latest 500 completed actions are stored privately under
`$XDG_STATE_HOME/vaultbox/history.jsonl` (default `~/.local/state/vaultbox/`).
Records include provider, operation, source, outcome, time, duration and error
summary. Routine status refreshes are not recorded. Automatic-source filtering
distinguishes scheduled plan backups from manual actions. Corrupt
history is reported and preserved. Open-file actions record successful launch;
a later file-manager failure appears separately in the error panel. This is a
local activity timeline, not a tamper-proof audit log or crash-recovery journal.

## Backup plans

The Backups page saves named plans from the selected folders. Each plan adds a
unique restic tag, so its retention preview only considers its own snapshots.
Plans are saved privately in `plans.json` next to the job journal. Run now,
structure checks, full-data checks, and scheduled backups use the shared queue.

Optional interval schedules run while the resident Vaultbox app is running, including with its window closed. They require a
configured restic password file or a validated password saved in the desktop keyring, and create one catch-up job for missed intervals. The desktop wallet must be accessible when a job runs; failures are shown in Jobs.
Pending runs are not duplicated. A provider configuration change suspends use of
old plans; create a reviewed replacement. Plans start with scheduling disabled.
Login startup can be enabled independently in Settings. Desktop notifications can be enabled in Settings; they require notify-send and a notification service, and omit paths and detailed errors.

Retention supports latest/daily/weekly/monthly counts and uses `forget --dry-run`
for a plan-tag-scoped preview. Results appear in Jobs & transfers. Previews never
forget snapshots or prune data. A completed preview with removable snapshots offers
**Review snapshot deletion** in Jobs. Applying it requires typing `REMOVE SNAPSHOTS`.
Vaultbox unmounts backup browsing, recomputes the preview, and rejects changed
snapshot decisions. It forgets only the full IDs reviewed, then prunes unreferenced
repository data. A failed forget prevents prune; a failed prune reports that
snapshot removal already happened. Interrupted deletion is never automatically retried.

### Optional automatic retention (since 0.3.6)

Automatic retention is **off by default**, including for existing plans and plans
copied to a second destination. In **Edit plan → Automatic retention after
successful backups**, generate a preview for the keep policy, inspect the counts
and snapshot IDs, then type `ENABLE AUTOMATIC RETENTION`, choose **Authorize this
policy**, and **Save plan**. The matching preview must be less than 15 minutes
old. Saving authorizes future policy decisions; it does not delete anything now.
Changing the keep policy clears authorization and requires another preview.

Each successful Vaultbox backup for that plan can queue a separate **Automatic
retention** job after the backup result is safely recorded. This includes manually
running a plan whose schedule is paused. Failed, partial, cancelled, interrupted,
and external CLI backups do not trigger cleanup. A missing successful snapshot ID
also prevents cleanup. A cleanup failure does not turn the saved backup into a
failed backup: inspect the separate job in Activity.

Before expiration, Vaultbox reloads the saved authorization, computes a fresh
plan-tag-scoped preview, protects the newly saved snapshot, and refuses snapshots
shared with another Vaultbox plan tag. It unmounts configured backup browsing and
checks the preview again before forgetting the selected full snapshot IDs.
Removed plans, changed repositories, revoked authorization and changed snapshot
decisions stop queued cleanup. Saving a disable stops future deletion checks; it
cannot undo a command already running. Cancel an ongoing cleanup in Activity.

**Also reclaim space with prune** is a separate opt-in, off by default. Without
it, expiration removes recovery points but does not immediately reclaim their
unreferenced data. With it, prune runs only after successful expiration and a new
authorization check. Prune reclaims unreferenced data across the repository and
can take time. Other clients' native restic locks remain respected; Vaultbox does
not forcibly unlock a repository. External clients can still change a repository
between checks, so avoid overlapping maintenance from other tools.

Cleanup uses the normal repository credential flow. Unattended runs need an
accessible supported credential method; a one-operation unlock may require
another prompt. No cleanup is replayed after a crash, nor inferred from old job
history. Interrupted maintenance requires review. If the app closes before a
follow-up can be queued, cleanup is skipped until a later successful plan backup.
Manual preview-and-confirm maintenance remains available independently.

## Synced folders (since 0.4.0)

A synced folder keeps a folder on this computer and a folder in one of your
storages the same, in both directions. Change, add or delete a file in either
place and the other place follows. Open **Synced folders** in the sidebar, or
press Ctrl+K and type "sync".

### Sync is not a backup

Sync mirrors changes, including deletions and mistakes. A backup keeps older
versions so you can go back in time. Use both: sync to have your files
everywhere, and a backup plan to keep their history. Existing backup plans are
not changed by synced folders.

### Adding a synced folder

1. Select **Add synced folder**.
2. Choose the folder on this computer, the storage, and the folder in that
   storage (it is created if it does not exist yet).
3. Choose how often Vaultbox checks the storage for changes (every 5 minutes by
   default). Changes on this computer sync about 5 seconds after you stop
   editing; a file that keeps changing syncs at the next storage check.
4. Save. Vaultbox checks the folder and that the storage answers before it
   saves. Then select **Preview first sync**.

Vaultbox refuses folders it should not sync: your whole home folder, folders
reached through a link, folders inside a mounted cloud drive (sync talks to the
storage directly, never through a mount such as `~/GoogleDrive`), folders with
another drive mounted inside, folders that overlap another synced folder, and
Vaultbox's own folders (its settings, credentials and records), rclone's
configuration, and folders holding a backup password file. Two synced folders
may not overlap in the same place on a storage, also when two storages point
at the same place.

### The first sync

Before anything is copied, the preview lists what will be copied to the
storage, what will be copied to this computer, and files that exist in both
places but differ. Nothing changes until you select **Start first sync**. For
files that differ, the newer version keeps its name in both places and the
older one is kept next to it as `name.conflict1.ext`, so nothing is lost.

Changing a folder's **Files to skip** list, moving it to another folder or
storage, or changing where the storage itself points needs a new reviewed
first sync. So does a sync whose records were lost or damaged: the folder then
shows **Preview first sync** again, and nothing is changed until you confirm.

### Managing synced folders

Each folder's card shows its state, the last sync and any conflict copies, and
has these buttons:

- **Sync now** syncs at once instead of waiting for the next check.
- **Pause** / **Resume** stops and restarts syncing this folder (a running
  sync is stopped safely).
- **Open folder** opens the folder on this computer in your file manager.
- **Open safety folder** opens the copies of files a sync overwrote or
  deleted.
- **Edit** changes the name, folders, storage, check interval or files to
  skip.
- **Remove** stops syncing the folder. Its files stay where they are, on this
  computer and in the storage, and so do its safety copies.

### Conflicts

If the same file changed in both places since the last sync, the newer version
keeps the original name and the older one is saved next to it as
`name.conflict1.ext` (then `conflict2`, and so on). Vaultbox notifies you, and
the folder shows how many conflict copies are present. Compare the two and
delete the copy you do not need. Conflict copies inside trash folders
(`trash`, `.trash`, `.Trash`, `.Trash-1000` and similar) are not counted.

### The safety folder

Anything a sync overwrites or deletes is moved to a dated safety folder first,
and kept for 30 days:

- on this computer: `~/.local/share/vaultbox/sync-safety/<folder>/<date>/`
  (**Open safety folder** on the folder's card);
- in the storage: the hidden `.vaultbox-sync-safety` folder next to your synced
  folders.

To get a file back, copy it from there into the synced folder.

### When sync stops for your review

If a sync would delete more than half of the files, or every file changed at
once, Vaultbox stops and asks you first. This protects you when, for example,
a folder was emptied by mistake or a drive went missing. Select **Review
changes** to see exactly what would happen, then **Continue sync** or **Keep
stopped**. Continue applies exactly the changes you reviewed: if anything
changed in the meantime, nothing is synced and you are asked to review again.
Continued deletions are still kept in the safety folder.

### Offline, sleep and when Vaultbox is closed

Folders only sync while Vaultbox is running (also in the tray). Turn on
**Start at login** (the Synced folders page offers it) so syncing continues
after you log in. Without a network connection, or while cloud credentials are
locked, folders show **Waiting** and catch up automatically when possible.
Vaultbox also syncs right after the computer wakes from sleep. You are notified
if a folder has not been able to sync for over 30 minutes; the notification
names the folder, and the details are on the Synced folders page and in
Activity. When you quit Vaultbox, a running sync is stopped safely before the
app closes and continues at the next start.

The Flatpak preview cannot start at login: open Vaultbox after you log in, and
close its window (rather than quitting) to keep it syncing in the tray.

Files apps write while saving (`*.tmp`), editor swap files (`*.swp`, `*~`,
`.#*`) and office lock files (`.~lock.*#`) are always skipped.

### For other apps: the sync status file

Vaultbox writes the state of every synced folder to
`$XDG_STATE_HOME/vaultbox/sync-status.json` (usually
`~/.local/state/vaultbox/sync-status.json`), replacing it atomically after
every sync, on every state change and at least every 5 minutes while Vaultbox
runs. The Flatpak preview writes it to the same place outside its sandbox, so
other apps find it either way. Only your user can read it. It contains no
credentials or file contents:

```json
{
  "version": 1,
  "pairs": [
    {
      "name": "Minni notes",
      "local": "/home/you/Documents/Minni",
      "remote": "hetzner-vault:Minni",
      "state": "synced",
      "last_success": 1765200000,
      "last_attempt": 1765200300,
      "message": null,
      "conflicts": 0
    }
  ]
}
```

`state` is one of `synced`, `syncing`, `waiting`, `paused`, `error` or
`needs_review`. Times are Unix seconds or `null`. The whole file, paused
folders included, is rewritten at least every 5 minutes, so a file older than
about 20 minutes means Vaultbox is not running. A changed shape will use a new
`version`.

Example: the Minni notes app saves notes in `~/Documents/Minni` and works
offline. A synced folder from `~/Documents/Minni` to a folder in an encrypted
storage keeps the notes on every computer, and Minni reads this file to show
"Synced 14:02" in its status bar.

## Backup safety

Cleanup requires typing `REWRITE AND PRUNE`. It unmounts the snapshot browser,
rewrites snapshots with the saved exclusions and `--forget`, and prunes only if
rewrite succeeds. This permanently changes history. External processes still
obey restic repository locks; no `--no-lock` or forced unlock is used.

Snapshot browsing is read-only. Mounts created here are unmounted when Vaultbox
quits normally. Choosing Keep running in background keeps the app
and its owned mounts running. A crash or forced termination can leave a mount active; inspect it and
recover with `fusermount -u /your/snapshot/mount`. An integrity check validates
repository structure; it is not a complete data read or a verified restore.

## Validation and current boundaries

```sh
cargo fmt --check
cargo clippy --offline --all-targets -- -D warnings
cargo test --offline
```

Tests cover exact quota units, missing values, private atomic settings/history
writes, conflicting edits, provider validation and switching, password
redaction, command timeouts, unknown status, and cleanup sequencing. They do not
mutate a live backup repository.

This is an early desktop application, not yet a production-proven backup product.
Important remaining capabilities include SSH-key provisioning and broad real-provider/distro
testing. Secret Service desktop-keyring integration is implemented. Guided account renewal, detailed storage scans and mount cache monitoring
are implemented with the restrictions described below. Cloud authentication flows are driven by installed rclone connectors. We have
received user confirmation of basic Google Drive and OneDrive operation. Full
real-account lifecycle testing, including token renewal and verified restores,
remains outstanding; Apple sign-in is not yet validated. See the
[provider support matrix](PROVIDER_SUPPORT.md). Provider support and account policies can vary.

## Guided account setup

**Add storage** offers Google Drive, Microsoft OneDrive, iCloud Drive, Hetzner
Storage Box, SFTP, Nextcloud/WebDAV, Dropbox, S3-compatible storage and Backblaze
B2. The wizard uses rclone's [structured configuration protocol](https://rclone.org/commands/rclone_config_create/)
for provider-specific questions, browser OAuth, drive selection and two-factor
prompts. Availability depends on the installed rclone backend/version.

Before the first sign-in, choose **Set up protection** in the connection wizard.
The guided step keeps your selected provider and explains the recovery passphrase
and desktop-keyring option. Continue back to the connection when protection is ready.
Existing locked stores offer **Unlock connection credentials** instead of a disabled
sign-in button. Getting started also opens this guide; Settings → Credentials remains
available for ongoing management. Account setup is staged in an encrypted
configuration inside a mode-0700 temporary directory. Rclone's configuration
API is exposed only on a private mode-0600 Unix socket, never a TCP listener.
Credentials and continuation state are sent in HTTP request bodies over that
socket, not command-line arguments or activity logs. Browser sign-in is initiated
only after the user begins setup and chooses the corresponding authorization
step. Cancel discards local staged configuration; any access already granted at
the provider can be revoked in that provider's account settings.

After configuration, the wizard tests read access by listing root directories.
Only after explicit confirmation does it append the new remote to Vaultbox’s encrypted
rclone configuration, preserving other sections and refusing name collisions.
The file is saved atomically with private permissions and a concurrent-edit
check. Externally encrypted or symlinked rclone configurations cannot be copied through
this migration; keep them externally managed. Credentials are held by rclone; Vaultbox
profiles store only remote identifiers and settings.

The final step adds the connected account to the sidebar with file browsing and capacity monitoring.
It does **not** silently encrypt existing cloud files, create backup repositories,
or install mount services. Live drives and backups can be configured separately
through Edit connection. Quota reporting is unavailable on some backends even
when their connection test succeeds.

Google Drive, OneDrive and Dropbox use browser authorization. Vaultbox does not
show account-password or manual-token fields for these providers. The consent
screen may name rclone. Google Drive starts with read-only access; choose file
management access if uploads are needed. Review the account and credential
storage before saving. Tokens are encrypted in Vaultbox’s managed configuration.
The optional cloud-store unlock key is separate from backup-password keyring entries.
Disconnecting a Vaultbox profile does not revoke the provider's authorization or
remove a shared rclone connection; use the provider's account settings to revoke access.

Google Drive currently uses rclone's shared OAuth client. No Google developer
account or personal client ID is needed. If rclone asks whether to continue using
the shared client, choose **Yes**. Google sign-in and consent still happen in your
browser. Availability and shared-client limits depend on Google and rclone.

For iCloud, Vaultbox asks for consent before starting local credential-based
sign-in. This connector uses the Apple Account password and two-factor verification,
not browser OAuth or an app-specific password. Rclone saves the password with
reversible obscuring inside the encrypted configuration. The outer credential-store
encryption protects the password and session tokens together.
Follow [rclone's current iCloud guidance](https://rclone.org/iclouddrive/)
for two-factor authentication, web access and trusted-device approval. The wizard
does not bypass Apple's security settings. SFTP setup requires an existing SSH
key and a server public key verified through a trusted provider source.

An additional integration test exercises the actual local rclone question/answer
protocol without contacting a cloud account:

```sh
cargo test --offline onboarding::tests::local_rclone_question_protocol -- --ignored --exact
```

This test needs permission to create a local Unix socket. Ordinary tests cover
question parsing, account-name validation, atomic config merging and collision/
encrypted-config rejection.

Folder analysis is available under **Files → Storage analysis**. Scans are queued,
cancellable, and retained in job history. Results report exact bytes and both
decimal and binary units. Unknown file sizes are explicitly flagged; folder totals
are logical listed-file sizes, not account quota or physical usage. Scans include
Vaultbox trash beneath the selected folder and are not atomic snapshots.

Mount setup shows the complete proposed user unit and a 1–1024 GiB VFS cache
limit before installation. Existing units (including units elsewhere in systemd's
search path) and nonempty mount directories are rejected. Installation does not
start or enable the mount: use the separate Start and Enable mount at login
controls. Cache limits are soft and cached content can be plaintext. Existing
custom service options are not edited by this flow. **Edit managed cache settings**
can change the cache limit only when the unit exactly matches Vaultbox's template,
has no systemd drop-ins, and the service is stopped and unmounted. Changed files
or a different systemd unit path are rejected. Saving reloads systemd without
starting the mount or changing login startup. External services remain externally
managed; the existing Hetzner service is not automatically converted.

The mount panel distinguishes missing, masked, stopped, starting, running and
failed services, and shows systemd's login-startup state. Expand **Service
diagnostics** to inspect or copy the last process exit and service result.
Diagnostics read an explicit list of state properties, not service environments
or credential values. Mount controls are disabled when service state is unknown;
the setup action appears only when systemd confirms the service is missing.

Connection & security checks the required tools by executing bounded version
commands, not merely looking for files on PATH. Tool details include the resolved
executable, version and feature it supports. Missing, non-executable, failing and
empty-output commands are reported as problems. Tools unrelated to the selected
profile's enabled workflows are omitted. Version checks do not establish full
provider compatibility and Vaultbox never installs packages automatically.

**Manage providers → Reconnect account** stages OAuth renewal for existing
Google Drive, OneDrive and Dropbox rclone accounts. It tests read access before
saving and permits only the token to change; changed provider options or a
concurrent edit to the live config abort the save. Users must confirm they chose
the original account and drive: a successful listing alone cannot prove account
identity. Existing mounts may need restarting after pending uploads finish.
Other backends and encrypted rclone configurations still require external renewal.
Real cloud-account renewal has not yet been validated in this environment.

Account setup and OAuth renewal save manual Activity events for successful saves,
failed attempts and cancellation. These events exclude provider responses and
credentials. A reserved provider ID keeps new-account events associated with the
profile when it is added to the sidebar. **Reload history** picks up events that
finished after a setup dialog closed. History writes are serialized with a bounded
file lock so overlapping job and account events cannot replace one another.

New Vaultbox-created mount services expose rclone monitoring only on a Unix socket
inside the private user runtime directory, with a restrictive umask. **Files →
Upload and cache status** shows queued/active uploads, local cache bytes and cache
errors. Stop/restart performs a fresh check when a monitoring socket exists and
refuses pending uploads or cache errors. This is a point-in-time check, not a
write freeze: close applications writing to the drive first. The API does not
report open writers. Legacy services are not rewritten and display monitoring as
unavailable; their stop/restart controls remain available without this guard.

Connection settings are grouped into **Connection**, **Live drive**, and
**Backups** sections. Disabled workflows keep their settings but do not expose
editable controls until enabled. All sections save together through the existing
provider validation and conflict checks. `vaultbox open edit-provider` opens the
selected provider's editor without saving changes.

Tray/CLI Quit reviews open connection, encryption and mount-setup forms before
exiting. Active account-setup requests must finish or be cancelled first. Closing
to the background preserves these forms, and setup completion/history processing
continues without a visible window. Quitting discards unsaved form changes but
does not undo remote storage creation or credentials that were already saved.

`vaultbox status --json` includes `schema_version`, `healthy`, `failed_checks`,
structured service details and optional cache-monitor counters. It returns a
nonzero exit status when any connection error or required tool/security check
fails, even if capacity lookup succeeded. Existing quota/mount/check fields are
preserved. Unavailable optional monitoring is reported separately and does not
by itself fail overall health. Diagnostics are configuration checks, not proof
that backups are recoverable.

Backup plans support explicit **Edit plan** and **Remove plan** actions. Editing
can rename a plan, change source folders, interval, scheduling and retention;
changes remain drafts until Save. Snapshot tags stay stable across edits, so
retention previews include earlier backups made by that plan. Removing a plan
keeps snapshots and history and requires its queued/running backups to finish or
be cancelled first. Manual create/update/remove actions appear in Activity.
Failed saves leave the active in-memory plan unchanged.

The Backups page has **Backup settings**, **Plans**, and **Saved backups** tabs.
Advanced tools are under **More → Repository maintenance**. Folder selection carries into new plan creation. Deep links
`vaultbox open plans`, `vaultbox open restore`, and `vaultbox open maintenance`
open those views directly; they do not start storage operations.

Plan saves compare the on-disk file with the version loaded by Vaultbox before
replacing it. External changes stop the save and pause scheduling; use **Reload
saved plans** after resolving the conflict. Cancel any open plan draft before
reloading. The app does not silently merge or overwrite external plan edits.

**Reload saved plans** reads in the background. Plan editing and automatic
scheduling wait until it finishes; a failed reload preserves the previous list
and reports the error. Password-file availability is also checked in the
background, with an explicit checking state until a current result is available.
That cached observation does not authorize access: the private password file is
validated again when the job runs. Disconnecting a provider checks saved plans
on the worker immediately before saving, including plans added outside the app.

Enabled plans and remembered drives are checked independently, so one delayed
check does not hold back results for unrelated storage. Disabled schedules do
not start these checks; queued manual jobs still check their remembered drives.
Checks sharing a remembered mount are serialized, and each monitor allows at
most four workers. If all slots are stuck, further checks wait rather than
creating unlimited threads or assuming storage is ready. Linux filesystem calls
can remain blocked until the affected storage or network recovers.


## Storage reports and recovery checks

**Files → Storage analysis → Analyze folders and largest files** performs an
optional recursive scan. It reports the largest 20 top-level groups and 20 files
with known sizes, plus unknown-size counts. Results use logical sizes and include
Vaultbox trash. Detailed listing output is limited to 32 MiB; exceeding the limit
fails explicitly instead of presenting a partial result. Use the totals-only scan
or choose a smaller folder for larger listings.

**Backups → More → Repository maintenance → Repository statistics** compares restic restore-size
with raw-data statistics. Files repeated across snapshots count repeatedly toward
restore size; referenced blob data is deduplicated. Neither measure is account
quota or total billed storage. The two scans are sequential and follow restic's
current snapshot selection, including environment filters. Statistics do not
replace an integrity check or a verified restore.

Overview warns when reported available capacity is at most 10% (low) or 5%
(very low), and separately when the provider explicitly reports zero free bytes.
It uses exact reported counters from the last check. Missing capacity is not zero,
and available space is not inferred from total minus used.

Restore scope is explicit: select paths or choose **Restore the entire snapshot**.
Selected paths can span snapshot folders and can be reviewed together before
choosing a new destination. An empty selection does not implicitly restore all
files. Restores still require a new destination and verify restored contents.

The security audit checks that crypt content encryption is enabled and that
`pass_bad_blocks` is disabled. That recovery-only option replaces damaged blocks
with zeros and must not be treated as normal integrity protection. Duplicate
account sections or options make the audit fail as ambiguous. These checks inspect
local configuration; environment overrides and successful decryption still need
separate verification. A mounted drive alone does not establish encryption.

Provider removal is blocked while backup plans or unfinished jobs still reference
it. Remove dependent plans first; their remote snapshots remain intact. Plan cards
show scheduling blockers and the latest backup result available in retained job
history. An enabled schedule is not a guarantee of successful repository access.


Uploads offer **Upload files…** and **Upload folders…** through the desktop's
XDG FileChooser portal, supporting multiple selections. You can also drop local
files and folders into the Files pane, including a multi-selection from your
file manager. On native Wayland and X11, the Files frame highlights while a
file drag is over it and says **Drop to review uploads**. The highlight clears
when you leave or cancel the drag. The picker runs off the UI thread. A
centered review names the storage and destination and lets you remove items;
nothing uploads until you confirm. Duplicate top-level names must be removed.
Only local paths are accepted; filenames must be valid UTF-8 for rclone.
Selections retain the destination chosen when the picker was opened.

Backup sources offer **Choose folder** through the same portal. Selection adds an
existing local directory to the source list without starting a backup; existing
entries are selected rather than duplicated. A result is discarded with an error
if the provider changed while the chooser was open. Restore and download forms offer **Choose parent folder**. Downloads propose the
remote item's name inside that parent; restores propose `restored-<snapshot>`.
The resulting full path remains editable and must pass the existing no-overwrite
checks. Picking never creates files or starts a transfer. Existing targets,
including dangling symlinks, are rejected; stale snapshot/form results are
rejected too. Native chooser parenting and cross-desktop testing remain pending.


### Browse existing backups

Select your provider, then **Backups → Saved backups → Load saved backups**.
This lists all snapshots in the configured restic repository, including backups
created manually from the CLI. Select a dated backup to browse its folders and
choose files to restore. The **Jobs** history only records operations run by
Vaultbox; it cannot reconstruct earlier CLI job logs.

The built-in browser uses short-lived restic commands, not a persistent mount.
Remote repository data stays encrypted; restoring writes decrypted files to the
local destination you review. The optional file-manager mount in **Maintenance**
holds a shared repository lock: new backups can still run, but exclusive
maintenance such as pruning requires unmounting first. Never remove a live lock
to force maintenance to proceed.

When a repository needs a password, the dialog names Vaultbox as the requester,
shows the provider, repository and requested operation, and asks specifically for
the backup repository password. The outlined field receives keyboard focus
automatically, masks input by default, and offers an explicit reveal checkbox.
**Unlock and continue** uses the selected retention option (session, desktop keyring, or one operation);
**Cancel operation** clears the entered password and cancels the request.


Closing the app window asks whether to **Quit Vaultbox**, **Keep running in
background**, or **Cancel**. Quitting cancels queued jobs and pending password
requests and discards unsaved edits. Running operations must finish or be
cancelled in Jobs first. Choosing background keeps schedules and jobs running.
All app-owned dialogs are fixed at the center of the app window. System file
pickers and provider sign-in windows are positioned by the desktop or browser.


### Unlock once, browse repeatedly

The default password choice is **Unlock for this session**. After a successful
repository operation, Vaultbox retains the password only in zeroizing memory,
scoped to the exact repository address. Listing snapshots, opening folders,
restoring, and the legacy mount/maintenance actions share that unlock. It expires
after 15 minutes without credential use and at app exit. **Lock session** clears
the in-memory password and the displayed snapshot browser. It does not delete a
saved keyring entry or unmount an existing backup mount. Running operations must
finish before locking.

**Remember in my desktop keyring** saves a successfully validated password through
Secret Service using `secret-tool` from libsecret. KDE Wallet or GNOME Keyring must
provide that service. Vaultbox never puts this password in its configuration,
job journal, command-line arguments or history. A private credential-preferences
file contains repository addresses only. The desktop may ask to unlock its wallet.
Keyring errors and timeouts are shown explicitly; they do not imply that a
completed storage operation failed. **Forget saved keyring password** removes
only Vaultbox's credential for that repository. Keep your own recovery copy.

**Use for this operation only** does not retain the supplied password. It does
not remove an already saved keyring password. Confirmed restic authentication failures (exit code 12) clear the reusable session
credential and require another unlock. Cancellation, network failures and local
filesystem errors preserve previously validated credentials; no failed password is saved. Restic subprocesses receive explicit credentials through their private
environment, overriding configured password files and inherited password commands.

A missing configured password file is reported in **Encryption, credentials and
verification**. It does not prevent using session or keyring unlock.

### Continue an existing manual backup

Open **Saved backups**, unlock and load the repository, select a snapshot, then
choose **Create plan from this backup**. Review the source folders: paths from a
different computer may need changing. Choose an interval and whether to enable
scheduling, then save. The new plan uses the same repository and deduplicated
data. Existing snapshots are not recreated, retagged, or deleted. The new plan's
retention preview covers its own tagged future backups.

Session-only credentials cannot support automatic backups after a restart.
Remember the password in your desktop keyring, or use an existing private password
file, before enabling scheduling. **Backups → Plans** shows whether Vaultbox
starts at login and links to the background-startup settings. Vaultbox's resident
process runs its schedules; a live-drive rclone mount is not a backup scheduler.
Quitting Vaultbox stops its schedules. No automatic pruning is enabled by this flow.

### Encryption versus verification

The Backups and Connection & security pages identify restic encryption:
AES-256-CTR, Poly1305-AES authentication and scrypt password key derivation.
These describe the restic repository format. They do not certify repository
health. Last successful repository access and the latest integrity-check result
are displayed separately, including whether that check read all data.
See the [restic format specification](https://restic.readthedocs.io/en/stable/100_references.html).
Restored files are decrypted on the local computer.


### Backup progress and schedule status

Every Backups tab shows the active backup (or latest result), its source folders,
elapsed time and cancellation control. Vaultbox requests periodic restic progress
even without a terminal. The bar measures source bytes processed, with file
counts, estimated remaining time and current file paths when restic supplies
them. Before a total is known, it shows an indeterminate preparation/scanning
state; a full bar can still be followed by finalizing the snapshot.

Completed backups keep a summary with snapshot ID, processed/new/changed/unchanged
file counts and restic's reported data sizes. Processing size is not upload size
because restic deduplicates data. Short backups may finish before a periodic update.

**Run now** performs one backup; it does not enable the recurring schedule.
Disabled plans state that no automatic backup is scheduled and show no due date.
Enabled schedules display their due date in the local timezone. A globally paused
or blocked schedule explains that it is waiting instead of promising a run.

### Closing, shutdown and interrupted operations

When closing Vaultbox, **Keep running in background** keeps jobs and schedules
running in your current login session. **Keep Vaultbox open** dismisses the prompt.
With an active job, **Cancel backup and quit** (or **Cancel jobs and quit**) asks
the worker to stop and waits for its result to be saved before exiting. Queued
jobs are cancelled; completed backups are kept. Cancellation is not a pause.

Background mode cannot keep working after power loss, shutdown or logout.
Vaultbox does not currently inhibit system shutdown or suspend. Sleep can interrupt
network connections; a failed operation appears in Activity for inspection.
After a crash or sudden power loss, the durable job journal marks unfinished jobs
**Interrupted**, with completion unknown. Vaultbox never automatically replays
those operations or deletes repository locks. A snapshot might have completed
just before the app stopped: inspect saved backups before starting another run.

A recovery notice links to **Activity → Needs attention**. Expand the operation to
inspect its destination or refresh snapshots. For a backup, **Review new backup
with these folders…** prepares a new run for confirmation. Restic can reuse
previously uploaded, indexed data, but may rescan files and upload recent data
again; this is not guaranteed exact-position resume. Only a completed snapshot
is a restore point. See [restic's interruption FAQ](https://github.com/restic/restic/blob/master/doc/faq.rst).
Partial transfers and restores require destination inspection; use a fresh restore
folder. Interrupted maintenance should be inspected with the repository tools;
never remove a lock while another client may still be using the repository.

Automatic backups for affected storage are held until you select **I have reviewed
this interruption**. This acknowledgment preserves the Interrupted result and
releases the hold; it does not certify repository health. A due plan can then
run once, rather than replaying every missed interval. Unreviewed interruptions
are retained even when ordinary job history is trimmed. If the journal cannot be
read or saved, Vaultbox blocks new jobs and reports the error instead of silently
forgetting the operation. Atomic journal writes reduce crash damage but cannot
protect against failing hardware; keep independent backups and run repository
integrity checks when storage health is in doubt.

## Terminal jobs and diagnostics

`vaultbox backup PATH...` and TUI backup/confirmed rewrite-and-prune use the same
durable queue, credential resolver, interruption review and Activity history as
the GUI. Use a saved desktop-keyring credential, a private password file or a
supported restic environment source. Terminal jobs report progress output and
handle SIGINT/SIGTERM cancellation. They require the resident app to be quit;
`vaultbox status --json` is read-only and works while it runs.
The TUI's file-manager launch and temporary FUSE browser remain foreground
utilities, not durable storage jobs. Closing or quitting always asks; the legacy
`close_to_background` configuration field is retained only for compatibility.

New provider identities are never recycled when profiles are removed. Text-based
folder editing preserves spaces and refuses paths containing line breaks or
non-UTF-8 bytes instead of silently changing backup sources.


## Protect cloud credentials

Use the guided **Set up protection** step when adding your first cloud account,
or open **Settings → Credentials**. Create a unique recovery passphrase (at least
16 characters; a long randomly generated passphrase is preferable). Save it in
another password manager and confirm your recovery copy. This is a new local
unlock secret, not your Apple Account password or restic backup password.

Choose whether to copy existing rclone connections, then enable encrypted storage.
The default copies connections, including crypt wrappers and transport entries,
so their references remain intact. The copy is encrypted and verified before it
becomes active. Keep `rclone.conf` and `store.json` from the displayed credential
folder together in backups; keep the recovery passphrase separately.

**Remember unlock key in the desktop keyring (recommended)** is selected for new
setup and enables future automatic unlocks
when the desktop wallet is available. Otherwise, enter the recovery passphrase
once per Vaultbox session, not for every file action or account. Closing the window
into the background keeps the session unlocked. Your desktop may ask to unlock
its wallet; manual locking, losing the saved key or reinstalling can require the
recovery passphrase again. Opening the guide does not undo a deliberate lock.
If a wallet is unavailable, setup fails rather than
saving weaker credentials; retry without remembering to use session-only access.
**Lock cloud credentials** clears Vaultbox's cached key and holds cloud jobs.
Use **Unlock cloud credentials** to resume. Independent mounts already running
retain their own credentials and must be stopped separately.

Original configuration files are not automatically deleted. Settings shows the
remaining original and offers removal after you verify the encrypted connections
and stop or update dependent CLI tools/mounts. Removal checks the source has not
changed and its entries are still in the encrypted copy. If token refresh or other
edits prevent an exact comparison, review migration manually; Vaultbox will not
delete an uncertain copy. Existing backups/snapshots may still contain the original.

New managed mount services use the saved desktop-keyring key. Session-only unlock
cannot start an independent systemd mount; enable remembering first. A locked wallet
must be unlocked before restarting a failed mount. Existing services are not
rewritten during migration. Never remove their original config until they have
been updated or retired.

This protects stored credential files against theft without the separate unlock
key. It does not make an unlocked, compromised computer safe: same-user malware,
root, keyloggers, swap and hibernation remain outside this protection. See
[SECURITY.md](../SECURITY.md) for the exact threat model and storage format.

## Backup health and restore tests

Overview and Backups show the last successful backup recorded by Vaultbox for the
current provider configuration. A later failure does not replace that timestamp.
Expand **Coverage and schedule details** for source folders, next due times and
reasons schedules are blocked. Exclusions still apply to those source folders.
An enabled plan is due or overdue when its first due time has arrived or its last
recorded successful tagged run is older than its interval. Advancing the next run
or performing an unrelated manual backup does not count as a successful plan run.

This is local evidence, not a live audit of every repository. Load **Saved backups**
to discover snapshots created outside Vaultbox. Retained history is bounded, and
changing the provider configuration prevents old records from being presented as
proof for the new setup.

In **Backups → Saved backups**, enable **Guide me through a restore test**. Select
a snapshot and a familiar small file, restore it into a new destination, then use
**Open restored folder** to inspect the file in your usual application. After a
successful restore, check the acknowledgement and choose **Record my restore test**.
The confirmation records your assessment of that particular restore, alongside
its snapshot and destination. It does not certify all files or snapshots and does
not replace restic repository integrity checks. It is retained with the restore
job; no cloud files are changed by confirming it.

## Waiting automatic backups

Pausing schedules prevents queued automatic backups from starting; it does not
cancel a running backup or stop manually requested work. Resume scheduling from
the tray when ready. If a queued automatic backup loses password access, it stays
queued without opening a password dialog or recording a failed backup attempt.
Use **Unlock backups** or **Password options** on that provider to restore access.
Those controls remain available while automatic work is waiting.

Plans using an rclone repository also wait when the cloud credential store is
locked. Unlock it in **Settings → Credentials**. Waiting reasons appear in the
status bar, backup progress and Activity. A failed desktop-keyring lookup stops
further automatic lookups for that repository during this session; explicitly
unlock and validate the password to restore access. Saved keyring entries are
not deleted, and cancelling a lookup does not invalidate credentials.

After sleep or a period when Vaultbox was not running, each eligible plan queues
one catch-up run and schedules its next interval from that dispatch time. It does
not enqueue one backup for every missed interval. Interrupted jobs still require
review before schedules resume. This does not wake the computer or run after logout.
Network failures during an actual backup remain visible failures; Vaultbox does
not infer internet reachability or silently replay a potentially partial operation.
Review the result and run again, or allow the next scheduled attempt.

## Backup source preflight

Before starting restic, Vaultbox checks every selected source folder and the
exclusions file. Missing folders, paths that are files instead of directories,
relative paths, broken links and directory-access failures are reported together.
The exclusions file must be a readable regular file. A failed check starts no
restic backup; Activity offers **Open backups** and preserves the affected paths
and operating-system errors in Technical details. Correct the paths or access and
start a new run. Scheduled runs use the same check and record a failure rather
than silently dropping an unavailable source.

Empty folders are valid. A symbolic link selected as a source folder is rejected:
restic would save the link itself, not the contents of its target. Select the real
target folder instead and review the plan before saving it. In the plan editor,
choose **Review symbolic links…** to see each selected link beside its actual
folder. **Use these actual folders** updates only the draft; it also turns off
scheduling and clears remembered source-drive protection because the paths changed.
Review drive protection, re-enable scheduling if wanted, and **Save plan**.
Cancelling the editor leaves the saved plan unchanged. Broken links, loops and
non-folder targets are reported without changing the selection. Changing the
original link later does not redirect a saved plan using the resolved folder.
Manual backups and existing schedules still reject unresolved selected links;
this guide does not silently rewrite them. Links inside a selected
ordinary folder retain restic's normal behavior: the links are saved, without
following them to copy other folders. This is a shallow access check, not a full
scan or a guarantee that every child file is readable. A source
can change after checking; restic still reports errors encountered during backup.
An unmounted drive can leave an ordinary empty directory behind: this check does
not establish removable-drive identity or prove the expected filesystem is mounted.
Confirm the drive is connected before relying on a backup of it.

### Starting a manual backup

**Back up now…** opens a centered **Review backup** dialog showing the provider
and selected source folders. Expand **Saved exclusion patterns** to review what
will be skipped, or choose **Edit exclusions**. Unsaved edits are not used. If the
saved exclusion file changes after review, the job stops before invoking restic;
use **Reload saved patterns** in the exclusions editor and review again instead
of silently backing up a different selection. Save or discard unsaved edits before
reloading; reloading never writes the file.
Choose **Start backup** to queue one backup, or
**Choose folders** to change the selection first. The folder-selection button uses
the same review. No folders selected means Start backup is disabled. Confirmation
brings queued/running feedback into view; password requests and errors remain
explicit. This does not turn on a recurring schedule.

## Protect a plan against disconnected source drives

Use **Backups → Plans → Edit plan → Remember connected source drives** while all
intended source drives are mounted. Review the detected mount locations and UUIDs,
then choose **Save plan**. Do not capture protection while a source drive is absent:
its empty mount directory may belong to the system disk, which would save the wrong
expectation. Protection currently supports local filesystems with a readable UUID;
network filesystems, tmpfs and unidentified filesystems are rejected during setup.
Detection runs in a background worker using util-linux
[`findmnt`](https://man7.org/linux/man-pages/man8/findmnt.8.html), with explicit
JSON columns rather than parsing its human-readable table.

A protected plan compares each source's filesystem UUID, filesystem type, mount
location and filesystem root (including a bind mount or subvolume root). An existing
empty mount directory on the parent filesystem does not satisfy the check, nor does
a different filesystem mounted at the same location. Unknown, failed and stale
checks keep the plan waiting. The UI shows the reason; reconnect the original drive
at its saved location. Checks refresh approximately every five seconds, although
multiple unavailable sources can take longer. Successful checks permit one due run,
not a backlog of missed intervals.

Protection applies to automatic backups and **Run now** on that saved plan. Queued
jobs retain their original guard settings even if you edit the plan. A worker
rechecks before accessing the repository and again before running the backup. A
failure at the early check returns the job to waiting without recording a failed
backup. During execution, periodic checks and a final check detect changes to the
remembered filesystems. Detected loss stops the operation and records it as failed,
with guidance to inspect any snapshot already saved. Partial work is never blindly
replayed. Polling cannot catch every brief disconnect or nested mount change, and
UUIDs are not authenticated hardware identities: a cloned UUID is not distinct.

All saved plans also check selected folders and exclusions asynchronously before
scheduling. Missing selected folders require attention; they are not silently removed
from the plan and do not consume its next due run.

Existing plans remain compatible and explicitly show **not configured** until you
opt in. Changing protected source folders requires remembering their drives again
or explicitly removing protection before saving. After moving or replacing a drive,
review the paths and identities before updating them. **Remove drive protection**
only takes effect when you save the plan. Older Vaultbox builds do not enforce this
new protection; do not rely on it after rolling back to one.

The top-level **Back up now…** creates a separate, unprotected one-off backup and
says so in its review. Use the saved plan's **Run now** when you want its protection.
Source-drive protection does not detect Internet availability or retry interrupted
cloud operations.

## Automatic backups while offline

Backup plans default to **Wait for a network connection before automatic remote
backups**, configurable in **Edit plan**. When no active non-loopback IPv4 or IPv6
interface is detected, remote automatic plans wait without advancing their due
time. Already queued automatic backups also wait. Reconnection releases one due
backup per plan, not a backlog; a worker checks again before repository access.
A pre-start offline hold is not recorded as a failed backup. If dispatch happened
before the first network sample, the durable queued job is retained for later
instead of losing that scheduled run.

The check reads local interface state in a background worker approximately every
three seconds. It sends no ping, DNS query or request to a third-party connectivity
service and retains no interface names or addresses. It does not certify Internet,
VPN or provider reachability. LAN-only links and virtual interfaces can count as
available. A provider outage, a stale VPN, or a disconnect during an operation can
still produce a normal failure; interrupted writes are not automatically replayed.
Unknown or stale detection does not impose an offline hold: the worker tries a
fresh local check and otherwise lets the storage tool report connection failures.

Local disk repositories and manual backups (including a plan's **Run now**) are
not held by this network check. Protected NAS destinations in version 0.3.4 and newer use the network check even though their repositories have local paths. Cancel an already queued automatic run first if
you want to run the same plan manually; duplicate plan jobs remain blocked.
Source-drive protection and credential requirements
still apply. For a loopback server or a network setup that the detector cannot
represent, turn off the option and save the plan. Queued jobs keep their original
setting. Existing plans and automatic queued backups adopt the default when the
field is absent; no files are rewritten just by loading them.

The detector uses Linux
[`getifaddrs`](https://man7.org/linux/man-pages/man3/getifaddrs.3.html) interface
flags and address families. There is no NetworkManager or `nmcli` dependency.

### Progress while browsing other pages

The bottom status area keeps running backup and transfer progress visible while
viewing another page. It shows a percentage only when the tool reports a nonzero
total; otherwise it identifies preparation or scanning. Backup bytes represent
source data processed, not uploaded data. Totals can change during scanning.
A full bar means finalization is underway, not that a snapshot has been saved.
Use **View activity** for file details, reported errors and cancellation controls.

When queued work needs the encrypted cloud credential store, the footer offers
**Unlock cloud credentials** to open Settings → Credentials. **Resume schedules**
appears while automatic scheduling is paused; resuming still respects network,
source-drive and credential checks. Waiting status identifies the provider and
queue count. Desktop-keyring operations show their own status.

Activity distinguishes **Queued** work from **Waiting** work with an unmet
prerequisite. Waiting rows use an amber status badge and show the reason directly,
including backup-password requests. Expand a row for queued, started and finished
times; duration measures execution, not time spent in the queue.

## Computer setup recovery

Use **Getting started → Protect this computer**, or **Backups → More → Protect
this computer**. Review the detected components and exclusions, close affected
apps and keep recovery passwords separately. Preparing a private recovery kit does
not start a backup; the next step explicitly queues the encrypted backup.
**Backups → More → Recover computer setup** opens the staged recovery guide.
See [Computer recovery](COMPUTER_RECOVERY.md) for scope, credentials, package
inventories and instructions after reinstalling Linux.

## Find a file across backups

In Saved backups, expand **Find a file across saved backups**. Enter 2–200
characters from a filename. Matching ignores case and treats characters such as
brackets and asterisks literally. It searches filenames, not file contents, using
restic's current repository/environment filters. It can take time on large
repositories; cancel from Activity. At most 1,000 matches are displayed. Refine the
query if results are truncated; oversized tool responses fail instead of being
silently accepted as a complete index.

**Select for restore** chooses that exact snapshot and path, replacing the previous
restore selection. It opens the corresponding backup folder without restoring
anything. Choose a new destination and review the restore as usual. Deleted or
inaccessible snapshots can still fail at restore time. Search results are kept in
memory; the normal private job journal retains the query and operation metadata.

### Finding computer setup recovery points

In Saved backups, switch between **All backups** and **Computer setup**. The recovery
guide opens the latter automatically. Load or refresh to fetch repository snapshots;
filtering itself does not contact storage or start a restore. Choose the source
computer and date, then restore the kit and folders into a new staging directory.
A setup tag is not proof that every setting or credential can be recovered.

### Localized and moved personal folders

Protect this computer reads your Linux desktop's Documents, Pictures, Music,
Videos, Desktop and Downloads locations. Review **included folders** on each
component card. Downloads is optional and starts unselected. Detection notices
identify missing, disabled or unsupported locations and are recorded in the kit.
Connect external drives and verify their files before continuing. Vaultbox reads
folder configuration as data; it never sources it into a shell.

### Setup backup source-drive checks

**Protect this computer** enables source-drive checks by default. Preparation records
filesystem identities for the selected folders and recovery kit in the background.
The queued backup checks them before starting; a missing or changed drive leaves
it waiting. Reconnect the expected drive or cancel the job in Activity.

A filesystem without a UUID cannot use this protection. You can explicitly turn
checks off in the guide; the review and recovery inventory record that choice.
Connect and inspect the intended drives before preparation. Periodic checks during
backup detect source-drive changes, but cannot catch every brief disconnect or nested
mount change. Review the result and test a restore.

### Recovering after a fresh installation

Open **Getting started → Recover after reinstall**. Reconnect the original storage
and existing repository, then choose **Find setup backups**. Unlock with the original
backup password to find saved computer setups without importing old Activity history.
Choose the source computer and date; restore selected files into a new folder before
applying settings. This does not roll back Linux or automatically reinstall apps.
The guide's **What can I recover** section explains coverage and exceptions. Older
and CLI-created backups remain available under **All backups**.

### Applying a recovered computer setup

After a successful verified restore of the kit and its source folders, choose
**Backups → Review and apply recovered setup**. Select one component, check its
proposed destination and compare files. Missing files are selected by default;
replacements require your selection. Close affected apps, pause sync and acknowledge
the review before applying. Activity shows the operation's phase and file progress.

Expand the apply operation in Activity to review undo. Originals are preserved
before changes; undo refuses to discard subsequent edits. Interrupted operations
are not automatically replayed. Firefox uses a new separate profile, with a reviewed
offline launch action. The Reinstall apps tab opens reviewed system installers in
your terminal; installation success is not inferred from opening the terminal.
See [Computer recovery](COMPUTER_RECOVERY.md#review-and-apply) for limits and recovery
steps. This is component recovery, not a whole-OS rollback or automatic database merge.

### Check my backup

Choose **Backups → Check my backup**. Load saved backups, select a
snapshot, and browse to a familiar regular file of at most 100 MiB. Select that one
file and choose **Review backup check**. Review the unique temporary folder,
then choose **Check this file**. The normal backup-password prompt/keyring flow is used.

Before copying, Vaultbox accesses the exact snapshot, checks that the selection is
one small regular file, and checks available destination space with 16 MiB headroom.
This is a point-in-time check, not a disk reservation or quota guarantee. Missing
restic, wrong credentials, inaccessible storage or failed checks produce a failed
job; they are never recorded as a passed test.

Restic restores and verifies the selected file beneath `files/` in a private test
folder. Existing settings are not applied or overwritten. The report separates
passed checks from untested areas: other files/snapshots, application compatibility,
OS recovery, saved-login usability and access without this computer's saved
credentials. Keep an independent copy of the repository password.

Open the restored folder and inspect the file yourself. Only then select **I opened
the restored file and its contents look correct → Record my restore test**.
Automatic verification and your confirmation remain distinct. The protection summary
shows the last verified recovery and its snapshot. A failed newer check appears
separately without erasing earlier successful evidence. Use **Back to backup
summary** to return to the overview. The latest rehearsal and latest
successful rehearsal per exact provider setup are retained beyond normal history
trimming. Changed provider settings do not borrow evidence from the old setup.

Test folders, including interrupted output, remain for inspection. Remove the
specific test folder yourself afterward; the OS may clear temporary files on reboot.
A saved result records what was tested at that time, not continued availability of
the local test copy. This exercise does not certify a whole-computer recovery.

### Manage local recovery copies

Open **Backups → More → Manage recovery copies**. This lists local receipts across
providers, even when their Activity jobs have been trimmed, with destination, creation
time, status, selected file count and estimated allocated disk bytes. Directory
metadata, filesystem compression and shared extents can affect actual reclaimed space.
Scanning runs in the background; the list refreshes as jobs change.

Choose **Review undo** to restore preserved originals. Undo still refuses later edits.
Choose **Review deleting copies** only when you no longer need that recovery's undo;
type **DELETE UNDO COPIES** and confirm. Cleanup removes the originals, incoming
copies and receipt for that recovery. Current files, staging folders and remote
backups remain untouched. Deleting copies is irreversible, even if application was
only partial. These local copies contain plaintext data protected by permissions.

Apply, undo and cleanup share a local lock. Cleanup first marks the directory for
deletion and retains its receipt until the copy files are gone. After interruption,
refresh and review remaining cleanup; undo is unavailable once deletion starts.
Unexpected files, links and unreadable or missing receipts are left for manual
inspection. A crash during final empty-directory removal can leave an empty folder.

### Connection problems and reconnection

Connection & security explains expired sign-in, locked local credentials, network
failures, permission problems, full storage and provider request limits separately.
These explanations are guidance based on tool messages; Technical details remain
available when a provider returns an unfamiliar error.

For expired Google Drive, OneDrive or Dropbox authorization, choose **Reconnect
account** from the failed operation, or the provider-specific reconnect button in
Connection & security. Vaultbox identifies the configured backend, opens the guided
browser sign-in and requires a read-access check before saving. Reconnect to the
original account and drive. Only the refreshed token is replaced; provider options
and backup plans are preserved. Closing a successfully saved reconnection starts a
new status check and discards stale results. Read access does not prove upload
permission or backup recoverability.

When desktop job notifications are enabled, repeated recognized failures for the
same operation and unchanged provider configuration are suppressed using retained
job history, including after restarting Vaultbox. A successful intervening run or a
different recognized problem allows a new alert. Unknown errors still notify.
Every attempt remains visible in Activity; notification suppression never changes
job status or retries a failed operation automatically.

## Local and USB backup drives

1. Connect and mount the drive using your desktop. Choose **Add storage → Local or USB drive…**. Vaultbox never formats or mounts a disk for you.
2. Choose **Create encrypted backup** or **Connect existing backup**, select its mounted folder, then check the drive. A filesystem UUID is required.
3. For a new backup, choose a new child folder and a strong encryption password. Save that password somewhere separate: it is needed after reinstalling your computer. Existing repositories require their original password.
4. Add the verified destination, choose your source folders and run a backup. Setup uses the password once; use the existing backup-password options to remember it for subsequent jobs. Cloud credential protection is not required for local storage.

Keep the drive mounted at the same location. Scheduled backups wait if the expected
filesystem is unavailable, and each repository operation checks again before starting.
A different disk at the same path is rejected. If you deliberately move the repository,
connect it again as an existing backup at its new location.

Use the Backups page to browse snapshots and restore files; the repository's raw
encrypted files are not a normal file browser. Capacity reflects the whole filesystem,
including other files on that drive. A separate physical disk protects against more
failures than another folder on your computer's internal disk. Vaultbox rejects a
source folder that contains its own backup repository.

Wait for jobs to finish and use your desktop's safe-removal controls before unplugging.
Physical hot-unplug behavior still needs testing on real USB hardware; the automated
checks use real local restic repositories and simulated filesystem identities.

## NAS and network backup shares

Available in version 0.3.4 and newer.

1. Connect your NAS in Linux as a mounted **NFS/NFS4** or **SMB (CIFS/SMB3)** filesystem. Confirm you can access it and have write permission. Vaultbox does not change system mounts, network settings or NAS accounts.
2. Choose **Add storage → NAS or network storage…**. Select a discovered share or enter its mounted folder, choose **Create encrypted backup** or **Connect existing backup**, then **Check this share**.
3. Continue to backup protection. New repositories need a new folder name and a strong backup encryption password saved somewhere separate. Existing restic repositories need their original encryption password. Your NAS account password stays with the Linux connection; cloud credential protection is not required.
4. Add the destination and use **Backups** for plans, saved snapshots and restores. Run a small backup and verify a restore before relying on the NAS. Setup uses the password once; configure remembering the backup password through the normal backup-password options.

Vaultbox remembers the server/share address, filesystem type, mount location and
filesystem root. A missing or changed share makes scheduled jobs wait. Repository
access is checked again before launch and bound to an open directory; it cannot
fall back to the local mount folder. Capacity comes from the mounted share and may
represent a filesystem or user quota rather than all disks in the NAS. An unavailable
capacity is not zero. A remount under a different server alias or path requires
reconnecting the existing repository through setup.

This flow is for encrypted backup destinations, not a general NAS file manager.
Browse saved versions through **Backups**; Linux's file manager can browse ordinary
files on the share. Restic encryption protects the repository, not unrelated files
or the NAS connection itself. Existing SFTP setup remains an alternative for a NAS
that offers SSH/SFTP.

Mounting a share does not guarantee the server remains reachable. Linux can hold
filesystem operations while a hard-mounted NFS server is offline. Checks and jobs
run off the GUI thread, but cancellation can wait for the kernel to return. Reconnect
the share, inspect the job outcome and retry; an interrupted run is not a verified
backup. Stacked mounts at one location are rejected when Vaultbox cannot identify
a single filesystem. GVfs-only `smb://` bookmarks are not supported by this flow:
use a kernel mount. Desktop-session mounts may disappear after logout.

Flatpak must see the mount and have permission to access its location; shares outside
the sandbox's allowed paths need an explicit filesystem permission. Vaultbox does
not silently broaden those permissions. Linux SMB mounts receive restic's documented
`GODEBUG=asyncpreemptoff=1` compatibility setting on restic processes only, preserving
other Go runtime options. See [restic's local-repository guidance](https://restic.readthedocs.io/en/stable/030_preparing_a_new_repo.html#local).

Automated coverage uses real restic repositories with simulated NFS/SMB mount
metadata. Real NAS hardware, server permissions, network interruptions and Flatpak
mount visibility still require acceptance testing; no universal NAS compatibility
is claimed.

## Compare what changed between backups

Open **Backups → Saved backups**, load the repository snapshots, then expand
**What changed between backups?** Select **From** and **To** snapshots and choose
**Compare snapshots**. Dates, computer names and IDs identify each choice; the
source folders appear on hover. By default, the newest loaded snapshot is compared
with an earlier one from the same computer and source folders when available.

The comparison runs in the background using `restic diff --json --metadata`.
It needs the repository password, using the existing session/keyring/password-file
handling. Activity shows queued, waiting, running and failed states and offers
cancellation. No mount is required and neither snapshot is changed.

Counts include files, directories and other entries. Results distinguish additions,
removals, content changes, metadata-only changes and type changes. Removed means
absent from the To snapshot: different source selections or exclusions can also
explain absence. Different computers or source folders produce a visible warning.
Restic's suspicious-content flag is shown as **Needs investigation**, not proof of
successful integrity verification. Comparison does not replace a repository check.

Filter by path or change type. **Select From snapshot** selects the earlier side
of the comparison; **Select To snapshot** selects the other side. Either continues
through the existing snapshot browser and reviewed restore to a new destination.
A removed entry is selectable only from From; an added entry only from To. Selecting
a version does not itself restore or overwrite anything. You may deliberately
reverse the selected snapshots; change direction follows From to To.

Up to 10,000 changed entries remain in memory, while counts cover all parsed entries.
A visible notice identifies truncated lists; filters apply only to retained rows.
The subprocess output also has a 32 MiB bound: an oversized or incomplete response
fails explicitly instead of claiming there were no changes. Results are not saved
as a filename index. Activity retains the selected snapshot IDs and summary counts;
compare again after restarting to reload detailed paths.

## Laptop and bandwidth preferences

In **Backups → Plans → Edit plan → Laptop and bandwidth preferences**, optionally
require AC power or an unmetered connection before automatic backups start.
Unknown readings wait; metered detection requires NetworkManager's `nmcli`.
Local disk repositories ignore the metered preference; protected NAS destinations use it. A running backup continues if
power or metering changes; preferences are checked before starting, not a reason
to interrupt a backup already writing data.

**Run anyway** starts one manual backup when these preferences are waiting.
Drive identity, source availability and repository safeguards still apply.
Upload/download limits use KiB/s; zero means unlimited. They apply to the plan's
restic backup, including manual runs, not other apps or unrelated file transfers.
Some local filesystem backends do not throttle local disk traffic.

## Review a private support report

In **Settings → About**, select **Prepare private support report…**. Vaultbox
collects software versions and aggregate profile/job counts locally, then shows
the exact text for review. Account/profile names, repository locations, filenames,
personal paths, raw logs, configuration and credentials are excluded at collection.
This deliberately omits detailed errors that could reveal private information.

After reviewing, select the acknowledgement to enable copying or export. Export
creates a new private folder containing `SUPPORT.txt`; nothing is uploaded. Share
it only where you choose, and describe the problem separately without pasting
passwords, tokens or personal paths.

### Add a second backup destination (since 0.3.6)

In **Backups → Plans → More → Add a second backup destination…**, choose
another configured backup storage. The guide reviews the repository, its unlock
method, source folders, exclusion rules, interval and retention settings.
The new plan receives its own snapshot tag and is saved with automatic backups
**off**. Run a small backup, test a restore, then enable it from the destination's
Plans view. The original plan and existing snapshots remain unchanged.

Sources, source-drive guards, computer-setup recipe, network/bandwidth preferences
and retention settings are retained. The destination keeps its own credentials
and exclusion file. Matching exclusion rules preserve the same selection;
different rules require explicit review and approval. No shared exclusion files
are overwritten. Ordinary plans continue to use their storage's current rules
on each run. Automatic retention authorization is never copied; deletion remains
manual unless you separately review and authorize it on the new plan.

This creates future backups from local sources, not a copy of existing snapshots.
Different accounts or repository names do not prove physical independence: choose
a separate device or location when building an independent backup copy.

### Open a temporary cloud-file copy (since 0.3.6)

Select a file in **Files → Open temporary copy…**, review it, and choose
**Download temporary copy**. This uses the regular download queue, progress and
cancellation controls in Activity. After success, **Open copy** asks your desktop
portal to open it in the associated application. No mount is required.

Opening is limited to PDF, PNG/JPEG/GIF/WebP and plain text (TXT/MD/CSV/LOG), with
extension, MIME and content checks. Scripts, applications, desktop launchers,
SVG and other formats are not launched through this flow; use Download to
inspect them manually. Viewers still process untrusted content: these checks
are not a malware scan or a sandbox for the viewer.

Copies are decrypted local files in a private, per-user temporary directory.
**Edits are never uploaded automatically.** Save important changes elsewhere.
**Temporary copies…** lists copies from retained download history and offers
explicit deletion after a download finishes. Close the viewer first; deletion
also removes local edits. Active or interrupted jobs awaiting recovery cannot
be cleaned up there. Copies remain after Vaultbox exits, but the operating
system may clear temporary files. Expired history can leave unlisted copies;
the dialog shows their private parent directory for manual cleanup when idle.
The Flatpak uses its own temporary directory and the desktop portal.

### Command palette (since 0.3.6)

Press **Ctrl+K**, or click **Search commands…** in the sidebar, to search pages,
storage accounts, settings and common backup actions. Type part of a name or
terms such as `restore`, `scale`, `credentials` or `progress`. Use **Up/Down**
to select, **Enter** to choose, and **Escape** to close. Mouse selection works too.

The palette respects existing restrictions: account switching is unavailable
while storage jobs run, and it does not open over an existing review or password
dialog. Unsaved preferences still require a decision when leaving Settings.
**Back up now…** opens the normal source review; **Check my backup…** opens the
restore-test guide. Neither shortcut bypasses confirmation or credential checks.

### Storage capacity breakdown (since 0.3.6)

Overview shows a labeled bar for reported **Used** and **Available** space.
A striped **Not classified** segment represents the remainder of the reported
total; it may include reserved space or missing counters and is never assumed
available. Missing values remain labeled **Not reported**. A missing/zero total
or inconsistent counters prevents a proportional bar from being shown.

Low-space colors use reported available space. Cached values remain explicitly
marked as last known, without a current-health color. The bar respects decimal
or binary display settings; hover for exact byte counts. It does not infer a
split between Vaultbox backups and other files from snapshot restore sizes.


## Trusted backup scripts (since 0.3.6)

Native installations offer **Edit plan → Advanced: trusted backup scripts**.
Hooks are off by default. Saving a plan with hooks upgrades the plan file to format
version 2: older builds refuse it instead of silently ignoring scripts. Before a
downgrade, clear hooks from every plan and save using a build that supports them.
Choose an absolute path for an optional **before-backup**
shell script and/or an **after-success** shell script, plus a time limit per script
(default 60 seconds, maximum one hour). Selected source folders must already exist;
a before script can prepare application exports inside those folders. Vaultbox does
not itself guarantee database or application consistency.

Read the scripts and the programs they invoke first. Choose **Review local script
authorization**, inspect the paths and fingerprint, type `TRUST BACKUP SCRIPTS`,
then authorize and **Save plan**. The fingerprint covers the plan tag, provider
configuration, hook settings and both script contents. Changed scripts/settings
require a fresh approval. Trust receipts live separately under
`$XDG_STATE_HOME/vaultbox/hook-trust` (normally `~/.local/state/vaultbox/hook-trust`),
not in plan JSON. Loading a plan does not create approval; copied destination plans
clear hooks. Treat those receipts as local executable trust, not portable settings:
do not import or restore them from another computer. Review scripts again instead.
To stop future hooks, clear both paths and save the plan. Already queued jobs retain
their original settings; cancel those jobs too if their scripts must not run.

| Event | Result |
| --- | --- |
| Missing local approval or changed script | Schedule needs attention; execution refuses the hook and backup |
| Before script fails, times out or is cancelled | Backup does not start; after script does not run |
| Backup fails, is partial or is cancelled | After script does not run; automatic retention does not run |
| Backup succeeds, after script succeeds | Job succeeds; separately authorized retention can follow |
| Backup succeeds, after script fails | Job fails **after saving the backup**; details identify the saved snapshot, and automatic retention does not run |
| Crash, shutdown or power loss | No guaranteed cleanup and no automatic replay; inspect interrupted work before retrying |

Scripts run as your user, **not inside a sandbox**. They can read or change your
files and can access credentials available to your user. Approval of the entry
script does not secure programs or additional files that it calls or sources.
Keep scripts simple, idempotent and under your control; do not daemonize helpers or
rely on an after hook to restore critical system state after every failure.

The selected script must be a regular, non-symlink UTF-8 shell script, owned by you,
not writable by group/others, and at most 64 KiB. Executable permission is not
required: Vaultbox runs a private pinned copy using `/bin/sh`, with HOME as its
working directory. Use absolute paths; the temporary script path is not the original
script directory. Other interpreters can be invoked explicitly by a trusted wrapper,
but their code and dependencies are your responsibility.

The child gets a restricted environment: HOME, a fixed `/usr/bin:/bin` PATH,
`LANG=C.UTF-8`, and `VAULTBOX_HOOK_PHASE=before` or `after`, along with the launcher's
constant HTTPS-downgrade guard and shell-generated variables. Vaultbox does not
pass its backup passwords, cloud keys, SSH agent socket or inherited session
environment to scripts. This does not prevent trusted user-level code from reading
credentials on disk. Avoid embedding secrets in scripts.

Activity shows the hook phase, timeout/failure and backup result. Script output is
not streamed or retained, because it may contain private database or credential
information. If needed, make the script write its own carefully protected log.
Timeout/cancellation uses the normal process-group shutdown mechanism with a grace
period; detached helpers and power loss cannot be made into guaranteed cleanup.
Source/destination identity checks still apply to the backup and monitored hooks.

Advanced CLI approval uses the same local checks:

```sh
vaultbox hooks review PLAN_ID
vaultbox hooks trust PLAN_ID FINGERPRINT_FROM_REVIEW
```

Read the configured scripts before using `trust`. These commands do not execute
hooks or start backups. Headless workers require the same local approvals and keep
unapproved plans waiting. This feature is unavailable in the Flatpak preview.
