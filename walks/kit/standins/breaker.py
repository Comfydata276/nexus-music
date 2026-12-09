"""The breaker (K2, the backend set): before every Nexus call, sign-in and the live line too.
`controls/breaker-mode` says how the backend's side is broken: pass (or no file), absent (another
site's 404), refused (the proxy's 502), ended (401 to every call), saturated (503 after 10 s, its
body slow), half (a body cut short), stalled (taken, never answered; a black hole is the same to
the app, whose calls end before any proxy's 504). A change of mode cuts every open connection.
Each request's first line goes to `breaker.log`, never a body.

    breaker.py <state folder> <listen port> <backend port> <live tap port>
"""
import asyncio
import sys
import time
from contextlib import suppress
from pathlib import Path

STATE = Path(sys.argv[1])
LISTEN, BACKEND, TAP = (int(port) for port in sys.argv[2:5])
OPEN = set()


def mode():
    control = STATE / "controls" / "breaker-mode"
    return (control.read_text().strip() if control.exists() else "") or "pass"


def log(*what):
    with (STATE / "evidence" / "breaker.log").open("a") as f:
        f.write(f"{time.time():.3f} " + " ".join(map(str, what)) + "\n")


def head(status, length, kind="text/html"):
    return f"HTTP/1.1 {status}\r\nContent-Type: {kind}\r\nContent-Length: {length}\r\nConnection: close\r\n\r\n".encode()


PAGES = {"absent": ("404 Not Found", b"<html><body><h1>404 Not Found</h1></body></html>"),
         "refused": ("502 Bad Gateway", b"<html><head><title>502 Bad Gateway</title></head></html>"),
         "ended": ("401 Unauthorized", b"<html><body>401 Authorization Required</body></html>")}


async def pipe(reader, writer):
    with suppress(OSError, asyncio.CancelledError):
        while data := await reader.read(65536):
            writer.write(data)
            await writer.drain()
    writer.close()


async def serve(reader, writer):
    entry = (asyncio.current_task(), writer)
    OPEN.add(entry)
    try:
        request = await reader.readuntil(b"\r\n\r\n")
        line, now = request.split(b"\r\n", 1)[0].decode(errors="replace"), mode()
        log(now, line)
        if now == "pass":
            live = (line.split(" ") + [""])[1].startswith("/nexus/api/live")
            up_reader, up_writer = await asyncio.open_connection("127.0.0.1", TAP if live else BACKEND)
            up_writer.write(request)
            await asyncio.gather(pipe(reader, up_writer), pipe(up_reader, writer))
        elif now in PAGES:
            writer.write(head(PAGES[now][0], len(PAGES[now][1])) + PAGES[now][1])
        elif now == "saturated":
            await asyncio.sleep(10)
            body = b"<html><body>Busy, come back later</body></html>"
            writer.write(head("503 Service Unavailable", len(body)))
            for byte in body:
                writer.write(bytes([byte]))
                await writer.drain()
                await asyncio.sleep(0.5)
        elif now == "half":
            writer.write(head("200 OK", 400, "application/json") + b'{"nexus":"0.1.0","id":"')
            await writer.drain()
            writer.transport.abort()
        elif now == "stalled":
            await asyncio.sleep(3600)
        await writer.drain()
    except (OSError, asyncio.IncompleteReadError, asyncio.CancelledError):
        pass
    finally:
        OPEN.discard(entry)
        writer.close()


async def main():
    server = await asyncio.start_server(serve, "127.0.0.1", LISTEN)
    last = mode()
    while True:
        await asyncio.sleep(0.2)
        if (now := mode()) != last:
            log("mode", last, "->", now, "cutting", len(OPEN))
            for task, writer in list(OPEN):
                writer.transport.abort()
                task.cancel()
            last = now

asyncio.run(main())
