# Optional headless worker preview

The normal Vaultbox desktop workflow has not changed: closing its window offers
background operation or quitting. Most users should keep using that workflow.
Running after logout is an advanced, separate requirement, not a default.

Vaultbox also has an opt-in worker that executes enabled saved backup plans without
creating a display, tray or desktop-keyring connection. It uses the same durable
job runtime and scheduling rules as the desktop app. This is an early preview,
not yet a transparent replacement for every desktop feature.

## Try it deliberately

Finish any running operations and fully quit the desktop app first. Then run:

```sh
vaultbox worker run
```

This runs in the foreground. Keep that terminal/process alive. It does not install
a service, enable login startup, change lingering, or guarantee survival after logout.
Enabled, due plans can start immediately; missed intervals catch up once rather
than building a backlog. Disabled plans remain disabled.

Open Vaultbox normally while a worker started in your graphical session is running.
The same process opens the full desktop using its existing runtime: active backups,
queue locks and progress continue without restarting. You can browse, configure and
unlock credentials through the normal desktop. Closing the window offers the usual
background/quit choices. A failed window creation leaves backups running.

This is an in-process transition to the resident desktop, not a separate remote GUI
client. After it succeeds, use the desktop/tray controls; the worker control socket
has closed. Existing unattended jobs keep their original authentication restrictions.
Keyring access resumes through the normal desktop workflow; secrets never travel
through the control socket.

If the worker started without a graphical display, Vaultbox opens a limited monitoring
window instead. It shows up to 100 plans and recent jobs, with off-thread status polling.
It can pause/resume schedules, finish the current backup and stop, or cancel and stop.
Closing that monitor leaves the worker running. Stop that worker before reopening the
full app. Pause lasts for the process lifetime and does not edit saved plans.

## Credential requirements

This preview admits local filesystem and SFTP repositories with an explicitly
configured backup password file. The file must be an absolute, regular, non-symlink
file owned by your user, with no group/other access, at most 64 KiB, and one nonempty
password line. Mode `0600` is the usual choice. It is still **plaintext on disk**:
private permissions are access control, not encryption. Do not create such a file
just to enable this preview unless that trade-off fits your security requirements.

The worker never exports desktop-wallet passwords, invokes a wallet unlock prompt,
or substitutes plaintext cloud keys. Plans using only the desktop keyring remain
held. Cloud backends and encrypted cloud configuration unlocking are not supported
by the worker yet; keep using the normal desktop workflow for those plans.

Passwords are reread and validated before execution, passed through the existing
in-memory credential path, and never put into socket messages or command arguments.
Inherited restic password overrides are removed for worker commands. SFTP uses
batch authentication, strict host-key checking and connection/liveness timeouts.
An unavailable encrypted SSH key or agent causes a visible failure, not an interactive
password prompt. The transport uses restic's documented
[`sftp.args` option](https://restic.readthedocs.io/en/stable/030_preparing_a_new_repo.html#sftp).

## Status and lifecycle commands

```sh
vaultbox worker status
vaultbox worker status --json
vaultbox worker pause
vaultbox worker resume
vaultbox worker stop
vaultbox worker cancel-and-stop
```

`stop` finishes the current backup; `cancel-and-stop` requests cancellation.
Both cancel queued runs before exiting. SIGINT/SIGTERM request cancellation and
wait for durable completion. A power loss or forced kill can still leave an unknown
result: startup marks unfinished jobs Interrupted and requires review in the main
app. No repository locks are automatically removed and no write is automatically
replayed.

If a control reply is lost, inspect status before retrying. Controls are tied to a
specific worker instance; a stale window cannot accidentally control a replacement.
For a nondefault configuration, prepend the same `--config /absolute/path` to every
command and GUI launch.

## Security and remaining limits

The application and journal locks prevent another Vaultbox execution owner from
starting. External restic processes and other computers still depend on restic's
repository locks. Local locking cannot eliminate those conflicts.

The private Unix socket lives under `$XDG_RUNTIME_DIR`, verifies peer UID in both
directions, and enforces message limits and I/O timeouts. The runtime directory must
be private, user-owned and not a symlink. Socket access is not protection against
malware running as your user or root. Status includes private filenames; treat it
like Activity output when sharing.

The foreground command does not install a service. Version 0.3.6 and later also
provide the opt-in service below. Lingering alone is not proof that a plan can run
after logout, and no backup runs while the computer is powered off.

## Optional background service (since 0.3.6)

Open **Settings → Background → Advanced background service**. Readiness checks run
off the GUI thread and inspect saved plans, supported credentials, source folders,
remembered drive identities, provider configuration, service state and user-session
persistence. They do not connect to repositories or test SSH authentication.
Network wait configuration is shown; the normal runtime still enforces network,
laptop, source-drive and interrupted-job review gates at execution time.

1. Disable desktop **Login startup** so two owners do not compete at sign-in.
2. Resolve enabled plans' readiness issues. This preview supports local/SFTP plans
   with an **existing private plaintext password file**; it never creates that file
   or exports wallet credentials. Disabled plans remain disabled.
3. Choose **Enable background worker service**. This writes a private managed
   `vaultbox-worker.service` and enables it for future user sessions. It does **not**
   start the worker, stop the desktop, or change lingering. Customized units and
   units for another binary/configuration are preserved and reported for review.
4. Finish current jobs and fully quit Vaultbox. Then run the copyable command:
   `systemctl --user start vaultbox-worker.service`.
5. Reopen Vaultbox to monitor backups. A supervised worker always remains headless,
   even if the user manager has inherited a graphical display. Closing its monitor
   leaves backups running. This preview monitor cannot edit storage or plans.

Equivalent native CLI commands (prepend `--config /absolute/path` when needed):

```sh
vaultbox worker service status
vaultbox worker service unit     # print the generated unit without installing
vaultbox worker service install  # enable future startup; does not start now
```

The service runs one resident worker, using saved plan intervals and the existing
catch-up-once rules. It does not create per-plan timers or duplicate backup logic.
It uses the executable running the installer: keep that path available, or review
and regenerate the unit if moving a source build. Normal in-place package upgrades
keep the path; stop the old worker and restart the service to use an updated binary.
Only one service/configuration is supported per user, matching the execution lock.
The generated unit records HOME and the XDG directory paths, keeping the worker
on the same plans and journal as the desktop. It does not copy other session
environment variables or credentials. If those directories are moved or become
unavailable after logout, review the unit before using the service.

To return to normal desktop use, choose **Finish and stop** in the monitor (or
`vaultbox worker stop`), then run `systemctl --user disable vaultbox-worker.service`.
Open Vaultbox again. The disabled unit stays on disk for review. Disabling startup
does not cancel a running backup. For emergency cancellation use the monitor's
explicit cancel-and-stop action. A systemd stop/shutdown sends SIGTERM: the worker
cancels the active job and saves its result; after 120 seconds systemd may kill it.
Forced termination or power loss still requires interrupted-job review. There is
no automatic process restart loop, which avoids retrying failed startup or
interrupted work without review. If the service fails, inspect
`systemctl --user status vaultbox-worker.service` and start it after resolving the
problem. An already-open desktop causes a safe ownership-conflict failure.

**Check your own session dependencies.** Graphical logout/login and reboot were
tested on Arch Linux with XFCE, LightDM and GNOME Keyring: the user service stopped
without lingering, and a password-file plan ran with lingering enabled. Completed
backups were not replayed after restart, and restored test data was verified.
Other desktops and credential arrangements may differ. Even `Linger=yes` does not prove that the
password file, home directory, SSH agent, NAS/USB mounts or network survives logout.
Vaultbox does not enable lingering, weaken SSH checks, or claim a backup was made
when a prerequisite is missing. Prefer the normal tray workflow unless you need
this advanced mode. See systemd's [user persistence documentation](https://www.freedesktop.org/software/systemd/man/latest/loginctl.html)
and [service lifecycle documentation](https://www.freedesktop.org/software/systemd/man/latest/systemd.service.html).


### Plans with backup scripts

Version 0.3.6 and later also enforce local hook approval before admitting scheduled plans.
Scripts are never trusted because a plan was loaded or copied. Review and authorize
scripts in the native plan editor (or with `vaultbox hooks review/trust`) before
using the worker. They run with the same restricted environment and failure rules
as desktop backups; see [Trusted backup scripts](USER_GUIDE.md#trusted-backup-scripts-since-036).
