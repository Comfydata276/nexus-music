"""The deeds stand-in (C61): between the front and the Nexus backend for the deeds set, so that
the answers around a delete of listening history can be spoiled at the right moment. Every
request passes to the backend unchanged unless a control file says otherwise, and each one is
logged (when, path, what was done) to `deeds.log`; bodies are never logged.

Controls (files in the control folder; each is used once, then removed by this stand-in):

- `deed-hold`: the next delete is passed to the backend at once (so it is done) and its answer
  is held for the number of seconds in the file before it goes back;
- `deed-spoil-404`, `deed-spoil-502` or `deed-spoil-cut`: while a delete's answer is held, the
  first other call (not the check, not a step of the delete, not the live line) is answered with
  a 404 page or a proxy's 502 page (each declaring its true length), or a body cut short (a 200
  declaring more than it sends, then the connection closed), without reaching the backend;
- `deed-own-502-done`: the next delete is passed to the backend (so it is done) and its
  answer replaced by a proxy's 502 page;
- `deed-own-502-unsent`: the next delete is answered with a proxy's 502 page and never
  reaches the backend.
- `rows-away` (C63): the next batch of listening rows is answered with a proxy's 502 page and
  never reaches the backend; then, for the number of seconds in the file, every call (the
  check too; not the live line) is answered with that page, as an owner's proxy does while the
  server behind it is away. `rows-away-json` (F2) does the same with a proxy's complete JSON
  error (a 404 with a JSON error object) in place of the 502 page.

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


def page(status, content_type, body, declared=None):
    """A whole answer: `declared` is the length it claims (its true length unless a cut is meant)."""
    length = len(body) if declared is None else declared
    return (f"HTTP/1.1 {status}\r\nContent-Type: {content_type}\r\nContent-Length: {length}\r\n"
            "Connection: close\r\n\r\n").encode() + body


PAGES = {
    # C61 (K11): each page declares its true length, so the app reads it whole.
    "404": page("404 Not Found", "text/html", b"<html><body><h1>Not Found</h1></body></html>"),
    "502": page("502 Bad Gateway", "text/html", b"<html><head><title>502 Bad Gateway</title></head></html>"),
    "json404": page("404 Not Found", "application/json", b'{"error":"Not Found","status":404}'),
    # A body cut short is its own check: it claims more than it sends, then the line closes.
    "cut": page("200 OK", "application/json", b'{"done":{"result":{"starts":0,"rec', declared=512),
}
for _kind, _answer in PAGES.items():
    _head, _body = _answer.split(b"\r\n\r\n", 1)
    _declared = int(_head.split(b"Content-Length: ")[1].split(b"\r\n")[0])
    assert (_declared > len(_body)) if _kind == "cut" else (_declared == len(_body)), (_kind, _declared, len(_body))
holding = {"on": False}
ROWS = ("/nexus/api/events/send", "/nexus/api/events/send/recap")
away = {"until": 0.0, "page": "502"}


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


def rows_away():
    """(seconds away, page) if the next batch of rows is to be answered with a proxy's page."""
    for name, kind in (("rows-away", "502"), ("rows-away-json", "json404")):
        if (seconds := take(name)) is not None:
            return float(seconds or 0), kind
    return None


def spoil():
    """The page the next other call is answered with ("404" or "502"), if one is asked for."""
    for kind in ("404", "502", "cut"):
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
        if path in ROWS and (asked := rows_away()):
            away["until"], away["page"] = time.time() + asked[0], asked[1]
            log(f"{path} rows batch answered with a {asked[1]} page, not sent to the backend; away {asked[0]:.0f} s")
            writer.write(PAGES[asked[1]])
        elif not upgrade and time.time() < away["until"]:
            log(f"{path} answered with a {away['page']} page (away)")
            writer.write(PAGES[away["page"]])
        elif path == DELETE and take("deed-own-502-unsent") is not None:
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

