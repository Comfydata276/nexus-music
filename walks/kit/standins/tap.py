"""The live line's relay tap: sits between the front and the Nexus backend on
`/nexus/api/live`, passes every frame on, and writes what each says to `live.jsonl`. It is the
path the two apps reach each other by, so stopping it is "the relay is down".

Made from X15's `live-tap.py` (experiments/x15), trimmed to what the checks read, with one
fault kept: while `<controls>/hold-<lane>-<side>` exists (lane `phone` or `pc`, side `up`, from
the device, or `down`, to it) that lane's frames that way are kept back and logged as held, and
go when the file goes.

    tap.py <state folder> <listen port> <backend port>
"""
import asyncio
import json
import sys
import time
from pathlib import Path

STATE = Path(sys.argv[1])
LISTEN, BACKEND = int(sys.argv[2]), int(sys.argv[3])
CONTROLS = STATE / "controls"
TRACE = STATE / "evidence" / "live.jsonl"
SEQUENCE = iter(range(1, 10**9))


def log(event, **fields):
    with TRACE.open("a") as stream:
        stream.write(json.dumps(dict(event=event, time=time.time(), **fields)) + "\n")


async def frames(reader, writer, number, side, lane):
    held = CONTROLS / f"hold-{lane}-{side}"
    while tag := await reader.read(1):
        second = await reader.readexactly(1)
        size = second[0] & 127
        extra = await reader.readexactly(2 if size == 126 else 8 if size == 127 else 0)
        if extra:
            size = int.from_bytes(extra, "big")
        if size > 1024 * 1024:
            raise ValueError("a frame over 1 MB")
        mask = await reader.readexactly(4 if second[0] & 128 else 0)
        data = await reader.readexactly(size)
        frame = tag + second + extra + mask + data
        opcode = tag[0] & 15
        if opcode == 8:
            log("close-frame", line=number, side=side, lane=lane)
        if opcode == 1:
            clear = bytes(byte ^ mask[i % 4] for i, byte in enumerate(data)) if mask else data
            try:
                whole = json.loads(clear)
            except ValueError:
                whole = {}
            note(whole, number, side, lane, size)
        if held.exists():
            log("held", line=number, side=side, lane=lane, size=size)
            while held.exists():
                await asyncio.sleep(.05)
            log("released", line=number, side=side, lane=lane)
        writer.write(frame)
        await writer.drain()


def form(said):
    """The names in a message without what they hold: which words it is made of."""
    if isinstance(said, dict):
        return sorted({name + (f".{inner}" if inner else "") for name, value in said.items() for inner in form(value) or [""]})
    if isinstance(said, list):
        return sorted({inner for value in said for inner in form(value)})
    return []


def note(whole, number, side, lane, size=None):
    if "sound" in whole:
        log("sound", line=number, side=side, lane=lane, **whole["sound"])
    elif "host" in whole:
        log("word", line=number, side=side, lane=lane, **whole["host"])
    elif "ready" in whole:
        ready = whole["ready"]
        own = next((p for p in ready.get("places", []) if p.get("place") == ready.get("place")), {})
        log("ready", line=number, side=side, lane=lane, place=ready.get("place"),
            device=own.get("device"), name=own.get("name"),
            places=[p.get("name") for p in ready.get("places", [])])
    elif "jam" in whole:
        log("jam", line=number, side=side, lane=lane, said=whole["jam"], size=size)
    if (CONTROLS / "every-frame").exists():   # (for counting them)
        log("frame", line=number, side=side, lane=lane, word=next(iter(whole), None), form=form(whole))
    peer = whole.get("peer") or {}
    if peer:
        payload = peer.get("payload", {})
        if isinstance(payload, str):
            try:
                payload = json.loads(payload)
            except ValueError:
                payload = {}
        verb = payload.get("do") or payload.get("want") or ("answer" if peer.get("kind") == "answer" else "state")
        log("peer", line=number, side=side, lane=lane, verb=verb, kind=peer.get("kind"),
            nonce=peer.get("nonce"), size=size, payload=payload)


async def connection(reader, writer):
    number = next(SEQUENCE)
    upstream = None
    lane = "?"
    try:
        head = await reader.readuntil(b"\r\n\r\n")
        rows = head.rstrip(b"\r\n").split(b"\r\n")
        agent = next((r.split(b":", 1)[1].strip().decode(errors="replace") for r in rows
                      if r.lower().startswith(b"user-agent:")), "")
        lane = "phone" if agent.lower().startswith("okhttp") else "pc"
        if (CONTROLS / f"refuse-{lane}").exists():
            log("refused", line=number, lane=lane)
            writer.write(b"HTTP/1.1 503 Service Unavailable\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
            await writer.drain()
            return
        server, upstream = await asyncio.open_connection("127.0.0.1", BACKEND)
        # As the front does for every other path: the backend answers only its proxy.
        forwarded = [r for r in rows if not r.lower().startswith((b"x-nexus-peer:", b"x-nexus-scheme:"))]
        forwarded += [b"X-Nexus-Peer: 127.0.0.1", b"X-Nexus-Scheme: https", b"", b""]
        upstream.write(b"\r\n".join(forwarded))
        await upstream.drain()
        header = await server.readuntil(b"\r\n\r\n")
        status = int(header.split(b" ")[1])
        asked = sorted(r.split(b":", 1)[0].decode(errors="replace") for r in rows[1:] if r.lower().startswith(b"x-nexus-"))
        names = sorted(r.split(b":", 1)[0].decode(errors="replace").casefold() for r in rows[1:])
        log("upgrade", line=number, status=status, lane=lane, agent=agent[:60], asked=asked, names=names)
        writer.write(header)
        await writer.drain()
        if status != 101:
            while data := await server.read(4096):
                writer.write(data)
                await writer.drain()
            return
        tasks = [asyncio.create_task(frames(reader, upstream, number, "up", lane)),
                 asyncio.create_task(frames(server, writer, number, "down", lane))]
        _, pending = await asyncio.wait(tasks, return_when=asyncio.FIRST_COMPLETED)
        for task in pending:
            task.cancel()
        await asyncio.gather(*tasks, return_exceptions=True)
    except (asyncio.IncompleteReadError, OSError, ValueError):
        pass
    finally:
        if upstream:
            upstream.close()
        writer.close()
        log("close", line=number, lane=lane)


async def main():
    async with await asyncio.start_server(connection, "127.0.0.1", LISTEN) as listener:
        log("tap-up", port=LISTEN)
        await listener.serve_forever()

asyncio.run(main())
