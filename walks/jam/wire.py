"""A WebSocket and an HTTP client small enough to misuse: every byte a guest's browser, an app or
a hostile caller sends is written here. Standard library alone, as the rest of the kit."""
import asyncio
import base64
import json
import os
import socket
import ssl
import struct


class Closed(Exception):
    pass


def frame(opcode, body=b"", masked=True):
    size, flag = len(body), 0x80 if masked else 0
    head = bytes([opcode])
    if size < 126:
        head += bytes([size | flag])
    elif size < 65536:
        head += bytes([126 | flag]) + struct.pack(">H", size)
    else:
        head += bytes([127 | flag]) + struct.pack(">Q", size)
    if not masked:
        return head + body
    mask = os.urandom(4)
    return head + mask + bytes(byte ^ mask[at % 4] for at, byte in enumerate(body))


class Front:
    """The front proxy, by its name and its own certificate."""

    def __init__(self, host, port, pem):
        self.host, self.port = host, port
        self.tls = ssl.create_default_context(cafile=str(pem))
        self.tls.verify_flags &= ~ssl.VERIFY_X509_STRICT   # the kit's certificate is its own authority

    @property
    def origin(self):
        return f"https://{self.host}:{self.port}"

    async def connect(self, receive=None):
        raw = socket.create_connection(("127.0.0.1", self.port), timeout=5) if receive is None else self.small(receive)
        raw.setblocking(False)
        raw.setsockopt(socket.IPPROTO_TCP, socket.TCP_NODELAY, 1)
        return await asyncio.open_connection(sock=raw, ssl=self.tls, server_hostname=self.host, limit=2**20)

    def small(self, receive):
        raw = socket.socket()
        raw.setsockopt(socket.SOL_SOCKET, socket.SO_RCVBUF, receive)
        raw.settimeout(5)
        raw.connect(("127.0.0.1", self.port))
        return raw

    async def ask(self, method, target, headers=(), body=b"", http="HTTP/1.1"):
        """One request; its status, its headers and its body."""
        reader, writer = await self.connect()
        try:
            lines = [f"{method} {target} {http}", f"Host: {self.host}:{self.port}", "Connection: close", *headers]
            writer.write("\r\n".join(lines).encode("latin-1") + b"\r\n\r\n" + body)
            await writer.drain()
            return await answer(reader)
        finally:
            writer.close()

    async def socket(self, target, headers=(), receive=None):
        reader, writer = await self.connect(receive)
        key = base64.b64encode(os.urandom(16)).decode()
        lines = [f"GET {target} HTTP/1.1", f"Host: {self.host}:{self.port}", "Connection: Upgrade", "Upgrade: websocket",
                 "Sec-WebSocket-Version: 13", f"Sec-WebSocket-Key: {key}", *headers]
        writer.write("\r\n".join(lines).encode() + b"\r\n\r\n")
        status, got, _ = await answer(reader, upgrade=True)
        if status != 101:
            writer.close()
            raise Closed(status)
        return Socket(reader, writer, got)


async def answer(reader, upgrade=False):
    head = await asyncio.wait_for(reader.readuntil(b"\r\n\r\n"), 15)
    first, *rest = head.decode("latin-1").split("\r\n")
    status, headers = int(first.split(" ")[1]), {}
    for line in filter(None, rest):
        name, _, value = line.partition(":")
        headers.setdefault(name.lower(), []).append(value.strip())
    if upgrade and status == 101:
        return status, headers, b""
    # (The proxy may keep a connection it has answered.)
    length = headers.get("content-length")
    return status, headers, await asyncio.wait_for(reader.readexactly(int(length[0])) if length and length[0] != "0" else reader.read(0 if length else -1), 15)


class Socket:
    def __init__(self, reader, writer, headers):
        self.reader, self.writer, self.headers = reader, writer, headers

    async def raw(self, data):
        self.writer.write(data)
        await self.writer.drain()

    async def send(self, said):
        await self.raw(frame(0x81, (said if isinstance(said, str) else json.dumps(said, ensure_ascii=False)).encode()))

    async def read(self):
        """The next message, as JSON; [`Closed`] once there are no more."""
        while True:
            try:
                first, size = await self.reader.readexactly(2)
                if size == 126:
                    size = struct.unpack(">H", await self.reader.readexactly(2))[0]
                elif size == 127:
                    size = struct.unpack(">Q", await self.reader.readexactly(8))[0]
                body = await self.reader.readexactly(size)
            except (asyncio.IncompleteReadError, ConnectionError, ssl.SSLError, OSError):
                raise Closed("cut") from None
            if first == 0x88:
                raise Closed("closed")
            if first == 0x89:
                await self.raw(frame(0x8A, body))
            elif first == 0x81:
                return json.loads(body)

    def close(self):
        self.writer.close()
