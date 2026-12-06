#!/usr/bin/env python3
"""Package the Rust app and command-line tool with FFmpeg for one OS.

  package_app.py --os macos|windows|linux --bin DIR --ffmpeg DIR --out DIR [--arch ARCH]

--bin holds the release builds (juggle65-app, juggle65); --ffmpeg holds
ffmpeg and ffprobe (directly or in bin/) and optionally FFMPEG-LICENSE.txt
and FFMPEG-SOURCE.txt.  Writes one archive into --out and prints its path.
"""
import argparse
import os
import plistlib
import shutil
import stat
import subprocess
import sys
import tarfile
import zipfile

import third_party

HERE = os.path.dirname(os.path.abspath(__file__))
ROOT = os.path.join(HERE, "..")
ASSETS = os.path.join(ROOT, "rust", "gui", "assets")   # icons, from tools/logo/render_logo.py --export


def version():
    for line in open(os.path.join(ROOT, "rust", "Cargo.toml")):
        if line.startswith("version"):
            return line.split('"')[1]
    return "0.0.0"


def find(d, name):
    for sub in ("", "bin"):
        p = os.path.join(d, sub, name)
        if os.path.isfile(p):
            return p
    raise SystemExit(f"{name} not found in {d}")


README = """Juggle65 {ver}: full-colour video for the MEGA65

  {app}  the encoder app: open or drop a video, press Encode
  {cli}  the same encoder on the command line ({cli} --help)

The app writes NAME.JGL (the video), NAME.PRG (the player) and NAME.D81 (a
disk image holding the player).  Copy the .JGL and .D81 into the same folder
on the MEGA65's SD card, then: MOUNT "NAME.D81", DLOAD "NAME", RUN.

JUGGLE65.D81 is the menu disk, one player for all your videos: copy it into a
folder of .JGL files on the SD card, then MOUNT "JUGGLE65.D81",
DLOAD "JUGGLE65", RUN.  It lists the videos there and in sub-folders (cursor
keys, RETURN plays, DEL goes up a folder, L loops, V switches the screen
between PAL and NTSC, Q quits).

Two picture codecs: Lossless (exact frames) and Cinema (smaller files, a
softer picture); each file gets the player for its codec.

Juggle65 is under the MIT licence (LICENSE.txt).  The MEGA65 players it writes
or ships (the .PRG files and the .D81 disk images holding them, including
JUGGLE65.D81) may also be used, copied and shared by anyone, for any purpose,
with no conditions and no licence text; they come without warranty.  Juggle65
claims no rights in the videos you make with it.

FFmpeg (ffmpeg, ffprobe) is included to read videos; it is licensed under the
LGPL, and the dav1d AV1 decoder inside it under the BSD 2-clause licence (see
FFMPEG-LICENSE.txt; source: FFMPEG-SOURCE.txt).  The Rust libraries and fonts
inside the app have their own licences (THIRD-PARTY-LICENSES.txt).
https://github.com/TiwazM/Juggle65
"""


# Linux menu entry; install.sh-free: the README says how to put it in place
DESKTOP = """[Desktop Entry]
Type=Application
Name=Juggle65
Comment=Turn videos into full-colour video for the MEGA65
Exec=juggle65-app %f
Icon=juggle65
Categories=AudioVideo;Video;
"""

DESKTOP_HELP = """
To add Juggle65 to your desktop's menu: put this folder on your PATH (or
change Exec= in juggle65.desktop to the full path of juggle65-app), then
  cp juggle65.desktop ~/.local/share/applications/
  cp juggle65.png ~/.local/share/icons/hicolor/512x512/apps/
"""


TARGETS = {"macos": "{arch}-apple-darwin", "windows": "{arch}-pc-windows-msvc", "linux": "{arch}-unknown-linux-gnu"}


def licences(a, dest):
    """Juggle65's licence, the Rust libraries' and FFmpeg's."""
    shutil.copy(os.path.join(ROOT, "LICENSE"), os.path.join(dest, "LICENSE.txt"))
    arch = {"arm64": "aarch64"}.get(a.arch, a.arch)
    third_party.write(os.path.join(dest, "THIRD-PARTY-LICENSES.txt"), TARGETS[a.os].format(arch=arch))
    ffdir = a.ffmpeg
    for name in ("FFMPEG-LICENSE.txt", "FFMPEG-SOURCE.txt", "LICENSE.txt", "COPYING.LGPLv2.1", "LICENSE"):
        p = os.path.join(ffdir, name)
        if os.path.isfile(p):
            target = "FFMPEG-LICENSE.txt" if name in ("LICENSE.txt", "COPYING.LGPLv2.1", "LICENSE") else name
            if not os.path.exists(os.path.join(dest, target)):
                shutil.copy(p, os.path.join(dest, target))


def menu_disk(dest):
    """JUGGLE65.D81, the menu disk (the same image `juggle65 menu` writes)."""
    sys.path.insert(0, ROOT)
    from jgl.d81 import make_d81
    make_d81(os.path.join(dest, "JUGGLE65.D81"),
             [os.path.join(ROOT, "rust", "jgl", "players", "JUGGLE65.PRG")])


def make_exec(p):
    os.chmod(p, os.stat(p).st_mode | stat.S_IXUSR | stat.S_IXGRP | stat.S_IXOTH)


def macos(a, ver, stage):
    app = os.path.join(stage, "Juggle65.app")
    macos_dir = os.path.join(app, "Contents", "MacOS")
    res = os.path.join(app, "Contents", "Resources")
    os.makedirs(macos_dir)
    os.makedirs(res)
    shutil.copy(os.path.join(a.bin, "juggle65-app"), os.path.join(macos_dir, "Juggle65"))
    shutil.copy(os.path.join(a.bin, "juggle65"), os.path.join(macos_dir, "juggle65-cli"))  # not "juggle65": names ignore case
    for t in ("ffmpeg", "ffprobe"):
        shutil.copy(find(a.ffmpeg, t), os.path.join(res, t))
    for p in (os.path.join(macos_dir, "Juggle65"), os.path.join(macos_dir, "juggle65-cli"),
              os.path.join(res, "ffmpeg"), os.path.join(res, "ffprobe")):
        make_exec(p)
    licences(a, res)
    shutil.copy(os.path.join(ASSETS, "juggle65.icns"), os.path.join(res, "Juggle65.icns"))
    with open(os.path.join(res, "README.txt"), "w") as f:
        f.write(README.format(ver=ver, app="Juggle65.app", cli="Juggle65.app/Contents/MacOS/juggle65-cli"))
    with open(os.path.join(app, "Contents", "Info.plist"), "wb") as f:
        plistlib.dump({
            "CFBundleName": "Juggle65", "CFBundleDisplayName": "Juggle65",
            "CFBundleIdentifier": "io.github.tiwazm.juggle65", "CFBundleExecutable": "Juggle65",
            "CFBundleIconFile": "Juggle65",
            "CFBundlePackageType": "APPL", "CFBundleShortVersionString": ver, "CFBundleVersion": ver,
            "LSMinimumSystemVersion": "11.0", "NSHighResolutionCapable": True,
            "LSApplicationCategoryType": "public.app-category.video",
        }, f)
    # ad-hoc signature (unsigned code does not run on Apple silicon)
    subprocess.run(["codesign", "--force", "--deep", "--sign", "-", app], check=True)
    out = os.path.join(a.out, f"Juggle65-{ver}-macos-{a.arch}.zip")
    subprocess.run(["ditto", "-c", "-k", "--keepParent", app, out], check=True)
    menu_disk(stage)                                    # beside the app in the zip
    with zipfile.ZipFile(out, "a", zipfile.ZIP_DEFLATED) as z:
        z.write(os.path.join(stage, "JUGGLE65.D81"), "JUGGLE65.D81")
    return out


def windows(a, ver, stage):
    d = os.path.join(stage, "Juggle65")
    os.makedirs(d)
    shutil.copy(os.path.join(a.bin, "juggle65-app.exe"), os.path.join(d, "Juggle65-App.exe"))
    shutil.copy(os.path.join(a.bin, "juggle65.exe"), os.path.join(d, "juggle65.exe"))
    for t in ("ffmpeg.exe", "ffprobe.exe"):
        shutil.copy(find(a.ffmpeg, t), os.path.join(d, t))
    licences(a, d)
    menu_disk(d)
    with open(os.path.join(d, "README.txt"), "w", newline="\r\n") as f:
        f.write(README.format(ver=ver, app="Juggle65-App.exe", cli="juggle65.exe"))
    out = os.path.join(a.out, f"Juggle65-{ver}-windows-{a.arch}.zip")
    with zipfile.ZipFile(out, "w", zipfile.ZIP_DEFLATED) as z:
        for root, _, files in os.walk(d):
            for fn in files:
                p = os.path.join(root, fn)
                z.write(p, os.path.relpath(p, stage))
    return out


def linux(a, ver, stage):
    d = os.path.join(stage, "juggle65")
    os.makedirs(d)
    for src, dst in (("juggle65-app", "juggle65-app"), ("juggle65", "juggle65")):
        shutil.copy(os.path.join(a.bin, src), os.path.join(d, dst))
        make_exec(os.path.join(d, dst))
    for t in ("ffmpeg", "ffprobe"):
        shutil.copy(find(a.ffmpeg, t), os.path.join(d, t))
        make_exec(os.path.join(d, t))
    licences(a, d)
    shutil.copy(os.path.join(ASSETS, "juggle65.png"), os.path.join(d, "juggle65.png"))
    menu_disk(d)
    with open(os.path.join(d, "juggle65.desktop"), "w") as f:
        f.write(DESKTOP)
    with open(os.path.join(d, "README.txt"), "w") as f:
        f.write(README.format(ver=ver, app="juggle65-app", cli="juggle65") + DESKTOP_HELP)
    out = os.path.join(a.out, f"Juggle65-{ver}-linux-{a.arch}.tar.gz")
    with tarfile.open(out, "w:gz") as t:
        t.add(d, arcname="juggle65")
    return out


def main():
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("--os", required=True, choices=["macos", "windows", "linux"])
    ap.add_argument("--bin", required=True)
    ap.add_argument("--ffmpeg", required=True)
    ap.add_argument("--out", required=True)
    ap.add_argument("--arch", default="x86_64")
    a = ap.parse_args()
    ver = version()
    os.makedirs(a.out, exist_ok=True)
    stage = os.path.join(a.out, "stage-" + a.os)
    shutil.rmtree(stage, ignore_errors=True)
    os.makedirs(stage)
    out = {"macos": macos, "windows": windows, "linux": linux}[a.os](a, ver, stage)
    shutil.rmtree(stage, ignore_errors=True)
    print(out)


if __name__ == "__main__":
    sys.exit(main())
