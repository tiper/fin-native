"""Run upstream's last-use test on the pinned parser before and after the patch."""
import hashlib
import os
from pathlib import Path
import subprocess
import tempfile

from deps import apply_patch

UPSTREAM = ("https://raw.githubusercontent.com/josippapez/dts_restore_plus/"
            "c194014531be0532bd05d025612a21706adc86dd/webos25/restore/src/test/")


def fetch(url, digest, path):
    subprocess.run(["curl", "-fsSL", "--retry", "3", url, "-o", path], check=True)
    if hashlib.sha256(path.read_bytes()).hexdigest() != digest:
        raise SystemExit(f"checksum mismatch for {path.name}")


with tempfile.TemporaryDirectory() as tmp:
    root = Path(tmp)
    (root / "test").mkdir()
    test = root / "test/test-felshvc-kept.c"
    film = root / "film.hevc"
    fetch(UPSTREAM + test.name, "a1ac3af6459b14c13079dde94cfd8396429b604dd8a31d274ef66e6e4e578957", test)
    fetch(UPSTREAM + "dovifel/film.hevc", "4fc6097c5ab5603530e2115ed4c68a6a55b6a956b23f7ddcf8802ad6425841c0", film)
    for line in Path("ci/fel-sources.txt").read_text().splitlines():
        digest, url = line.split()
        if Path(url).name in ("felshvc.c", "felshvc.h"):
            fetch(url, digest, root / Path(url).name)

    for patched in (False, True):
        if patched:
            apply_patch(root, Path("ci/fel-last-use.patch"))
        for spare in (4, 2):
            exe = root / "kept"
            subprocess.run([os.environ.get("CC", "cc"), "-std=gnu11", "-DFELSHVC_WEBOS6=1",
                            f"-DSPARE_BUFFERS={spare}", test, "-lm", "-o", exe], check=True)
            result = subprocess.run([exe, film], capture_output=True, text=True)
            print(f"patched={patched} spare={spare}", result.stdout, sep="\n", end="", flush=True)
            # Both decoder forms must emit every frame. A crash or missing input
            # must never count as reproducing the original retention failure.
            expected = "0 times" if patched else "52 times"
            rows = result.stdout.splitlines()
            if (result.returncode != (0 if patched else 1) or len(rows) != 2 or
                    any("48 film frames" not in row or f", {expected} one is kept" not in row
                        for row in rows)):
                raise SystemExit(f"unexpected last-use result: {result.stderr}")
