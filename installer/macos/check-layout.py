# check-layout.py <mountpoint>: the dmg window's layout (NOM-398), read from a mounted dmg's .DS_Store with
# ds_store (no Finder): the window, the view, the two icon positions and the background picture. layout.sh
# runs it on the layout it built, and release-build.yml's dry run on the finished dmg. Exits 1 on a mismatch.
import os
import sys

from ds_store import DSStore
from mac_alias import Alias

mnt = sys.argv[1]
bad = []


def want(what, got, expected):
    print(f"{what}: {got!r}")
    if got != expected:
        bad.append(f"{what} is {got!r}, want {expected!r}")


with DSStore.open(os.path.join(mnt, ".DS_Store"), "r") as d:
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
    want("Nomo.app at", d["Nomo.app"]["Iloc"], (160, 196))
    want("Applications at", d["Applications"]["Iloc"], (440, 196))

want("background picture present", os.path.isfile(os.path.join(mnt, ".background.tiff")), True)
want("Applications links to", os.readlink(os.path.join(mnt, "Applications")), "/Applications")
if bad:
    print("\n".join(["dmg layout check FAILED:"] + bad), file=sys.stderr)
    sys.exit(1)
print("dmg layout check: ok")
