"""The 0.x servers beside the 1.x ones, for the walks that begin with a real 0.x app: Navidrome and a 0.x Nexus
server, brought up by the kit as it was before the 1.x series (OLD_KIT, taken from this repository's history),
under names, ports and a folder of their own. The front's certificate is the same one, so a phone needs only one.

The old kit's modules have the same names as this one's, so it runs as a program of its own:

    python3 old_servers.py <the old kit's folder> up|down <image> <run folder>"""
import io
import json
import os
import shutil
import subprocess
import sys
import tarfile
from pathlib import Path

OLD_KIT = "59c1a374"            # the last commit of main before t3/nexus-1x left it
OLD_IMAGE = "nexus-music-server:build-6360f80"
APART = 40                      # its ports, after this kit's


class Old:
    """Where the 0.x servers of a run are, as config.Run says it of the 1.x ones."""
    def __init__(self, run, image=OLD_IMAGE):
        self.run, self.image = run, image
        self.base, self.slice = run.base + APART, run.slice + "0x"
        self.root = run.root / "0x"
        self.state = self.root / "runs" / run.run_dir.name if run.run_dir else None
        self.kit = self.root / f"kit-{OLD_KIT}"
        self.music_front, self.nexus_front = self.base + 11, self.base + 13

    @property
    def origin(self): return f"https://nexus.example.org:{self.nexus_front}"
    @property
    def evidence(self): return self.state / "evidence"

    def name(self, part): return f"nexus-{self.slice}-{part}"

    def fetch_kit(self):
        if (self.kit / "walks").is_dir():
            return
        repo = Path(__file__).resolve().parents[2]
        tar = subprocess.run(["git", "-C", str(repo), "archive", "--format=tar", OLD_KIT, "walks", "server/README.md"],
                             capture_output=True, check=True).stdout
        half = self.kit.with_name(self.kit.name + ".half")
        shutil.rmtree(half, ignore_errors=True)
        half.mkdir(parents=True)
        with tarfile.open(fileobj=io.BytesIO(tar)) as files:
            files.extractall(half, filter="data")
        half.rename(self.kit)

    def tell(self, what):
        env = {**os.environ, "NEXUS_SLICE": self.slice, "NEXUS_WALK_PORTS": str(self.base), "NEXUS_WALKS_DIR": str(self.root)}
        said = subprocess.run([sys.executable, str(Path(__file__).resolve()), str(self.kit), what, self.image, str(self.state)],
                              env=env, capture_output=True, text=True, timeout=600)
        if said.returncode:
            raise RuntimeError(f"the 0.x servers, {what}: " + (said.stderr or said.stdout).strip().splitlines()[-1])

    def up(self):
        self.fetch_kit()
        (self.root / "tls").mkdir(parents=True, exist_ok=True)
        for part in ("front.pem", "front.key"):
            shutil.copy2(self.run.tls / part, self.root / "tls" / part)
        self.tell("down")
        self.tell("up")

    def down(self):
        if (self.kit / "walks").is_dir():
            self.tell("down")

    # ---- what they saw --------------------------------------------------------------------
    def music(self, since, *methods):
        """The music requests since then, as (time, method, id)."""
        rows = [line.split() for line in lines(self.evidence / "music.log")]
        return [(float(r[0]), r[3], r[4]) for r in rows if len(r) > 4 and float(r[0]) >= since and (not methods or r[3] in methods)]

    def nexus(self, since):
        """The paths asked for at the 0.x Nexus server's name since then."""
        rows = [line.split() for line in lines(self.evidence / "front.log")]
        return [r[4] for r in rows if len(r) > 4 and float(r[0]) >= since and r[4].startswith("/nexus/")]


def lines(path):
    try:
        return path.read_text().splitlines()
    except OSError:
        return []


if __name__ == "__main__":
    kit, what, image, folder = sys.argv[1:]
    sys.path[0] = str(Path(kit) / "walks" / "kit")
    import config
    import rig
    run = config.Run(server_image=image, run_dir=Path(folder))
    if what == "up":
        print(json.dumps({"songs": rig.up(run)}))
    else:
        rig.down(run)
