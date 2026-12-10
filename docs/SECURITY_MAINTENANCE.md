# Dependency security policy

The **Dependency security** workflow runs on pushes, pull requests, weekly and on
manual request. It installs pinned `cargo-audit` 0.23.0 and fetches the current
RustSec database into a fresh temporary directory. Fetch/parse failures fail the
check. `--deny warnings` includes unsoundness advisories as well as vulnerabilities.

`bin/audit-dependencies.py` rejects affected vulnerabilities and unreviewed warnings.
No vulnerability exceptions are configured. These exact maintenance-only notices
were reviewed on 2026-11-29 and expire on **2027-02-28**:

| Advisory | Package/version | Reason and migration |
|---|---|---|
| RUSTSEC-2024-0436 | paste 1.0.15 | Lockfile dependency, inactive on the current Linux target. Remove through the parent dependency upgrade. |
| RUSTSEC-2026-0192 | ttf-parser 0.25.1 | Font stack through ab_glyph/egui. Upgrade the parent stack with font/rendering verification. |
| RUSTSEC-2026-0370 | zvariant 5.15.1 | Standalone crate merged into zbus 6; migrate with portal/tray parents. |
| RUSTSEC-2026-0371 | zbus_names 4.3.5 | Same zbus migration; verify portal and tray behavior. |
| RUSTSEC-2026-0372 | zvariant_derive 5.15.1 | Same zbus migration; no blanket warning suppression. |

These notices remain visible in CI output. A new advisory, a different package or
version, an unsoundness/vulnerability classification, or expiration fails the gate.
Renewal requires an explicit review; do not turn off the gate to make CI green.
The policy tests exercise unknown findings, vulnerabilities and expiration.

RustSec checks Rust dependencies, not system rclone/restic/SSH binaries. Vaultbox
separately reports runtime versions. The reviewed rclone security baseline is 1.76.0,
covering GHSA-m97j-7x65-wh93 and GHSA-f8p4-8g4j-q3m2. Keep runtime tools current using
the distribution's supported package sources and validate provider compatibility.

Checksums verify agreement with a release record; they are not an independent
signature or a guarantee against compromise of the release publisher. This policy
also does not replace security review, negative testing, or recovery rehearsals.

## Integration and release gates

The normal Checks workflow installs a checksum-pinned rclone 1.76.0 test binary
without replacing the runner's system executable. It runs the complete loopback
provider suite, including SSH host pinning and negative TLS/override checks, plus
mount lifecycle tests against the runner's systemd user manager. No real cloud
accounts or user credentials are needed.

The Release artifacts workflow builds the exact checked-out commit in an Arch
container using the existing PKGBUILD, checks the package, and prepares both Arch
and portable archives, natively for x86_64 and aarch64 (`bin/ci-build-release`).
No official Arch container image exists for aarch64, so `bin/ci-alarm-image`
builds one from the Arch Linux ARM root filesystem and refuses it unless it is
signed by the pinned Arch Linux ARM Build System key
(`packaging/ci/archlinuxarm-builder.asc`, fingerprint in
`archlinuxarm-builder.fingerprint`). That download uses HTTP because the mirror's
certificate does not match its name; the signature is the trust anchor. On a
matching version tag the workflow requires both architectures, writes one
`SHA256SUMS` for all assets, attests the exact artifacts and creates a draft
GitHub release. A manual branch run builds and checks artifacts
without publishing a release. The container's system packages are rolling; build
provenance is evidence of source and workflow identity, not a claim of bit-for-bit
reproducibility across dates.

Before publishing the draft, review its assets and smoke-test OmaStore, then record
each architecture's package checksum in `packaging/published-releases.json` and
regenerate the download documentation (`bin/update-release-docs.py --artifact`
once per package). That also regenerates the single-architecture
`packaging/published-release.json` that Vaultbox 0.3.x reads; never edit it by
hand. Existing published releases are not retroactively attested by this change.
Users can verify future artifacts with `gh attestation verify <artifact> --repo
davidkodar/vaultbox`. The installed artifact must be the exact attested file.

## Local push gate

Maintainers enable the checked-in gate with `git config core.hooksPath .githooks`.
It rejects dirty worktrees, outgoing revisions other than the checked-out commit,
and release tags that disagree with Cargo. `bin/check-before-push` then checks
release metadata, formatting, Python tests, Clippy, the Rust suite and real
loopback provider contracts, stopping on the first failure. Workflow edits also
require actionlint. It never performs a push itself and never bypasses failures.
The integration tests require a Linux desktop user manager and installed test
tools; resolve missing prerequisites before pushing. GitHub CI remains required
because its environment and dependency-advisory database can differ locally.

## Credential and release boundaries

See [credential and transport compatibility](SECURITY_MIGRATION.md) for the
post-0.3.6 password channel, legacy metadata handling, endpoint rules and native
provenance verification. Maintenance-only RustSec exceptions remain scoped and
expiring; none permits a known vulnerability or unsoundness advisory.
