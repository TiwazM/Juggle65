#!/usr/bin/env python3
"""Run the Juggle65 player in Xemu (headless) against an encoded file.

  xemu_run.py FILE.JGL [--build verify|bench|plain] [--throttle MB/s]
              [--shots N] [--timeout S] [--json OUT]

* clones Xemu's SD card image (APFS copy-on-write, the original is never
  touched) and copies FILE.JGL onto it as VIDEO.JGL (with mtools);
* boots Xemu (`$XEMU`, default the xemu-mcp build, whose CPU/DMA timing
  matches a MEGA65 R6) and RUNs the player built for this test;
* waits for the player's done flag and reads its counters, the per-frame
  bench records (attic RAM) and optional screenshots.
"""
import argparse
import json
import os
import shutil
import struct
import subprocess
import sys
import time

HERE = os.path.dirname(os.path.abspath(__file__))
ROOT = os.path.dirname(HERE)
sys.path.insert(0, ROOT)

from jgl import player, refdec                      # noqa: E402
from jgl.format import from_linear, regs_to_palette  # noqa: E402

XEMU = os.environ.get("XEMU", os.path.expanduser("~/Documents/GitHub/xemu-mcp/build/bin/xmega65.native"))
M65RS = os.environ.get("M65RS", "/Applications/mega65studio/m65rs")
BASE_IMG = os.environ.get("XEMU_SDIMG", os.path.expanduser(
    "~/Library/Application Support/xemu-lgb/mega65/mega65.img"))
BP = 0x5F00
OFF = dict(frame_no=0x48, shown=0x46, stalls=0x42, vbl=0x44, sectors=0x71, bad=0x7D,
           first_bad=0x7F, done=0xB2, errcode=0x5E, quit=0xBE)


class Xemu:
    def __init__(self, workdir, img, videostd=0, sleepless=True):
        self.sock = os.path.join("/tmp", f"juggle65-xemu-{os.getpid()}.sock")
        if os.path.exists(self.sock):
            os.remove(self.sock)
        # Xemu rewrites mega65-template.cfg in its shared preferences folder at
        # every start (write .TMP, rename); two starting at once collide and
        # one pops an error dialog.  Only one instance runs at a time.
        import fcntl
        self.lockf = open("/tmp/juggle65-xemu.lock", "w")
        fcntl.flock(self.lockf, fcntl.LOCK_EX)
        self.log = open(os.path.join(workdir, "xemu.log"), "w")
        args = [XEMU, "-headless", "-besure", "-fastboot", "-nomcp",
                "-sdimg", img, "-uartmon", self.sock, "-videostd", str(videostd)]
        if sleepless:
            args.append("-sleepless")
        self.p = subprocess.Popen(args, cwd=workdir, stdout=self.log, stderr=subprocess.STDOUT)
        for _ in range(120):
            time.sleep(0.25)
            if os.path.exists(self.sock) and self.m65("info", check=False).returncode == 0:
                break
        else:
            self.close()
            raise SystemExit("Xemu did not come up; see xemu.log")
        time.sleep(3)          # BASIC's READY.

    def m65(self, *args, check=True):
        r = subprocess.run([M65RS, "-l", self.sock, *args], capture_output=True, text=True)
        if check and r.returncode:
            raise RuntimeError(f"m65rs {' '.join(args)}: {r.stdout}{r.stderr}")
        return r

    def peek(self, addr):
        out = self.m65("peek", f"{addr:x}").stdout
        return int(out.split("$")[-1].split()[0], 16)

    def mem(self, addr, n):
        """Bytes via the ~mem extension (one line of hex)."""
        out = b""
        while n > 0:
            k = min(n, 0x10000)
            r = self.m65("raw", f"~mem {addr:x} {k:x}").stdout
            hexs = "".join(t for t in r.split() if all(c in "0123456789abcdefABCDEF" for c in t)
                           and len(t) == 2 * k)
            chunk = bytes.fromhex(hexs)[:k]
            if len(chunk) != k:
                raise RuntimeError(f"~mem returned {len(chunk)} of {k} bytes")
            out += chunk
            addr += k
            n -= k
        return out

    def bp(self):
        return self.mem(0xFF00000 * 0 + BP, 256)

    def shot(self, path):
        if os.path.exists(path):
            os.remove(path)
        self.m65("raw", f"~shot {path}")
        self.m65("frames", "1")
        last = -1
        for _ in range(100):                    # wait until Xemu has finished the file
            size = os.path.getsize(path) if os.path.exists(path) else -1
            if size > 0 and size == last:
                return
            last = size
            time.sleep(0.1)

    def close(self):
        try:
            self.p.terminate()
            self.p.wait(5)
        except Exception:
            self.p.kill()
        self.log.close()
        if os.path.exists(self.sock):
            os.remove(self.sock)
        self.lockf.close()                      # releases the lock


def make_sd(workdir, files, fragment=0):
    """Clone Xemu's card and copy files onto it.  fragment=N first leaves N
    one-cluster holes in the free space, so the copy is split into many runs."""
    img = os.path.join(workdir, "sd.img")
    if os.path.exists(img):
        os.remove(img)
    subprocess.run(["cp", "-c", BASE_IMG, img], check=True)
    env = dict(os.environ, MTOOLS_SKIP_CHECK="1")
    if fragment:
        pad = os.path.join(workdir, "pad.bin")
        with open(pad, "wb") as f:
            f.write(b"\0" * 4096)
        subprocess.run(["mmd", "-i", f"{img}@@1M", "::FRAG"], env=env)
        for i in range(2 * fragment):
            subprocess.run(["mcopy", "-o", "-i", f"{img}@@1M", pad, f"::FRAG/P{i:04d}.BIN"],
                           check=True, env=env)
        for i in range(0, 2 * fragment, 2):
            subprocess.run(["mdel", "-i", f"{img}@@1M", f"::FRAG/P{i:04d}.BIN"], check=True, env=env)
        # FSInfo: forget the next-free hint so the next copy fills the holes
        with open(img, "r+b") as f:
            f.seek(2048 * 512)
            bpb = f.read(512)
            fsinfo = int.from_bytes(bpb[0x30:0x32], "little")
            f.seek((2048 + fsinfo) * 512 + 0x1EC)
            f.write((2).to_bytes(4, "little"))
    for src, name in files:
        subprocess.run(["mcopy", "-o", "-i", f"{img}@@1M", src, f"::{name}"], check=True, env=env)
    return img


def u16(b, o):
    return b[o] | (b[o + 1] << 8)


def u32(b, o):
    return struct.unpack_from("<I", b, o)[0]


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("file")
    ap.add_argument("--build", default="verify", choices=["verify", "bench", "plain", "both", "sdbench"])
    ap.add_argument("--throttle", type=float, default=0.0, help="emulated SD MB/s (0 = Xemu's instant SD)")
    ap.add_argument("--shots", type=int, default=0, help="screenshots to compare with the reference")
    ap.add_argument("--timeout", type=float, default=900)
    ap.add_argument("--json")
    ap.add_argument("--name", default="VIDEO.JGL")
    ap.add_argument("--ntsc", action="store_true")
    ap.add_argument("--fragment", type=int, default=0, help="split the file into about N+1 runs")
    ap.add_argument("--peek", action="append", default=[], help="ADDR:LEN (hex) to read at the end")
    a = ap.parse_args()

    tag = os.path.splitext(os.path.basename(a.file))[0]
    work = os.path.join(ROOT, "out", "xemu", f"{tag}-{a.build}-{a.throttle:g}" + (f"-frag{a.fragment}" if a.fragment else ""))
    os.makedirs(work, exist_ok=True)
    prg = os.path.join(work, "JUGGLE65.PRG")
    data = open(a.file, "rb").read()
    codebook = len(data) > 0x4B and data[4] == 3 and data[0x4B] == 1   # the codebook codec's player
    syms = player.build_player(prg, a.name, bench=a.build in ("bench", "both"),
                               verify=a.build in ("verify", "both"), throttle=a.throttle,
                               sdbench=a.build == "sdbench", codebook=codebook)
    img = make_sd(work, [(a.file, a.name)], a.fragment)
    hdr = refdec.unpack_header(data[:512])
    nframes = hdr["frames"]

    x = Xemu(work, img, 1 if a.ntsc else 0)
    res = {"file": a.file, "build": a.build, "throttle": a.throttle, "frames": nframes}
    t0 = time.time()
    try:
        x.m65("prg", "-r", prg)
        shots_at = []
        if a.shots:
            x.m65("frames", "1")                  # pause; screenshots step the emulator
        if a.shots:
            step = max(1, nframes // (a.shots + 1))
            shots_at = [step * (i + 1) for i in range(a.shots)]
        shot_files = []
        resumed = False
        last = -1
        while True:
            b = x.mem(BP, 256)
            fn = u16(b, OFF["frame_no"])
            if b[OFF["done"]] == 0xA5 or b[OFF["errcode"]] and b[OFF["quit"]] == 0 and fn == last:
                pass
            if b[OFF["done"]] == 0xA5:
                break
            if shots_at and u16(b, OFF["shown"]) >= shots_at[0]:
                k = shots_at.pop(0)
                path = os.path.join(work, f"shot{k:05d}.png")
                x.shot(path)                      # the emulator stays paused
                bb = x.mem(BP, 256)
                shot_files.append((path, u16(bb, OFF["shown"])))
            if shots_at and time.time() - t0 < a.timeout:   # step in small paused increments
                x.m65("frames", "3")
                continue
            if a.shots and not shots_at and not resumed:
                x.m65("raw", "t0")
                resumed = True
            if time.time() - t0 > a.timeout:
                res["timeout"] = True
                break
            if fn != last:
                last = fn
                print(f"\r  decoded {fn}/{nframes}  shown {u16(b, OFF['shown'])}  "
                      f"stalls {u16(b, OFF['stalls'])}", end="", file=sys.stderr, flush=True)
            time.sleep(0.5)
        print(file=sys.stderr)
        b = x.mem(BP, 256)
        res.update(frames_decoded=u16(b, OFF["frame_no"]), shown=u16(b, OFF["shown"]),
                   stall_vblanks=u16(b, OFF["stalls"]), vblanks=u16(b, OFF["vbl"]),
                   sectors=u32(b, OFF["sectors"]), errcode=b[OFF["errcode"]],
                   wall_s=time.time() - t0)
        if a.build == "sdbench":
            res["sdbench_kb_s"] = u16(b, 0xE0)
            res["sdbench_vblanks"] = u16(b, 0xFC)
            res["sdbench_mb_s"] = res["sectors"] * 512 / (res["sdbench_vblanks"] / (59.94 if a.ntsc else 50.0)) / 1e6
        if a.build in ("verify", "both"):
            res["checksum_bad"] = u16(b, OFF["bad"])
            res["first_bad"] = u16(b, OFF["first_bad"])
        if a.build in ("bench", "both"):
            n = res["frames_decoded"]
            recs = x.mem(0x8000000, 16 * n)
            ntsc = a.ntsc or hdr["flags"] & 0x20
            cia_hz = 1022727 if ntsc else 984375
            bench = []
            for i in range(n):
                t0, t1, vbl, shown, stalls, secs, waits, apg = struct.unpack_from("<HHHHHHHH", recs, 16 * i)
                bench.append({"decode_ms": ((t0 - t1) & 0xFFFF) / cia_hz * 1000, "ready_vbl": vbl,
                              "shown": shown, "stalls": stalls, "sectors": secs,
                              "data_wait_polls": waits, "attic_kb": apg // 4})
            res["bench"] = bench
            pr = x.mem(0x5EF0, 8)
            res["probes"] = {"attic_read_64000_ticks": u16(b, 0xFE), "attic_write_64000_ticks": u16(pr, 0),
                             "sd_to_attic_125_ticks": u16(pr, 2), "sd_to_ring_125_ticks": u16(pr, 4),
                             "pump_32x2k_ticks": u16(pr, 6)}
            d = [b["decode_ms"] for b in bench[2:]]
            res["decode_ms_mean"] = sum(d) / len(d)
            res["decode_ms_max"] = max(d)
            res["decode_ms_p99"] = sorted(d)[int(len(d) * 0.99)]
        for spec in a.peek:
            ad, ln = (int(v, 16) for v in spec.split(":"))
            res.setdefault("peek", {})[spec] = x.mem(ad, ln).hex()
        # screenshots: compare with the reference decoder's frames
        if shot_files:
            res["shots"] = compare_shots(data, shot_files)
    finally:
        x.close()
    if a.json:
        with open(a.json, "w") as f:
            json.dump(res, f)
    summary = {k: v for k, v in res.items() if k != "bench"}
    print(json.dumps(summary, indent=1))


def compare_shots(data, shots):
    """Each screenshot must equal one decoded frame pixel for pixel, after the
    palette.  Xemu draws the 320x200 window at 2x2 pixels from (32, 104) in
    PAL; the offset is searched in case it differs."""
    import numpy as np

    def read_png(path):                          # any PNG flavour, via FFmpeg
        r = subprocess.run(["ffmpeg", "-v", "error", "-i", path, "-f", "rawvideo",
                            "-pix_fmt", "rgb24", "-"], capture_output=True, check=True)
        w, h = subprocess.run(["ffprobe", "-v", "error", "-show_entries", "stream=width,height",
                               "-of", "csv=p=0", path], capture_output=True, text=True,
                              check=True).stdout.strip().split(",")
        return np.frombuffer(r.stdout, np.uint8).reshape(int(h), int(w), 3)
    need = set()
    for _, shown in shots:
        need.update(range(max(0, shown - 4), shown + 2))
    want = {}
    for ev in refdec.decode(data):
        if ev[0] == "frame" and ev[1] in need:
            want[ev[1]] = regs_to_palette(ev[3])[from_linear(ev[2])].astype(int)
    out = []
    for path, shown in shots:
        shot = read_png(path).astype(int)
        best = None
        for (x0, y0) in [(32, 104)] + [(x, y) for x in range(0, 64) for y in range(0, 200)]:
            if y0 + 400 > shot.shape[0] or x0 + 640 > shot.shape[1]:
                continue
            area = shot[y0:y0 + 400:2, x0:x0 + 640:2]
            for k, e in want.items():
                diff = int((area != e).any(-1).sum())
                if best is None or diff < best[0]:
                    best = (diff, k, x0, y0)
            if best and best[0] == 0:
                break
        out.append({"png": os.path.basename(path), "shown": shown, "matched_frame": best[1],
                    "differing_pixels": best[0], "window": [best[2], best[3]]})
    return out


if __name__ == "__main__":
    main()
