"""The front proxy (nginx, as Nginx Proxy Manager would be) and its certificate.

Taken from X15's `nginx.conf` (experiments/x15), with its ports made the run's, its access log
given the query's harmless fields, and every music request sent through the gate. The Wine copy does not come
to it directly: it comes through `standins/pacer.py` (from 127.0.0.6), which hands it the TLS
stream one record at a time, because under Wine, Schannel holds back a record that a read takes
only part of (memory "wine-github-download-stall"). X15's small records and compacted music
answers for Wine are not needed with it.

The certificate is self-signed and its own trust anchor (`CA:TRUE`): under Wine, revocation of
a private authority's leaf fails (0x800b010e)."""
import re
import subprocess

from config import MUSIC_HOST, NEXUS_HOST, REPO, Run


def certificate(run: Run):
    run.tls.mkdir(parents=True, exist_ok=True)
    pem, key = run.tls / "front.pem", run.tls / "front.key"
    if pem.exists() and key.exists():
        return pem
    names = f"DNS:{NEXUS_HOST},DNS:{MUSIC_HOST},DNS:api.github.com,IP:127.0.0.1,IP:10.0.2.2"
    subprocess.run(["openssl", "req", "-x509", "-newkey", "rsa:2048", "-nodes", "-days", "3650",
                    "-keyout", str(key), "-out", str(pem), "-subj", f"/CN={NEXUS_HOST}",
                    "-addext", f"subjectAltName={names}", "-addext", "basicConstraints=critical,CA:TRUE"],
                   check=True, capture_output=True)
    key.chmod(0o644)  # read by nginx inside its container, as this user
    return pem


def documented(backend):
    """The proxy block `server/README.md` gives, cut from it, so that what is walked is what is
    written; `backend` is "name:port"."""
    text = (REPO / "server/README.md").read_text()
    block = re.search(r"^       location / \{\n.*?^       \}\n", text, re.M | re.S)
    if not block or "set $nexus_up nexus-server;" not in block[0] or "proxy_pass http://$nexus_up:8080;" not in block[0]:
        raise RuntimeError("server/README.md has no proxy block to walk")
    name, port = backend.split(":")
    return block[0].replace("set $nexus_up nexus-server;", f"set $nexus_up {name};").replace("$nexus_up:8080;", f"$nexus_up:{port};")


def config(run: Run, whole_frames: bool = False, deeds: bool = False, breaker: bool = False) -> str:
    """`whole_frames`: the live line's frames reach Wine as whole TLS records, as before F16
    (the `wine-whole-frames` break): a frame over about 1 KB is then held by Wine's Schannel
    until more data comes. `deeds`: the Nexus calls (not sign-in, not the live line) go through
    the deeds stand-in (`standins/deeds.py`, the deeds set) on their way to the backend.
    `breaker`: every Nexus call, sign-in and the live line too, goes through the breaker
    (`standins/breaker.py`, the backend set)."""
    b = run
    nexus_upstream = b.breaker if breaker else b.deeds if deeds else b.backend
    signin, live = (b.breaker, b.breaker) if breaker else (b.backend, b.tap)
    # nginx writes an upgraded (websocket) connection's bytes as it reads them from upstream,
    # one TLS record per read: ssl_buffer_size does not apply there. Reading at most 512 bytes
    # at a time keeps every live-line record small enough for any read the Wine copy makes;
    # without it a frame over about 1 KB (a Full with five songs) was held back by Wine until
    # the next large one, 12 s later (F16: the false L16 fault).
    live_records = "" if whole_frames else "\n            proxy_buffer_size 512;"
    nexus = f"""
        proxy_http_version 1.1;
        proxy_set_header Host $http_host;
        proxy_set_header X-Nexus-Scheme https;
        proxy_set_header X-Nexus-Peer 127.0.0.1;"""
    jams = documented(f"127.0.0.1:{b.backend}").replace("location / {", "location /jam/ {") if run.jams else ""
    return f"""worker_processes 1;
error_log /dev/null emerg;
pid /tmp/nginx.pid;
events {{ worker_connections 512; }}
http {{
    client_body_temp_path /tmp/body; proxy_temp_path /tmp/proxy;
    fastcgi_temp_path /tmp/f; uwsgi_temp_path /tmp/u; scgi_temp_path /tmp/s;
    map $http_upgrade $connection_upgrade {{ default upgrade; '' close; }}
    # Who is asking: the Wine copy comes through the pacer, from 127.0.0.6.
    map $remote_addr $walk_lane {{ 127.0.0.6 pc; default phone; }}
    # The query's harmless parts only: never the music login's token or salt.
    map $args $walk_id {{ default ""; "~(^|&)id=(?<i>[^&]+)" $i; }}
    log_format paths '$msec $remote_addr $server_addr:$server_port $request_method $uri id=$walk_id $status $request_time $body_bytes_sent';
    access_log /state/evidence/front.log paths;

    server {{
        listen 127.0.0.1:{b.github} ssl;
        server_name api.github.com;
        ssl_certificate /tls/front.pem; ssl_certificate_key /tls/front.key;
        default_type application/json;
        return 404 '{{"message":"No releases in the walk fixture"}}';
    }}
    server {{
        listen 127.0.0.1:{b.nexus_front} ssl;
        ssl_certificate /tls/front.pem; ssl_certificate_key /tls/front.key;
        # Small records, so that a whole one fits any read the Wine copy makes (with the pacer).
        ssl_buffer_size 512;
        client_max_body_size 1m;
        location = /nexus/api/signin {{{nexus}
            proxy_pass http://127.0.0.1:{signin};
            proxy_set_header Connection close;
            proxy_buffering on;
            proxy_read_timeout 150s;
            chunked_transfer_encoding off;
            keepalive_timeout 0;
        }}
        location = /nexus/api/live {{
            proxy_pass http://127.0.0.1:{live};
            proxy_http_version 1.1;
            proxy_set_header Upgrade $http_upgrade;
            proxy_set_header Connection $connection_upgrade;
            proxy_set_header Host $http_host;
            proxy_read_timeout 85s;
            proxy_buffering off;{live_records}
        }}
{jams}        location / {{{nexus}
            proxy_pass http://127.0.0.1:{nexus_upstream};
            proxy_set_header Upgrade $http_upgrade;
            proxy_set_header Connection $connection_upgrade;
            proxy_read_timeout 85s;
            proxy_buffering off;
        }}
    }}
    # The music server, for the phone.
    server {{
        listen 127.0.0.1:{b.music_front} ssl;
        ssl_certificate /tls/front.pem; ssl_certificate_key /tls/front.key;
        ssl_buffer_size 512;
        location / {{
            proxy_pass http://127.0.0.1:{b.gate};
            proxy_http_version 1.1;
            proxy_set_header X-Walk-Lane $walk_lane;
            proxy_buffering off;
            proxy_read_timeout 120s;
        }}
    }}
}}
"""
