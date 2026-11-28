#!/usr/bin/env python3
"""Juggle65: lossless 320x200x256 video for the stock MEGA65.

  juggle65.py encode INPUT -o OUT.JGL [options]   video file -> Juggle65 stream
  juggle65.py info FILE.JGL                       header and statistics
  juggle65.py verify FILE.JGL [--png DIR]         decode on the PC, check checksums
  juggle65.py player [-o PLAYER.PRG] [--file NAME] [--bench] [--verify-build]
  juggle65.py d81 OUT.D81 FILE.PRG...             put player(s) on a D81 image
"""
import argparse
import json
import os
import sys

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, HERE)


def cmd_encode(a):
    from jgl.encoder import Options, encode
    o = Options(fps=a.fps, scale=a.scale, par=a.par, start=a.start, duration=a.duration,
                palette=a.palette, scene_threshold=a.scene_threshold, dither=a.dither,
                tile_t=a.stabilise, pix_t=a.pixel_stabilise, tile_max=a.stabilise_max,
                audio=not a.no_audio,
                audio_rate=a.audio_rate, audio_channels=2 if a.stereo else 1,
                audio_bits=a.audio_bits, sid=a.sid, sid_song=a.sid_song,
                sd_rate=a.sd_rate * 1e6, rate_control=not a.no_rate_control,
                preroll_s=a.preroll,
                checksums=a.checksums, display=a.display, title=a.title or "",
                quiet=a.quiet)
    out = a.output or os.path.splitext(os.path.basename(a.input))[0][:8].upper() + ".JGL"
    rep = encode(a.input, out, o)
    if a.report:
        with open(a.report, "w") as f:
            json.dump(rep, f, indent=1)
    if a.player:
        from jgl.player import build_player
        name = os.path.basename(out).upper()
        prg = os.path.splitext(out)[0] + ".PRG"
        build_player(prg, name)
        print(f"player for {name}: {prg}", file=sys.stderr)


def cmd_info(a):
    from jgl.format import unpack_header, SECTOR, CH_VIDEO, CH_AUDIO, CH_PALETTE, CH_FRAME
    data = open(a.file, "rb").read()
    h = unpack_header(data[:SECTOR])
    for k, v in h.items():
        print(f"{k:12} {v}")
    s, end = SECTOR, SECTOR + h["stream_len"]
    tot = {}
    while s < end:
        t = data[s]; ln = data[s + 1] | data[s + 2] << 8
        tot[t] = tot.get(t, 0) + ln + 3
        s += 3 + ln
    names = {CH_VIDEO: "video", CH_AUDIO: "audio", CH_PALETTE: "palette", CH_FRAME: "frame"}
    for t, v in sorted(tot.items()):
        print(f"chunks {names.get(t, hex(t)):8} {v:10d} bytes")


def cmd_verify(a):
    from jgl import refdec
    from jgl.format import from_linear, regs_to_palette
    data = open(a.file, "rb").read()
    n = 0
    for ev in refdec.decode(data, want_frames=bool(a.png)):
        if ev[0] == "frame":
            n += 1
            if a.png and (ev[1] % a.every == 0):
                from jgl.png import write_png
                os.makedirs(a.png, exist_ok=True)
                img = regs_to_palette(ev[3])[from_linear(ev[2])]
                write_png(os.path.join(a.png, f"f{ev[1]:05d}.png"), img)
    print(f"{n} frames decoded, stream consistent")


def cmd_player(a):
    from jgl.player import build_player
    build_player(a.output, a.file.upper(), bench=a.bench, verify=a.verify_build,
                 throttle=a.throttle)
    print(a.output)


def cmd_d81(a):
    from jgl.d81 import make_d81
    make_d81(a.output, a.files, a.label)
    print(a.output)


def main():
    p = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    sp = p.add_subparsers(dest="cmd", required=True)
    e = sp.add_parser("encode", help="encode a video file")
    e.add_argument("input")
    e.add_argument("-o", "--output")
    e.add_argument("--fps", default="25", help="25, 30, 50 or 60 (30/60 = NTSC 29.97/59.94; 30x/60x exact)")
    e.add_argument("--scale", default="fit", choices=["fit", "fill", "stretch"])
    e.add_argument("--par", type=float, default=1.0, help="display aspect of one MEGA65 pixel")
    e.add_argument("--start", type=float)
    e.add_argument("--duration", type=float)
    e.add_argument("--palette", default="scene", choices=["scene", "global"])
    e.add_argument("--scene-threshold", type=float, default=0.45)
    e.add_argument("--dither", type=float, default=8.0, help="ordered dither strength, 0 = off")
    e.add_argument("--stabilise", type=float, default=6.0, help="tile stabilisation threshold")
    e.add_argument("--pixel-stabilise", type=float, default=2.0)
    e.add_argument("--stabilise-max", type=float, default=3.0,
                   help="a tile is kept only if no pixel gets worse than this times --stabilise (0 = no cap)")
    e.add_argument("--no-audio", action="store_true")
    e.add_argument("--audio-rate", type=int, default=22050)
    e.add_argument("--audio-bits", type=int, default=16, choices=[8, 16])
    e.add_argument("--stereo", action="store_true")
    e.add_argument("--sid", help="PSID tune to play during the video")
    e.add_argument("--sid-song", type=int)
    e.add_argument("--sd-rate", type=float, default=0.66,
                   help="SD card read speed to fit, MB/s (an R6 delivers 0.69-0.77 during playback)")
    e.add_argument("--preroll", type=float, default=3.0,
                   help="longest buffering before playback starts, seconds")
    e.add_argument("--no-rate-control", action="store_true")
    e.add_argument("--checksums", action="store_true", help="per-frame checksums for verify players")
    e.add_argument("--display", default="auto", choices=["auto", "pal", "ntsc", "any"])
    e.add_argument("--title")
    e.add_argument("--report", help="write a JSON report")
    e.add_argument("--player", action="store_true", help="also build a player PRG for this file")
    e.add_argument("-q", "--quiet", action="store_true")
    e.set_defaults(func=cmd_encode)
    i = sp.add_parser("info"); i.add_argument("file"); i.set_defaults(func=cmd_info)
    v = sp.add_parser("verify"); v.add_argument("file"); v.add_argument("--png")
    v.add_argument("--every", type=int, default=25); v.set_defaults(func=cmd_verify)
    pl = sp.add_parser("player")
    pl.add_argument("-o", "--output", default="JUGGLE65.PRG")
    pl.add_argument("--file", default="VIDEO.JGL", help="file name the player opens")
    pl.add_argument("--bench", action="store_true", help="record per-frame timings")
    pl.add_argument("--verify-build", action="store_true", help="check frame checksums")
    pl.add_argument("--throttle", type=float, default=0, help="emulate an SD card of this many MB/s (for Xemu)")
    pl.set_defaults(func=cmd_player)
    d = sp.add_parser("d81"); d.add_argument("output"); d.add_argument("files", nargs="+")
    d.add_argument("--label", default="JUGGLE65"); d.set_defaults(func=cmd_d81)
    a = p.parse_args()
    a.func(a)


if __name__ == "__main__":
    main()
