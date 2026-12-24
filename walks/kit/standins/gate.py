"""The music gate: every request to the music server (Aurral) passes here, from the phone's
front and from the Wine copy's. It logs each (when, who, which method, which id: never the
login's token) to `music.log`, and takes these from the control folder:

- `refuse-<id>`: a request naming that song or album id is answered 404, as a server that does
  not have it would ("give Windows a song the server does not have"); `refuse-<method>` or
  `refuse-<method>-<lane>` (for example `refuse-stream-phone`) answers every such request so;
- `hold-<method>` or `hold-<method>-<lane>` (for example `hold-search3-pc`, Windows' fetch of
  the whole library): such requests wait until the file goes; `hold-<id>` holds what names that
  song or album;
- `answer-<method>` (for example `answer-getSimilarSongs2`, which Aurral answers with little
  when it may ask nobody outside): such requests are answered with the JSON in the file;
- `redirect-<method>` (`redirect-getCoverArt`): such requests are sent on (302) to the address in the
  file, as Aurral does for a cover it has no picture of but knows on the web.

Made from X15's `hold-relay.py` and `hold-lookup.py` (experiments/x15), which did one fault each.

A second log, `music.jsonl`, has a line for each request with what the walks of 1.x ask about: whether
a stream was asked for as it is or converted (`format`, `maxBitRate`), and the status it was answered with.

    gate.py <state folder> <listen port> <the music server, host:port>
"""
import asyncio
import json
import sys
import time
from pathlib import Path
from urllib.parse import parse_qs, urlsplit

STATE = Path(sys.argv[1])
LISTEN = int(sys.argv[2])
HOST, PORT = sys.argv[3].rsplit(":", 1)
CONTROLS = STATE / "controls"
LOG = STATE / "evidence" / "music.log"
ASKED = STATE / "evidence" / "music.jsonl"


async def pipe(reader, writer, first=None):
    try:
        while data := await reader.read(65536):
            if first is not None and not first:
                first.append(data[:200])
            writer.write(data)
            await writer.drain()
    except (ConnectionError, asyncio.CancelledError):
        pass
    finally:
        writer.close()


async def relay(reader, writer):
    try:
        head = await reader.readuntil(b"\r\n\r\n")
    except (asyncio.IncompleteReadError, asyncio.LimitOverrunError, ConnectionError):
        writer.close()
        return
    first = head.split(b"\r\n", 1)[0].decode(errors="replace").split(" ")
    target = first[1] if len(first) > 1 else "/"
    route = urlsplit(target)
    method = route.path.rsplit("/", 1)[-1].removesuffix(".view")
    query = parse_qs(route.query)
    ident = (query.get("id") or [""])[0]
    lane = next((row.split(b":", 1)[1].strip().decode() for row in head.split(b"\r\n")
                 if row.lower().startswith(b"x-walk-lane:")), "?")
    came = time.time()
    outcome, answer_head = "passed", []
    refusals = [CONTROLS / f"refuse-{ident}"] if ident else []
    refusals += [CONTROLS / f"refuse-{method}", CONTROLS / f"refuse-{method}-{lane}"]
    if any(r.exists() for r in refusals):
        outcome = "refused"
        writer.write(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
        await writer.drain()
        writer.close()
    elif (answer := CONTROLS / f"answer-{method}").exists():
        outcome = "answered"
        body = answer.read_bytes()
        writer.write(b"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: %d\r\nConnection: close\r\n\r\n" % len(body) + body)
        await writer.drain()
        writer.close()
    elif (away := CONTROLS / f"redirect-{method}").exists():
        outcome = "sent on"
        writer.write(b"HTTP/1.1 302 Found\r\nLocation: %s\r\nCache-Control: public, max-age=31536000, immutable\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                     % away.read_bytes().strip())
        await writer.drain()
        writer.close()
    else:
        holds = [CONTROLS / f"hold-{method}", CONTROLS / f"hold-{method}-{lane}"]
        holds += [CONTROLS / f"hold-{ident}"] if ident else []
        if any(h.exists() for h in holds):
            outcome = "held"
            while any(h.exists() for h in holds):
                await asyncio.sleep(.05)
        try:
            up_reader, up_writer = await asyncio.open_connection(HOST, int(PORT))
        except OSError:
            outcome = "upstream down"
            writer.close()
        else:
            up_writer.write(head)
            await up_writer.drain()
            await asyncio.gather(pipe(reader, up_writer), pipe(up_reader, writer, answer_head))
    with LOG.open("a") as log:
        log.write(f"{came:.3f} {time.time() - came:.3f} {lane} {method} id={ident} {outcome}\n")
    status = answer_head[0].split(b" ", 2)[1].decode(errors="replace") if answer_head and b" " in answer_head[0] else ""
    with ASKED.open("a") as log:
        # Fields named one by one, so that no login can ever be among them.
        log.write(json.dumps(dict(at=round(came, 3), lane=lane, method=method, id=ident, outcome=outcome, status=status,
                                  **{key: query[key][0] for key in ("format", "maxBitRate", "size") if query.get(key)})) + "\n")


async def main():
    async with await asyncio.start_server(relay, "127.0.0.1", LISTEN) as server:
        await server.serve_forever()

asyncio.run(main())
