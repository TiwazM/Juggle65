"""Reference decoder: the player's semantics in Python.

Used to prove that a stream reconstructs the indexed frames bit-exactly,
and as the model the 45GS02 player is tested against.
"""
import numpy as np

from .format import (FB_SIZE, SECTOR, CH_VIDEO, CH_AUDIO, CH_PALETTE, CH_FRAME,
                     CH_SID, CH_END, CH_CBOOK, CH_UNITS, OP_SKIP, OP_LIT, OP_FILL, OP_PREV, OP_MOVE,
                     OP_MASK, OP_SELF, OP_EXT, EXT_END, unpack_header, checksum,
                     F_CHECKSUM)


class DecodeError(Exception):
    pass


def run_ops(body, back, front, cur):
    """Execute the ops of one VIDEO chunk body; returns the new cursor."""
    i = 0
    n_body = len(body)
    while True:
        if i >= n_body:
            raise DecodeError("VIDEO chunk without EXT END")
        h = body[i]; i += 1
        op = h >> 5
        L = h & 31
        if op == OP_EXT:
            if L == EXT_END:
                return cur
            raise DecodeError(f"unknown EXT {L}")
        if L == 0:
            raise DecodeError("reserved length 0")
        if L <= 29:
            n = L
        elif L == 30:
            n = 30 + body[i]; i += 1
        else:
            n = body[i] | (body[i + 1] << 8); i += 2
        if cur + n > FB_SIZE:
            raise DecodeError(f"op runs past the frame (cursor {cur}, n {n})")
        if op == OP_SKIP:
            pass
        elif op == OP_LIT:
            back[cur:cur + n] = np.frombuffer(body, np.uint8, n, i); i += n
        elif op == OP_FILL:
            back[cur:cur + n] = body[i]; i += 1
        elif op == OP_PREV:
            back[cur:cur + n] = front[cur:cur + n]
        elif op == OP_MOVE:
            d = body[i] | (body[i + 1] << 8); i += 2
            if d >= 0x8000:
                d -= 0x10000
            s = cur + d
            if s < 0 or s + n > FB_SIZE:
                raise DecodeError("MOVE source outside the frame")
            back[cur:cur + n] = front[s:s + n]
        elif op == OP_MASK:
            t = body[i]; i += 1
            data = np.frombuffer(body, np.uint8, n, i); i += n
            m = data != t
            back[cur:cur + n][m] = data[m]
        elif op == OP_SELF:
            d = body[i] | (body[i + 1] << 8); i += 2
            if d < n or cur - d < 0:
                raise DecodeError("SELF with overlap or before the frame")
            back[cur:cur + n] = back[cur - d:cur - d + n]
        cur += n


# --- codebook codec (rust/jgl/src/cbook.rs is the reference)
_QUAD = (0, 2, 16, 18)
_PIX = (0, 1, 8, 9)


def apply_book(body, books):
    t = books[body[0]]
    i = 1
    for g in range(32):
        m = body[i]; i += 1
        for k in range(8):
            if m >> k & 1:
                t[g * 8 + k] = bytes(body[i:i + 4]); i += 4
    if i != len(body):
        raise DecodeError("codebook chunk length")


def run_units(body, back, front, cur, books):
    """Execute a CH_UNITS chunk; cur is the unit cursor."""
    i = 0
    while True:
        h = body[i]; i += 1
        t, n = h >> 6, (h & 63) + 1
        if t == 3:
            return cur
        if t == 1:
            back[cur * 32:(cur + n) * 32] = front[cur * 32:(cur + n) * 32]
        elif t == 2:
            for u in range(cur, cur + n):
                m = body[i]; i += 1
                o = u * 32
                for h2 in range(2):
                    mode, base = m >> (2 * h2) & 3, o + 4 * h2
                    if mode == 0:
                        for q in range(4):
                            e = books[0][body[i + q]]
                            for p in range(4):
                                back[base + _QUAD[q] + _PIX[p]] = e[p]
                        i += 4
                    elif mode == 1:
                        e = books[1][body[i]]; i += 1
                        for q in range(4):
                            for p in range(4):
                                back[base + _QUAD[q] + _PIX[p]] = e[q]
                    elif mode == 2:
                        for r in range(4):
                            back[base + r * 8:base + r * 8 + 4] = np.frombuffer(body, np.uint8, 4, i); i += 4
                    else:
                        raise DecodeError("bad half mode")
        cur += n


def decode(data, want_frames=True):
    """Yield events: ('frame', n, linear_frame, palette_regs),
    ('audio', bytes), ('sid', bytes), ('checksum_ok', n)."""
    hdr = unpack_header(data[:SECTOR])
    s = SECTOR
    end = SECTOR + hdr["stream_len"]
    bufs = [np.zeros(FB_SIZE, np.uint8), np.zeros(FB_SIZE, np.uint8)]
    frame = 0
    cur = 0
    pal = None
    books = [[bytes(4)] * 256, [bytes(4)] * 256]
    while s < end:
        t = data[s]
        ln = data[s + 1] | (data[s + 2] << 8)
        body = data[s + 3:s + 3 + ln]
        s += 3 + ln
        if t == CH_VIDEO:
            back, front = bufs[frame & 1], bufs[(frame + 1) & 1]
            cur = run_ops(body, back, front, cur)
        elif t == CH_CBOOK:
            apply_book(body, books)
        elif t == CH_UNITS:
            back, front = bufs[frame & 1], bufs[(frame + 1) & 1]
            cur = run_units(body, back, front, cur, books)
        elif t == CH_AUDIO:
            yield ("audio", body)
        elif t == CH_PALETTE:
            pal = body
        elif t == CH_FRAME:
            back = bufs[frame & 1]
            if ln >= 8 and hdr["flags"] & F_CHECKSUM:
                s1 = int.from_bytes(body[0:4], "little")
                s2 = int.from_bytes(body[4:8], "little")
                if (s1, s2) != checksum(back):
                    raise DecodeError(f"checksum mismatch in frame {frame}")
            yield ("frame", frame, back.copy() if want_frames else None, pal)
            frame += 1
            cur = 0
        elif t == CH_SID:
            yield ("sid", body)
        elif t == CH_END:
            break
        else:
            raise DecodeError(f"unknown chunk type {t:#x} at {s}")
