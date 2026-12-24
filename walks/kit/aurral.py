"""The music server of a walk: Aurral 3.5.2 (the 1.x series has no other), in a container of its
own with the walk library, new for every run. It sits on an internal Docker network of its own:
nothing is published, it reaches nothing outside, and only this machine reaches it (through the
gate, `standins/gate.py`). YouTube is switched off and no download source is set, so it can only
serve what is in the walk library.

`aurral-<slice>` is the container and the network. Its one admin is the walk's own (`ADMIN`); the
two people's music users are ordinary ones, as the Nexus server makes them."""
import json
import os
import subprocess
import time
import urllib.error
import urllib.request

IMAGE = "ghcr.io/lklynet/aurral:3.5.2@sha256:3d00eb6d6d83842a39e511586b8bc292b46baabc1d55b2f998625e23354851ef"
ADMIN = ("keeper", "keeper-walk-1")          # fixture words, used nowhere else
OPENER = urllib.request.build_opener(urllib.request.ProxyHandler({}))


class AurralError(RuntimeError):
    pass


def docker(*words, check=True):
    said = subprocess.run(["docker", *map(str, words)], capture_output=True, text=True)
    if check and said.returncode:
        raise AurralError(f"docker {words[0]}: {said.stderr.strip()[-300:]}")
    return said.stdout.strip()


def address(run):
    """host:port, as this machine reaches it."""
    ip = docker("inspect", "-f", "{{range .NetworkSettings.Networks}}{{.IPAddress}}{{end}}", run.music_name)
    if not ip:
        raise AurralError(f"{run.music_name} is not running")
    return f"{ip}:3001"


def call(run, method, path, body=None, token=""):
    ask = urllib.request.Request(f"http://{address(run)}{path}", None if body is None else json.dumps(body).encode(),
                                 {"Content-Type": "application/json", **({"Authorization": f"Bearer {token}"} if token else {})},
                                 method=method)
    try:
        with OPENER.open(ask, timeout=30) as answer:
            return json.loads(answer.read() or b"null")
    except urllib.error.HTTPError as error:
        raise AurralError(f"{method} {path}: HTTP {error.code} {error.read()[:200]!r}") from None


def until(what, test, seconds):
    end, last = time.monotonic() + seconds, None
    while time.monotonic() < end:
        try:
            if value := test():
                return value
        except (AurralError, OSError, ValueError) as error:
            last = error
        time.sleep(.3)
    raise AurralError(f"{what}: not so after {seconds} s" + (f" ({last})" if last else ""))


def admin(run):
    return call(run, "POST", "/api/auth/login", {"username": ADMIN[0], "password": ADMIN[1]})["token"]


def start(run, music):
    """The container, empty but for the walk library (read where it is, never written), and its admin."""
    home = run.state / "aurral"
    for folder in ("config", "data/downloads/aurral"):
        (home / folder).mkdir(parents=True, exist_ok=True)
    docker("network", "create", "--internal", run.music_name)
    docker("run", "-d", "--rm", "--memory", "512m", "--cpus", "2", "--name", run.music_name, "--network", run.music_name,
           "-e", f"PUID={os.getuid()}", "-e", f"PGID={os.getgid()}", "-e", "LIBRARY_FOLDER=/data/downloads/aurral",
           "-e", "AURRAL_YTDLP_ASSET=", "-v", f"{home / 'config'}:/config", "-v", f"{home / 'data'}:/data",
           "-v", f"{music}:/music:ro", IMAGE)
    until("Aurral", lambda: call(run, "GET", "/api/health/live") is not None, 60)
    call(run, "POST", "/api/onboarding/complete", {
        "authUser": ADMIN[0], "authPassword": ADMIN[1], "downloadFolderPath": "/data/downloads/aurral",
        "existingMusic": {"path": "/music", "mode": "read-in-place"}})
    token = admin(run)
    call(run, "POST", "/api/settings", {"integrations": {"ytdlp": {"enabled": False}}}, token)
    scan(run, token)


def scan(run, token=""):
    """One full scan, waited out."""
    token = token or admin(run)
    job = call(run, "POST", "/api/library/refresh", {"mode": "full"}, token)["jobId"]

    def done():
        status = call(run, "GET", f"/api/library/refresh/{job}", None, token)["status"]
        if status == "failed":
            raise AurralError("the scan failed")
        return status in ("done", "completed")
    until("Aurral's scan of the walk library", done, 90)


def users(run):
    return {user["username"]: user for user in call(run, "GET", "/api/users", None, admin(run))}


def add_user(run, name, password):
    """An ordinary user, as the Nexus server makes one."""
    return call(run, "POST", "/api/users", {"username": name, "password": password, "role": "user"}, admin(run))


def new_password(run, name, password):
    """Somebody's password changed by Aurral's admin: the music login Nexus holds stops working."""
    call(run, "PATCH", f"/api/users/{users(run)[name]['id']}", {"password": password}, admin(run))


def stop(run):
    docker("rm", "-f", run.music_name, check=False)
    docker("network", "rm", run.music_name, check=False)
