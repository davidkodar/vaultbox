## Vaultbox compatibility patch

Based on smithay-clipboard 0.7.3 from crates.io (MIT; see LICENSE).
The upstream clipboard implementation is retained. `src/file_drop.rs` adds an
opt-in, bounded incoming URI-list subscription on the existing data device;
`state.rs` forwards drag enter/drop callbacks and flushes negotiation requests.
This avoids competing clipboard and drag receivers on compositors that deliver
those events to only one data device. No outgoing drags or clipboard contents
are exposed by the added API. Vaultbox always requests Copy. A finish request
is sent only when the compositor has explicitly selected Copy, so a missing
or Move action can never request deletion of local source files.

Remove this patch when the native window stack supports incoming Wayland drops
without competing with its clipboard device. Verify both drag/drop and clipboard
copy/paste on native Wayland before removing it.

---

[![crates.io](https://img.shields.io/crates/v/smithay-clipboard.svg)](https://crates.io/crates/smithay-clipboard)


# Smithay Clipboard

This crate provides access to the Wayland clipboard for applications
already using some sort of GUI toolkit or a windowing library, like
[winit](https://github.com/rust-windowing/winit), since you should
have some surface around to receive keyboard/pointer events.

If you want to access clipboard from the CLI or to write clipboard manager,
this is not what you're looking for.

## Documentation

The documentation for the master branch is [available online](https://smithay.github.io/smithay-clipboard/).

The documentation for the releases can be found on [docs.rs](https://docs.rs/smithay-clipboard).

## Contact Us

If you have questions or want to discuss the project with us, join our chatroom on matrix:
[#sctk:matrix.org](https://matrix.to/#/#sctk:matrix.org).
