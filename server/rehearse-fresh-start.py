#!/usr/bin/env python3
"""The rehearsal before a server is changed from 0.x to 1.x: the real programs, on folders of
their own, with made-up people. It needs Docker, and touches nothing it did not make.

    server/rehearse-fresh-start.py <0.x image> <1.x image, or the program built from this tree>

1. The 0.x server makes its folders: two people, plays, a lyric index, a nightly copy. It is
   killed, as Docker kills it, so some of its data is still in the file SQLite writes ahead in.
2. The 1.x server is given copies of them, in every way it can be run. Each time it must stop,
   say that these are an older server's, and leave every file and folder as it was: the bytes,
   the size, the mode, the number on the disk and the times.
3. The 0.x server is started on the same copies again, and has everything.
4. The 1.x server is started on two empty folders and again on what it made. The 0.x server
   refuses those, and changes nothing either.

About a quarter of a minute. The folders it leaves behind on a failure are named; else they are deleted.
"""
import hashlib, http.client, itertools, json, os, re, secrets, shutil, signal, stat, subprocess, sys, tempfile, time
from concurrent.futures import ThreadPoolExecutor

AT, PROXY, PORT, ORIGIN = "127.2.0.5", "127.2.0.8", 38441, "https://rehearsal.example"
NAME = f"nexus-fresh-start-{os.getpid()}"
CODE = r"\b[0-9A-Z]{6}-[0-9A-Z]{6}\b"
PASSWORD = "a made-up password " + secrets.token_hex(6)
WORDS = ("older than 1.0", "starts afresh", "two new, empty folders")
if len(sys.argv) != 3:
    sys.exit(__doc__)
OLD, NEW = sys.argv[1:]
NUMBER = itertools.count(1)
ROOT = tempfile.mkdtemp(prefix="nexus-fresh-start-")


def docker(*args, check=True, within=60):
    done = subprocess.run(["docker", *args], text=True, capture_output=True, timeout=within)
    if check and done.returncode:
        raise SystemExit(f"docker {args[0]}: {done.stderr.strip()}")
    return done


def program(which, root, *args, serve=False):
    """`which` on the folders in `root`. Its own exit and words, or served in the background."""
    name = NAME if serve else f"{NAME}-{next(NUMBER)}"
    run = ["run", "--network", "host", "--user", f"{os.getuid()}:{os.getgid()}", "--memory", "512m", "--name", name,
           "-v", f"{root}/data:/data", "-v", f"{root}/state:/state", "-v", f"{ROOT}/other:/other:ro", "-v", f"{ROOT}/reader.json:/run/secrets/nexus-lyrics-reader:ro"]
    for setting, value in {"NEXUS_MUSIC_SERVER": "http://127.0.0.1:9", "NEXUS_PROXY": PROXY, "NEXUS_LISTEN": f"{AT}:{PORT}", "NEXUS_PUBLIC_ORIGIN": ORIGIN}.items():
        run += ["-e", f"{setting}={value}"]
    if serve:
        run.append("-d")
    if os.path.isfile(which):
        run += ["-v", f"{os.path.abspath(which)}:/nexus-music-server:ro", "--entrypoint", "/nexus-music-server", "nexus-music-dev"]
    else:
        run.append(which)
    try:
        done = docker(*run, *args, check=serve, within=20)
    except subprocess.TimeoutExpired:
        raise AssertionError((which, args, "it went on instead of stopping", stop(name))) from None
    if not serve:
        stop(name)
    return done.returncode, done.stdout + done.stderr


def stop(name=NAME):
    """As Docker stops this server: killed."""
    said = docker("logs", name, check=False)
    docker("rm", "-f", name, check=False)
    return said.stdout + said.stderr


def call(path, body=None, session=None):
    line = http.client.HTTPConnection(AT, PORT, timeout=20, source_address=(PROXY, 0))
    head = {"X-Nexus-Scheme": "https", "Content-Type": "application/json"}
    if session:
        head["Authorization"] = "Bearer " + session
    line.request("GET" if body is None else "POST", "/nexus/api/" + path, None if body is None else json.dumps(body), head)
    answer = line.getresponse()
    said = answer.read()
    line.close()
    if answer.status != 200:
        raise AssertionError((path, answer.status, said[:200]))
    return json.loads(said)


def hello():
    """What it says of itself, once it answers."""
    for _ in range(100):
        try:
            return call("hello")
        except OSError:
            time.sleep(0.1)
    raise SystemExit("it does not answer:\n" + stop())


def sign_in(email, speaks, credential):
    done = call("signin", {"credential": credential, "device_secret": secrets.token_hex(32), "device_name": "A phone", "device_kind": "phone",
                           "app_version": "0.41.30", "speaks": speaks, "restore": None})["done"]
    return done["result"], done["receipt"]["stamp"]["life"]


def everything(root):
    """All that can be told of the folders without opening a file for writing."""
    found = {}
    for folder in ("data", "state"):
        for at, folders, files in os.walk(f"{root}/{folder}"):
            for path in [at] + [f"{at}/{name}" for name in files]:
                is_ = os.lstat(path)
                read = hashlib.sha256(open(path, "rb").read()).hexdigest() if stat.S_ISREG(is_.st_mode) else None
                found[os.path.relpath(path, root)] = (read, is_.st_size, oct(is_.st_mode), is_.st_ino, is_.st_mtime_ns, is_.st_ctime_ns)
    return found


def folders(name, data=None, state=None):
    root = f"{ROOT}/{name}"
    for folder, of in (("data", data), ("state", state)):
        if of:
            shutil.copytree(f"{of}/{folder}", f"{root}/{folder}")
        else:
            os.makedirs(f"{root}/{folder}")
    return root


def refused(which, root, way, words=WORDS):
    before = everything(root)
    code, said = program(which, root, *way)
    after = everything(root)
    changed = sorted(name for name in before.keys() | after.keys() if before.get(name) != after.get(name))
    assert code == 1 and all(word in said for word in words), (way, code, said)
    assert not changed, (way, "changed", changed)


def form(root):
    head = open(f"{root}/data/nexus.db", "rb").read(100)
    return int.from_bytes(head[60:64], "big")


def plays(count):
    now = int(time.time() * 1000) - count * 240_000
    events = []
    for n in range(count):
        start = secrets.token_hex(16)
        song = {"song_id": f"made-up-{n % 40}", "title": f"Song {n % 40}", "artist": "Brindle Hollow", "album": "Cartography of Rain"}
        events.append({"id": start, "at_ms": now + n * 240_000, "sequence": 2 * n + 1, "event": {
            "kind": "start", **song, "genres": ["Folk"], "from": {"kind": "queue"}, "began": "pressed_here", "sound": "streamed", "position_ms": 0}})
        events.append({"id": secrets.token_hex(16), "at_ms": now + n * 240_000 + 180_000, "sequence": 2 * n + 2, "event": {
            "kind": "stop", "start": start, "position_ms": 180_000, "duration_ms": 180_000, "heard_ms": 180_000, "why": {"kind": "finished"}}})
    return events


def starts(session, restore):
    whole = {"from_ms": 0, "before_ms": 253402300800000}
    return call("events/overview", {"head": {"speaks": [1, 1], "restore": restore}, "span": whole}, session)["done"]["result"]["starts"]


def main():
    os.makedirs(f"{ROOT}/other")
    with open(f"{ROOT}/reader.json", "w") as file:
        json.dump({"internal": "http://127.0.0.1:9", "name": "reader", "password": "made up"}, file)
    os.chmod(f"{ROOT}/reader.json", 0o400)

    old = folders("old")
    code, said = program(OLD, old, "set-up", "ada@example.org", "Ada")
    assert code == 0, said
    first = re.search(CODE, said)[0].replace("-", "")
    program(OLD, old, serve=True)
    was = hello()
    who, life = sign_in("ada@example.org", [1, 1], {"code": {"code": first, "new_password": PASSWORD}})
    for part in (plays(100), plays(100)):
        answers = call("events/send", {"head": {"speaks": [1, 1], "restore": who["restore"]}, "life": life, "events": part}, who["session"])["done"]["result"]["answers"]
        assert all(answer["outcome"] == "taken" for answer in answers), answers[:2]
    assert starts(who["session"], who["restore"]) == 200
    for _ in range(100):
        if os.path.exists(f"{old}/data/lyrics-index.db") and any(name.endswith(".db") for name in os.listdir(f"{old}/data/copies")):
            break
        time.sleep(0.1)
    stop()
    there = everything(old)
    copy = next(name for name in there if name.startswith("data/copies/") and name.endswith(".db"))
    assert "data/lyrics-index.db" in there and "state/id" in there and there["data/nexus.db-wal"][1] > 0, sorted(there)
    print(f"1. {OLD} made form {form(old)}: {len(there)} files and folders, 200 plays, killed with "
          f"{there['data/nexus.db-wal'][1]:,} bytes still written ahead")

    shutil.copy(f"{old}/{copy}", f"{ROOT}/other/old-copy.db")
    ways = [(), ("set-up", "bo@example.org", "Bo"), ("recover", "ada@example.org"), ("put-back", "/other/old-copy.db"), ("put-back", f"/{copy}"), ("take-as-is",)]
    cases = {"both": folders("both", old, old), "the data alone": folders("data-only", data=old), "the state alone": folders("state-only", state=old)}
    copies = folders("copies-only")
    shutil.copytree(f"{old}/data/copies", f"{copies}/data/copies")
    index = folders("index-only")
    shutil.copy(f"{old}/data/lyrics-index.db", f"{index}/data")
    cases.update({"its nightly copies alone": copies, "its lyric index alone": index})
    def tried(case):
        for way in ways:
            refused(NEW, cases[case], way)
        return f"2. 1.x on {case}: refused {len(ways)} ways, nothing changed"
    with ThreadPoolExecutor(len(cases)) as side_by_side:
        for said in side_by_side.map(tried, cases):
            print(said)
    assert everything(old) == there, "the first folders were changed"

    program(OLD, cases["both"], serve=True)
    again = hello()
    who, _ = sign_in("ada@example.org", [1, 1], {"password": {"email": "ada@example.org", "password": PASSWORD}})
    assert (again["id"], starts(who["session"], who["restore"])) == (was["id"], 200)
    stop()
    print("3. 0.x again on those folders: the same server, Ada signs in, 200 plays")

    new = folders("new")
    program(NEW, new, serve=True)
    fresh = hello()
    first = re.search(CODE, stop())
    assert first and form(new) >= 100 and fresh["id"] != was["id"], (form(new), fresh)
    program(NEW, new, serve=True)
    assert hello()["id"] == fresh["id"]
    stop()
    print(f"4. 1.x on two empty folders: form {form(new)}, a server of its own with a set-up code, and the same one when started again")
    before = everything(new)
    code, said = program(OLD, new)
    assert code != 0 and everything(new) == before, (code, said)
    print(f"   0.x on the 1.x folders: refused, nothing changed ({said.strip().splitlines()[-1][:150]})")
    shutil.rmtree(ROOT)
    print("GOOD")


if __name__ == "__main__":
    signal.signal(signal.SIGTERM, lambda *_: sys.exit("stopped"))
    try:
        main()
    except BaseException:
        stop()
        print(f"NOT GOOD. The folders are in {ROOT}", file=sys.stderr)
        raise
