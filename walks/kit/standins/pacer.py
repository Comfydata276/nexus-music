"""Between the Wine copy and the front: hands the copy the front's TLS one whole record at a
time, never part of one.

Under Wine, Schannel loses a TLS record that one socket read takes only part of
(SEC_E_INCOMPLETE_MESSAGE, and the rest is not read until more data arrives): an answer, or a
live-line frame, of about 1 KB or more can be held back until the next large one (memory
"wine-github-download-stall"; X11's false twelve-second fault). Real Windows reads them. This
cuts the stream from the front at record boundaries and sends each record by itself, with a
moment between, so that a read never ends inside one. Bytes from the copy pass untouched.

    pacer.py <state folder> <listen address> <port> [<port> ...]   (each to 127.0.0.1:<port>, from <listen address>,
    so the front can tell the Wine copy's requests by where they come from)
"""
import asyncio
import sys
import time
from pathlib import Path

STATE = Path(sys.argv[1])
ADDRESS = sys.argv[2]
PORTS = [int(p) for p in sys.argv[3:]]
LOG = STATE / "evidence" / "pacer.log"
GAP = 0.004


async def upward(reader, writer):
    try:
        while data := await reader.read(65536):
            writer.write(data)
            await writer.drain()
    except (ConnectionError, asyncio.CancelledError):
        pass
    finally:
        writer.close()


async def downward(reader, writer, tally):
    try:
        while True:
            head = await reader.readexactly(5)
            size = int.from_bytes(head[3:5], "big")
            body = await reader.readexactly(size)
            writer.write(head + body)
            await writer.drain()
            tally[0] += 1
            await asyncio.sleep(GAP)
    except (asyncio.IncompleteReadError, ConnectionError, asyncio.CancelledError):
        pass
    finally:
        writer.close()


def serve(port):
    async def handle(reader, writer):
        came, tally = time.time(), [0]
        try:
            up_reader, up_writer = await asyncio.open_connection("127.0.0.1", port, local_addr=(ADDRESS, 0))
        except OSError:
            writer.close()
            return
        await asyncio.gather(upward(reader, up_writer), downward(up_reader, writer, tally))
        with LOG.open("a") as log:
            log.write(f"{came:.3f} {port} {time.time() - came:.1f}s {tally[0]} records\n")
    return handle


async def main():
    servers = [await asyncio.start_server(serve(port), ADDRESS, port) for port in PORTS]
    await asyncio.gather(*(server.serve_forever() for server in servers))

asyncio.run(main())
