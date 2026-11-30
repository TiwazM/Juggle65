#!/usr/bin/env python3
"""Test the menu disk (JUGGLE65.D81, player/menu.asm) in Xemu.

  xemu_menu.py LOSSLESS.JGL CINEMA.JGL [--sid SID.JGL] [--prg JUGGLE65.PRG]

Builds a card with videos in the root and in folders (plus a macOS "._" file,
a text file, a file that is not a video and one cut short), starts the menu
the way a user does (CHDIR into a folder, MOUNT, DLOAD, RUN) and drives it
with keys through m65rs: browsing, both codecs, the end of a video, a key
during playback, loop on, errors, folders up and down, V (PAL/NTSC),
quitting and RUN again, 40 columns.  Checks read the text screen.  Exit status 1 if a check
fails.  Screenshots and the card go to out/xemu/menu.
"""
import argparse
import os
import subprocess
import sys
import time

HERE = os.path.dirname(os.path.abspath(__file__))
ROOT = os.path.dirname(HERE)
sys.path.insert(0, ROOT)
sys.path.insert(0, HERE)

import xemu_run as xr                                  # noqa: E402
from jgl.d81 import make_d81                          # noqa: E402
from jgl.player import build_menu                     # noqa: E402

BP = 0x5F00


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("lossless")
    ap.add_argument("cinema")
    ap.add_argument("--sid", help="a video with a SID tune")
    ap.add_argument("--prg", help="menu program to test (default: assemble player/menu.asm)")
    a = ap.parse_args()

    work = os.path.join(ROOT, "out", "xemu", "menu")
    os.makedirs(work, exist_ok=True)
    prg = os.path.join(work, "JUGGLE65.PRG")
    if a.prg:
        open(prg, "wb").write(open(a.prg, "rb").read())
    else:
        build_menu(prg)
    d81 = os.path.join(work, "JUGGLE65.D81")
    make_d81(d81, [prg])
    for name, data in (("junk4k.bin", os.urandom(4096)), ("broken.bin", os.urandom(2000)),
                       ("notes.txt", b"hello\n"),
                       ("trunc.bin", open(a.lossless, "rb").read()[:100 * 1024])):
        open(os.path.join(work, name), "wb").write(data)
    w = lambda n: os.path.join(work, n)                # noqa: E731
    img = xr.make_sd(work, [(a.lossless, "LOSSLESS.JGL"), (a.cinema, "CINEMA.JGL"),
                            (w("junk4k.bin"), "._LOSSLESS.JGL"), (w("notes.txt"), "NOTES.TXT"),
                            (w("broken.bin"), "BROKEN.JGL"), (w("trunc.bin"), "TRUNC.JGL")])
    env = dict(os.environ, MTOOLS_SKIP_CHECK="1")
    mt = lambda *args: subprocess.run([*args], check=True, env=env)   # noqa: E731
    mt("mmd", "-i", f"{img}@@1M", "::VIDEOS")
    mt("mmd", "-i", f"{img}@@1M", "::VIDEOS/CLASSIC")
    mt("mcopy", "-i", f"{img}@@1M", d81, "::VIDEOS/CLASSIC/JUGGLE65.D81")
    mt("mcopy", "-i", f"{img}@@1M", a.sid or a.lossless, "::VIDEOS/CLASSIC/TUNE.JGL")
    mt("mcopy", "-i", f"{img}@@1M", a.cinema, "::VIDEOS/A LONGER NAME FOR A VIDEO.JGL")

    x = xr.Xemu(work, img)
    fails = []
    shots = [0]

    def screen():
        return x.m65("screenshot", "--plain").stdout

    def shot(tag):
        shots[0] += 1
        x.shot(os.path.join(work, f"s{shots[0]:02d}_{tag}.png"))
        x.m65("raw", "t0")                              # (a screenshot pauses Xemu)

    def key(k, wait=1.0):
        x.m65("type", k)
        time.sleep(wait)

    def frame_no():
        b = x.mem(BP, 256)
        return b[0x48] | b[0x49] << 8

    def check(ok, what, detail=""):
        print(("ok    " if ok else "FAIL  ") + what + (f"  ({detail})" if detail else ""))
        if not ok:
            fails.append(what)
            print(screen())

    def expect(text, what):
        check(text in screen(), what)

    def back_in_menu(t=60):
        t0 = time.time()
        while time.time() - t0 < t:
            if "RETURN:PLAY" in screen():
                return True
            time.sleep(0.5)
        return False

    def playing(t=20):
        t0 = time.time()
        while time.time() - t0 < t:
            if frame_no() > 5:
                return True
            time.sleep(0.3)
        return False

    try:
        key('chdir "videos",u12~M', 2)
        key('chdir "classic",u12~M', 2)
        key('mount "juggle65.d81"~M', 2)
        key('dload "juggle65"~M', 4)
        key("run~M", 6)
        expect("/VIDEOS/CLASSIC", "started from a folder: the path is found")
        shot("classic")
        key("~D")                                       # TUNE.JGL
        key("~M", 0.2)
        check(playing(), "a video plays")
        key("x", 2)
        check(back_in_menu(), "a key during playback: back in the menu")
        key("~T", 2)                                    # up: /VIDEOS, CLASSIC/ selected
        expect("/VIDEOS", "DEL: up one folder")
        expect("A LONGER NAME FOR A VIDEO.JGL", "long file names listed")
        key("~D")
        key("~M", 0.2)
        check(playing(), "the long-named video plays")
        check(back_in_menu(), "at its end (loop off): back in the menu")
        check(x.mem(BP + 0x5E, 1)[0] == 0, "no error code")
        key("~T", 2)                                    # up: /
        s = screen()
        check("VIDEOS/" in s and "CINEMA.JGL" in s and "TRUNC.JGL" in s, "the root folder")
        check("._" not in s and "NOTES" not in s, "the ._ file and the text file are hidden")
        shot("root")
        check(s.splitlines()[0].rstrip().endswith("PAL"), "the title shows the screen standard (PAL)")
        key("v", 2)                                     # V: to NTSC
        s = screen()
        check(s.splitlines()[0].rstrip().endswith("NTSC") and "CINEMA.JGL" in s,
              "V: NTSC, and the list is drawn again")
        shot("ntsc")
        key("~D")
        key("~D", 1.5)                                  # CINEMA (VIDEOS/ was selected)
        s = screen()
        check("CINEMA" in s.split("━")[-1] and "FPS" in s, "info line for a Cinema file")
        shot("cinema_info")
        key("~M", 0.2)
        check(playing(), "the Cinema video plays")
        check(back_in_menu(), "back after the Cinema video")
        check(screen().splitlines()[0].rstrip().endswith("NTSC"),
              "the PAL video switched for itself and the screen is NTSC again after it")
        key("~D", 1.5)                                  # LOSSLESS
        check("LOSSLESS" in screen().split("━")[-1], "info line for a Lossless file")
        key("l")
        expect("LOOP ON", "L: loop on")
        key("~M", 0.2)
        check(playing(), "the Lossless video plays")
        peak, wrapped, t0 = 0, False, time.time()
        while time.time() - t0 < 90:
            f = frame_no()
            if f < peak - 3:
                wrapped = True
                break
            peak = max(peak, f)
            time.sleep(0.2)
        check(wrapped, "loop on: it starts again at the end", f"peak frame {peak}")
        key("x", 2)
        check(back_in_menu(), "a key stops the looping video")
        key("l")
        key("~D")                                       # TRUNC
        key("~M", 3)
        expect("SHORTER", "a file cut short: the player's error is shown")
        shot("error")
        key("~U")
        key("~U")
        key("~U")                                       # BROKEN
        key("~M")
        expect("NOT A JUGGLE65", "a file that is not a video is refused")
        key("q", 2)
        expect("READY.", "Q: back to BASIC")
        key("print peek(53359)~M", 2)                   # $D06F
        check("\n 0" in screen(), "BASIC is back in PAL after the menu was left in NTSC")
        key("run~M", 4)
        expect("RETURN:PLAY", "RUN opens the menu again")
        key("q", 2)
        key('print chr$(27)"x"~M', 2)                   # 40 columns
        key("run~M", 4)
        s = screen()
        check("RETURN:PLAY" in s and "CINEMA.JGL" in s, "40 columns")
        shot("forty")
        key("q", 2)
        key("dir~M", 3)
        expect("JUGGLE65", "DIR works afterwards")
    finally:
        x.close()
    print(f"\n{len(fails)} failed" if fails else "\nall passed")
    sys.exit(1 if fails else 0)


if __name__ == "__main__":
    main()
