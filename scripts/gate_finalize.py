"""Publish a single decision after the ordinary reader and supervised observation.

The reader and supervisor use a private receipt directory. This parent publishes
the matching pair. The gate holds the shared lock throughout.
"""
import hashlib
import os
from pathlib import Path
import re
import stat
import subprocess
import sys
import tempfile

INDEX_HEADER = 'step\tline\ttest\tworker\tclassification'
HERE = Path(__file__).resolve().parent


def read_regular(path, limit):
    with open(path, "rb", opener=lambda p, flags: os.open(
            p, flags | os.O_NONBLOCK | os.O_NOFOLLOW)) as f:
        if not stat.S_ISREG(os.fstat(f.fileno()).st_mode):
            raise ValueError("not a regular file")
        data = f.read(limit + 1)
        if len(data) > limit or not data.endswith(b"\n"):
            raise ValueError("incomplete file")
        return data.decode("utf-8")


def digest(body):
    return hashlib.sha256(body.encode()).hexdigest()


def evidence(run, sibling, body):
    lines = read_regular(sibling, 65536 + 512).splitlines()
    fields = dict(line.split("=", 1) for line in lines)
    if (len(fields) != len(lines) or fields["uncaught.receipt_sha256"] != digest(body)
            or fields["uncaught.policy"] != "warn"):
        raise ValueError("unbound evidence")
    del fields["uncaught.receipt_sha256"], fields["uncaught.policy"]
    if "uncaught.incomplete" in fields:
        return fields, None
    if not re.fullmatch(r"[0-9]{1,5}", fields["uncaught.count"]):
        raise ValueError("invalid count")
    count = int(fields["uncaught.count"])
    # Count the entire index, including groups beyond the display cap.
    rows = read_regular(run / "uncaught.tsv", 8 << 20).splitlines()
    if not rows or rows.pop(0) != INDEX_HEADER:
        raise ValueError("wrong index")
    events = []
    width = len(INDEX_HEADER.split("\t"))
    for row in rows:
        columns = row.split("\t")
        if len(columns) != width:
            raise ValueError("invalid row")
        if columns[-1] not in ("warning", "failed", "expected"):
            raise ValueError("invalid classification")
        if columns[-1] == "warning":
            events.append(row)
    if len(events) != count or len(rows) > 32768:
        raise ValueError("inconsistent count")
    return fields, events


def finalize(run, receipt, stage, policy, code, output):
    private = stage / receipt.name
    body = private.read_text()
    if (body.splitlines().count(f"run={run}") != 1 or
            (code == 0) != ("verdict=PASS" in body.splitlines())):
        raise ValueError("wrong reader result")
    try:
        subprocess.run(["timeout", "-k", "5", "90", "bash", HERE / "gate-observe",
                        run, private], check=True)
        fields, events = evidence(run, stage / (receipt.name + ".uncaught"), body)
    except (OSError, ValueError, KeyError, subprocess.CalledProcessError):
        fields = {"uncaught.coverage": "visible-banners-only", "uncaught.incomplete": "observation"}
        events = None

    reason = ""
    if events is None:
        reason = "Incomplete uncaught evidence. Check gate.log and uncaught.txt."
    elif events:
        reason = f"Uncaught events: {len(events)}. See uncaught.tsv for every step and location."
    if reason:
        block = events is None or policy == "fail"
        output += ("  FAILED  " if block else "  WARNING (override)  ") + reason + "\n"
        for event in (events or ())[:5]:
            step, line, *_ = event.split("\t")
            output += f"  See {step}.log line {line} for the panic and its location.\n"
        if block:
            with (run / "failed.txt").open("a") as failed:
                print(reason, file=failed)
                for event in events or ():
                    print(event, file=failed)
            if events:
                display = run / "uncaught.txt"
                text = read_regular(display, 65536 + 512)
                # Keep the observer's capped groups and the full index. A blocker
                # must be labelled as a failure when the gate is attached later.
                (stage / "display").write_text(text.replace("WARNING UNCAUGHT", "FAILED UNCAUGHT"))
                (stage / "display").replace(display)
            if code == 0:
                code = 1
                body = body.replace("\nverdict=PASS\n", "\nverdict=FAIL\n", 1)
                output = output.replace("GATE PASSED ", "GATE FAILED ", 1)

    # The observer's digest was for the private decision. Bind to the final
    # verdict instead, then make the receipt visible last, by atomic rename.
    side = stage / "final.uncaught"
    side.write_text(f"uncaught.receipt_sha256={digest(body)}\nuncaught.policy={policy}\n"
                    + "".join(f"{k}={v}\n" for k, v in fields.items()))
    private.write_text(body)
    side.replace(str(receipt) + ".uncaught")
    private.replace(receipt)
    print(output.replace(f"  receipt {private}\n", f"  receipt {receipt}\n"), end="")
    return code


def main(run, turn_rc, seconds, receipt, warn):
    policy = {"0": "fail", "1": "warn"}[warn]
    with tempfile.TemporaryDirectory(dir=receipt.parent, prefix=".decision-") as tmp:
        result = subprocess.run([sys.executable, "-I", HERE / "gate_results.py", "verdict",
                                 run, turn_rc, seconds, tmp], stdout=subprocess.PIPE, text=True)
        if result.returncode in (2, 75):  # refused or missed turn
            print(result.stdout, end="")
            return result.returncode
        if result.returncode not in (0, 1):
            raise ValueError("reader failed")
        return finalize(run, receipt, Path(tmp), policy, result.returncode, result.stdout)


if __name__ == "__main__":
    sys.exit(main(Path(sys.argv[1]), sys.argv[2], sys.argv[3], Path(sys.argv[4]), sys.argv[5]))
