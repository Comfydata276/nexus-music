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
# Every record over BIG bytes handed to the Wine copy: Wine's Schannel may hold such a record
# until more data comes (memory "wine-github-download-stall"). The kit reads this file to tell a
# check that failed while one was handed over (the rig's fault, not the app's; walk.py).
BIG_LOG = STATE / "evidence" / "pacer-big.log"
BIG = 1000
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


async def downward(reader, writer, tally, port, came):
    try:
        while True:
            head = await reader.readexactly(5)
            size = int.from_bytes(head[3:5], "big")
            body = await reader.readexactly(size)
            # Application data, past the handshake (under TLS 1.3 the certificate also goes as
            # application data, in the connection's first moments, and Wine reads it whole).
            if head[0] == 23 and 5 + size > BIG and time.time() - came > 2:
                with BIG_LOG.open("a") as log:
                    log.write(f"{time.time():.3f} {port} {5 + size}\n")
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
        await asyncio.gather(upward(reader, up_writer), downward(up_reader, writer, tally, port, came))
        with LOG.open("a") as log:
            log.write(f"{came:.3f} {port} {time.time() - came:.1f}s {tally[0]} records\n")
    return handle


async def main():
    servers = [await asyncio.start_server(serve(port), ADDRESS, port) for port in PORTS]
    await asyncio.gather(*(server.serve_forever() for server in servers))

asyncio.run(main())
