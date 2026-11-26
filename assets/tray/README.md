# Tray icon fallbacks

These bundled images are rendered from `packaging/vaultbox.svg` at 16, 22,
32 and 48 pixels. StatusNotifier uses raw ARGB32 in network byte order
(alpha, red, green, blue), with no header. They allow tray hosts to display
Vaultbox even when the installed icon cannot be resolved by name.

To regenerate, render the SVG using `rsvg-convert -w SIZE -h SIZE`, convert
that PNG to 8-bit RGBA using `magick png:- -depth 8 rgba:-`, then reorder each
four-byte pixel from R,G,B,A to A,R,G,B. No runtime image tools are required.
