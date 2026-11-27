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

No systemd units or after-logout controls are installed by this feature. A future
readiness check must separately assess session persistence, credentials, SSH/cloud
authentication, source mounts and network availability. Lingering alone is not proof
that a plan can run after logout, and no backup runs while the computer is powered off.
