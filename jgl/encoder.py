"""The Juggle65 encoder: video file in, .JGL stream out."""
import hashlib
import math
import sys
import time
from dataclasses import dataclass
from fractions import Fraction

import numpy as np

from . import codec, media, quantize, sim
from .format import (FB_SIZE, SECTOR, RING_SIZE, BUFFER_SIZE, CHUNK_MAX, AUDIO_RING_BYTES, CPU_HZ,
                     CH_VIDEO, CH_AUDIO, CH_PALETTE, CH_FRAME, CH_SID, CH_END,
                     F_AUDIO, F_STEREO, F_AUDIO16, F_SID, F_CHECKSUM, F_NTSC, F_PAL,
                     to_linear, checksum, palette_regs, pick_audio_rate, frame_clock, pack_header,
                     frame_start_sample)


LEAD_MIN = 0.1           # rate control: a frame is ready at least this part of a period early
RING_LOW = 0x8000        # ... with at least this much left in the chip ring

@dataclass
class Options:
    fps: str = "25"
    scale: str = "fit"
    par: float = 1.0
    start: float = None
    duration: float = None
    palette: str = "scene"          # scene | global
    scene_threshold: float = 0.45
    dither: float = 8.0
    tile_t: float = 4.0             # temporal stabilisation (RGB units)
    tile_max: float = 2.0           # ... and no kept pixel worse than this times tile_t
    pix_t: float = 2.0
    audio: bool = True
    audio_rate: int = 22050
    audio_channels: int = 1
    audio_bits: int = 16
    audio_lead_s: float = 0.25
    sid: str = None
    sid_song: int = None
    sd_rate: float = 660_000        # measured on an R6: 0.74 MB/s (single-sector SPI reads)
    rate_control: bool = True
    preroll_s: float = 3.0          # longest wait before the first frame
    checksums: bool = False
    display: str = "auto"           # auto | pal | ntsc | any
    title: str = ""
    lam: float = 0.012
    quiet: bool = False


FPS_MAP = {"25": Fraction(25), "50": Fraction(50), "30": Fraction(30000, 1001),
           "60": Fraction(60000, 1001), "30x": Fraction(30), "60x": Fraction(60),
           "29.97": Fraction(30000, 1001), "59.94": Fraction(60000, 1001),
           "12.5": Fraction(25, 2), "16.67": Fraction(50, 3), "15": Fraction(15000, 1001),
           "20": Fraction(20000, 1001)}


def log(o, *a):
    if not o.quiet:
        print(*a, file=sys.stderr, flush=True)


def encode(path, out_path, o: Options):
    t_start = time.time()
    fps = FPS_MAP.get(o.fps) or Fraction(o.fps)
    info = media.probe(path)
    display = o.display
    if display == "auto":
        display = "ntsc" if fps > 50 or fps.denominator == 1001 or fps == 30 else "pal"
    vb = sim.VB_NTSC if display == "ntsc" else sim.VB_PAL
    refresh = CPU_HZ / vb
    if fps > refresh + 0.01:
        log(o, f"warning: {float(fps):.2f} fps is faster than the {display.upper()} "
               f"display ({refresh:.2f} Hz); frames cannot all be shown")

    # ---------------- pass 1: scenes and palettes
    log(o, f"pass 1: scenes and palettes ({float(fps):.3f} fps, {o.scale})")
    hists, samples = [], []
    for rgb in media.video_frames(path, fps, info, o.scale, o.par, o.start, o.duration):
        hists.append(quantize.coarse_hist(rgb))
        samples.append(rgb[::4, ::8].reshape(-1, 3).copy())
    nframes = len(hists)
    if not nframes:
        raise SystemExit("no frames decoded")
    if o.palette == "global":
        cuts = [0]
    else:
        cuts = quantize.scene_cuts(hists, o.scene_threshold)
    bounds = cuts + [nframes]
    palettes = []
    rng = np.random.default_rng(0)
    for a, b in zip(bounds[:-1], bounds[1:]):
        s = np.concatenate(samples[a:b])
        if len(s) > 150000:
            s = s[rng.choice(len(s), 150000, replace=False)]
        palettes.append(quantize.kmeans_palette(s))
    del samples
    scene_of = np.zeros(nframes, np.int32)
    for k, (a, b) in enumerate(zip(bounds[:-1], bounds[1:])):
        scene_of[a:b] = k
    log(o, f"  {nframes} frames, {len(palettes)} scene palette(s)")

    # ---------------- audio
    flags = 0
    aud = None
    rate = 0
    freq_reg = 0
    spf = None
    lead = 0
    if o.audio and info["audio"]:
        rate, freq_reg = pick_audio_rate(o.audio_rate)
        a16 = media.audio_pcm(path, rate, o.audio_channels, o.start, o.duration)
        need = frame_start_sample(nframes, rate, fps.numerator, fps.denominator)
        if len(a16) < need:
            a16 = np.concatenate([a16, np.zeros((need - len(a16), o.audio_channels), a16.dtype)])
        a16 = a16[:need]
        aud = a16 if o.audio_bits == 16 else media.to_8bit(a16)
        flags |= F_AUDIO
        if o.audio_channels == 2:
            flags |= F_STEREO
        if o.audio_bits == 16:
            flags |= F_AUDIO16
        bps = o.audio_bits // 8
        ring_samples = AUDIO_RING_BYTES // bps
        per_frame = rate * fps.denominator / fps.numerator
        lead = max(2, int(math.ceil(o.audio_lead_s * float(fps))))
        lead = min(lead, int(ring_samples / per_frame) - 4)
        if lead < 2:
            raise SystemExit("audio ring too small for this rate/fps")
        log(o, f"  audio {rate} Hz, {o.audio_channels} ch, {o.audio_bits} bit, lead {lead} frames")

    def audio_body(s0, s1):
        if aud is None or s1 <= s0:
            return b""
        seg = aud[s0:s1]
        if o.audio_channels == 1:
            return seg[:, 0].tobytes()
        return seg[:, 0].tobytes() + seg[:, 1].tobytes()

    def fsample(n):
        return frame_start_sample(min(n, nframes), rate, fps.numerator, fps.denominator)

    sid = None
    if o.sid:
        from . import psid
        sid = psid.load(o.sid, o.sid_song)
        flags |= F_SID
        log(o, f"  SID '{sid.name}' by {sid.author}: ${sid.load:04X}-${sid.end:04X}, "
               f"init ${sid.init:04X}, play ${sid.play:04X}, song {sid.start_song + 1}, "
               f"{'60' if sid.speed else '50'} Hz")
    if o.checksums:
        flags |= F_CHECKSUM
    if display == "ntsc":
        flags |= F_NTSC
    elif display == "pal":
        flags |= F_PAL

    # ---------------- pass 2: quantise + encode
    log(o, "pass 2: quantise and encode")
    stream = bytearray()
    chunks = []                       # sim.Chunk

    def put(kind, body, frame, cycles=0):
        st = len(stream)
        stream.append(kind)
        stream.extend(len(body).to_bytes(2, "little"))
        stream.extend(body)
        chunks.append(sim.Chunk(st, len(stream), kind, frame, cycles))

    if sid:
        for i in range(0, len(sid.data), CHUNK_MAX):
            put(CH_SID, sid.data[i:i + CHUNK_MAX], 0, 30 + len(sid.data[i:i + CHUNK_MAX]) * 2)
    if aud is not None:
        s0, s1 = 0, fsample(lead)
        bps = (o.audio_bits // 8) * o.audio_channels
        step = (CHUNK_MAX // bps) & ~1
        for a in range(s0, s1, step):
            b = min(s1, a + step)
            put(CH_AUDIO, audio_body(a, b), 0, 200 + (b - a) * bps * 2)

    bufs = [np.zeros(FB_SIZE, np.uint8), np.zeros(FB_SIZE, np.uint8)]
    prev_idx = None
    q = None
    q_scene = -1
    hashes = []
    sums = []
    stats_bytes = []
    stats_cycles = []
    op_tot = {}
    # rate control: a leaky bucket of how far reading is ahead of decoding.
    # Playback starts after up to preroll_s seconds of reading; the chip ring
    # plus the attic buffer cap how far ahead it can get.
    pre_max = max(float(RING_SIZE), o.preroll_s * o.sd_rate)
    level = min(pre_max, float(BUFFER_SIZE))
    per_frame_in = o.sd_rate / float(fps)
    period_cyc = CPU_HZ / float(fps)
    sd_cyc = per_frame_in / SECTOR * codec.CYC_SECTOR + per_frame_in * codec.CYC_ATTIC
    budget = 0.85 * period_cyc - sd_cyc
    margin = 2 * CHUNK_MAX
    t_levels = [o.tile_t * m for m in (1, 2, 4, 8, 16, 1e6)] if o.tile_t > 0 else [0]
    rc_hits = 0
    rc_levels = [0] * len(t_levels)   # frames per stabilisation level used
    # ... and the playback model itself, frame by frame: a frame must leave
    # LEAD_MIN of its period to spare and RING_LOW bytes in the chip ring, so
    # that the pump (attic RAM reads are slow) keeps up through heavy stretches
    model = sim.Model(o.sd_rate, fps, vb)
    model.preroll(int(min(pre_max, BUFFER_SIZE)) // SECTOR * SECTOR)
    fed = 0

    def feed_model():
        nonlocal fed
        for c in chunks[fed:]:
            model.feed(c)
        fed = len(chunks)

    def try_frame(n, abody, new_pal, bodies, cycles):
        m = model.copy()
        for c in chunks[fed:]:
            m.feed(c)
        p = len(stream)
        parts = ([(CH_AUDIO, len(abody), 200 + len(abody) * 2)] if abody else []) + \
                ([(CH_PALETTE, 768, 2500)] if new_pal else [])
        tot = sum(len(b) for b in bodies) or 1
        parts += [(CH_VIDEO, len(b), int(cycles * len(b) / tot)) for b in bodies]
        parts.append((CH_FRAME, 8 if o.checksums else 0, 40))
        for kind, blen, cyc in parts:
            m.feed(sim.Chunk(p, p + 3 + blen, kind, n, cyc))
            p += 3 + blen
        return m.lead is None or (not m.late and m.lead >= LEAD_MIN * period_cyc
                                  and m.ring_level() >= RING_LOW)

    last_log = time.time()
    for n, rgb in enumerate(media.video_frames(path, fps, info, o.scale, o.par, o.start, o.duration)):
        if n >= nframes:
            break
        sc = int(scene_of[n])
        new_pal = sc != q_scene
        if new_pal:
            q = quantize.Quantizer(palettes[sc], o.dither)
            q_scene = sc
        fresh = q.map(rgb)
        level = min(float(BUFFER_SIZE), level + per_frame_in)
        B, F = bufs[n & 1], bufs[(n + 1) & 1]
        abody = audio_body(fsample(n + lead), fsample(n + lead + 1)) if aud is not None else b""
        fixed = (3 + len(abody) if abody else 0) + (3 + 768 if new_pal else 0) + 3 + (8 if o.checksums else 0)
        tries = t_levels if (o.rate_control and not new_pal) else t_levels[:1]
        lam = o.lam
        for ti, tt in enumerate(tries):
            idx = q.stabilise(rgb, fresh, prev_idx, tt, o.pix_t if ti == 0 else o.pix_t * (ti + 1),
                              tt * o.tile_max if o.tile_max else None)
            T = to_linear(idx)
            prm = codec.EncParams(lam=lam)
            ops, st = codec.encode_frame(T, B, F, prm)
            while st.cycles > budget and lam < 1.0:
                lam *= 2
                ops, st = codec.encode_frame(T, B, F, codec.EncParams(lam=lam))
            bodies = codec.ops_to_chunks(codec.finalize_masks(ops, B), CHUNK_MAX)
            size = fixed + sum(3 + len(b) for b in bodies)
            if ti == len(tries) - 1:
                break
            if size <= level - margin and (len(tries) == 1 or try_frame(n, abody, new_pal, bodies, st.cycles)):
                break
        if ti:
            rc_hits += 1
        rc_levels[ti] += 1
        level -= size
        if abody:
            put(CH_AUDIO, abody, n, 200 + len(abody) * 2)
        if new_pal:
            put(CH_PALETTE, palette_regs(q.pal), n, 2500)
        # split decode cycles over the video chunks in proportion to size
        tot = sum(len(b) for b in bodies) or 1
        for b in bodies:
            put(CH_VIDEO, b, n, int(st.cycles * len(b) / tot))
        s1, s2 = checksum(T)
        sums.append((s1, s2))
        put(CH_FRAME, (s1.to_bytes(4, "little") + s2.to_bytes(4, "little")) if o.checksums else b"",
            n, 40)               # the normal player skips the checksum
        feed_model()
        bufs[n & 1] = T
        prev_idx = idx
        hashes.append(hashlib.md5(T.tobytes()).digest())
        stats_bytes.append(size)
        stats_cycles.append(st.cycles)
        for k, v in st.ops.items():
            op_tot[k] = op_tot.get(k, 0) + v
        if time.time() - last_log > 5:
            last_log = time.time()
            log(o, f"  frame {n + 1}/{nframes}  avg {np.mean(stats_bytes) / 1024:.1f} KB/frame")
    nframes = len(hashes)
    put(CH_END, b"", nframes)

    # preroll: the fewest bytes to read before the first frame with no stall
    total = len(stream)
    preroll = sim.min_preroll(chunks, o.sd_rate, fps, vb, total, upto=int(min(pre_max, BUFFER_SIZE)))
    if preroll is None:
        preroll = int(min(total, pre_max)) // SECTOR * SECTOR or min(total, RING_SIZE)
    clk = frame_clock(fps.numerator, fps.denominator)
    hdr = pack_header(
        flags=flags, fps_num=fps.numerator, fps_den=fps.denominator, frames=nframes,
        audio_rate=rate, audio_freq=freq_reg,
        audio_lead=lead, stream_len=len(stream), preroll=preroll,
        chunk_max=CHUNK_MAX,
        sid_load=sid.load if sid else 0, sid_init=sid.init if sid else 0,
        sid_play=sid.play if sid else 0, sid_song=sid.start_song if sid else 0,
        sid_speed=sid.speed if sid else 0, sid_len=len(sid.data) if sid else 0,
        title=o.title or path.rsplit("/", 1)[-1][:24],
        clk_q=clk[0], clk_r=clk[1], clk_n=clk[2])
    data = hdr.ljust(SECTOR, b"\0") + bytes(stream)
    # pad to whole sectors so the player never reads past the file
    data += b"\0" * (-len(data) % SECTOR)
    with open(out_path, "wb") as f:
        f.write(data)

    # ---------------- verify: decode the file and compare every frame
    from . import refdec
    ok = 0
    for ev in refdec.decode(data):
        if ev[0] == "frame":
            n = ev[1]
            if hashlib.md5(ev[2].tobytes()).digest() != hashes[n]:
                raise SystemExit(f"VERIFY FAILED: frame {n} does not match")
            ok += 1
    if ok != nframes:
        raise SystemExit(f"VERIFY FAILED: decoded {ok} of {nframes} frames")

    r = sim.simulate(chunks, o.sd_rate, fps, vb, preroll=preroll)
    mr = sim.min_rate(chunks, fps, vb, preroll=preroll)
    import pickle
    with open(out_path + ".chunks", "wb") as f:
        pickle.dump({"chunks": chunks, "fps": fps, "vb": vb}, f)
    secs = nframes / float(fps)
    raw = nframes * FB_SIZE
    vid = sum(c.end - c.start for c in chunks if c.kind in (CH_VIDEO, CH_FRAME, CH_PALETTE))
    report = {
        "frames": nframes, "seconds": secs, "fps": float(fps), "display": display,
        "file_bytes": len(data), "video_bytes": vid,
        "ratio": raw / max(1, vid), "avg_rate": len(stream) / secs,
        "peak_frame": max(stats_bytes), "avg_frame": float(np.mean(stats_bytes)),
        "max_decode_cycles": max(stats_cycles), "avg_decode_cycles": float(np.mean(stats_cycles)),
        "ops": op_tot, "rate_control_frames": rc_hits, "rate_control_levels": rc_levels,
        "sim_rate": o.sd_rate, "sim_stalls": len(r.stalls), "sim_stall_s": r.stall_s,
        "min_sd_rate": mr, "preroll_s": r.preroll_s, "max_decode_frac": r.max_decode_frac,
        "scenes": len(palettes), "encode_s": time.time() - t_start,
    }
    log(o, f"wrote {out_path}: {len(data) / 1e6:.2f} MB, {nframes} frames, "
           f"{secs:.1f} s, lossless ratio {report['ratio']:.2f}:1 (video)")
    log(o, f"  average {report['avg_rate'] / 1e3:.0f} KB/s, peak frame "
           f"{report['peak_frame'] / 1024:.1f} KB, decode max "
           f"{report['max_decode_cycles'] / period_cyc * 100:.0f}% of a frame")
    log(o, f"  verified: all {nframes} frames decode bit-exactly")
    log(o, f"  at {o.sd_rate / 1e6:.2f} MB/s: {r.preroll_s:.1f} s of buffering, then "
           f"{len(r.stalls)} stall(s), {r.stall_s * 1000:.0f} ms; lowest SD rate "
           f"without stalls: {(mr or 0) / 1e6:.2f} MB/s; rate control touched {rc_hits} frames")
    return report
