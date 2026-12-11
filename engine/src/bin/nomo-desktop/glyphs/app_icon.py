# Nomo Desktop's Windows app icon (NOM-341): the exe's icon resource (engine/build.rs) and the installer's.
# Source: the light render `nomo-macos-Default.png` (1024 px) in NOM-341's "Nomo Desktop app icon" attachment.
#   uv run --with pillow python app_icon.py nomo-macos-Default.png
# Writes app-icon.ico beside this file: 16 to 48 px for lists and the taskbar, 256 px for Explorer's large views
# (Windows scales the 256 frame down for anything between). Every frame a PNG, optimised: the exe's 1 MiB budget.
import io, pathlib, struct, sys
from PIL import Image

SIZES = [16, 20, 24, 32, 40, 48, 256]
src = Image.open(sys.argv[1]).convert("RGBA")
src.info.pop("icc_profile", None)  # sRGB anyway; the profile alone was 300+ bytes a frame
frames = []
for s in SIZES:
    buf = io.BytesIO()
    src.resize((s, s), Image.LANCZOS).save(buf, "PNG", optimize=True, icc_profile=None)
    frames.append(buf.getvalue())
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
