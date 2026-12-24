"""The picture sites on the web (coverartarchive.org, then archive.org), for the one case in which a phone asks them
itself: Aurral has no picture of an album and says where one is. Answers as they do (the first sends on to the second,
which has the picture: here one plain colour), and writes down everything each request carried, in `outside.jsonl`.

    outside.py <state folder> <port> <certificate> <key> <red,green,blue>"""
import http.server
import json
import ssl
import struct
import sys
import time
import zlib
from pathlib import Path


def picture(colour, size=500):
    part = lambda kind, body: struct.pack(">I", len(body)) + kind + body + struct.pack(">I", zlib.crc32(kind + body))
    rows = (b"\0" + bytes(colour) * size) * size
    return b"\x89PNG\r\n\x1a\n" + part(b"IHDR", struct.pack(">IIBBBBB", size, size, 8, 2, 0, 0, 0)) + part(b"IDAT", zlib.compress(rows)) + part(b"IEND", b"")


class Site(http.server.BaseHTTPRequestHandler):
    protocol_version, log, body = "HTTP/1.1", None, b""

    def do_GET(self):
        host = self.headers.get("Host", "")
        with self.log.open("a") as log:
            log.write(json.dumps(dict(at=round(time.time(), 3), host=host, path=self.path, headers=dict(self.headers.items()))) + "\n")
        if host.startswith("coverartarchive.org"):
            self.send_response(307)
            self.send_header("Location", "https://archive.org/download/walk/front.png")
            self.send_header("Content-Length", "0")
            self.end_headers()
            return
        self.send_response(200)
        self.send_header("Content-Type", "image/png")
        self.send_header("Content-Length", str(len(self.body)))
        self.end_headers()
        self.wfile.write(self.body)

    def log_message(self, *_):
        pass


if __name__ == "__main__":
    state, port, certificate, key, colour = sys.argv[1:]
    Site.log, Site.body = Path(state) / "evidence" / "outside.jsonl", picture([int(part) for part in colour.split(",")])
    server = http.server.ThreadingHTTPServer(("127.0.0.1", int(port)), Site)
    context = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
    context.load_cert_chain(certificate, key)
    # (The handshake in each request's own thread: one that never finishes holds up nobody.)
    server.socket = context.wrap_socket(server.socket, server_side=True, do_handshake_on_connect=False)
    server.serve_forever()
