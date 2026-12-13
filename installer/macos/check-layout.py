# check-layout.py <dir>: the dmg window's layout (NOM-398) as layout.sh hands it on, <dir>/DS_Store and
# <dir>/background.tiff, read with ds_store and mac_alias (no Finder): the window, the view, the two icon
# positions and the background picture. The picture is an alias that names the volume "Nomo" and the path
# /.background.tiff on it. tools/sign-macos.sh makes that volume from a folder, so the alias finds the
# picture there by the volume's name and the path (checked with mac_alias on a finished dmg: name, folder,
# path and file number agree, only the volume's creation date is the layout image's). Runs in layout.sh only.
# With <committed-dir> (layout.sh's second argument, the dmg-layout CI check) it also compares <dir> with the
# committed files: background.tiff byte for byte (tiffutil's output is stable); DS_Store record by record,
# the background alias with its two creation dates (the layout image's volume and file, new on every run)
# left out, as dmgbuild writes those 8 bytes anew each time. Exits 1 on a mismatch.
import os
import sys

from ds_store import DSStore
from mac_alias import Alias

src = sys.argv[1]
committed = sys.argv[2] if len(sys.argv) > 2 else None
bad = []


def want(what, got, expected):
    print(f"{what}: {got!r}")
    if got != expected:
        bad.append(f"{what} is {got!r}, want {expected!r}")


with DSStore.open(os.path.join(src, "DS_Store"), "r") as d:
    bwsp, icvp = d["."]["bwsp"], d["."]["icvp"]
    want("window", bwsp["WindowBounds"], "{{200, 120}, {600, 428}}")
    for bar in ("ShowToolbar", "ShowSidebar", "ShowPathbar", "ShowStatusBar", "ShowTabView"):
        want(bar, bwsp[bar], False)
    want("icon size", icvp["iconSize"], 128.0)
    want("text size", icvp["textSize"], 13.0)
    want("labels below", icvp["labelOnBottom"], True)
    want("arrange by", icvp["arrangeBy"], "none")
    want("background type (2: a picture)", icvp["backgroundType"], 2)
    alias = Alias.from_bytes(icvp["backgroundImageAlias"])
    want("background picture", alias.target.filename, ".background.tiff")
    want("on the volume", alias.volume.name, "Nomo")
    want("in the folder (2: the volume's root)", alias.target.folder_cnid, 2)
    want("its path", alias.target.posix_path, "/.background.tiff")
    want("its Carbon path", alias.target.carbon_path, b"Nomo:.background.tiff")
    want("Nomo.app at", d["Nomo.app"]["Iloc"], (160, 196))
    want("Applications at", d["Applications"]["Iloc"], (440, 196))

with open(os.path.join(src, "background.tiff"), "rb") as f:
    want("background.tiff is a TIFF", f.read(4) in (b"MM\x00*", b"II*\x00"), True)


def records(dir):
    """The DS_Store's records, with the alias's two per-run creation dates set to one value."""
    out = []
    with DSStore.open(os.path.join(dir, "DS_Store"), "r") as d:
        for e in d:
            value = e.value
            if e.code == b"icvp":
                value = dict(value)
                alias = Alias.from_bytes(value["backgroundImageAlias"])
                alias.volume.creation_date = alias.target.creation_date = None
                value["backgroundImageAlias"] = repr(vars(alias.volume)) + repr(vars(alias.target))
            out.append((e.filename, e.code, value))
    return out


if committed is not None:
    with open(os.path.join(src, "background.tiff"), "rb") as a, open(os.path.join(committed, "background.tiff"), "rb") as b:
        want("background.tiff is the committed one", a.read() == b.read(), True)
    same = records(src) == records(committed)
    want("DS_Store is the committed one (the alias's dates aside)", same, True)

if bad:
    print("\n".join(["dmg layout check FAILED:"] + bad), file=sys.stderr)
    sys.exit(1)
print("dmg layout check: ok")
