Nomo Desktop's menu bar glyphs (NOM-337). `tray.rs` embeds the two `menubar-*@2x.png` files; the SVGs are their source.
Regenerate from this folder: `uv run python gen.py` (writes `mac-*.svg` and `win-*.svg`), then
`for s in connected disconnected; do rsvg-convert -w 32 -h 32 mac-$s.svg -o menubar-$s@2x.png; done` (16 px 1x and Windows .ico: NOM-339).
