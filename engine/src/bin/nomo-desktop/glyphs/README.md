Nomo Desktop's menu bar and tray glyphs (NOM-337 macOS, NOM-339 Windows), approved 9 Dec 2026: `tray/mac.rs` embeds the two
`menubar-*@2x.png` (one-colour templates macOS tints), `tray/windows.rs` the two `tray-*.ico` (colour, glass finish, 16 to 64 px
frames for 100% to 400% scaling). The SVGs are their source. Under `src/` so the build stamp covers them.
Regenerate from this folder: `uv run python gen.py` (writes `mac-*.svg`, `win-*.svg` and, through `rsvg-convert`, the
`tray-*.ico`), then `for s in connected disconnected; do rsvg-convert -w 32 -h 32 mac-$s.svg -o menubar-$s@2x.png; done`.
The `.ico` frames match the approved files in NOM-337's attachment pixel for pixel (only the PNG encoding inside differs).

`app-icon.ico` is Nomo Desktop's Windows app icon (NOM-341), not a tray glyph: `engine/build.rs` links it into
`nomo-desktop.exe` as its icon resource, and the installer (`installer/windows/nomo-desktop.iss`) uses it for Setup.
Its source is the light render `nomo-macos-Default.png` in NOM-341's "Nomo Desktop app icon" attachment (the owner's
Icon Composer file); regenerate with `uv run --with pillow --with pyoxipng python app_icon.py <that png>`.
