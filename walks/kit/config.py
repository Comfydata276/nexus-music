"""Names, ports, accounts and folders of one walk run. Everything is made up and on this
machine only: the names are reserved example names, the passwords are fixture passwords that
exist nowhere else, and every listener is on loopback."""
import os
from dataclasses import dataclass, field
from pathlib import Path

KIT = Path(__file__).resolve().parent
WALKS = KIT.parent
REPO = WALKS.parent

# The two made-up people. Wren is the server's admin and the account both apps sign in to.
PEOPLE = {
    "wren": dict(email="wren@example.org", name="Wren", password="Wren-walk-fixture-1234",
                 music=("tester", "tester-walk-1")),
    "gannet": dict(email="gannet@example.org", name="Gannet", password="Gannet-walk-fixture-1234",
                   music=("guest", "guest-walk-1")),
}
NEXUS_HOST = "nexus.example.org"
MUSIC_HOST = "music.example.org"
SPEAKS = [2, 2]             # the versions of the calls a 1.x app speaks (core's nexus::proto)
PC_NAME = "Porch"            # the Windows copy's device name (settings.json)
PHONE_NAME = "sdk_gphone64_x86_64"  # what the phone app calls the emulator


@dataclass
class Run:
    """One run's names and ports. `slice` names every container and unit (nexus-<slice>-*)."""
    slice: str = field(default_factory=lambda: os.environ.get("NEXUS_SLICE", "walk"))
    base: int = int(os.environ.get("NEXUS_WALK_PORTS", "7200"))
    root: Path = field(default_factory=lambda: Path(os.environ.get(
        "NEXUS_WALKS_DIR", Path.home() / ".cache" / "nexus-walks")))
    server_image: str = ""
    wine_image: str = "nexus-music-w7b-wine:local"
    jams: bool = False      # the backend offers Jams, and the front passes /jam/ (walks/jam/hosting.py)
    comparisons: str = ""   # what NEXUS_COMPARISONS says ("on", "off", anything); empty: not given
    run_dir: Path = None    # one run's folder: its servers' logs, controls and evidence go there

    # -- ports (all on loopback) -------------------------------------------------------
    @property
    def music_front(self): return self.base + 11   # https, the music server
    @property
    def nexus_front(self): return self.base + 13   # https, the Nexus backend's name
    @property
    def tap(self): return self.base + 14            # the live line's relay tap
    @property
    def backend(self): return self.base + 15
    @property
    def gate(self): return self.base + 19           # every music request passes here
    @property
    def github(self): return self.base + 24         # a refusal where GitHub's API would be
    @property
    def deeds(self): return self.base + 25          # the deeds set's stand-in before the backend (C61)
    @property
    def breaker(self): return self.base + 26        # the backend set's stand-in before every Nexus call (K2)

    @property
    def outside(self): return self.base + 27        # the picture sites on the web (the fresh set)

    # -- names and folders ---------------------------------------------------------------
    @property
    def music_name(self): return f"aurral-{self.slice}"   # the music server's container and its network (aurral.py)
    def name(self, part): return f"nexus-{self.slice}-{part}"
    @property
    def nexus_origin(self): return f"https://{NEXUS_HOST}:{self.nexus_front}"
    @property
    def music_origin(self): return f"https://{MUSIC_HOST}:{self.music_front}"
    @property
    def state(self): return self.run_dir or self.root / "state"   # servers' data, controls and logs
    @property
    def controls(self): return self.state / "controls"   # files that switch a stand-in's faults
    @property
    def evidence(self): return self.state / "evidence"
    @property
    def tls(self): return self.root / "tls"
    @property
    def library(self): return self.root / "library-1x"      # (0.x's kit keeps its own beside it)
    @property
    def homes(self):
        """This run's own Windows homes (its copies' Wine homes and profiles): made by the run,
        removed by its tear-down, never shared with another run or slice (home.py)."""
        return self.root / "run-homes" / f"{self.slice}-{self.run_dir.name if self.run_dir else 'none'}"
    @property
    def cache(self): return self.root / "cache"           # kept between runs: template Wine home
