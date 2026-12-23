"""Old copies of the shared core in the nightly walk's own phone build. Every time the phone moves to a new
core, cargo makes another folder of it for each kind of machine (0.075 GB each, six at a time) and never
removes one. `old_cores` finds those not needed any more: all but the two newest **and** the last built,
of the core and of its small neighbour, each counted by itself."""
import json
import os
import re
import shutil
from pathlib import Path

TARGETS = ("target", "target-plain")
TRIPLES = ("x86_64-unknown-linux-gnu", "x86_64-linux-android", "aarch64-linux-android")
CORE, NEIGHBOUR = "nexus-core", "nexus-core-android"
KEEP = 2


def folders(where):
    """The folders cargo made there, newest first, by the newest file inside. Anything else there is left alone."""
    found = []
    for path in where.iterdir() if where.is_dir() and not where.is_symlink() else ():
        if re.fullmatch(r"[0-9a-f]{16}", path.name) and path.is_dir() and not path.is_symlink():
            times = [os.lstat(os.path.join(at, name)).st_mtime for at, _, names in os.walk(path) for name in names]
            found.append((max(times, default=os.lstat(path).st_mtime), path))
    return [path for _, path in sorted(found, reverse=True)]


def last_built(release):
    """(core folder, neighbour folder) of the last build in this `release`, or None if it can't be told.
    Going back to an earlier core makes nothing newer, so the time doesn't say. The library beside does: it is
    the very file (a second name of it) in the neighbour's folder, whose record names the core it was made
    with by the number in that core's own record."""
    try:
        library = os.stat(release / "libnexus_core_android.so")
        for neighbour in folders(release / "build" / NEIGHBOUR):
            if not any(os.path.samestat(library, file.stat()) for file in (neighbour / "out").glob("*.so")):
                continue
            record, = (neighbour / "fingerprint").glob("lib-*.json")
            made_with, = {dep[3].to_bytes(8, "little").hex() for dep in json.loads(record.read_text())["deps"] if dep[1] == "nexus_core"}
            core, = [path for path in folders(release / "build" / CORE)
                     if (path / "fingerprint" / "lib-nexus_core").read_text().strip() == made_with]
            return core, neighbour
    except (OSError, ValueError, KeyError, IndexError, TypeError, AttributeError, OverflowError):
        pass
    return None


def old_cores(phone, say=print):
    """The folders that may go from this phone checkout's build, or none of a kind whose last build can't be told."""
    old = []
    for target in TARGETS:
        for triple in TRIPLES:
            release = Path(phone) / "app" / "build" / "core" / target / triple / "release"
            if not (release / "build").is_dir() or release.resolve() != Path(phone).resolve() / release.relative_to(phone):
                continue
            many = {name: folders(release / "build" / name) for name in (CORE, NEIGHBOUR)}
            if all(len(those) <= KEEP for those in many.values()):
                continue
            last = last_built(release)
            if last is None:
                say(f"old cores: {target}/{triple}: the last built can't be told, so all stay")
                continue
            old += [path for those in many.values() for path in those[KEEP:] if path not in last]
    return old


def tidy_cores(phone, stays, dry=False, say=print):
    """Removes them, each folder whole: half of one can make the next build believe it is done. `stays`: asked of
    each folder right before; the reason why nothing may go now (a gate, the protect list), or None."""
    old = old_cores(phone, say)
    gone = 0
    if not dry and not stays(Path(phone)):
        # What an earlier night was cut off in.
        for target in TARGETS:
            for triple in TRIPLES:
                for name in (CORE, NEIGHBOUR):
                    for half in (Path(phone) / "app" / "build" / "core" / target / triple / "release" / "build" / name).glob(".old-*"):
                        shutil.rmtree(half, ignore_errors=True)
    for path in old:
        if not dry:
            if (why := stays(path)):
                say(f"old cores: {why}, {len(old) - gone} left for the next night")
                break
            # Out of cargo's sight in one step, then deleted: no half folder under its own name, ever.
            away = path.with_name(f".old-{path.name}")
            shutil.rmtree(away, ignore_errors=True)
            path.rename(away)
            shutil.rmtree(away)
        gone += 1
    if old:
        say(f"old cores: {gone} of {len(old)} {'would go' if dry else 'removed'}")
    return old
