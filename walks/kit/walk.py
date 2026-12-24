"""What every check shares: its result (PASS, FAIL or NOT RUN, one line of what was seen, where
its evidence is), the readiness gates it needs, and waiting with a deadline.

A check is a function that does what a person would and returns one line of what it saw. It
says FAIL by raising `Fail`; it says NOT RUN by raising `NotRun` (something it needs before
its press was not so: that is never a pass); a check that only writes down what happens (what is
right there is not known yet) ends by raising `Record`: RECORD, counted apart, never a failure.
A gate that was not reached makes every check that needs it NOT RUN, with the gate's own reason."""
import json
import time
import traceback
from dataclasses import dataclass, field
from pathlib import Path


class Fail(Exception):
    pass


class NotRun(Exception):
    pass


class Record(Exception):
    """What was seen, kept as a record: no verdict either way."""


@dataclass
class Result:
    id: str
    name: str
    status: str = "NOT RUN"
    seen: str = ""
    evidence: str = ""
    seconds: float = 0.0
    rig: bool = False               # no verdict: the rig handed the Wine copy a record it may hold


@dataclass
class Walk:
    out: Path                       # this run's folder
    run: object = None              # config.Run
    pc: object = None               # windows.Windows
    phone: object = None            # the phone repository's walks/phone.Phone
    car: object = None              # the phone repository's walks/car.Car (the car set)
    old: object = None              # old_servers.Old: the 0.x servers (the fresh set)
    car_library: dict = None        # the car set's lists on the server (rig.car_library)
    gates: dict = field(default_factory=dict)    # name -> None (reached) or the reason it was not
    results: list = field(default_factory=list)
    breaks: tuple = ()
    faults: dict = field(default_factory=dict)  # check id -> [(name, breaks.Break)] in force while it runs
    args: object = None
    wine_in: bool = True            # the Wine copy takes part in the checks now (not the phone alone)

    def gate(self, name, test):
        """Runs a readiness test; it returns None when ready, or why not."""
        started = time.monotonic()
        try:
            reason = test()
        except Exception as error:  # noqa: BLE001 - any failure to get ready is a reason
            reason = f"{type(error).__name__}: {error}"
        self.gates[name] = reason
        self.log("gates", f"{name}: {'ready' if reason is None else reason} ({time.monotonic() - started:.1f} s)")
        return reason is None

    def log(self, part, line):
        (self.out / "evidence").mkdir(parents=True, exist_ok=True)
        with (self.out / "evidence" / f"{part}.log").open("a") as f:
            f.write(f"{time.strftime('%H:%M:%S')} {line}\n")

    current: str = ""                            # the id of the check running, for its evidence folder

    def check(self, id, name, needs, body):
        self.current = id
        result = Result(id, name)
        folder = self.out / "evidence" / id
        folder.mkdir(parents=True, exist_ok=True)
        result.evidence = str(folder.relative_to(self.out))
        started, begun = time.monotonic(), time.time()
        marks = {"pc": len(self.pc.steps) if self.pc else 0, "phone": len(self.phone.steps) if self.phone else 0}
        blocked = [f"{gate}: {self.gates.get(gate, 'not reached')}" for gate in needs if self.gates.get(gate, "not reached")]
        if blocked:
            result.seen = "needs " + "; ".join(blocked)
        else:
            put = self._put = []
            self._pending = [(n, f) for n, f in self.faults.get(id, []) if getattr(f, "armed", False)]
            try:
                for name, fault in self.faults.get(id, []):
                    if not getattr(fault, "armed", False):
                        self._put_in(name, fault)
                result.seen = body() or ""
                result.status = "PASS"
            except Fail as why:
                result.status, result.seen = "FAIL", str(why)
            except NotRun as why:
                result.status, result.seen = "NOT RUN", str(why)
            except Record as what:
                result.status, result.seen = "RECORD", str(what)
            except Exception as error:  # noqa: BLE001 - the driver failed: the check did not run
                result.status, result.seen = "NOT RUN", f"the kit could not do it: {type(error).__name__}: {error}"
                (folder / "traceback.txt").write_text(traceback.format_exc())
            finally:
                for name, fault in put:
                    try:
                        fault.undo(self, self.args)
                    except Exception as error:  # noqa: BLE001 - said on the page, the run goes on
                        result.seen += f" (fault {name} could not be taken out: {error})"
            if result.status in ("PASS", "FAIL") and self.wine_in and (held := self.wine_held(begun)):
                # Not the app's verdict, either way: what the app was waiting for may never have
                # reached it, or reached it late. Counted as a rig row of its own (run.py).
                said = result.status
                result.status, result.rig = "NOT RUN", True
                result.seen = (f"rig: {held} reached the Wine copy during the check, and Wine's Schannel "
                               f"holds such a record until more data comes; it would have said {said}: {result.seen}")
            if put:
                result.seen += " [broken on purpose: " + ", ".join(name for name, _ in put) + "]"
            if self._pending:
                result.seen += (" [fault never put in, the check did not reach its starting point: "
                                + ", ".join(name for name, _ in self._pending) + "]")
            self._pending = []
        result.seconds = time.monotonic() - started
        self.evidence(folder, result, marks)
        self.results.append(result)
        self.log("checks", f"{id} {result.status} {result.seconds:.1f}s {result.seen}")
        return result

    def wine_held(self, since):
        """The live-line or HTTPS records over 1000 bytes the pacer handed the Wine copy since
        `since` (wall time), after their connection's handshake, as words, or "" (memory
        "wine-github-download-stall": Wine holds such a record until the next large one; the
        fronts keep every record smaller, so one here is the rig gone wrong, or broken on
        purpose)."""
        log = self.out / "evidence" / "pacer-big.log"
        try:
            rows = [line.split() for line in log.read_text().splitlines()]
        except OSError:
            return ""
        big = [int(size) for at, _port, size in rows if float(at) >= since]
        if not big:
            return ""
        return f"{len(big)} TLS record{'s' if len(big) > 1 else ''} of up to {max(big)} bytes"

    def _put_in(self, name, fault):
        fault.apply(self, self.args)
        self._put.append((name, fault))
        self.log("gates", f"{self.current}: broken on purpose: {name}: {fault.what}")

    def arm(self):
        """Called by a check once its starting point is reached: puts in the faults that must
        not break the way there (a hold on everything one device sends, say)."""
        pending, self._pending = getattr(self, "_pending", []), []
        for name, fault in pending:
            self._put_in(name, fault)

    def evidence(self, folder, result, marks):
        """What was pressed (each device's steps since the check began), and pictures of both
        screens if it did not pass."""
        lines = [f"{result.id} {result.name}: {result.status}", result.seen, ""]
        for label, device in (("pc", self.pc), ("phone", self.phone)):
            if device is None:
                continue
            for at, what in device.steps[marks[label]:]:
                lines.append(f"{time.strftime('%H:%M:%S', time.localtime(at))}.{int(at % 1 * 1000):03d} {label}: {what}")
        (folder / "steps.txt").write_text("\n".join(lines) + "\n")
        sound = getattr(self.pc, "sound", None)
        if sound is not None:
            # Windows' sound over the check: seconds from its start, frames, level, tone.
            begun = time.monotonic() - result.seconds
            rows = [f"{t - begun:7.2f} {frames:6d} {level:.4f} {hz or 0:6.1f}"
                    for t, frames, level, hz in list(sound.samples) if t >= begun - 1]
            (folder / "pc-sound.txt").write_text("seconds frames level hertz\n" + "\n".join(rows) + "\n")
        if result.status not in ("PASS", "RECORD"):
            for label, device in (("pc", self.pc), ("phone", self.phone)):
                try:
                    if device is not None and device.running():
                        device.shot(folder / f"{label}.png")
                except Exception:  # noqa: BLE001 - a picture is a help, never a result
                    pass


def until(test, seconds, step=0.3):
    """`test`'s first true answer within `seconds`, or None."""
    end = time.monotonic() + seconds
    while True:
        value = test()
        if value:
            return value
        if time.monotonic() > end:
            return None
        time.sleep(step)


def staying(test, seconds, step=0.3):
    """True if `test` holds every time it is asked for `seconds`."""
    end = time.monotonic() + seconds
    while time.monotonic() < end:
        if not test():
            return False
        time.sleep(step)
    return True


def page(out: Path, results, title, summary, times, notes=()):
    """The one page: a table, one row per check, and the summary line."""
    rows = ["| # | Check | Result | What was seen | Evidence |", "|---|---|---|---|---|"]
    for r in results:
        seen = r.seen.replace("|", "/").replace("\n", " ")
        rows.append(f"| {r.id} | {r.name} | {r.status}{' (rig)' if r.rig else ''} | {seen} | `{r.evidence}` |")
    body = [f"# {title}", "", f"**{summary}**", "", *rows, "",
            "Times: " + ", ".join(f"{k} {v:.0f} s" for k, v in times.items()), *notes, ""]
    (out / "report.md").write_text("\n".join(body))
    (out / "results.json").write_text(json.dumps([r.__dict__ for r in results], indent=1))
    return out / "report.md"
