"""The Jam walk's servers: the backend with `NEXUS_JAMS=on` behind nginx with the very block
`server/README.md` gives for Nginx Proxy Manager, on a Docker network of their own. No music
server: a Jam never asks one anything. Every container is named `nexus-<slice>-*` and is stopped
by its name; each also ends by itself after `LASTS`. Nothing here reaches anything off this
machine, and every name is made up."""
import json
import re
import secrets
import subprocess
import sys
import time
from pathlib import Path

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE.parent / "kit"))
import front as kit_front  # noqa: E402
from config import NEXUS_HOST, REPO, Run  # noqa: E402
from rig import HEADERS, NGINX_IMAGE, RigError, server_image, sh, wait  # noqa: E402,F401

from wire import Front  # noqa: E402

LASTS = "100m"
SUBNET = "10.231.83."
ADMIN = ("wren@example.org", "Wren", "Wren-walk-fixture-1234")


def recipe(backend):
    """The README's block, cut from the README, so that what is walked is what is written."""
    text = (REPO / "server/README.md").read_text()
    block = re.search(r"^       location / \{\n.*?^       \}\n", text, re.M | re.S)
    if not block or "proxy_pass http://$nexus_up:8080;" not in block[0]:
        raise RigError("server/README.md has no proxy block to walk")
    return block[0].replace("set $nexus_up nexus-server;", f"set $nexus_up {backend};")


class Rig:
    def __init__(self, slice_name, port, image=""):
        self.run = Run(slice=slice_name, base=port - 13, server_image=image)
        self.run.root = Path.home() / ".cache" / f"nexus-walk-jam-{slice_name}"
        self.state = self.run.state
        self.port = port
        self.logs = []
        self.front = None

    def name(self, part):
        return self.run.name(part)

    def start(self, part, *args):
        """A container in the foreground of a client of its own, its output in a file."""
        log = self.state / f"{part}-{len(self.logs)}.log"
        self.logs.append(log)
        with log.open("wb") as out:
            subprocess.Popen(["timeout", LASTS, "docker", "run", "--rm", "--name", self.name(part), *map(str, args)],
                             stdout=out, stderr=subprocess.STDOUT, stdin=subprocess.DEVNULL, start_new_session=True)

    def env(self):
        return ["-e", f"NEXUS_PROXY={SUBNET}2", "-e", "NEXUS_MUSIC_SERVER=http://127.0.0.1:9",
                "-e", f"NEXUS_PUBLIC_ORIGIN={self.run.nexus_origin}", "-e", "NEXUS_LINKING=on", "-e", "NEXUS_JAMS=on",
                "-v", f"{self.name('data')}:/data", "-v", f"{self.name('store')}:/state", "--user", "65532:65532"]

    def backend_up(self):
        self.start("backend", "--memory", "512m", "--network", self.name("net"), "--ip", f"{SUBNET}3",
                   "--tmpfs", "/tmp:rw,noexec,nosuid,size=64m", *self.env(), self.image)

    def front_up(self):
        self.start("front", "--memory", "128m", "--network", self.name("net"), "--ip", f"{SUBNET}2",
                   "-p", f"127.0.0.1:{self.port}:8443", "-v", f"{self.run.tls}:/tls:ro", "-v", f"{self.state}/front.conf:/front.conf:ro",
                   NGINX_IMAGE, "nginx", "-g", "daemon off;", "-c", "/front.conf")

    def stop(self, part, seconds=10):
        sh("docker", "stop", "-t", seconds, self.name(part), check=False)
        wait(f"{part} gone", lambda: sh("docker", "inspect", self.name(part), check=False).returncode != 0, 30)

    def up(self):
        self.down()
        self.state.mkdir(parents=True, exist_ok=True)
        self.image = server_image(self.run)
        self.front = Front(NEXUS_HOST, self.port, kit_front.certificate(self.run))
        (self.state / "front.conf").write_text(f"""worker_processes 1;
error_log /dev/stderr warn;
pid /tmp/nginx.pid;
events {{ worker_connections 1024; }}
http {{
    access_log off;
    server {{
        listen 8443 ssl;
        server_name {NEXUS_HOST};
        ssl_certificate /tls/front.pem; ssl_certificate_key /tls/front.key;
{recipe(self.name('backend'))}
    }}
}}
""")
        sh("docker", "network", "create", "--subnet", f"{SUBNET}0/24", self.name("net"))
        for volume in ("data", "store"):
            sh("docker", "volume", "create", self.name(volume))
        sh("docker", "run", "--rm", "--name", self.name("init"), "-v", f"{self.name('data')}:/data",
           "-v", f"{self.name('store')}:/state", "alpine:3.20", "sh", "-c", "chown 65532:65532 /data /state && chmod 700 /data /state")
        said = sh("docker", "run", "--rm", "--name", self.name("setup"), "--network", "none", *self.env(), self.image,
                  "set-up", ADMIN[0], ADMIN[1]).stdout
        self.code = re.search(r"\b[A-Z0-9]{6}-[A-Z0-9]{6}\b", said)[0]
        self.backend_up()
        self.front_up()

    def down(self):
        for part in ("front", "backend", "setup", "init"):
            sh("docker", "rm", "-f", self.name(part), check=False)
        for volume in ("data", "store"):
            sh("docker", "volume", "rm", "-f", self.name(volume), check=False)
        sh("docker", "network", "rm", self.name("net"), check=False)

    # ---- what the server holds and has written ------------------------------------------------
    def memory(self, what="anon"):
        """The server's own memory in KiB: what it has allocated and touched, not the disk's
        cache; or with "sock", what the network holds for it."""
        inside = sh("docker", "inspect", "--format", "{{.Id}}", self.name("backend")).stdout.strip()
        stat = Path(f"/sys/fs/cgroup/system.slice/docker-{inside}.scope/memory.stat").read_text()
        return int(re.search(rf"^{what} (\d+)$", stat, re.M)[1]) // 1024

    def written(self):
        """Everything the servers have written: their output, the data and the store kept apart."""
        for log in self.logs:
            yield log.name, log.read_bytes()
        for volume in ("data", "store"):
            yield volume, subprocess.run(["docker", "run", "--rm", "--name", self.name("init"), "-v", f"{self.name(volume)}:/it:ro",
                                          "alpine:3.20", "tar", "-C", "/it", "-cf", "-", "."], capture_output=True, check=True).stdout

    # ---- accounts ---------------------------------------------------------------------------
    async def post(self, path, body, headers=()):
        said = json.dumps(body).encode()
        status, _, answer = await self.front.ask("POST", "/nexus/api/" + path, [
            "Content-Type: application/json", f"Content-Length: {len(said)}", *headers], said)
        if status != 200:
            raise RigError(f"{path}: HTTP {status} {answer[:200]!r}")
        return json.loads(answer)

    def page(self):
        return ["X-Nexus-Admin: 1", f"Origin: {self.run.nexus_origin}"]

    async def sign_in(self, credential, name, admin=False):
        done = (await self.post("signin", {"credential": credential, "device_secret": secrets.token_hex(32), "device_name": name,
                                           "device_kind": "pc", "app_version": "0.41.30", "speaks": [1, 1], "restore": None},
                                self.page() if admin else ()))["done"]["result"]
        return {"session": done["session"], "restore": done["restore"], "device": done.get("device")}

    async def accounts(self, count):
        """The admin's own two devices, and `count` hosts, each an account of its own."""
        await self.sign_in({"code": {"code": self.code.replace("-", ""), "new_password": ADMIN[2]}}, "Desk", True)
        known = {"password": {"email": ADMIN[0], "password": ADMIN[2]}}
        self.admin = await self.sign_in(known, "Desk", True)
        own = [await self.sign_in(known, name) for name in ("Porch", "Kitchen")]
        hosts = []
        for number in range(count):
            email, rid = f"host{number}@example.org", secrets.randbits(62) + 1
            made = await self.change("create-account", {"create_account": email}, {"email": email, "name": f"Host{number}"}, rid)
            code = find_code(made)
            hosts.append(await self.sign_in({"code": {"code": code, "new_password": f"Host{number}-walk-fixture-1234"}}, f"Den{number}"))
        return own, hosts

    def signed(self, who):
        return [*self.page(), "Authorization: Bearer " + who["session"]]

    async def change(self, path, action, change, rid):
        head = {"speaks": [1, 1], "restore": self.admin["restore"]}
        grant = (await self.post("admin/grant", {"head": head, "change": {"request_id": rid, "action": action}, "password": ADMIN[2]},
                                 self.signed(self.admin)))["done"]["grant"]
        return await self.post("admin/" + path, {"head": head, "request_id": rid, "change": change, "grant": grant}, self.signed(self.admin))


def find_code(made):
    """The one-time code in a created account's answer, wherever it stands in it."""
    if isinstance(made, dict):
        for name, value in made.items():
            if name == "issued" and isinstance(value, str):
                return value.replace("-", "")
            if (found := find_code(value)):
                return found
    return None


async def ready(rig, seconds=40):
    import asyncio
    end = time.monotonic() + seconds
    while time.monotonic() < end:
        try:
            status, _, body = await rig.front.ask("GET", "/nexus/api/hello")
            if status == 200:
                return json.loads(body)
        except Exception:  # noqa: BLE001 - not up yet, in any way
            pass
        await asyncio.sleep(0.2)
    raise RigError("the backend did not answer behind the proxy")
