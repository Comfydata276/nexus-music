"""Who signed an APK: read from the file itself (its v2 or v3 signing block), so that two builds that cannot be
installed over one another are told before anything starts."""
import hashlib
import struct
from pathlib import Path

BLOCKS = {0x7109871a, 0xf05368c0, 0x1b93ad61}       # APK Signature Scheme v2, v3, v3.1


def signer(path):
    """The SHA-256 of the first signer's certificate, or None if there is no such block to read."""
    data = Path(path).read_bytes()
    try:
        directory = struct.unpack_from("<I", data, data.rindex(b"PK\x05\x06") + 16)[0]
        if data[directory - 16:directory] != b"APK Sig Block 42":
            return None
        at, end = directory - struct.unpack_from("<Q", data, directory - 24)[0], directory - 24
        while at < end:
            size, kind = struct.unpack_from("<QI", data, at)
            if kind in BLOCKS:
                # signers > the first signer > its signed data > digests, then certificates > the first; each with its length before it.
                signed = at + 12 + 12
                certificates = signed + 4 + struct.unpack_from("<I", data, signed)[0]
                length = struct.unpack_from("<I", data, certificates + 4)[0]
                return hashlib.sha256(data[certificates + 8:certificates + 8 + length]).hexdigest()
            at += 8 + size
    except (ValueError, struct.error):
        pass
    return None
