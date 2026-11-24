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
`gio`. Install the workflow prerequisites before running them. Core checks can be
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

## Provider protocol checks

Run `cargo test --locked --bin vaultbox provider_tests -- --ignored` with local TCP
sockets allowed, rclone and ssh-keygen installed. These use isolated loopback SFTP
and WebDAV servers, generated fixture credentials and the actual operation executor.
The SFTP and connector-catalog checks require rclone with `host_keys` and all
advertised backends; WebDAV also runs in CI. See the
[provider support matrix](docs/PROVIDER_SUPPORT.md) for scope and real-account acceptance.

## Review expectations

Explain the user-visible problem, resulting behavior and meaningful validation.
Preserve existing storage, credentials and custom service files. Test failure and
interruption paths for operations that can modify data. Native visual checks should
cover relevant appearance modes and constrained layouts, in addition to unit tests.

Do not commit personal profiles, tokens, keys, passwords, runtime state, logs,
screenshots, plans, research or session notes. Keep working material outside the
repository and review `git diff --cached` before committing.

Commits use the contributor's git identity and a sign-off:

```sh
git commit -s
```

Do not add automated co-author trailers or generated-by footers. The sign-off must
be made by someone entitled to submit the change; it is not a substitute for review.
