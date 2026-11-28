"""Frame encoder: turns an indexed frame into Juggle65 video ops.

The decoder writes frame N into the back buffer, which still holds frame
N-2; the front buffer (being displayed) holds frame N-1.  Every op runs at
a cursor p (0..63999) in the linear column-major frame order:

  SKIP n        p += n                  (back buffer already right)
  LIT  n, data  back[p:p+n] = data      (DMA copy from the stream ring)
  FILL n, v     back[p:p+n] = v         (DMA fill)
  PREV n        back[p:p+n] = front[p:p+n]
  MOVE n, d     back[p:p+n] = front[p+d:p+d+n]       (d signed 16 bit)
  MASK n, t, data   like LIT, but bytes equal to t are not written
                    (DMA transparency) -> sparse changes in one job
  SELF n, d     back[p:p+n] = back[p-d:p-d+n]        (1 <= n <= d)
  EXT END       end of the ops of this chunk

The parser is greedy with a cost of  bytes + lam * decode_cycles, using
run lengths computed with numpy; lam trades stream size for decode time
and is raised when a frame would exceed its decode-cycle budget.
"""
from dataclasses import dataclass, field

import numpy as np

from .format import (FB_SIZE, STRIP, OP_SKIP, OP_LIT, OP_FILL, OP_PREV, OP_MOVE,
                     OP_MASK, OP_SELF, OP_EXT, EXT_END, OP_NAMES, op_header,
                     len_hdr_size)

# ----------------------------------------------------------------------------
# Decode cost model (CPU cycles at 40.5 MHz), measured with the player in
# Xemu (whose CPU and DMA timing matches a MEGA65 R6) on synthetic streams of
# one op kind each (tools/synth.py): fixed cost per op, plus 1 cycle a byte
# for a fill and 2 for a copy, plus a further piece every 1 KB (the SD
# controller is serviced between pieces).
OP_CYC = {OP_SKIP: 125, OP_FILL: 295, OP_PREV: 295, OP_MOVE: 354, OP_SELF: 354,
          OP_LIT: 575, OP_MASK: 597}
CYC_PIECE = 120       # each further 1 KB piece of a long DMA op
CYC_CHUNK = 400       # per chunk (header, availability check, release)
CYC_SECTOR = 1900     # SD sector: DMA 512 bytes out of the buffer (~1600), bookkeeping, next read
CYC_ATTIC = 20.5      # extra per byte through the attic buffer: SD -> attic ~3.4 more than -> ring,
                      # attic -> ring ~16.5 (attic RAM reads wait ~14.5 cycles a byte)
DMA_PIECE = 1024


def op_cycles(op, n):
    if op == OP_SKIP:
        return OP_CYC[OP_SKIP]
    pieces = (n + DMA_PIECE - 1) // DMA_PIECE
    return OP_CYC[op] + (1 if op == OP_FILL else 2) * n + (pieces - 1) * CYC_PIECE


def op_bytes(op, n):
    h = len_hdr_size(n)
    return h + {OP_SKIP: 0, OP_LIT: n, OP_FILL: 1, OP_PREV: 0, OP_MOVE: 2,
                OP_MASK: 1 + n, OP_SELF: 2}[op]


# ----------------------------------------------------------------------------
def run_lengths(mask):
    """r[i] = number of consecutive True values starting at i."""
    n = mask.shape[0]
    idx = np.arange(n + 1, dtype=np.int64)
    stop = np.where(np.append(~mask, True), idx, n + 1)
    nxt = np.minimum.accumulate(stop[::-1])[::-1]
    return (nxt[:n] - idx[:n]).astype(np.int32)


def shifted_eq(a, b, d):
    """m[i] = a[i] == b[i+d] (False where i+d is outside)."""
    n = a.shape[0]
    m = np.zeros(n, dtype=bool)
    if d >= 0:
        m[:n - d] = a[:n - d] == b[d:]
    else:
        m[-d:] = a[-d:] == b[:n + d]
    return m


MOVE_CANDIDATES = sorted(set(
    [8 * k for k in range(-24, 25) if k] +
    [s * STRIP + 8 * k for s in (-2, -1, 1, 2) for k in range(-6, 7)]))
SELF_CANDIDATES = [8, 16, 24, 64, STRIP - 8, STRIP, STRIP + 8, 2 * STRIP]


@dataclass
class EncParams:
    lam: float = 0.012          # bytes per decode cycle
    max_move: int = 3           # MOVE offsets tried per frame
    max_self: int = 3
    use_mask: bool = True
    mask_gap: int = 12          # longest SKIP absorbed into a MASK
    min_count: int = 192        # matches needed to keep a candidate offset


@dataclass
class FrameStats:
    ops: dict = field(default_factory=dict)
    nbytes: int = 0
    cycles: int = 0
    nops: int = 0


def encode_frame(T, B, F, prm=EncParams()):
    """Ops turning back buffer B into target T, with front buffer F.
    Returns (ops, stats).  ops: list of (op, n, arg)."""
    N = FB_SIZE
    lam = prm.lam
    eqB = T == B
    need = ~eqB
    if not need.any():
        return [], FrameStats()

    cands = []                                   # (op, d, runs)
    skip = run_lengths(eqB)
    prev = run_lengths(T == F)
    cands.append((OP_PREV, 0, prev))
    fill = np.ones(N, dtype=np.int32)
    fill[:-1] += run_lengths(T[:-1] == T[1:])
    cands.append((OP_FILL, 0, fill))

    work = need & (T != F)
    if work.sum() > prm.min_count:
        scores = []
        for d in MOVE_CANDIDATES:
            c = int(np.count_nonzero(work & shifted_eq(T, F, d)))
            if c >= prm.min_count:
                scores.append((c, d))
        for c, d in sorted(scores, reverse=True)[:prm.max_move]:
            cands.append((OP_MOVE, d, run_lengths(shifted_eq(T, F, d))))
        scores = []
        for d in SELF_CANDIDATES:
            m = shifted_eq(T, T, -d)             # T[i] == T[i-d]
            c = int(np.count_nonzero(work & m))
            if c >= prm.min_count:
                scores.append((c, d, m))
        for c, d, m in sorted(scores, key=lambda s: -s[0])[:prm.max_self]:
            cands.append((OP_SELF, d, np.minimum(run_lengths(m), d)))

    # savings of each candidate versus coding the same bytes as literals
    lit_unit = 1.0 + 2.0 * lam
    best_s = np.full(N, -1e9)
    best_k = np.full(N, -1, dtype=np.int16)
    def add(k, op, runs):
        L = runs.astype(np.float64)
        hdr = np.where(L <= 29, 1, np.where(L <= 285, 2, 3))
        arg = {OP_SKIP: 0, OP_FILL: 1, OP_PREV: 0, OP_MOVE: 2, OP_SELF: 2}[op]
        if op == OP_SKIP:
            cyc = OP_CYC[OP_SKIP]
        else:
            per = 1 if op == OP_FILL else 2
            cyc = OP_CYC[op] + per * L + np.maximum(0, np.ceil(L / DMA_PIECE) - 1) * CYC_PIECE
        s = L * lit_unit - hdr - arg - lam * cyc
        s = np.where(runs > 0, s, -1e9)
        better = s > best_s
        best_s[better] = s[better]
        best_k[better] = k
    allc = [(OP_SKIP, 0, skip)] + cands
    for k, (op, d, runs) in enumerate(allc):
        add(k, op, runs)

    # splitting a literal run costs a new header and an extra op
    split_pen = 1.0 + lam * OP_CYC[OP_LIT]
    ok = best_s > split_pen
    okidx = np.flatnonzero(ok)

    ops = []
    i = 0
    Tb = T
    while i < N:
        if ok[i]:
            k = int(best_k[i])
            op, d, runs = allc[k]
            L = int(runs[i])
            L = min(L, N - i)
            if op == OP_FILL:
                ops.append((op, L, int(Tb[i])))
            elif op in (OP_MOVE, OP_SELF):
                ops.append((op, L, d))
            else:
                ops.append((op, L, None))
            i += L
            continue
        j = np.searchsorted(okidx, i)
        j = int(okidx[j]) if j < len(okidx) else N
        # a literal run [i, j); trailing bytes already right become a skip
        ops.append((OP_LIT, j - i, None))
        i = j

    ops = _merge_literals(ops)
    # drop a trailing SKIP: the end of the frame needs no op
    while ops and ops[-1][0] == OP_SKIP:
        ops.pop()
    if prm.use_mask:
        ops = _masks(ops, T, prm, lam)
    ops = _attach_data(ops, T)
    st = FrameStats()
    for op, n, arg in ops:
        st.ops[OP_NAMES[op]] = st.ops.get(OP_NAMES[op], 0) + 1
        st.nbytes += op_bytes(op, n)
        st.cycles += op_cycles(op, n)
        st.nops += 1
    return ops, st


def _merge_literals(ops):
    out = []
    for o in ops:
        if out and o[0] == OP_LIT and out[-1][0] == OP_LIT:
            out[-1] = (OP_LIT, out[-1][1] + o[1], None)
        else:
            out.append(o)
    return out


def _masks(ops, T, prm, lam):
    """Merge LIT (SKIP<=gap LIT)+ windows into MASK ops where cheaper."""
    out = []
    pos = 0
    i = 0
    starts = []
    p = 0
    for o in ops:
        starts.append(p)
        p += o[1]
    n = len(ops)
    while i < n:
        op, L, arg = ops[i]
        if op != OP_LIT:
            out.append(ops[i]); i += 1
            continue
        # grow a window
        j = i
        while (j + 2 < n and ops[j + 1][0] == OP_SKIP and ops[j + 1][1] <= prm.mask_gap
               and ops[j + 2][0] == OP_LIT):
            j += 2
        if j == i:
            out.append(ops[i]); i += 1
            continue
        a = starts[i]
        b = starts[j] + ops[j][1]
        sep_bytes = sum(op_bytes(o[0], o[1]) for o in ops[i:j + 1])
        sep_cyc = sum(op_cycles(o[0], o[1]) for o in ops[i:j + 1])
        lits = np.concatenate([T[starts[k]:starts[k] + ops[k][1]] for k in range(i, j + 1, 2)])
        used = np.bincount(lits, minlength=256)
        free = np.flatnonzero(used == 0)
        mbytes = op_bytes(OP_MASK, b - a)
        mcyc = op_cycles(OP_MASK, b - a)
        if len(free) and mbytes + lam * mcyc < sep_bytes + lam * sep_cyc:
            out.append((OP_MASK, b - a, int(free[0])))
            i = j + 1
        else:
            out.append(ops[i]); i += 1
    return out


def _attach_data(ops, T):
    out = []
    p = 0
    for op, n, arg in ops:
        if op == OP_LIT:
            out.append((op, n, T[p:p + n].tobytes()))
        elif op == OP_MASK:
            seg = T[p:p + n].copy()
            out.append((op, n, (arg, seg)))
        else:
            out.append((op, n, arg))
        p += n
    return out


def finalize_masks(ops, B):
    """MASK data: bytes that need no write become the transparent value."""
    out = []
    p = 0
    for op, n, arg in ops:
        if op == OP_MASK:
            t, seg = arg
            seg = seg.copy()
            seg[seg == B[p:p + n]] = t
            assert not np.any((seg == t) & (arg[1] != B[p:p + n]))
            out.append((op, n, (t, seg.tobytes())))
        else:
            out.append((op, n, arg))
        p += n
    return out


def op_to_bytes(op, n, arg):
    h = op_header(op, n)
    if op in (OP_SKIP, OP_PREV):
        return h
    if op == OP_LIT:
        return h + arg
    if op == OP_FILL:
        return h + bytes([arg])
    if op == OP_MOVE:
        return h + (arg & 0xFFFF).to_bytes(2, "little")
    if op == OP_SELF:
        return h + arg.to_bytes(2, "little")
    if op == OP_MASK:
        return h + bytes([arg[0]]) + arg[1]
    raise ValueError(op)


END_OP = bytes([(OP_EXT << 5) | EXT_END])


def split_op(op, n, arg, k):
    """Split a LIT/MASK op after k bytes."""
    if op == OP_LIT:
        return (op, k, arg[:k]), (op, n - k, arg[k:])
    t, seg = arg
    return (op, k, (t, seg[:k])), (op, n - k, (t, seg[k:]))


def ops_to_chunks(ops, chunk_max):
    """Pack ops into VIDEO chunk bodies (each ends with EXT END)."""
    bodies = []
    cur = bytearray()
    cap = chunk_max - 1
    q = list(ops)
    q.reverse()
    while q:
        o = q.pop()
        b = op_to_bytes(*o)
        if len(cur) + len(b) <= cap:
            cur += b
            continue
        room = cap - len(cur)
        if o[0] in (OP_LIT, OP_MASK):
            extra = 1 if o[0] == OP_MASK else 0
            # largest k whose header + data fit
            k = room - 3 - extra
            if k >= 32:
                a, rest = split_op(*o, k)
                cur += op_to_bytes(*a)
                q.append(rest)
                bodies.append(bytes(cur + END_OP))
                cur = bytearray()
                continue
        bodies.append(bytes(cur + END_OP))
        cur = bytearray()
        q.append(o)
    if cur:
        bodies.append(bytes(cur + END_OP))
    return bodies
