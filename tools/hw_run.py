#!/usr/bin/env python3
"""Run a Juggle65 player build on a real MEGA65 over the serial monitor.

  hw_run.py PLAYER.PRG [--dir JUGGLE65] [--build verify|bench|both|sdbench|plain]
            [--seconds N] [--no-reset] [--json OUT]

Resets the machine, changes to the folder on the SD card that holds the
video, loads and runs the player with m65rs, and watches the player's
counters in its base page without stopping the CPU.  Bench builds leave
16-byte per-frame records in attic RAM at $8000000, read at the end.
The video file must already be on the card (m65rs sd put).
"""
import argparse
import json
import os
import struct
import subprocess
import sys
import tempfile
import time

M65RS = os.environ.get("M65RS", "/Applications/mega65studio/m65rs")
BP = 0x5F00
OFF = dict(frame_no=0x48, shown=0x46, stalls=0x42, vbl=0x44, sectors=0x71, bad=0x7D,
           first_bad=0x7F, done=0xB2, errcode=0x5E, quit=0xBE)


def m65(*args, check=True, timeout=60):
    r = subprocess.run([M65RS, *args], capture_output=True, text=True, timeout=timeout)
    if check and r.returncode:
        raise RuntimeError(f"m65rs {' '.join(args)}: {r.stdout}{r.stderr}")
    return r


def mem(addr, n):
    """Read memory while the CPU keeps running."""
    with tempfile.NamedTemporaryFile(suffix=".bin", delete=False) as f:
        path = f.name
    try:
        m65("save", "--no-pause", f"{addr:x}", f"{addr + n:x}", path)
        data = open(path, "rb").read()
    finally:
        os.remove(path)
    if len(data) != n:
        raise RuntimeError(f"read {len(data)} of {n} bytes at ${addr:x}")
    return data


def u16(b, o):
    return b[o] | b[o + 1] << 8


def u32(b, o):
    return struct.unpack_from("<I", b, o)[0]


def main():
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("prg")
    ap.add_argument("--dir", default="JUGGLE65", help="SD card folder holding the video ('' = root)")
    ap.add_argument("--build", default="verify", choices=["verify", "bench", "both", "sdbench", "plain"])
    ap.add_argument("--seconds", type=float, default=300, help="stop watching after this long")
    ap.add_argument("--poll", type=float, default=2.0)
    ap.add_argument("--ntsc", action="store_true", help="the stream is NTSC (bench timing)")
    ap.add_argument("--no-reset", action="store_true")
    ap.add_argument("--audio-watch", action="store_true",
                    help="also log the audio DMA play position and the player's write position at every poll")
    ap.add_argument("--json")
    a = ap.parse_args()

    if not a.no_reset:
        m65("reset")
        time.sleep(5)
    if a.dir:
        m65("type", f'chdir "{a.dir.lower()}",u12~M')
        time.sleep(2)
    t0 = time.time()
    m65("prg", "-r", a.prg)
    res = {"prg": a.prg, "build": a.build}
    last = None
    b = b""
    watch = []
    while True:
        time.sleep(a.poll)
        b = mem(BP, 256)
        if a.audio_watch:
            cur = mem(0xFFD372A, 3)
            play = (cur[0] | cur[1] << 8) - 0x2000          # offset in the 24 KB left ring
            fr = mem(0xFFD3724, 3)                          # the rate the sound sync has set
            freq = fr[0] | fr[1] << 8 | fr[2] << 16
            awp = u16(b, 0x4A)
            gap = (awp - play) % 0x6000
            watch.append({"t": round(time.time() - t0, 2), "frame": u16(b, OFF["frame_no"]),
                          "shown": u16(b, OFF["shown"]), "stalls": u16(b, OFF["stalls"]),
                          "play": play, "write": awp, "gap": gap, "freq": freq})
            print(f"\n    t {time.time() - t0:6.1f}s shown {u16(b, OFF['shown']):5d} play {play:5d} write {awp:5d} "
                  f"gap {gap:5d} bytes rate {freq}", end="", file=sys.stderr, flush=True)
        fn, shown, stalls = u16(b, OFF["frame_no"]), u16(b, OFF["shown"]), u16(b, OFF["stalls"])
        state = (fn, shown, stalls, b[OFF["errcode"]])
        if state != last:
            last = state
            print(f"\r  {time.time() - t0:6.1f}s  decoded {fn}  shown {shown}  stalls {stalls}"
                  f"  err {b[OFF['errcode']]}", end="", file=sys.stderr, flush=True)
        if b[OFF["done"]] == 0xA5:
            break
        if b[OFF["errcode"]]:
            res["error"] = True
            break
        if time.time() - t0 > a.seconds:
            res["timeout"] = a.build != "plain"
            break
    print(file=sys.stderr)
    if a.audio_watch:
        res["audio_watch"] = watch
    res.update(frames_decoded=u16(b, OFF["frame_no"]), shown=u16(b, OFF["shown"]),
               stall_vblanks=u16(b, OFF["stalls"]), vblanks=u16(b, OFF["vbl"]),
               sectors=u32(b, OFF["sectors"]), errcode=b[OFF["errcode"]],
               wall_s=round(time.time() - t0, 1))
    if a.build == "sdbench":
        res["sdbench_kb_s"] = u16(b, 0xE0)
        res["sdbench_vblanks"] = u16(b, 0xFC)
        hz = 59.94 if a.ntsc else 50.0
        if res["sdbench_vblanks"]:
            res["sdbench_mb_s"] = round(res["sectors"] * 512 / (res["sdbench_vblanks"] / hz) / 1e6, 3)
    if a.build in ("verify", "both"):
        res["checksum_bad"] = u16(b, OFF["bad"])
        res["first_bad"] = u16(b, OFF["first_bad"])
    if a.build in ("bench", "both") and res["frames_decoded"]:
        n = res["frames_decoded"]
        recs = mem(0x8000000, 16 * n)
        cia_hz = 1022727 if a.ntsc else 984375
        bench = []
        for i in range(n):
            t_0, t_1, vbl, shown, stalls, secs, waits, apg = struct.unpack_from("<HHHHHHHH", recs, 16 * i)
            bench.append({"decode_ms": ((t_0 - t_1) & 0xFFFF) / cia_hz * 1000, "ready_vbl": vbl,
                          "shown": shown, "stalls": stalls, "sectors": secs, "data_wait_polls": waits, "attic_kb": apg // 4})
        res["bench"] = bench
        pr = mem(0x5EF0, 8)
        res["probes"] = {"attic_read_64000_ticks": u16(b, 0xFE), "attic_write_64000_ticks": u16(pr, 0),
                         "sd_to_attic_125_ticks": u16(pr, 2), "sd_to_ring_125_ticks": u16(pr, 4),
                         "pump_32x2k_ticks": u16(pr, 6)}
        d = sorted(x["decode_ms"] for x in bench[2:])
        if d:
            res["decode_ms_mean"] = round(sum(d) / len(d), 2)
            res["decode_ms_max"] = round(d[-1], 2)
            res["decode_ms_p99"] = round(d[int(len(d) * 0.99)], 2)
    if a.json:
        with open(a.json, "w") as f:
            json.dump(res, f)
    print(json.dumps({k: v for k, v in res.items() if k != "bench"}, indent=1))


if __name__ == "__main__":
    main()
