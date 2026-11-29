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
