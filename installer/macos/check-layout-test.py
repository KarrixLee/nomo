# check-layout-test.py <committed-dir>: check-layout.py's comparison must refuse a DS_Store that decodes the same
# but is not the same file (review of NOM-398): one with an extra tag in the background alias, one with bytes
# written into the file's unused space. And it accepts the committed files themselves. layout.sh runs this in
# the dmg-layout CI check, in its throwaway venv. Exits 1 when check-layout.py lets a changed file through.
import os
import shutil
import subprocess
import sys
import tempfile

from ds_store import DSStore
from mac_alias import Alias

HERE = os.path.dirname(os.path.abspath(__file__))
committed = sys.argv[1]
failed = []


def records(path):
    with DSStore.open(path, "r") as d:
        return [(e.filename, e.code, e.value) for e in d]


def check(name, mutate, ok):
    with tempfile.TemporaryDirectory() as tmp:
        dir = os.path.join(tmp, "layout")
        shutil.copytree(committed, dir)
        mutate(os.path.join(dir, "DS_Store"))
        r = subprocess.run([sys.executable, "-I", os.path.join(HERE, "check-layout.py"), dir, committed], capture_output=True, text=True)
    print(f"{name}: check-layout.py exit {r.returncode}")
    if (r.returncode == 0) != ok:
        failed.append(f"{name}: check-layout.py exited {r.returncode}, want {'0' if ok else '1'}\n{r.stdout}{r.stderr}")


def extra_alias_tag(path):
    with DSStore.open(path, "r+") as d:
        icvp = d["."]["icvp"]
        alias = Alias.from_bytes(icvp["backgroundImageAlias"])
        alias.extra.append((99, b"from elsewhere"))
        icvp["backgroundImageAlias"] = alias.to_bytes()
        d["."]["icvp"] = icvp


def unused_space(path):
    before = records(path)
    with open(path, "rb") as f:
        data = bytearray(f.read())
    # A run of zeros from the end back: free blocks of the file's buddy allocator. Proven unused below: the
    # records read back the same.
    at = data.rfind(bytes(64))
    if at < 0:
        raise SystemExit("no 64 zero bytes in the DS_Store to write into")
    data[at + 16 : at + 24] = b"elsewhere"[:8]
    with open(path, "wb") as f:
        f.write(data)
    if records(path) != before:
        raise SystemExit("the bytes written were not in unused space")


check("the committed files", lambda path: None, ok=True)
check("an extra tag in the background alias", extra_alias_tag, ok=False)
check("bytes in the file's unused space", unused_space, ok=False)
if failed:
    print("\n".join(["check-layout-test FAILED:"] + failed), file=sys.stderr)
    sys.exit(1)
print("check-layout-test: ok")
