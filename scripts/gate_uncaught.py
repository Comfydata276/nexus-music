#!/usr/bin/env python3
"""Observe visible Rust panic banners. Only gate-observe publishes the staged results."""
import codecs
from collections import Counter
import hashlib
import os
import re
import stat
import sys

MAX_GROUPS = 64
MAX_LINE = 65536
BOUNDARY = re.compile(r"\r\n|[\r\n\v\f\x1c-\x1e\x85\u2028\u2029]")
# Every step of scripts/gate (gate_results.FULL and ROUND; test_gate_panics.py checks they are
# all here) and the gate's own log. A step named in steps.tsv but missing here is scanned too.
LOG_NAMES = ("named", "workspace", "server", "harness", "locked", "msvc", "release", "gate")
STEP_NAME = re.compile(r"[a-z][a-z0-9_-]{0,31}")
# Exact, source-checked test names from the retained panic inventory. A path
# that merely resembles one of these must not put arbitrary text in the output.
KNOWN_TESTS = {
    "confirmation::guard_callers::destructive_deeds_have_only_the_audited_direct_callers",
    "controller::jam::tests::what_a_guest_asks_for_goes_through_the_queue_as_any_song_does",
    "controller::own_lists::tests::c59_a2_a_failed_read_back_is_asked_again_and_a_press_meanwhile_waits_for_it",
    "controller::own_lists::tests::c59_a2_twenty_thousand_liked_songs_are_kept_and_open_offline_after_a_restart",
    "controller::own_lists::tests::c66_an_open_album_pages_hearts_follow_likes_made_elsewhere_after_the_bars_reading",
    "controller::own_lists::tests::c72_hint_while_own_edit_waits_asks_nothing_and_settlement_reads_once",
    "controller::own_lists::tests::c89_a_page_s_error_says_what_the_chip_says",
    "downloads::tests::a_write_failure_waits_for_the_next_start_without_fetching_to_a_missing_drive",
    "nexus::client::line_tests::recheck_tests::a_signed_in_unverified_account_online_always_has_a_check_in_flight_or_due",
    "nexus::signin::held::tests::the_stats_page_says_it_is_held_and_leads_to_the_question",
    "nexus::tests::nothing_that_plays_names_it",
    "link::device::live::harness::the_live_device_in_one_host_mode_at_random_long",
}
PANIC = re.compile(r"""(?:test .+? \.\.\. )?thread (['"])(.*?)\1(?: \(\d+\))? panicked at .+:\d+:\d+:?""")
TEST_LINE = re.compile(r"test (.+?)( - should panic)? \.\.\. (ok|FAILED)?")
BLOCK = re.compile(r"---- (.+) stdout ----")


def hashed(prefix, name):
    return prefix + "-" + hashlib.sha256(name.encode()).hexdigest()[:12]


def test_label(name, known):
    if not name:
        return "unattributed"
    return name if known and name in KNOWN_TESTS else hashed("test", name)


def panic_records(lines, gaps):
    """Correlate within one binary. Never use the last test printed as a worker's owner."""
    results = {}
    pending = {}
    owner = single = None
    one_test = False
    for number, line in enumerate(lines, 1):
        if line is None:
            gaps.add("long line")
            continue
        summary = line.startswith(("test result: ok.", "test result: FAILED."))
        if summary or re.fullmatch(r"running \d+ tests?", line):
            # Only one own-thread banner per confirmed failed or should_panic test.
            for case, (n, ownerless) in pending.items():
                status = results.get(case, "warning") if summary else "warning"
                if status == "failed" and not line.startswith("test result: FAILED."):
                    status = "warning"
                if ownerless and status != "failed":
                    yield n, "unattributed", hashed("worker", case), "warning"
                else:
                    yield n, test_label(case, case in results), "test", status
            pending.clear()
            results.clear()
            one_test = line == "running 1 test"
            owner = single = None
            continue
        if line in ("failures:", "successes:"):
            owner = None
        block = BLOCK.fullmatch(line)
        if block:
            owner = block[1]
            continue
        test = TEST_LINE.fullmatch(line)
        if test and owner is None:
            name, expected, status = test.groups()
            if one_test and not status:
                single = name, expected
        elif single and line in ("ok", "FAILED"):
            # With --nocapture the one test's result can be split around stderr.
            name, expected = single
            status = line
            single = None
        else:
            status = None
        if status:
            if len(results) >= 16384 or len(name) > 1024:
                raise ValueError("too many or oversized test names")
            if name in results:  # ambiguous in this binary
                results[name] = "warning"
            else:
                results[name] = "failed" if status == "FAILED" else "expected" if expected else "warning"
        panic = PANIC.fullmatch(line)
        if not panic:
            continue
        if line.count(" panicked at ") > 1 and len(re.findall(r"""thread ['"]""", line)) > 1:
            gaps.add("interleaved")
        case = owner or (single[0] if single else None)
        thread = panic[2]
        if case == thread and case not in pending and (case in results or (single and case == single[0])):
            pending[case] = number, False
        elif (one_test and case is None and thread not in results and thread not in pending
              and len(thread) <= 1024 and len(pending) < 16384):
            # With parallel libtest and --nocapture, the harness banner can
            # precede its only test line. Require a matching failure and summary.
            pending[thread] = number, True
        else:
            worker = "test" if thread == case else hashed("worker", thread)
            yield number, test_label(case, case in results), worker, "warning"
    for case, (n, ownerless) in pending.items():
        if ownerless:
            yield n, "unattributed", hashed("worker", case), "warning"
        else:
            yield n, test_label(case, case in results), "test", "warning"


def log_chunks(path, limit):
    if not stat.S_ISREG(os.lstat(path).st_mode):
        raise ValueError("nonregular log")
    flags = os.O_RDONLY | os.O_NONBLOCK | os.O_NOFOLLOW
    with open(path, "rb", opener=lambda p, _: os.open(p, flags)) as f:
        info = os.fstat(f.fileno())
        if not stat.S_ISREG(info.st_mode) or info.st_size > limit:
            raise ValueError("unsafe or oversized log")
        remaining = info.st_size
        while chunk := f.read(16384):
            remaining -= len(chunk)
            if remaining < 0:
                raise ValueError("growing log")
            yield chunk
        if remaining:
            raise ValueError("truncated log")


def log_lines(path, gaps, limit=32 << 20):
    """Yield one None per overlong line, preserving the positions of later banners."""
    tail = ""
    after_cr = False
    for chunk in codecs.iterdecode(log_chunks(path, limit), "utf-8", "surrogateescape"):
        # Distinguish damaged bytes from a valid, literal U+FFFD in the log.
        chunk, bad = re.subn(r"[\udc80-\udcff]", "\ufffd", chunk)
        if bad:
            gaps.add("utf8")
        if after_cr and chunk.startswith("\n"):
            chunk = chunk[1:]
        after_cr = chunk.endswith("\r")
        parts = BOUNDARY.split(chunk)
        parts[0] = None if tail is None else tail + parts[0]
        tail = parts.pop()
        if tail is not None and len(tail) > MAX_LINE:
            tail = None
        for line in parts:
            yield line if line is not None and len(line) <= MAX_LINE else None
    if tail != "":
        yield tail


class Output:
    """Hash the intended bytes while spooling, including the final line."""
    def __init__(self, file):
        self.file = file
        self.digest = hashlib.sha256()

    def write(self, text):
        data = text.encode()
        self.digest.update(data)
        if self.file.write(data) != len(data):
            raise OSError("short write")


def scan(run, index):
    steps = os.path.join(run, "steps.tsv")
    incomplete = None
    recorded = set()
    gaps = set()
    if os.path.lexists(steps):
        for line in log_lines(steps, gaps, 65536):
            recorded.add(line.partition("\t")[0])
    else:
        incomplete = "missing"
    counts, groups = Counter(), Counter()
    index.write("step\tline\ttest\tworker\tclassification\n")
    # A step the gate recorded is read even if this list forgot it (G1: server was forgotten).
    extra = sorted(r for r in recorded if r not in LOG_NAMES and STEP_NAME.fullmatch(r))
    for step in (*LOG_NAMES, *extra):
        path = os.path.join(run, step + ".log")
        if not os.path.lexists(path):
            if step in recorded or step == "gate":
                incomplete = "missing"
            continue
        if step not in recorded and step != "gate":
            incomplete = incomplete or "unfinished"
        for number, case, worker, status in panic_records(log_lines(path, gaps), gaps):
            counts[status] += 1
            groups[status, step, case, worker] += 1
            if len(groups) > 16384 or sum(counts.values()) > 32768:
                raise ValueError("index limit")
            index.write(f"{step}\t{number}\t{case}\t{worker}\t{status}\n")
    out = []
    fields = [f"uncaught.count={counts['warning']}", f"uncaught.already_failed={counts['failed']}",
              f"uncaught.expected={counts['expected']}"]
    labels = {"warning": "WARNING UNCAUGHT", "failed": "PANIC already failed", "expected": "PANIC expected"}
    ordered = sorted(groups, key=lambda key: (key[0] != "warning", key))
    for i, (status, step, case, worker) in enumerate(ordered[:MAX_GROUPS], 1):
        count = groups[status, step, case, worker]
        detail = f"{step} {case} RustPanic {worker} x{count}"
        out.append(f"  {labels[status]}  {detail}")
        fields.append(f"uncaught.{i}={status} {detail}")
    if len(groups) > MAX_GROUPS:
        omitted = len(groups) - MAX_GROUPS
        fields.append(f"uncaught.omitted={omitted}")
        out.append(f"  {omitted} more panic groups in uncaught.tsv")
    if gaps:
        incomplete = next(reason for reason in ("interleaved", "long line", "utf8") if reason in gaps)
    if incomplete:
        fields.append(f"uncaught.incomplete={incomplete}")
        out.append(f"  WARNING incomplete panic evidence  {incomplete}")
    return out, fields


def main(run, scratch):
    # Every file is exclusive within a private directory the parent just made.
    with open(os.path.join(scratch, "index"), "xb") as f:
        index = Output(f)
        summaries = scan(run, index)
    manifest = [index.digest.hexdigest() + "  index"]
    for name, lines in zip(("warnings", "fields"), summaries):
        with open(os.path.join(scratch, name), "xb") as f:
            output = Output(f)
            for line in lines:
                output.write(line + "\n")
            manifest.append(output.digest.hexdigest() + "  " + name)
    with open(os.path.join(scratch, "ready"), "x", encoding="ascii") as f:
        f.write("\n".join(manifest) + "\n")


if __name__ == "__main__":
    main(*sys.argv[1:])
