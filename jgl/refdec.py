"""Reference decoder: the player's semantics in Python.

Used to prove that a stream reconstructs the indexed frames bit-exactly,
and as the model the 45GS02 player is tested against.
"""
import numpy as np

from .format import (FB_SIZE, SECTOR, CH_VIDEO, CH_AUDIO, CH_PALETTE, CH_FRAME,
                     CH_SID, CH_END, OP_SKIP, OP_LIT, OP_FILL, OP_PREV, OP_MOVE,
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
    while s < end:
        t = data[s]
        ln = data[s + 1] | (data[s + 2] << 8)
        body = data[s + 3:s + 3 + ln]
        s += 3 + ln
        if t == CH_VIDEO:
            back, front = bufs[frame & 1], bufs[(frame + 1) & 1]
            cur = run_ops(body, back, front, cur)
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
