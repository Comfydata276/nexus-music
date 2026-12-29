#!/usr/bin/env python3
"""scripts/gate's reader: what a Windows gate's steps found, as a short verdict and a receipt.

    gate_results.py verdict <run folder> <turn exit status> <seconds in all> <receipts folder>

Run by scripts/gate; nothing else needs it. The verdict goes to standard output (about ten
lines) and its exit status is the gate's: 0 passed, 1 failed or invalid, 2 refused, 75 no build
turn. The receipt (<receipts>/<full commit>.windows.<mode>) is written only for a gate that ran
to its end.

A step passes only when its command exited 0 AND its log shows what passing looks like (tests
ran and none failed; the harness reported every run asked of it; the build said Finished). Any
step that is missing, failed, timed out or reads otherwise makes the gate FAILED.
"""
import os
import re
import sys
import time

FULL = ["locked", "workspace", "server", "msvc", "harness", "release"]
ROUND = ["named", "workspace", "harness"]


def read(path):
    try:
        with open(path, encoding="utf-8", errors="replace") as f:
            return f.read()
    except OSError:
        return ""


def minutes(seconds):
    seconds = int(seconds)
    return f"{seconds // 60}m{seconds % 60:02d}s" if seconds >= 60 else f"{seconds}s"


def cargo_seconds(text):
    """'1m 05s' or '29.79s' (cargo's Finished line) as seconds."""
    m = re.fullmatch(r"(?:(\d+)m )?([\d.]+)s", text.strip())
    return (int(m.group(1) or 0) * 60 + float(m.group(2))) if m else None


def gib(path):
    try:
        return f"peak {int(read(path).strip()) / 2**30:.1f} GiB"
    except ValueError:
        return ""


def swap_gib(path):
    try:
        raw = int(read(path).strip())
    except ValueError:
        return ""
    if raw == 0:
        return "swap 0 MiB"
    if raw < 2**30:
        return f"swap {max(raw / 2**20, 0.1):.1f} MiB"
    return f"swap {raw / 2**30:.1f} GiB"


def step_peaks(run, name):
    parts = [p for p in (gib(os.path.join(run, f"{name}.peak")),
                         swap_gib(os.path.join(run, f"{name}.swap.peak"))) if p]
    return ", ".join(parts)


def oom_kills(path):
    """Returns cgroup v2 `oom_kill` count from memory.events, or None if the file is absent/unreadable."""
    for line in read(path).splitlines():
        parts = line.split()
        if len(parts) == 2 and parts[0] == "oom_kill" and parts[1].isdigit():
            return int(parts[1])
    return None


def oom_phrase(kills, cap):
    noun = "process" if kills == 1 else "processes"
    return f"{kills} {noun} killed at the memory limit" + (f" ({cap})" if cap else "")


def test_counts(log):
    """Sums of every libtest 'test result' line, the names of failed tests, and whether any
    result line said FAILED."""
    passed = failed = ignored = 0
    any_failed_result = False
    for m in re.finditer(r"^test result: (\w+)\. (\d+) passed; (\d+) failed; (\d+) ignored", log, re.M):
        any_failed_result |= m.group(1) != "ok"
        passed += int(m.group(2)); failed += int(m.group(3)); ignored += int(m.group(4))
    names = []
    for m in re.finditer(r"^test (.+?) \.\.\. FAILED\s*$", log, re.M):
        if m.group(1) not in names:
            names.append(m.group(1))
    return passed, failed, ignored, names, any_failed_result


def first_error(log):
    for line in log.splitlines():
        if line.startswith("error"):
            return line.strip()[:160]
    return ""


def judge(name, rc, secs, run, meta):
    """(result, detail, notes, failed test names) for one step that ran."""
    log = read(os.path.join(run, f"{name}.log"))
    notes, named = [], []
    timed_out = os.path.exists(os.path.join(run, f"{name}.timeout"))
    if timed_out:
        notes.append(f"stopped at its time limit ({read(os.path.join(run, name + '.timeout')).strip()}s)")
    elif rc == 137:
        notes.append("killed (exit 137): out of memory under the cap?")
    result = "passed" if rc == 0 and not timed_out else "FAILED"
    detail = ""
    if name in ("workspace", "named", "server"):
        passed, failed, ignored, names, bad = test_counts(log)
        detail = f"{passed} passed, {failed} failed, {ignored} ignored"
        named = names
        if failed or names or bad:
            result = "FAILED"
            if rc == 0:
                notes.append("tests failed although cargo exited 0")
        elif rc != 0 and not timed_out and rc != 137:
            notes.append(f"exit {rc} with no failed test: {first_error(log) or 'see the log'}")
        if result == "passed" and passed == 0:
            result = "FAILED"
            notes.append("no test matched the filters" if name == "named" else "no test ran")
        if name == "server":
            detail = "server suite: " + detail
    elif name == "harness":
        runs = int(read(os.path.join(run, "harness.runs")).strip() or 0)
        # Two and three devices, each that often; then again half as often (rounded up) with
        # devices that sleep. Out of time, the harness ends either part early without a failure.
        want, want_asleep = 2 * runs, 2 * ((runs + 1) // 2)
        report = r"the live device at random: (\d+) runs of (\d+) steps, no failure"
        asleep = r"with devices that sleep: (\d+) more, no failure"
        m, n = re.search(report, log), re.search(asleep, log)
        got, got_asleep = int(m.group(1)) if m else 0, int(n.group(1)) if n else 0
        built = re.search(r"Finished `harness` profile .* in ([\dm. ]+s)\s*$", log, re.M)
        # The harness's own lines can land inside libtest's result, even mid-word.
        # Remove just those lines and their newlines before checking the complete result.
        results = re.sub(rf"(?:{report}|H2 source Pause after a timed-out Give: \d+ runs|{asleep}|with devices that sleep:)\n", "", log)
        ran = re.search(r"^test result: ok\. 1 passed;.* finished in ([\d.]+)s", results, re.M)
        detail = f"{got} of {want} runs"
        if built:
            detail += f", compile {minutes(cargo_seconds(built.group(1)) or 0)}"
        if ran:
            detail += f", runs {minutes(float(ran.group(1)))}"
        detail += f", {got_asleep} of {want_asleep} with devices that sleep"
        if result == "passed" and (got != want or got_asleep != want_asleep or want == 0 or not ran):
            result = "FAILED"
            notes.append(f"the harness reported {got} runs and {got_asleep} with devices that sleep, "
                         f"not the {want} and {want_asleep} asked for" if (got, got_asleep) != (want, want_asleep) or want == 0
                         else "the harness reported every run, but its test has no complete result")
        if rc != 0 and not timed_out:
            fail = re.search(r"panicked at .*\n(.+)", log)
            seed = re.search(r"(\d+ devices, seed \d+)", log)
            # Panic hooks run even for caught panics in later batches. Only
            # the caller, after joining every worker, prints the winning seed.
            winners = re.findall(r"^long search failure: (\d+ devices, seed \d+) \((panic|violation)\)(?:: (.*))?$", log, re.M)
            if winners:
                winner, kind, message = winners[-1]
                if kind == "panic":
                    notes.append(f"a run panicked: {winner}: {message[:160]}")
                else:
                    notes.append(f"a run failed: {winner} (the shortest failing sequence is in the log)")
                named.append(f"harness {winner}")
            elif seed:
                notes.append(f"a run failed: {seed.group(1)} (the shortest failing sequence is in the log)")
                named.append(f"harness {seed.group(1)}")
            elif fail:
                notes.append(fail.group(1).strip()[:160])
            elif rc != 137:
                notes.append(f"exit {rc}: {first_error(log) or 'see the log'}")
    elif name == "locked":
        audit = re.search(r"^borrow-audit: no cell .*$", log, re.M)
        finished = re.search(r"Finished `dev` profile", log)
        detail = "borrow audit clean" if audit else "borrow audit NOT clean"
        detail += ", locked build" + (" done" if finished else " not finished")
        if result == "passed" and not (audit and finished):
            result = "FAILED"
            notes.append("exit 0 but the log does not show a clean audit and a finished build")
        if rc != 0 and not timed_out and rc != 137:
            notes.append(first_error(log) or f"exit {rc}: see the log")
    elif name == "msvc":
        finished = re.search(r"Finished `release` profile", log)
        detail = "x86_64-pc-windows-msvc check" + (" done" if finished else " not finished")
        if result == "passed" and not finished:
            result = "FAILED"
            notes.append("exit 0 but the log does not show a finished check")
        if rc != 0 and not timed_out and rc != 137:
            notes.append(first_error(log) or f"exit {rc}: see the log")
    elif name == "release":
        # unittest's own report (-v): a line per test, "Ran N tests", then OK, OK (skipped=K) or FAILED.
        ran = re.search(r"^Ran (\d+) tests? in", log, re.M)
        ends = re.findall(r"^(OK|FAILED)(?: \(([^)]*)\))?\s*$", log, re.M)
        count = int(ran.group(1)) if ran else 0
        skipped = sum(int(n) for n in re.findall(r"skipped=(\d+)", ends[-1][1])) if ends else 0
        for test, where, how in re.findall(r"^(\w+) \(([\w.]+)\) \.\.\. (FAIL|ERROR)\s*$", log, re.M):
            named.append(where if where.endswith("." + test) else f"{where}.{test}")
        detail = f"{count} tests of the release scripts" + (f", {skipped} SKIPPED" if skipped else "")
        if not count:
            result = "FAILED"
            notes.append("no test ran")
        elif result == "passed" and not (ends and ends[-1][0] == "OK" and not named):
            result = "FAILED"
            notes.append("exit 0 but unittest did not report OK")
        if skipped:
            # (unittest writes the reason as Python would: in double quotes when it holds a ').
            why = re.search(r"""\.\.\. skipped (['"])(.*)\1\s*$""", log, re.M)
            notes.append((why.group(2) if why else "some tests were skipped: see release.log")[:200])
        if rc != 0 and not timed_out and rc != 137 and not named and count:
            notes.append(first_error(log) or f"exit {rc}: see the log")
    else:
        result = "FAILED"
        notes.append("a step this gate does not know")
    return result, detail, notes, named


def verdict(run, turn_rc, seconds, receipts):
    turn_rc, seconds = int(turn_rc), int(seconds)
    meta = dict(l.split("=", 1) for l in read(os.path.join(run, "meta")).splitlines() if "=" in l)
    commit = read(os.path.join(run, "commit")).strip()
    mode = meta.get("mode", "?")
    what = f"{mode} gate" + (f" ({meta.get('filters', '')})" if mode == "round" else "")
    head = f"{what}, windows, {commit[:12]} ({meta.get('branch', '?')}, slice {meta.get('slice', '?')})"
    refused = read(os.path.join(run, "refused")).strip()
    if refused:
        print(f"GATE REFUSED  {head}\n  {refused}\n  nothing was run; logs {run}")
        return 2
    if turn_rc == 75:
        print(f"GATE NOT RUN  {head}\n  the rust build turn was not had in 40 minutes (build-turn gave up); tell the lead\n  logs {run}")
        return 75
    steps = []
    for line in read(os.path.join(run, "steps.tsv")).splitlines():
        parts = line.split("\t")
        if len(parts) == 3 and parts[1].lstrip("-").isdigit() and parts[2].isdigit():
            steps.append((parts[0], int(parts[1]), int(parts[2])))
    by_name = {}
    for s in steps:
        by_name.setdefault(s[0], s)
    expected = FULL if mode == "full" else ROUND if mode == "round" else []
    ok = bool(expected) and mode in ("full", "round")
    lines, receipt, failures, named = [], [], [], []
    memory = read(os.path.join(run, "memory")).strip()
    cap = memory.split(" ")[0].split("=")[-1] if memory else ""
    decision = dict(l.split("=", 1) for l in read(os.path.join(run, "server.decision")).splitlines() if "=" in l)
    for name in expected:
        if name == "server" and name not in by_name and decision.get("suite") == "not-needed":
            # Decided, and not run: the receipt says so, and nothing else about the server.
            lines.append(f"  {'server':<10} {'not needed':<16} {decision.get('why', '')} "
                         f"(decided in {decision.get('decided_ms', '?')} ms)")
            receipt.append("server.suite=not-needed")
            continue
        if name not in by_name:
            why = "not run (the locked build failed)" if mode == "full" and name != "locked" \
                and "locked" in by_name and by_name["locked"][1] != 0 else "NOT RUN (the gate stopped early: see gate.log)"
            lines.append(f"  {name:<10} {why}")
            if name != "server":  # the receipt's server lines are only ran or not-needed
                receipt.append(f"step.{name}=not-run")
            ok = False
            continue
        _, rc, secs = by_name[name]
        result, detail, notes, names = judge(name, rc, secs, run, meta)
        kills = oom_kills(os.path.join(run, f"{name}.events"))
        oom_text = oom_phrase(kills, cap) if kills else ""
        if oom_text:
            result = "FAILED"
            notes.insert(0, f"{oom_text}: out of memory")
        if result != "passed":
            ok = False
            if oom_text:
                failures.append(f"{name}: {oom_text}: out of memory")
            if names:
                failures += [f"{name}: {n}" for n in names]
                named += names
            elif not oom_text:
                failures.append(f"{name}: exit {rc}; {'; '.join(notes) or 'see ' + name + '.log'}")
        peak = step_peaks(run, name)
        summary_tail = "; ".join(p for p in (peak, oom_text) if p)
        lines.append(f"  {name:<10} {result:<6} {minutes(secs):>6}   {detail:<44} {summary_tail}".rstrip())
        for n in notes:
            lines.append(f"  {'':<10} {n}")
        if name == "server":
            passed, failed, ignored = test_counts(read(os.path.join(run, "server.log")))[:3]
            receipt += ["server.suite=ran", f"server.passed={passed}", f"server.failed={failed}",
                        f"server.ignored={ignored}", f"server.seconds={secs}",
                        f"server.base={decision.get('base') or 'none'}"]
            if summary_tail:
                receipt.append(f"peak.server={summary_tail}")
            if kills is not None:
                receipt.append(f"oom_kills.server={kills}")
            lines.append(f"  {'':<10} {decision.get('why', 'no decision recorded')}")
            continue
        receipt.append(
            f"step.{name}={result} {secs}s {detail}"
            f"{' (' + '; '.join(notes) + ')' if notes else ''}"
            f"{' ' + peak if peak else ''}"
        )
        if kills is not None:
            receipt.append(f"step.{name}.oom_kills={kills}")
    if turn_rc not in (0,) and ok:
        ok = False
        lines.append(f"  the build turn ended with exit {turn_rc}: see gate.log")
    changed = read(os.path.join(run, "changed")).strip()
    if changed:
        ok = False
    word = "PASSED" if ok else ("INVALID" if changed else "FAILED")
    with open(os.path.join(run, "failed.txt"), "w", encoding="utf-8") as f:
        f.write("\n".join(failures) + ("\n" if failures else ""))
    waited = read(os.path.join(run, "waited")).strip() or "?"
    out = [f"GATE {word}  {head}"] + lines
    if changed:
        out.append(f"  VOID: {changed}")
    if named:
        shown = ", ".join(named[:5])
        more = f" and {len(named) - 5} more" if len(named) > 5 else ""
        out.append(f"  failed: {shown}{more} (all in failed.txt)")
    out.append(f"  waited {waited}s for the rust turn; {minutes(seconds)} in all; memory cap {memory.split(' ')[0].split('=')[-1] if memory else '?'}")
    out.append(f"  logs    {run}")
    if mode in ("full", "round"):
        os.makedirs(receipts, exist_ok=True)
        path = os.path.join(receipts, f"{commit}.windows.{mode}")
        body = ["repo=windows", f"commit={commit}", f"mode={mode}",
                f"verdict={ {'PASSED': 'PASS', 'FAILED': 'FAIL'}.get(word, word) }",
                f"finished={time.strftime('%Y-%m-%dT%H:%M:%S%z')}", f"seconds={seconds}", f"waited={waited}",
                f"filters={meta.get('filters', '')}", f"slice={meta.get('slice', '')}", f"tree={meta.get('tree', '')}",
                f"branch={meta.get('branch', '')}", f"gate={meta.get('gate', '')}", f"{memory.replace(' ', chr(10))}",
                f"run={run}"] + receipt
        with open(path + ".new", "w", encoding="utf-8") as f:
            f.write("\n".join(l for l in body if l) + "\n")
        os.replace(path + ".new", path)
        out.append(f"  receipt {path}")
    print("\n".join(out))
    return 0 if ok else 1


def main(argv):
    if len(argv) == 5 and argv[0] == "verdict":
        return verdict(*argv[1:])
    print(__doc__, file=sys.stderr)
    return 2


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
