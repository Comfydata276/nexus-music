"""The deeds stand-in (C61): between the front and the Nexus backend for the deeds set, so that
the answers around a delete of listening history can be spoiled at the right moment. Every
request passes to the backend unchanged unless a control file says otherwise, and each one is
logged (when, path, what was done) to `deeds.log`; bodies are never logged.

Controls (files in the control folder; each is used once, then removed by this stand-in):

- `deed-hold`: the next delete is passed to the backend at once (so it is done) and its answer
  is held for the number of seconds in the file before it goes back;
- `deed-spoil-404` or `deed-spoil-502`: while a delete's answer is held, the first other call
  (not the check, not a step of the delete, not the live line) is answered with a 404 page or
  a proxy's 502 page, without reaching the backend;
- `deed-own-502-done`: the next delete is passed to the backend (so it is done) and its
  answer replaced by a proxy's 502 page;
- `deed-own-502-unsent`: the next delete is answered with a proxy's 502 page and never
  reaches the backend.

    deeds.py <state folder> <listen port> <backend port>
"""
import asyncio
import sys
import time
from pathlib import Path

STATE = Path(sys.argv[1])
LISTEN, UPSTREAM = int(sys.argv[2]), int(sys.argv[3])
CONTROLS = STATE / "controls"
LOG = STATE / "evidence" / "deeds.log"

DELETE = "/nexus/api/delete-listening-data"
# The check and the delete's own steps are never the "other call".
NOT_OTHER = ("/nexus/api/hello", DELETE, "/nexus/api/grant", "/nexus/api/events/stats", "/nexus/api/live",
             "/nexus/api/signin")
PAGES = {
    "404": b"HTTP/1.1 404 Not Found\r\nContent-Type: text/html\r\nContent-Length: 45\r\nConnection: close\r\n\r\n"
           b"<html><body><h1>Not Found</h1></body></html>",
    "502": b"HTTP/1.1 502 Bad Gateway\r\nContent-Type: text/html\r\nContent-Length: 58\r\nConnection: close\r\n\r\n"
           b"<html><head><title>502 Bad Gateway</title></head></html>",
}
holding = {"on": False}


def log(line):
    with LOG.open("a") as f:
        f.write(f"{time.time():.3f} {line}\n")


def take(name):
    """The control `name` if it is there (its text), removed; else None."""
    path = CONTROLS / name
    try:
        text = path.read_text().strip()
        path.unlink()
        return text
    except FileNotFoundError:
        return None


def spoil():
    """The page the next other call is answered with ("404" or "502"), if one is asked for."""
    for kind in ("404", "502"):
        if take(f"deed-spoil-{kind}") is not None:
            return kind
    return None


async def read_request(reader):
    head = await reader.readuntil(b"\r\n\r\n")
    length = 0
    for row in head.split(b"\r\n")[1:]:
        if row.lower().startswith(b"content-length:"):
            length = int(row.split(b":", 1)[1].strip() or 0)
    body = await reader.readexactly(length) if length else b""
    return head, body


async def backend(head, body):
    """The backend's whole answer to one request (the front asks with Connection: close)."""
    up_reader, up_writer = await asyncio.open_connection("127.0.0.1", UPSTREAM)
    up_writer.write(head + body)
    await up_writer.drain()
    answer = await up_reader.read()
    up_writer.close()
    return answer


async def pipe(reader, writer):
    try:
        while data := await reader.read(65536):
            writer.write(data)
            await writer.drain()
    except (ConnectionError, asyncio.CancelledError):
        pass
    finally:
        writer.close()


async def relay(reader, writer):
    try:
        head, body = await read_request(reader)
    except (asyncio.IncompleteReadError, asyncio.LimitOverrunError, ConnectionError, ValueError):
        writer.close()
        return
    first = head.split(b"\r\n", 1)[0].decode(errors="replace").split(" ")
    path = (first[1] if len(first) > 1 else "/").split("?", 1)[0]
    upgrade = any(row.lower().startswith(b"upgrade:") for row in head.split(b"\r\n"))
    try:
        if path == DELETE and take("deed-own-502-unsent") is not None:
            log(f"{path} answered with a 502 page, not sent to the backend")
            writer.write(PAGES["502"])
        elif path == DELETE and take("deed-own-502-done") is not None:
            answer = await backend(head, body)
            log(f"{path} done by the backend ({answer.split(b' ', 2)[1].decode(errors='replace')}); "
                "answered with a 502 page")
            writer.write(PAGES["502"])
        elif path == DELETE and (hold := take("deed-hold")) is not None:
            answer = await backend(head, body)
            seconds = float(hold or 12)
            log(f"{path} done by the backend ({answer.split(b' ', 2)[1].decode(errors='replace')}); "
                f"answer held {seconds:.0f} s")
            holding["on"] = True
            await asyncio.sleep(seconds)
            holding["on"] = False
            log(f"{path} answer let go")
            writer.write(answer)
        elif holding["on"] and not upgrade and path not in NOT_OTHER and (kind := spoil()):
            log(f"{path} answered with a {kind} page while the delete's answer is held")
            writer.write(PAGES[kind])
        else:
            # Everything else, the live line's upgrade too, passes as it is.
            up_reader, up_writer = await asyncio.open_connection("127.0.0.1", UPSTREAM)
            up_writer.write(head + body)
            await up_writer.drain()
            log(f"{path} passed")
            await asyncio.gather(pipe(reader, up_writer), pipe(up_reader, writer))
            return
        await writer.drain()
    except (ConnectionError, OSError) as e:
        log(f"{path} {type(e).__name__}")
    finally:
        writer.close()


async def main():
    async with await asyncio.start_server(relay, "127.0.0.1", LISTEN) as server:
        await server.serve_forever()

asyncio.run(main())
