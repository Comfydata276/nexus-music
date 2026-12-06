"""walks/faults: the kit's own test. Runs every fault case (walks/run --break ...) against one
pair and writes a table: check, fault, result, as expected?

    walks/faults --windows <exe> --apk <apk> [--server-image <image>] [--case <n>]...

A case is one walks/run with a few faults that do not get in each other's way (most live only
while their own check runs). What each fault should do is in breaks.py (its `targets`): FAIL,
or "not PASS" where a FAIL or a NOT RUN are both true, or "rig" (NOT RUN marked as the rig's own
fault, never another NOT RUN), or PASS where a check must be untouched by it. Exit 0 only if every row is as expected. Slow on purpose: about eight runs."""
import argparse
import json
import os
import re
import subprocess
import sys
import time
from pathlib import Path

from breaks import BREAKS
from config import Run

KIT = Path(__file__).resolve().parent
CASES = [
    (["--set", "local", "--no-phone"], ["missing-song"]),
    (["--set", "local"], ["exe-broken", "phone-library-held"]),
    (["--set", "local"], ["library-held", "phone-stream-refused"]),
    (["--set", "local"], ["pause-lost", "next-lost", "menu-lost", "typing-garbled", "backend-paused",
                          "phone-pause-lost", "phone-next-lost", "phone-menu-lost", "phone-typing-garbled"]),
    (["--set", "linking"], ["relay"]),
    (["--set", "linking"], ["phone-held"]),
    (["--set", "linking"], ["play-held", "handback-held", "phone-menu-lost", "play-next-lost", "seek-held",
                            "previous-held", "connect-held", "takeback-held", "pc-up-held", "phone-move-held",
                            "songs-row-held", "remove-lost", "link-down-held", "close-unheard"]),
    # F16: the rig's own fault on demand reads as the rig's (L16 NOT RUN, rig), never the app's.
    # L13 to L15 put the phone's music where L16 takes it from.
    (["--set", "linking", "--only", "L13,L14,L15,L16"], ["wine-whole-frames"]),
    (["--set", "recap"], ["recap-accept-lost"]),
]


def expected(row, want):
    """Whether a check's row (None: absent) is what a fault wants of it. "rig": NOT RUN marked as
    the rig's own (F16 second closing round, 6: a NOT RUN for any other reason is not it)."""
    status = row["status"] if row else "absent"
    if want == "rig":
        return status == "NOT RUN" and bool(row.get("rig"))
    if want == "not PASS":
        return status != "PASS"
    return status == want


def main(argv=None):
    parser = argparse.ArgumentParser(prog="walks/faults", description=__doc__.split("\n\n")[1])
    parser.add_argument("--windows", required=True, type=Path)
    parser.add_argument("--apk", required=True, type=Path)
    parser.add_argument("--server-image", default="")
    parser.add_argument("--case", type=int, action="append", help="run only these cases (1-based)")
    args = parser.parse_args(argv)
    out = Run().root / "faults" / time.strftime("%Y%m%d-%H%M%S")
    out.mkdir(parents=True)
    rows, runs = [], []
    for number, (flags, names) in enumerate(CASES, 1):
        if args.case and number not in args.case:
            continue
        command = [sys.executable, str(KIT / "run.py"), "--windows", str(args.windows), "--apk", str(args.apk),
                   *flags, *[x for n in names for x in ("--break", n)]]
        if args.server_image:
            command += ["--server-image", args.server_image]
        print(f"faults: case {number}: {' '.join(flags)} --break {' --break '.join(names)}", flush=True)
        started = time.monotonic()
        said = subprocess.run(command, capture_output=True, text=True).stdout
        report = re.findall(r"walk: (\S+/report\.md)", said)
        results = {}
        if report:
            results = {r["id"]: r for r in json.loads((Path(report[-1]).parent / "results.json").read_text())}
        summary = re.findall(r"walk: (\d+ passed.*)", said)
        runs.append(f"{number}. `{' '.join(flags)}` + {', '.join(names)}: {summary[-1] if summary else 'no page'}"
                    f" ({time.monotonic() - started:.0f} s) `{report[-1] if report else '-'}`")
        for name in names:
            for check, want in BREAKS[name].targets.items():
                got = results.get(check)
                if got is None and results:
                    continue            # not in this case's set (a fault listed in two cases)
                status = got["status"] if got else "absent"
                if got and got.get("rig"):
                    status += " (rig)"
                rows.append((check, name, status, want, expected(got, want), (got or {}).get("seen", "")))
        print(f"faults: case {number}: {summary[-1] if summary else 'no page'}", flush=True)
    good = sum(1 for r in rows if r[4])
    order = {f"{p}{n}": (i, n) for i, p in enumerate("WLP") for n in range(1, 40)}
    rows.sort(key=lambda r: order.get(r[0], (9, 0)))
    lines = [f"# Fault cases {out.name}", "", f"**{good} of {len(rows)} as expected**", "",
             "| Check | Fault | Result | Expected | As expected? | What was seen |", "|---|---|---|---|---|---|"]
    lines += [f"| {c} | {f} | {s} | {w} | {'yes' if ok else '**NO**'} | {seen.replace('|', '/')[:140]} |"
              for c, f, s, w, ok, seen in rows]
    lines += ["", "Runs:", *runs, ""]
    (out / "faults.md").write_text("\n".join(lines))
    print(f"faults: {good} of {len(rows)} as expected\nfaults: {out / 'faults.md'}", flush=True)
    return 0 if rows and good == len(rows) else 1


if __name__ == "__main__":
    sys.exit(main())
