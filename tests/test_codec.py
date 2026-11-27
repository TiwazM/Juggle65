"""Round-trip tests of the codec against the reference decoder.

  python3 -m unittest discover -s tests
"""
import os
import sys
import unittest

import numpy as np

sys.path.insert(0, os.path.join(os.path.dirname(__file__), ".."))

from m65v import codec, refdec                               # noqa: E402
from m65v.format import (FB_SIZE, SECTOR, CHUNK_MAX, CH_VIDEO, CH_FRAME, CH_END,  # noqa: E402
                         CH_PALETTE, F_CHECKSUM, pack_header, frame_clock, palette_regs,
                         checksum, to_linear, from_linear, op_header)


def build_stream(frames, params=codec.EncParams()):
    bufs = [np.zeros(FB_SIZE, np.uint8), np.zeros(FB_SIZE, np.uint8)]
    st = bytearray()

    def put(k, body):
        st.append(k)
        st.extend(len(body).to_bytes(2, "little"))
        st.extend(body)
    put(CH_PALETTE, palette_regs(np.zeros((256, 3), np.uint8)))
    for n, T in enumerate(frames):
        B, F = bufs[n & 1], bufs[(n + 1) & 1]
        ops, _ = codec.encode_frame(T, B, F, params)
        for b in codec.ops_to_chunks(codec.finalize_masks(ops, B), CHUNK_MAX):
            put(CH_VIDEO, b)
        s1, s2 = checksum(T)
        put(CH_FRAME, s1.to_bytes(4, "little") + s2.to_bytes(4, "little"))
        bufs[n & 1] = T
    put(CH_END, b"")
    q, r, nn = frame_clock(25, 1)
    hdr = pack_header(flags=F_CHECKSUM, fps_num=25, fps_den=1, frames=len(frames), audio_rate=0,
                      audio_freq=0, audio_lead=0, stream_len=len(st), preroll=0, chunk_max=CHUNK_MAX,
                      sid_load=0, sid_init=0, sid_play=0, sid_song=0, sid_speed=0, sid_len=0,
                      title="test", clk_q=q, clk_r=r, clk_n=nn)
    return hdr.ljust(SECTOR, b"\0") + bytes(st)


def decode_all(data):
    return [ev[2] for ev in refdec.decode(data) if ev[0] == "frame"]


class CodecTests(unittest.TestCase):
    def roundtrip(self, frames, params=codec.EncParams()):
        out = decode_all(build_stream(frames, params))
        self.assertEqual(len(out), len(frames))
        for a, b in zip(frames, out):
            self.assertTrue(np.array_equal(a, b))

    def test_layout(self):
        img = np.arange(64000, dtype=np.uint32).reshape(200, 320)
        lin = to_linear(img)
        self.assertEqual(lin[1600], img[0, 8])      # next strip = 8 pixels right
        self.assertEqual(lin[8], img[1, 0])         # +8 bytes = one row down
        self.assertTrue(np.array_equal(from_linear(lin), img))

    def test_headers(self):
        for n in (1, 29, 30, 285, 286, 64000):
            h = op_header(1, n)
            L = h[0] & 31
            got = L if L <= 29 else (30 + h[1] if L == 30 else h[1] | h[2] << 8)
            self.assertEqual(got, n)

    def test_random_noise(self):
        rng = np.random.default_rng(1)
        self.roundtrip([rng.integers(0, 256, FB_SIZE, dtype=np.uint8) for _ in range(4)])

    def test_static_and_sparse(self):
        rng = np.random.default_rng(2)
        base = rng.integers(0, 256, FB_SIZE, dtype=np.uint8)
        frames = [base.copy()]
        for _ in range(6):
            f = frames[-1].copy()
            idx = rng.integers(0, FB_SIZE, 3000)
            f[idx] = rng.integers(0, 256, len(idx))
            frames.append(f)
        frames.append(frames[-1].copy())             # an unchanged frame
        self.roundtrip(frames)

    def test_motion_and_fills(self):
        img = np.zeros((200, 320), np.uint8)
        img[50:150, 100:200] = 7
        img[60:70, :] = np.arange(320) % 256
        frames = []
        for k in range(6):
            frames.append(to_linear(np.roll(img, (k * 3, k * 8), (0, 1))))
        self.roundtrip(frames)

    def test_decode_budget_lambda(self):
        rng = np.random.default_rng(3)
        frames = [rng.integers(0, 4, FB_SIZE, dtype=np.uint8) for _ in range(3)]
        self.roundtrip(frames, codec.EncParams(lam=0.5))
        self.roundtrip(frames, codec.EncParams(lam=0.0, use_mask=False))


if __name__ == "__main__":
    unittest.main()
