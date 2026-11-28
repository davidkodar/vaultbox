# Third-party licenses

Vaultbox itself is GPL-3.0-only, copyright © 2026 David Bolin. Dependencies,
embedded fonts and provider marks keep their original copyrights and licenses.

`bin/third-party-licenses.py` collects the license files from the locked Cargo
sources, including the Ubuntu Font Licence and Open Font License used by egui's
bundled fonts. For crates publishing only an Apache-2.0 SPDX declaration (or an
MIT OR Apache-2.0 choice), it includes the Apache-2.0 text here. Provider artwork
provenance and CC0 terms are included separately. The inventory conservatively
includes resolved optional and build dependencies as well as runtime dependencies.

Generate the notices after fetching the locked dependencies:

```sh
python3 bin/third-party-licenses.py --target x86_64-unknown-linux-gnu \
  --output target/THIRD_PARTY_LICENSES.txt
```

Arch packages install the resulting file under `/usr/share/licenses/vaultbox/`.
Portable release archives also include it. Regenerate it whenever Cargo.lock or
bundled artwork changes. This does not relicense third-party code under Vaultbox's
license. Earlier revisions explicitly released under MIT retain that license.
