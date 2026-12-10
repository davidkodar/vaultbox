# Architecture

[Back to README](../README.md)

Vaultbox is a Rust binary with a small shared library. Its UI uses egui and a
persistent winit/glutin event loop. Storage engines remain external executables;
Vaultbox does not implement its own encryption or backup format.

| Area | Modules | Responsibility |
| --- | --- | --- |
| Native UI | `native.rs`, `gui.rs`, `theme.rs` | Window lifecycle, navigation, settings, appearance and legacy worker actions |
| Jobs and files | `workbench.rs`, `job_runtime.rs`, `jobs.rs`, `operations.rs` | Review/rendering, durable execution, progress, file browsing, restores, integrity and analysis |
| Execution ownership | `execution.rs` | Shared admission permits, cancellation and close readiness |
| Cloud sessions | `cloud_store.rs`, `rclone_document.rs` | Store-bound operation context, unlock generations and guarded key publication |
| Repository access | `repository_access.rs`, `credentials.rs` | Authentication protocol, password precedence, session scope and keyring storage |
| Diagnostics | `status.rs` | Read-only collection and categorized checks shared by GUI and CLI |
| Terminal jobs | `terminal.rs` | Adapter to the shared durable runtime, with signal cancellation |
| Backup selection | `backup_browser.rs` | Snapshot/folder transitions, restore scope and request identity for rejecting stale results |
| Plan editing | `workbench/plan_editor.rs` | Draft lifetime, source-link review and failed-save recovery; durable writes remain in the runtime |
| Background observations | `background_checks.rs`, `plan_monitor.rs`, `inspection.rs` | Bounded filesystem inspection, independent freshness and stale-result rejection |
| Transport policy | `transport_security.rs` | Shared effective rclone transport admission and configuration diagnostics |
| Path editing | `path_edit.rs` | Lossless text conversion and representation checks |
| Processes | `storage_process.rs`, `process.rs` | Shared secure launch and child resource lifetime; process groups, bounded output, cancellation, timeouts and password redaction |
| Providers | `catalog.rs`, `onboarding.rs`, `account.rs`, `rclone_document.rs` | Profiles, private staged rclone setup and supported token renewal |
| Encryption | `provision.rs`, `security.rs` | New crypt/restic workflows, recovery acknowledgment and configuration checks |
| Local recovery | `recovery_apply.rs`, `recovery_ui.rs` | Reviewed file selection, revalidation, non-executable history summaries and durable undo receipts |
| Backups | `plans.rs`, `scheduling.rs`, `retention.rs` | Saved plans, shared readiness/dispatch, stable tags and exact-ID retention decisions |
| Mounted destinations | `local_backup.rs`, `source_mounts.rs` | Guided creation/import, filesystem identity checks, pinned repository access and native capacity |
| Mounts | `mount_setup.rs`, `mount_monitor.rs`, `service_status.rs` | Generated user units, reviewed cache edits, VFS monitoring and service status |
| Desktop | `background.rs`, `startup.rs`, `file_picker.rs`, `file_manager.rs` | Tray/control socket, login startup, portals and file-manager launch |
| Supporting data | `history.rs`, `capacity.rs`, `tool_checks.rs` | Action history, exact byte counters and executable checks |

## Optional headless execution

`worker.rs` is a second adapter for `job_runtime.rs` and shared schedule dispatch.
It owns the existing application and journal locks, loads enabled plans, checks
explicit unattended eligibility, and runs backups without initializing a display
or wallet. `worker_protocol.rs` carries bounded, same-UID authenticated status and
lifecycle messages over a private Unix socket. Credentials never cross that seam.
`worker_ui.rs` is a non-owning monitoring client; it never loads a journal as an
execution owner or runs storage commands. Its socket polling is off the UI thread.

A worker started with a graphical display can prepare a desktop attachment and move
its live Runtime into Gui in the same process. Fallible preparation happens before
that move. The application lock, journal lock and Execution permits remain held;
legacy operations still share execution admission. No secret crosses IPC. In-flight
worker jobs retain unattended transport policy through a thread-local guard.
Workers without a display retain the limited monitoring client. See
[Headless worker](HEADLESS_WORKER.md) for credential limits and lifecycle semantics.

## Execution and persistence

The native event loop remains alive with no window when background mode is enabled.
Storage work runs off the UI thread. The shared queue serializes tasks; legacy mount
and rewrite/prune actions use a separate worker and are prevented from overlapping
queued jobs by a shared execution permit. The permit remains held until completion
is processed and its journal save is attempted; a failed save blocks further queued
work and prevents normal cancel-and-quit completion. Closing a window is distinct
from quitting the process. Tray status updates use a dedicated worker and a bounded
nonblocking queue. A delayed StatusNotifier/D-Bus acknowledgement cannot hold the
window event loop; unchanged status is not repeatedly published. On Wayland,
buffer swaps are nonblocking and `pre_present_notify` requests compositor frame
callbacks to pace redraws. A window on a hidden workspace must never wait for
presentation on the event thread. Background polling continues independently of
those callbacks, including when the compositor stops requesting frames.

A private journal records queued/running/completed tasks. Startup converts unfinished
records to Interrupted instead of replaying them. A job-start journal save must
succeed before its worker starts. Password prompts are not serialized into jobs.

The catalog, plans and journal are private local files. Atomic replacement and
conflict checks protect applicable writes; history uses a bounded file lock. These
are local consistency safeguards, not transactions against arbitrary external editors
or distributed storage clients.

The non-rendering job runtime owns queue locking, durable transitions, worker channels,
progress and completion history. The workbench renders snapshots of those jobs and
applies completed browsing results only to matching provider/configuration selections.
Runtime requests use stable job IDs, so journal retention cannot redirect a launch.
Tests can exercise admission, persistence failure and local command completion without
an egui context. Existing rendering tests retain test-only fixture access.

Both legacy and queued repository operations use the same authentication protocol:
capture the session generation, resolve credentials off the UI thread, execute,
and retain only on success. A retention failure is a warning alongside a successful
operation, not an operation failure. Restic command construction and prompt eligibility
also share password-source rules. Explicit session locks still win over late completion.

Schedule readiness has one owner used by dispatch, overview and plan cards. Recovery
holds, missing credentials, changed providers, pending backups and storage errors have
consistent explanations. Dispatch first durably enqueues the job, then advances and saves its due time.
The queued job is the dispatch intent: an interruption between the two writes
leaves a visible interrupted job whose recovery hold prevents automatic replay. Disabled or blocked plans
never advertise an unconditional next run.

## Synced folders

`sync_pairs` holds the persisted pairs (`$XDG_STATE_HOME/vaultbox/sync-pairs.json`,
same optimistic-revision save as backup plans) and their validation.
`sync_engine` wraps `rclone bisync` (newer-wins conflicts with numbered,
extension-keeping losers; `--backup-dir1/2` dated safety folders; bisync's own
delete and all-changed guards surfaced as review states; a read-only
`lsjson`-based first-sync preview). `sync_runtime::Service` is a separate lane:
it does not take the global `Execution` permit, runs at most one sync at a
time, and is polled from `Gui::poll` (also while hidden in the tray). Triggers
come from `sync_watch` (recursive inotify via `libc`, and a
`CLOCK_BOOTTIME`/`CLOCK_MONOTONIC` gap for resume), the per-pair cloud-check
timer, startup and the existing network monitor. rclone is spawned through the
same `operations::Runtime`/`storage_process` path as Files, so cloud
credentials and transport checks apply unchanged. bisync records live in
`$XDG_STATE_HOME/vaultbox/sync/<pair>/`, not rclone's cache folder, so cache
cleaners cannot force a resync. The headless worker does not run syncs.

The window's thread never waits for disk or network work for sync: folder
checks (`check_local`), the storage reachability check on save, previews and
syncs run on worker threads; `sync-pairs.json` is written by a settings writer
thread (sync records of a moved or removed folder are deleted only after that
save succeeds), the status file by its own writer, and Activity entries and
notifications by an outbox thread that reports failures. Closing
(`Service::set_closing`) cancels the running sync, drops a save still being
checked and starts nothing new; the window waits until every settings, status
and Activity write finished and the cancelled bisync exited (`--recover`
resumes it next time), giving up on a run stuck in the kernel after 15 s. A
stopped run is recorded as waiting, never as a failure. "Keep Vaultbox open"
clears the closing state and syncing resumes. The first-sync preview compares two `rclone lsjson` listings
rather than `rclone check`, because deciding which copy is older needs both
modification times. A safety-stop "Continue" carries the reviewed pending list
and runs `--force` only if a fresh dry run still lists exactly those changes.
Pairs follow their storage's current settings; if the storage root changes,
the pair loses its established state and needs a new reviewed first sync.

## Mounted repository execution

A protected local profile persists `destination_drive` alongside its repository
path. Scheduling and queued execution wait for that identity; process execution
checks again. `local_backup::prepare` opens and verifies the directory and sets
the restic child working directory through `fchdir`; repository access uses `.`.
The open directory anchors access across a visible path replacement. Unprepared
guarded commands point at an invalid repository and fail closed. Jobs, GUI/terminal FUSE mounts and provider sign-in sessions all launch through
`storage_process::spawn`. It checks cancellation, prepares the destination before
cloud credentials, checks cancellation again, and returns a child owner retaining
both resources. Failed launches release their resources; dropping a live child
kills and reaps it before releasing its credential channel. Adapters retain their
own I/O, timeout and graceful shutdown policies. Cloud keys use sealed descriptor
channels; this does not change restic's existing password transport or policy.
Tool builders still encode repository/configuration selection in command arguments
and guard metadata, interpreted by the launch helpers. Build a fresh command for
each launch because preparation may install a descriptor-dependent pre-exec hook.

Starting with version 0.3.4, the same boundary supports Linux-mounted NFS/NFS4
and CIFS/SMB3 shares. `DriveIdentity` retains legacy disk UUIDs and adds an optional
network source. Network identities require an empty UUID and match source, mount
target, filesystem type and root. Their monitor reads the kernel mount table without
statting a potentially stalled NAS. Missing, changed, nested replacement or ambiguous
stacked mounts fail closed. Identity checks do not authenticate a server: Linux's
mount configuration owns protocol security and login. The GUI inspection is
single-flight even across dialog closure. Linux hard-mount syscalls can outlive
cancellation; filesystem operations stay off the GUI thread.

Mounted NAS destinations use automatic network/laptop conditions. Destination
identities are monitored during backup as well as before launch; a detected change
makes the run incomplete. Restic CIFS commands get its documented compatibility
setting without changing the parent environment. Network share capacity reports
filesystem counters, which can reflect a quota rather than physical NAS capacity.

New setup uses a new child directory and refuses existing folders; import verifies
access to an existing repository. Local profiles are backup-only and reject raw
rclone file operations. Capacity uses the pinned filesystem counters and includes
other data on that filesystem. Destination checks are distinct from optional
source-drive monitoring.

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

Provider setup owns its phase and action eligibility; rendering cannot mark a
connection verified or saved. The shared rclone document module rejects duplicate
sections/options and malformed documents, preserves untouched source text, and
checks revisions before private replacement. External writers remain outside the
process lock; atomic replacement is not a cross-application transaction.

Only typed restic exit code 12 invalidates a known credential (see the
[restic exit-code contract](https://restic.readthedocs.io/en/stable/075_scripting.html#exit-codes)).
The keyring helper uses nonblocking pipes and bounded cancellation, including when
its wallet is waiting for user input. Tool output pipes also have bounded draining
when a detached helper retains a descriptor.

Job start writes its journal snapshot on the execution worker before credential
resolution or storage commands. Execution admission stays occupied during that
write; competing journal mutations are rejected until polling adopts the saved
snapshot. A failed start write blocks new jobs and reports an interrupted operation.
Cancellation during the write prevents storage work after the write completes.

`JobLifecycle` represents `Idle`, `Starting`, `Running` and `SavingResult`.
Each active variant owns its job ID and the correctly typed pending worker,
so start/completion flags cannot disagree with an unrelated job or inbox.
`QueuePersistence` separately represents `Idle`, `Editing` and `Saving`; a
saving state owns its rollback snapshot, dirty-batch flag and pending writer.
These are orthogonal: queue changes may be persisted while a storage job runs.
The shared admission permit remains with the runtime across both lifecycles,
including preflight holds and durable completion.

`Pending<T>` pairs a worker handle with its result channel. Transitions retire
the pair without waiting on the event thread; polling reaps finished handles.
Shutdown disconnects all channels before joining active and retired workers,
then releases the journal lock. Retired workers are not silently detached when
another job or persistence batch starts.

Scheduled dispatch also runs on a worker: it saves queue intent before advancing
the plan's due time. The runtime reserves execution admission for the complete
transaction and permits the queued job to launch only after both writes succeed. Polling
delivers the saved plans to the GUI or background worker; plan editing and reload
are held while dispatch is pending. Failure of either write blocks further jobs.
A crash between writes leaves an interrupted job for recovery review, not an
automatically replayed backup.

Manual enqueue and queued cancellation also persist off the event thread.
Accepting a request updates the visible queue; it does not authorize execution.
Additional queue actions received during a save are batched into the next save,
and launch remains held until all accepted changes are durable. Polling adopts
retention changes without dropping newer requests. A failed write restores the
last acknowledged queue and keeps unsaved new requests visible as interrupted,
unstarted work. Cancellation received during a start or completion commit is
retained until that commit is adopted. Quit waits for durable cancellation, and
save failure keeps the app open. The terminal adapter also waits for queue
persistence before launching or reporting cancellation.

Preflight waiting states, recovery acknowledgements and restore confirmations
use the same asynchronous job-state saver. Preflight keeps admission until the
waiting or cancelled state is durable; a failed write marks the stopped job
interrupted and blocks further jobs. Cancellation takes precedence over all three
preflight holds (network, source drive and cloud unlock). Review flags are applied
to the saved snapshot, not the visible journal: recovery holds and unconfirmed
restore indicators remain until polling adopts the durable result. Failures retain
the last acknowledged state.

Journal retention enforces both a 250-record target and a strict 16 MiB serialized
byte limit. Diagnostics are UTF-8-safe head/tail summaries capped at 32 KiB per
job. Compact JSON byte counting includes escaping, delimiters and the final
newline, without building another serialized copy of large recovery metadata.
Oldest eligible completed records are removed first. Unfinished work, unresolved
recovery, the latest queued/recorded operation, the latest completed result and
the retained latest/successful rehearsal records are protected. Executable
intent and recovery metadata are not truncated. An oversized protected set fails
closed with capacity guidance. Retention and diagnostic normalization are adopted
in memory only after the atomic journal replacement is durable; failed writes
leave the prior in-memory records intact. Legacy journals within the existing read-size limit remain readable.

Manual plan edits and their Activity entries also persist on the runtime worker.
Execution admission, scheduling and shutdown wait for acknowledgement. The UI
adopts the new plans only after a successful save. Failed saves retain the previous
plans, pause scheduling and restore the draft for review; external-edit revision
checks still prevent overwriting another writer. An Activity failure after a
successful plan save is reported separately and does not undo the saved plan.

Job completion writes the journal and Activity on a persistence worker. Execution
admission remains occupied until that worker reports durable completion; new
queue mutations wait until this brief commit finishes. Runtime teardown cancels
and joins its worker before releasing the journal lock. A window-rendering failure
hides the unavailable window while jobs continue; reopening retries window creation.

All saved plans receive asynchronous source/exclusion validation before scheduling.
Protected backups also monitor remembered filesystem identities during restic execution
and verify them at completion. Detected loss requests cancellation and records Failed,
even though cancellation was used internally. Polling cannot detect every brief change
or nested mount; partial results are never automatically replayed.
Snapshot and snapshot-file lists render only visible rows.

CI runs format, Clippy, portable regressions, GUI workflow fixtures and real
loopback WebDAV checks with the lockfile. Local repository tests use real restic
with simulated filesystem identities. Checks requiring a systemd user manager and
the remaining ignored integrations need separate local runs; see
[Contributing](../CONTRIBUTING.md). CI does not substitute for physical USB, cloud
sign-in or desktop integration testing on supported distributions.

Snapshot comparison is a read-only, password-aware `CompareSnapshots` job in the
shared runtime. `snapshot_compare.rs` validates restic JSON-lines results (including
the terminal summary's exact snapshot IDs), bounds retained rows, and owns picker
and result state. Workbench only adopts results for the current provider/config and
selected pair. Selecting a result reuses the snapshot browser and existing reviewed
restore path. Failed/cancelled requests never become an empty successful comparison.

## Backup-browser selection

`backup_browser::Selection` owns the selected snapshot, confirmed folder contents
and restore scope. Rendering reads its state; snapshot browsing, filename-search
results and comparison results use the same transition methods. Navigation is
recorded only after its job is accepted, so a rejected enqueue preserves the
current selection. Moving between folders preserves selected paths; changing
snapshots clears them and the whole-snapshot flag.

Folder completion must match the exact job ID, snapshot and requested directory.
Until then, previously confirmed contents remain visible as such. Snapshot lists,
filename searches and comparisons also track request IDs, preventing older results
from replacing newer ones. Provider/configuration changes reconstruct the owner;
session locking resets it and clears loaded backup metadata. Returning to the same
provider cannot make a pre-reset request current again. Filtering loaded snapshots
does not silently change the selected recovery point.

## Cloud credential sessions

The process-wide registry selects a store; each credential operation captures a
`cloud_store::Session` with an immutable root and unlock generation. Configuring a
different store clears the cached key and advances the generation. Lock and Forget
also advance it. Returning to an earlier path cannot revive its previous session.
Readers, conflict-checked writers and command preparation use one captured context
throughout an operation; the credential panel captures it before spawning work.

Wallet access and key derivation happen outside the state mutex. Publishing a key
checks store identity and generation under that mutex, so delayed automatic or
explicit unlocks cannot undo Lock or populate a different store. Old lookup
failures cannot lock a newer successful session. Wallet store/clear mutations are
serialized off the UI thread so Forget can clear a pending remembered key.

File writes validate their captured context before replacement. This is an
in-process session guarantee, not cross-process revocation: already authorized
writes may finish, and already launched commands retain their private channels
until they exit. Lock does not terminate existing mounts or erase an independently
saved desktop-keyring credential. No encryption format or recovery passphrase is
changed by session ownership.

## Recovery review and history

`recovery_apply::Plan` holds a compared file manifest for a reviewed application.
Selection changes go through recovery-owned methods; the UI receives read-only
entries. Apply still validates destination safety and source/destination stamps
before changing files, and undo receipts retain the complete manifest.

`recovery_apply::Summary` contains display metadata and the undo transaction
reference, with no executable file entries. Finished jobs are compacted into the
separate `RecoveryHistory` task when saving; live history adopts that conversion
only after persistence succeeds. Neither enqueue nor execution accepts a history
record as an apply request. Activity can display it and request a receipt-based
undo, or the user can compare staged files again to create a fresh plan.

Loading normalizes older compact `apply_recovered` records and full old manifests
into summaries. Jobs interrupted by restart retain their recovery-review hold,
and are never restored as executable approval. Legacy summary counts are used
only for historical display, never as an executable selection count. New history
uses the `recovery_history` task kind; existing undo receipts remain readable.

## Execution lifecycle

Native event-loop iterations advance `Gui::poll`; redraws render and collect user
intents without polling jobs. Hidden windows keep progressing, and extra redraws
cannot consume completions or run scheduling again. The GUI test harness models
polling explicitly before a frame.

Desktop and headless adapters use `Runtime::tick` to refresh plan/source watches,
poll monitors and adopt durable job transitions. Desktop `Workbench::advance`
adopts completions before scheduling. Credential eligibility, editing pauses and
presentation stay in the adapters. `Runtime::stop_outcome` owns the shared stop
contract: admission must be closed, active work and adapter-owned setup must
finish, and queued cancellation must be durable before reporting ready. A failed
queue save reports blocked; desktop stays open for review, while the headless
worker reports failure. Graceful worker stop closes admission without cancelling
the active job; explicit cancellation also signals its execution permit.

## Navigation transitions

`navigation::Navigation` owns the page, backup/settings subsections and one-shot
backup focus. Startup, existing-window messages and GUI controls use its complete
transitions instead of coordinating separate numeric fields. Explicit backup and
credential destinations choose their subsection and clear stale focus; sidebar
page changes retain the previously chosen subsection. Unknown existing-window
messages preserve the current route, while fresh startup still honors the guide.

## Completed setup registration

Cloud authorization, local repository setup and encrypted-workflow creation hand
completed profiles to `registration::Completed`. Registration owns cloud profile
defaults, exact-identity retry checks, branding preservation, validation and
revision-checked catalog persistence. A retry of the same identity/configuration
is idempotent; an existing identity with different configuration is rejected.
The desktop storage worker still owns mount cleanup before changing the active
provider, and adopts the returned catalog only after persistence succeeds.
Setup dialogs retain completed storage on failure so retry never recreates it.

## Published release identity

`packaging/published-releases.json` records the public Arch preview identity and
one package checksum per architecture, independently of the current Cargo source
version. The in-app update check (0.4.0 and later) reads it and picks this
computer's architecture; unknown fields are ignored so the record can grow.
Vaultbox 0.3.x reads `packaging/published-release.json` instead, which rejects
unknown fields and holds one x86_64 package; it is generated from the record and
must keep that exact shape for as long as 0.3.x copies may check for updates.
`bin/release_info.py` validates the record and renders both files, the README
install block (one command that picks the package with `uname -m`), website
download information, Arch recipe identity and installation example. Run
`python3 bin/update-release-docs.py --check` to detect drift; omit `--check` to
refresh copy after intentionally updating the record. Use `--artifact PATH`, once
per package, to verify downloaded packages against the record.

Portable packaging uses the same release-information module to validate requested
version, ELF architecture and the executable's `--version` output. It requires a
clean source revision and a compatible native runner, and includes a `release.json`
with version, revision, architecture and binary checksum. Replacing the executable
between verification and archive creation is rejected. This verifies consistency,
not publisher authenticity; it does not replace signing or a trusted download.
Updating source does not automatically change the published preview or its digest.

## UI inspection and navigation

`background_checks::Checks` owns independent observations for `plan_monitor` and
`source_mounts::Monitor`. Each monitor has at most four in-flight probes, with
per-request five-second refresh and twenty-second freshness limits. Polling only
reads channels and memory. Requests sharing a remembered mount are serialized;
plan checks also serialize overlapping source selections and the same plan ID.
Round-robin admission prevents early entries from continually taking free slots.
Edits, removal and invalidation retire observation tickets without dropping the
running probe's slot. Late results cannot authorize a changed or re-added request.
A blocked syscall is not replaced by another worker. Exhausted capacity leaves
unobserved or expired requests pending, never implicitly ready.

Only enabled schedules request recurring plan/drive observations. Unfinished
jobs independently retain their drive checks, including manually queued backups.
These observations authorize scheduling only: execution still validates source,
drive and credential state before contacting the repository.

`inspection::Cache` provides bounded single-flight filesystem inspection for the
GUI. Each cache has at most one in-flight read and 16 retained keys. Requests
never wait on disk; invalidation generations prevent old reads from replacing
new selections. Cached observations are presentation hints: execution still
validates password files, source folders and destinations before use. A hung
filesystem can hold its worker, but cannot create unlimited replacement threads.
Text inspection rejects non-regular and oversized files.

`gui/preferences.rs` is the admission point for navigation intents, including
tray commands, deep links and automatic page changes. Dirty preferences require
an explicit save/discard decision independently of the current page. Preference
rendering, asynchronous inspection adoption, backup-plan editing and destination
selection live in focused modules under `gui/` and `workbench/`. The established
execution permit and durable job runtime retain ownership of storage operations.

`workbench::plan_editor::State` owns draft source text, creation/removal intent,
source-drive detection, exclusion review and the submitted plan awaiting durable
acknowledgement. Beginning or closing a draft drops its pending observations;
results from that draft cannot be adopted by a replacement draft. A typed
create/update/remove action supplies the history label and determines which
review is restored after a failed save, so UI wording does not control recovery.
The runtime still owns persistence, while Workbench owns the saved plan catalog
and asynchronous reload admission. Backup selection and recovery retain their
existing focused modules; this ownership change does not alter their execution.

Plan-source link review uses the bounded single-flight inspection cache, outside
GUI rendering. The review is keyed to the exact draft source text and invalidated
on a new request. Confirmation requires that text to remain unchanged; only then
are resolved paths copied into the draft. It clears old drive guards and disables
scheduling for explicit re-review. Persistence still requires Save plan; execution
revalidates folders through backup source preflight. This does not provide an
atomic filesystem snapshot or protect against later source changes.

Transport admission resolves the selected remote's named wrapper/upstream graph,
including environment-defined accounts. Environment overrides resolve exactly as
rclone v1.76 resolves them at runtime: backend-wide `RCLONE_<BACKEND>_<KEY>` before
per-remote `RCLONE_CONFIG_<NAME>_<KEY>` before the config file (verified against
the rclone v1.76.0 binary; an empty backend-wide value is an error there, not
"unset"). Certificate and HTTPS-downgrade overrides are rejected. Composite quoting or inline connection syntax that cannot be
inspected is rejected with guidance rather than silently accepted. Unrelated
remote sections do not affect the selected connection's result.


For rclone SFTP, this policy requires pinned host keys or a known-hosts file,
rejects disabled checking (`known_hosts_file=none`) even alongside pins, and
rejects external SSH commands, automatic key acceptance and global/CLI trust
overrides. Supported per-remote environment settings are included in inspection.
Configuration checks establish policy eligibility, not proof of the connected
server's identity; rclone verifies that identity during connection. The policy
also applies through supported wrappers. It does not rewrite independently
managed mount services or replace restic's OpenSSH configuration.

### Automatic plan retention

A persisted successful `BackupCompleted` result may enqueue a distinct
`AutomaticRetention` task through the shared runtime. The task captures the plan
identity, successful snapshot and saved authorization, never credentials. Failed
or unpersisted results and historical jobs cannot trigger it. Copied plans clear
authorization. `operations/automatic_retention.rs` reloads the saved plan before
expiration and prune, checks repository/policy identity, recomputes scoped
previews, protects the successful snapshot and rejects shared plan tags. Explicit
full-ID expiration precedes optional prune; interrupted maintenance is never
replayed. Native restic locking remains the external-client boundary. These checks
are conservative gates, not a transaction spanning concurrent external clients.

### Opt-in worker supervision

`worker_service.rs` owns service rendering, conservative installation and read-only
readiness inspection. Settings uses the single-flight inspection cache and legacy
operation worker so filesystem and systemd calls stay outside rendering. Installation
never starts another execution owner and never exports secrets or enables lingering.
`worker run --supervised` refuses desktop promotion and keeps the existing private
monitor protocol available; the single journal/execution owner and native restic
locks are unchanged. Service lifecycle and limits are documented in the worker guide.

### Locally trusted backup hooks

`backup_hooks.rs` separates hook configuration from local approval receipts.
Versioned fingerprints bind the plan tag, provider config, time limit, selected
paths and bounded script bytes. Descriptor-based inspection rejects symlinks,
non-regular files and group/other-writable scripts. The executor checks approval
before preparing pinned copies, then runs `/bin/sh` through the bounded shared
process runner with an explicit cleared environment. Script output is discarded
and error wrapping never forwards its captured text. This is a trusted-code feature,
not a sandbox against the user's own code or its dependencies.

The plan editor's review/approval I/O runs off-thread; saved/imported plan data has
no trust bit. Source monitoring and the headless worker hold unapproved plans.
Operations run pre-hooks only after local preflight and post-hooks only after
restic success. Post-hook failure produces a failed job containing the saved
snapshot result, so automatic retention cannot follow. Cloned destination plans
clear hooks; interrupted runs retain the existing no-replay recovery contract.

Plan files containing configured hooks are saved as version 2. This deliberately
fails closed in older clients, whose version-1 reader would otherwise ignore an
unknown hook field. Current readers accept both versions; removing all hooks saves
version 1 again. The format version is adopted only after the atomic write succeeds.
