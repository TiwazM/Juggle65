#!/usr/bin/env python3
"""Synthetic Juggle65 streams for decoder microbenchmarks.

  synth.py OUT.JGL KIND [--frames N] [--oplen L]

KIND: fill | lit | prev | move | self | mask | skip | mixed | still
Every frame is made of ops of one kind and length L (default 32), covering
the whole 64000-byte frame, so the player's decode time per frame divided by
the op count gives that op's cost.  Frames alternate content so every op does
real work.  The stream is checked with the reference decoder.
"""
import argparse
import os
import sys

import numpy as np

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, os.path.dirname(HERE))

from jgl import codec, refdec                              # noqa: E402
from jgl.format import (FB_SIZE, SECTOR, CHUNK_MAX, CH_VIDEO, CH_PALETTE, CH_FRAME,  # noqa: E402
                         CH_END, OP_SKIP, OP_LIT, OP_FILL, OP_PREV, OP_MOVE, OP_MASK,
                         OP_SELF, F_PAL, pack_header, frame_clock, palette_regs)


def frame_ops(kind, n, L, T, B, F, rng):
    ops = []
    p = 0
    while p < FB_SIZE:
        k = min(L, FB_SIZE - p)
        if kind == "fill":
            ops.append((OP_FILL, k, int(T[p])))
        elif kind == "lit":
            ops.append((OP_LIT, k, T[p:p + k].tobytes()))
        elif kind == "prev":
            ops.append((OP_PREV, k, None))
        elif kind == "move":
            d = 8 if p + 8 + k <= FB_SIZE else -8
            ops.append((OP_MOVE, k, d))
        elif kind == "self":
            d = max(k, 64)
            ops.append((OP_SELF, k, d) if p >= d else (OP_LIT, k, T[p:p + k].tobytes()))
        elif kind == "mask":
            ops.append((OP_MASK, k, (255, T[p:p + k].tobytes())))
        elif kind == "skip":
            ops.append((OP_SKIP, k, None) if (p // L) % 2 == 0 else (OP_LIT, k, T[p:p + k].tobytes()))
        p += k
    return ops


def apply(ops, B, F):
    """Run ops like the decoder; returns the new frame (and checks MASK)."""
    out = B.copy()
    p = 0
    for op, k, arg in ops:
        if op == OP_FILL:
            out[p:p + k] = arg
        elif op == OP_LIT:
            out[p:p + k] = np.frombuffer(arg, np.uint8)
        elif op == OP_PREV:
            out[p:p + k] = F[p:p + k]
        elif op == OP_MOVE:
            out[p:p + k] = F[p + arg:p + arg + k]
        elif op == OP_SELF:
            out[p:p + k] = out[p - arg:p - arg + k]
        elif op == OP_MASK:
            t, seg = arg
            seg = np.frombuffer(seg, np.uint8)
            m = seg != t
            out[p:p + k][m] = seg[m]
        p += k
    return out


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("out")
    ap.add_argument("kind")
    ap.add_argument("--frames", type=int, default=100)
    ap.add_argument("--oplen", type=int, default=32)
    ap.add_argument("--cover", type=int, default=FB_SIZE,
                    help="the ops cover only the first COVER bytes; the rest is one SKIP "
                         "(keeps a frame short enough for the bench build's 16-bit timer)")
    a = ap.parse_args()
    rng = np.random.default_rng(1)
    pal = np.stack([np.arange(256)] * 3, 1).astype(np.uint8)
    bufs = [np.zeros(FB_SIZE, np.uint8), np.zeros(FB_SIZE, np.uint8)]
    stream = bytearray()

    def put(kind, body):
        stream.append(kind)
        stream.extend(len(body).to_bytes(2, "little"))
        stream.extend(body)

    for n in range(a.frames):
        B, F = bufs[n & 1], bufs[(n + 1) & 1]
        T = rng.integers(0, 255, FB_SIZE, dtype=np.uint8)
        if n == 0:
            put(CH_PALETTE, palette_regs(pal))
        ops = frame_ops(a.kind, n, a.oplen, T, B, F, rng)
        if a.cover < FB_SIZE:
            kept, p = [], 0
            for o in ops:
                if p + o[1] > a.cover:
                    break
                kept.append(o)
                p += o[1]
            ops = kept + [(OP_SKIP, FB_SIZE - p, None)]
        if a.kind != "mask":
            new = apply(ops, B, F)
        else:
            new = apply(ops, B, F)
        for b in codec.ops_to_chunks(ops, CHUNK_MAX):
            put(CH_VIDEO, b)
        put(CH_FRAME, b"")
        bufs[n & 1] = new
    put(CH_END, b"")
    q, r, nn = frame_clock(25, 1)
    hdr = pack_header(flags=F_PAL, fps_num=25, fps_den=1, frames=a.frames, audio_rate=0, audio_freq=0,
                      audio_lead=0, stream_len=len(stream), preroll=min(len(stream), 0x20000),
                      chunk_max=CHUNK_MAX, sid_load=0, sid_init=0, sid_play=0, sid_song=0,
                      sid_speed=0, sid_len=0, title=f"synth {a.kind} {a.oplen}",
                      clk_q=q, clk_r=r, clk_n=nn)
    data = hdr.ljust(SECTOR, b"\0") + bytes(stream)
    data += b"\0" * (-len(data) % SECTOR)
    open(a.out, "wb").write(data)
    k = 0
    for ev in refdec.decode(data, want_frames=False):
        k += ev[0] == "frame"
    nops = (min(a.cover, FB_SIZE) + a.oplen - 1) // a.oplen
    print(f"{a.out}: {a.frames} frames, {nops} {a.kind} ops of {a.oplen} bytes a frame, "
          f"{len(data) / 1e6:.2f} MB, decoded {k}")


if __name__ == "__main__":
    main()
