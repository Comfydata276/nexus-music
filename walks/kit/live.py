"""Reading the live line's trace (`evidence/live.jsonl`, written by standins/tap.py): what each
device said about itself, as the checks need it."""
import json
import time


def rows(run, since=0.0):
    path = run.evidence / "live.jsonl"
    if not path.exists():
        return []
    found = []
    for line in path.read_text().splitlines():
        try:
            row = json.loads(line)
        except ValueError:
            continue
        if row.get("time", 0) >= since:
            found.append(row)
    return found


def reports(run, lane, since=0.0):
    """The device's own reports of its player (state frames and answers going up), oldest first."""
    found = []
    for r in rows(run, since):
        if r.get("event") == "peer" and r.get("lane") == lane and r.get("side") == "up":
            p = r.get("payload") or {}
            p = p.get("state", p) if isinstance(p.get("state"), dict) else p
            if "playing" in p:
                found.append((r["time"], p))
    return found


def position(run, lane="pc", since=0.0):
    """The latest (time, title, position in seconds) a device reported with its full state."""
    for at, p in reversed(reports(run, lane, since)):
        full = p.get("full") or {}
        if "position" in full:
            return at, (full.get("now") or {}).get("title"), float(full["position"])
    return None


def ready_since(run, lane, since):
    """When the device's line came up (its `ready` frame) after `since`, or None."""
    for r in rows(run, since):
        if r.get("event") == "ready" and r.get("lane") == lane:
            return r["time"]
    return None


def now():
    return time.time()
