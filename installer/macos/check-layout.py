# check-layout.py <dir>: the dmg window's layout (NOM-398) as layout.sh hands it on, <dir>/DS_Store and
# <dir>/background.tiff, read with ds_store and mac_alias (no Finder): the window, the view, the two icon
# positions and the background picture. The picture is an alias that names the volume "Nomo" and the path
# /.background.tiff on it. tools/sign-macos.sh makes that volume from a folder, so the alias finds the
# picture there by the volume's name and the path (checked with mac_alias on a finished dmg: name, folder,
# path and file number agree, only the volume's creation date is the layout image's). Runs in layout.sh only.
# With <committed-dir> (layout.sh's second argument, the dmg-layout CI check) it also compares <dir> with the
# committed files: background.tiff byte for byte (tiffutil's output is stable); DS_Store record by record and
# byte for byte, except the background alias's four creation-date fields (the layout image's volume and file,
# in seconds and in 1/65536 s), which dmgbuild writes anew on every run. Exits 1 on a mismatch.
import os
import struct
import sys

from ds_store import DSStore
from mac_alias import Alias
from mac_alias.utils import mac_epoch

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
    """The DS_Store's records, the background alias decoded whole (appinfo, version, extra tags too) with its
    per-run creation dates left out."""
    out = []
    with DSStore.open(os.path.join(dir, "DS_Store"), "r") as d:
        for e in d:
            value = e.value
            if e.code == b"icvp":
                value = dict(value)
                alias = Alias.from_bytes(value["backgroundImageAlias"])
                alias.volume.creation_date = alias.target.creation_date = None
                value["backgroundImageAlias"] = repr(
                    (alias.appinfo, alias.version, alias.extra, vars(alias.volume), vars(alias.target))
                )
            out.append((e.filename, e.code, value))
    return out


# The alias record (version 2, as mac_alias writes it): a 150-byte fixed part, then (tag, length, value) items,
# each value padded to an even length, ended by tag -1. The fixed part holds the volume's creation date at 38 and
# the file's at 118 (4 bytes each, seconds since 1904); tags 16 and 17 hold the same two dates at 1/65536 s.
FIXED = struct.calcsize(">4shh") + struct.calcsize(">h28pI2shI64pII4s4shhI2s10s")
DATE_TAGS = (16, 17)


def date_bytes(alias_bytes):
    """The offsets, inside the alias record, of its four creation-date fields (and nothing else)."""
    alias = Alias.from_bytes(alias_bytes)
    if alias.version != 2 or FIXED != 150:
        raise ValueError(f"alias version {alias.version}: not the record layout this check knows")
    seconds = lambda when: int((when - mac_epoch).total_seconds())
    for at, when in ((38, alias.volume.creation_date), (118, alias.target.creation_date)):
        if struct.unpack(">I", alias_bytes[at : at + 4])[0] != seconds(when):
            raise ValueError(f"the alias's date is not at byte {at}")
    offsets = set(range(38, 42)) | set(range(118, 122))
    at, seen = FIXED, []
    while True:
        tag, length = struct.unpack(">hh", alias_bytes[at : at + 4])
        if tag == -1:
            break
        if tag in DATE_TAGS:
            if length != 8:
                raise ValueError(f"alias tag {tag} is {length} bytes, not 8")
            offsets |= set(range(at + 4, at + 12))
            seen.append(tag)
        at += 4 + length + (length & 1)
    if sorted(seen) != list(DATE_TAGS):
        raise ValueError(f"the alias's date tags are {seen}, want {list(DATE_TAGS)}")
    return offsets


def ds_store_bytes_match(new_dir, committed_dir):
    """The two DS_Store files byte for byte, apart from the alias's four creation-date fields: same length, the
    alias at the same place, and every other byte equal (no extra tag, nothing in the file's unused space)."""
    files = []
    for dir in (new_dir, committed_dir):
        path = os.path.join(dir, "DS_Store")
        with open(path, "rb") as f:
            data = f.read()
        with DSStore.open(path, "r") as d:
            alias = d["."]["icvp"]["backgroundImageAlias"]
        at = data.find(alias)
        if at < 0 or data.find(alias, at + 1) >= 0:
            return f"{path}: its background alias is not in the file exactly once"
        files.append((data, alias, at))
    (a, alias_a, at_a), (b, alias_b, at_b) = files
    if len(a) != len(b) or len(alias_a) != len(alias_b) or at_a != at_b:
        return f"lengths or the alias's place differ ({len(a)}/{len(b)} bytes, alias {len(alias_a)}/{len(alias_b)} at {at_a}/{at_b})"
    allowed = {at_a + o for o in date_bytes(alias_a) & date_bytes(alias_b)}
    other = [i for i in range(len(a)) if a[i] != b[i] and i not in allowed]
    return f"{len(other)} bytes differ outside the alias's dates (first at {other[0]})" if other else None


if committed is not None:
    with open(os.path.join(src, "background.tiff"), "rb") as a, open(os.path.join(committed, "background.tiff"), "rb") as b:
        want("background.tiff is the committed one", a.read() == b.read(), True)
    want("DS_Store records are the committed ones (the alias's dates aside)", records(src) == records(committed), True)
    problem = ds_store_bytes_match(src, committed)
    want("DS_Store bytes are the committed ones (the alias's dates aside)", problem is None, True)
    if problem:
        bad.append(problem)

if bad:
    print("\n".join(["dmg layout check FAILED:"] + bad), file=sys.stderr)
    sys.exit(1)
print("dmg layout check: ok")
