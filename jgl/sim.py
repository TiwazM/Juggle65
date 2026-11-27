"""Playback model of the MEGA65 player: SD reads into the ring, decode
time per chunk, vblank-aligned flips, stalls.  Used by the encoder to check
that a stream plays in real time at a given SD rate, and to find the lowest
rate at which it does.  Time is counted in CPU cycles (40.5 MHz); the
display's frame is exactly 810000 (PAL) or 675675 (NTSC) cycles.
"""
from dataclasses import dataclass, field
from fractions import Fraction

from .codec import CYC_SECTOR, CYC_CHUNK
from .format import CPU_HZ, RING_SIZE, SECTOR, CH_VIDEO, CH_PALETTE, CH_FRAME

VB_PAL = 810000
VB_NTSC = 675675
PAL_HZ = CPU_HZ / VB_PAL          # 50.0
NTSC_HZ = CPU_HZ / VB_NTSC        # 59.94


@dataclass
class Chunk:
    start: int        # stream offset of the chunk header
    end: int          # stream offset after the body
    kind: int
    frame: int        # frame the chunk belongs to (audio: the frame it precedes)
    cycles: int       # decode cycles, excluding SD service


@dataclass
class SimResult:
    sd_rate: float
    preroll_s: float = 0.0
    stalls: list = field(default_factory=list)   # (frame, seconds)
    stall_s: float = 0.0
    late_frames: int = 0
    max_decode_frac: float = 0.0                 # worst frame decode time / frame period
    min_lead_s: float = 1e9                      # smallest margin between ready and due


def simulate(chunks, sd_rate, fps, vb=VB_PAL, ring=RING_SIZE, total=None):
    """fps: Fraction (or number); vb: display frame in CPU cycles."""
    fps = Fraction(fps).limit_denominator(1001)
    if total is None:
        total = chunks[-1].end if chunks else 0
    res = SimResult(sd_rate)
    cyc_per_byte = CPU_HZ / sd_rate
    period = Fraction(CPU_HZ) / fps

    written = 0.0
    reader_t = 0.0
    consumed = 0

    def advance(t):
        nonlocal written, reader_t
        cap = min(total, consumed + ring)
        if written < cap:
            written = min(cap, written + (t - reader_t) / cyc_per_byte)
        reader_t = t

    def vb_ceil(t):
        k = int(t // vb)
        return k * vb if k * vb >= t else (k + 1) * vb

    t = min(total, ring) * cyc_per_byte          # preroll
    advance(t)
    res.preroll_s = t / CPU_HZ
    flip = {}
    t0 = None
    shift = 0
    frame_start = None
    for c in chunks:
        advance(t)
        if written < c.end:
            t += (c.end - written) * cyc_per_byte
            advance(t)
        if c.kind in (CH_VIDEO, CH_PALETTE, CH_FRAME) and c.frame - 1 in flip:
            t = max(t, flip[c.frame - 1])
            advance(t)
        if frame_start is None and c.kind in (CH_VIDEO, CH_PALETTE, CH_FRAME):
            frame_start = t
        # SD service is charged per sector the stream actually consumes
        t += c.cycles + CYC_CHUNK + (c.end - c.start) * CYC_SECTOR / SECTOR
        advance(t)
        consumed = c.end
        if c.kind == CH_FRAME:
            n = c.frame
            ready = t
            res.max_decode_frac = max(res.max_decode_frac, (ready - frame_start) / float(period))
            frame_start = None
            if t0 is None:
                t0 = vb_ceil(ready + 1)
                flip[n] = t0
                continue
            due = t0 + -(-(n * period.numerator) // period.denominator) + shift
            due_vb = vb_ceil(due)
            res.min_lead_s = min(res.min_lead_s, (due_vb - ready) / CPU_HZ)
            if ready <= due_vb:
                flip[n] = due_vb
            else:
                f = vb_ceil(ready)
                flip[n] = f
                res.stalls.append((n, (f - due_vb) / CPU_HZ))
                shift += f - due_vb
                res.late_frames += 1
    res.stall_s = shift / CPU_HZ
    return res


def min_rate(chunks, fps, vb=VB_PAL, lo=50e3, hi=8e6):
    """Lowest SD rate (bytes/s) with no stalls, or None if even hi stalls."""
    if simulate(chunks, hi, fps, vb).late_frames:
        return None
    for _ in range(22):
        mid = (lo + hi) / 2
        if simulate(chunks, mid, fps, vb).late_frames:
            lo = mid
        else:
            hi = mid
    return hi
