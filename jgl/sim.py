"""Playback model of the MEGA65 player: SD reads into the ring, decode
time per chunk, vblank-aligned flips, stalls.  Used by the encoder to check
that a stream plays in real time at a given SD rate, and to find the lowest
rate at which it does.  Time is counted in CPU cycles (40.5 MHz); the
display's frame is exactly 810000 (PAL) or 675675 (NTSC) cycles.
"""
import copy
from dataclasses import dataclass, field
from fractions import Fraction

from .codec import CYC_SECTOR, CYC_CHUNK, CYC_ATTIC
from .format import CPU_HZ, RING_SIZE, BUFFER_SIZE, SECTOR, CH_VIDEO, CH_PALETTE, CH_FRAME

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


LOW_WATER = 0x10000          # while decoding, the pump only runs below this much in the ring
STEP = 81000                 # wait loops are simulated in steps of 2 ms
# While a sector read is in flight the pump only works early in the read, so
# that the sector is collected on time: it moves at most this many bytes per
# byte the card delivers, in the wait loops (KW) and while decoding (KD).
# The player's 256-byte steps in the first 6 of the ~9 raster lines a read
# takes would give a little over 2; 1.6 matches the stalls measured on an R6.
KW = 1.6
KD = 1.6


class Model:
    """The player's buffers and clock, fed one chunk at a time.

    Two buffers, as in the player: the chip ring (RING_SIZE) and the attic
    buffer (ring - RING_SIZE).  The card fills the ring directly while the
    attic buffer is empty and the ring has room, else the attic buffer.  The
    pump moves attic -> ring at 1/CYC_ATTIC bytes a cycle: in the wait loops
    (for a vblank or for data), and while decoding only when the ring holds
    less than LOW_WATER; while a read is in flight at most KW/KD times the
    card's rate.  total: stream length (None: the stream goes on, as while
    encoding).  copy() is cheap, for trying out a frame."""

    def __init__(self, sd_rate, fps, vb=VB_PAL, ring=BUFFER_SIZE, total=None):
        self.fps = Fraction(fps).limit_denominator(1001)
        self.vb = vb
        self.rd = sd_rate / CPU_HZ               # bytes a cycle from the card
        self.pump = 1.0 / CYC_ATTIC              # bytes a cycle the pump moves
        self.attic = max(0, ring - RING_SIZE)
        self.ring = ring
        self.period = Fraction(CPU_HZ) / self.fps
        self.total = float("inf") if total is None else total
        self.A = 0.0                             # read from the card
        self.R = 0.0                             # in the ring
        self.consumed = 0
        self.t = 0.0
        self.flip_n = self.flip_t = None         # last frame put on screen
        self.t0 = None
        self.shift = 0
        self.frame_start = None
        self.lead = None                         # last frame: cycles to spare (None: first)
        self.late = False
        self.res = SimResult(sd_rate)

    def copy(self):
        m = copy.copy(self)
        m.res = copy.copy(self.res)
        m.res.stalls = list(self.res.stalls)
        return m

    def _limit(self):
        return min(self.total, self.consumed + RING_SIZE + self.attic)

    def _card(self, dt):
        dA = min(dt * self.rd, self._limit() - self.A)
        if dA <= 0:
            return
        if self.R >= self.A - 0.5:               # attic empty: straight into the ring
            self.R += max(0.0, min(dA, self.consumed + RING_SIZE - self.R))
        self.A += dA

    def _wait(self, dt):                         # a wait loop: card and pump
        while dt > 0:
            d = min(dt, STEP)
            reading = self.A < self._limit() - 0.5
            self._card(d)
            rate = min(self.pump, KW * self.rd) if reading else self.pump
            self.R += max(0.0, min(d * rate, self.A - self.R, self.consumed + RING_SIZE - self.R))
            self.t += d
            dt -= d

    def _vb_ceil(self, x):
        k = int(x // self.vb)
        return k * self.vb if k * self.vb >= x else (k + 1) * self.vb

    def preroll(self, n=None):
        """Read n stream bytes (default: what fills the ring), then fill the ring."""
        want = min(self.total, self.ring, RING_SIZE if n is None else n)
        while self.A < want - 0.5 or (self.R < self.A - 0.5 and self.R < self.consumed + RING_SIZE - SECTOR):
            self._wait(STEP)
        self.res.preroll_s = self.t / CPU_HZ

    def ring_level(self):
        """Stream bytes in the chip ring ahead of what has been decoded."""
        return self.R - self.consumed

    def feed(self, c):
        """Decode one chunk.  After a FRAME chunk, lead and late describe it."""
        while self.R < c.end - 0.5:              # wait for data
            if self.A >= self.total and self.R >= self.A - 0.5:
                break
            self._wait(min(STEP, 8100))
        if c.kind in (CH_VIDEO, CH_PALETTE, CH_FRAME) and self.flip_n == c.frame - 1:
            if self.flip_t > self.t:
                self._wait(self.flip_t - self.t)
        if self.frame_start is None and c.kind in (CH_VIDEO, CH_PALETTE, CH_FRAME):
            self.frame_start = self.t
        d = c.cycles + CYC_CHUNK + (c.end - c.start) * CYC_SECTOR / SECTOR
        if self.R - c.start < LOW_WATER and self.A > self.R:     # the pump while decoding
            mv = min(LOW_WATER - (self.R - c.start), self.A - self.R, c.start + RING_SIZE - self.R)
            k = KD * self.rd
            if self.A < self._limit() - 0.5 and k * CYC_ATTIC < 1:
                mv = min(mv, k * d / (1 - k * CYC_ATTIC))     # k x card rate over the whole time
            if mv > 0:
                self.R += mv
                d += mv * CYC_ATTIC
        self._card(d)
        self.t += d
        self.consumed = c.end
        if c.kind != CH_FRAME:
            return
        res = self.res
        n = c.frame
        ready = self.t
        res.max_decode_frac = max(res.max_decode_frac, (ready - self.frame_start) / float(self.period))
        self.frame_start = None
        self.late = False
        if self.t0 is None:
            self.t0 = self._vb_ceil(ready + 1)
            self.flip_n, self.flip_t = n, self.t0
            self.lead = None
            return
        due = self.t0 + -(-(n * self.period.numerator) // self.period.denominator) + self.shift
        due_vb = self._vb_ceil(due)
        self.lead = due_vb - ready
        res.min_lead_s = min(res.min_lead_s, self.lead / CPU_HZ)
        if ready <= due_vb:
            self.flip_n, self.flip_t = n, due_vb
        else:
            f = self._vb_ceil(ready)
            self.flip_n, self.flip_t = n, f
            res.stalls.append((n, (f - due_vb) / CPU_HZ))
            self.shift += f - due_vb
            res.late_frames += 1
            self.late = True

    def result(self):
        self.res.stall_s = self.shift / CPU_HZ
        return self.res


def simulate(chunks, sd_rate, fps, vb=VB_PAL, ring=BUFFER_SIZE, total=None, preroll=None):
    """fps: Fraction (or number); vb: display frame in CPU cycles.  The whole
    stream through Model.  preroll: stream bytes read before the first frame
    (default: what fills the ring)."""
    if total is None:
        total = chunks[-1].end if chunks else 0
    m = Model(sd_rate, fps, vb, ring, total)
    m.preroll(preroll)
    for c in chunks:
        m.feed(c)
    return m.result()


def min_rate(chunks, fps, vb=VB_PAL, lo=50e3, hi=8e6, preroll=None):
    """Lowest SD rate (bytes/s) with no stalls, or None if even hi stalls."""
    if simulate(chunks, hi, fps, vb, preroll=preroll).late_frames:
        return None
    for _ in range(22):
        mid = (lo + hi) / 2
        if simulate(chunks, mid, fps, vb, preroll=preroll).late_frames:
            lo = mid
        else:
            hi = mid
    return hi


def min_preroll(chunks, sd_rate, fps, vb=VB_PAL, total=None, upto=None):
    """Fewest stream bytes (a multiple of 512, at least what fills the chip
    ring) to read before the first frame so that nothing stalls at sd_rate;
    None if none up to a full buffer plays without a stall.

    More preroll is not always better (the attic buffer stays in use longer,
    and its pump costs time), and the encoder tunes its frames for one preroll
    (upto), so this scans upwards in steps of a quarter of a second of card
    data, with upto itself as the last step, narrows down the first step that
    plays, and only then looks beyond upto, up to a full buffer."""
    if total is None:
        total = chunks[-1].end if chunks else 0
    lo = min(total, RING_SIZE)
    full = min(total, BUFFER_SIZE)
    upto = full if upto is None else max(lo, min(full, upto // SECTOR * SECTOR))

    def stalls(n):
        return simulate(chunks, sd_rate, fps, vb, total=total, preroll=n).late_frames

    if stalls(lo) == 0:
        return lo
    step = max(SECTOR, int(sd_rate / 4) // SECTOR * SECTOR)
    for top in (upto, full):
        prev = n = lo
        found = False
        while n < top:
            n = min(top, (n + step) // SECTOR * SECTOR)
            if stalls(n) == 0:
                found = True
                break
            prev = n
        if found:
            break
        lo = top
    else:
        return None
    a, b = prev, n                   # a stalls, b plays
    while b - a > SECTOR:
        mid = (a + b) // 2 // SECTOR * SECTOR
        if mid <= a:
            break
        if stalls(mid):
            a = mid
        else:
            b = mid
    return b
