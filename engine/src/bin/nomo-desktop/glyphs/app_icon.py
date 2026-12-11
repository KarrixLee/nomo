# Nomo Desktop's Windows app icon (NOM-341): the exe's icon resource (engine/build.rs) and the installer's.
# Source: the light render `nomo-macos-Default.png` (1024 px) in NOM-341's "Nomo Desktop app icon" attachment.
#   uv run --with pillow --with pyoxipng python app_icon.py nomo-macos-Default.png
# Writes app-icon.ico beside this file: the sizes Windows asks for at 100% scaling, 16, 24, 32 and 48 px (lists,
# the taskbar, Alt+Tab), and 256 px for Explorer's large views (Windows scales the nearest frame for anything
# between). Every frame a PNG, recompressed losslessly (oxipng with zopfli, metadata stripped): the exe's 1 MiB budget.
import io, pathlib, struct, sys
import oxipng
from PIL import Image

SIZES = [16, 24, 32, 48, 256]
src = Image.open(sys.argv[1]).convert("RGBA")
src.info.pop("icc_profile", None)  # sRGB anyway; the profile alone was 300+ bytes a frame
frames = []
for s in SIZES:
    buf = io.BytesIO()
    src.resize((s, s), Image.LANCZOS).save(buf, "PNG", optimize=True, icc_profile=None)
    frames.append(oxipng.optimize_from_memory(
        buf.getvalue(), level=6, strip=oxipng.StripChunks.all(), deflate=oxipng.Deflaters.zopfli(15)))
out = bytearray(struct.pack("<HHH", 0, 1, len(SIZES)))
offset = 6 + 16 * len(SIZES)
for s, png in zip(SIZES, frames):
    # A width or height of 256 is written as 0.
    out += struct.pack("<BBBBHHII", s % 256, s % 256, 0, 0, 1, 32, len(png), offset)
    offset += len(png)
for png in frames:
    out += png
pathlib.Path(__file__).with_name("app-icon.ico").write_bytes(out)
print(f"app-icon.ico {len(out)} bytes")
