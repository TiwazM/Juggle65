<p align="center"><img src="rust/gui/assets/logo.png" width="160" alt="Juggle65 logo: three mirror balls juggled over a checkerboard"></p>

# Juggle65: full-colour video for the stock MEGA65

320×200, 256 colours, 25/30/50/60 fps, PCM or ADPCM sound or a SID tune, streamed
from the SD card as `.JGL` files. Two picture codecs: the lossless one reproduces the
indexed frames exactly, and Cinema (a codebook codec, since 0.1.7) trades a softer picture for
streams often a third to a half the size. A 45GS02 player written in ACME runs the
decoding mostly on the DMAgic; each codec has its own player build, and the app writes
the right one.

| | |
|---|---|
| `rust/` | the encoder app for macOS, Windows and Linux, and a fast command-line `juggle65` (a Rust port of the Python encoder) |
| `juggle65.py` | command-line tool: encode, inspect, verify, build the player, make a D81 |
| `jgl/` | encoder (FFmpeg in, quantiser, frame coder, container, playback model, reference decoder) |
| `player/juggle65.asm` | the MEGA65 player (ACME 0.97) |
| `tools/xemu_run.py` | runs the player in Xemu: verify, benchmark, screenshots, emulated SD card speed |
| `tools/hw_run.py` | runs a player build on a real MEGA65 over the serial monitor and collects its results |
| `tools/synth.py` | synthetic streams for decoder microbenchmarks |
| `tools/logo/render_logo.py` | ray-traces the logo and writes the app's icons (`--export rust/gui/assets`) |
| `tests/` | codec round-trip tests, a test SID tune |
| `DESIGN.md` | format specification, design decisions, measurements |

## The app

`rust/` holds a desktop app: open or drop a video, pick the frame rate,
press Encode. It shows each frame as it will look on the MEGA65 while it
encodes, says whether the video will play without a stall at the card speed
you set, lets you play, pause, step and scrub through the result with its
sound (or any other `.JGL`, opened or dropped on the window), and writes the video
(`.JGL`), the player (`.PRG`) and a disk image holding the player (`.D81`).
**Save the menu disk** (under Output) writes `JUGGLE65.D81`, one player for
all your videos (see *The menu disk* below); the downloads include it too.
The same encoder is also a command-line tool, `juggle65`, with the options of
`juggle65.py` below and no need for Python (the 62 s test clip: 13 s at
25 fps, 32 s at 50 fps, against 18 s and 37 s in Python). With denoise off
(`--denoise 0`; the Python encoder has none) both encoders make streams of the
same size and the same playback timing.

**Frame rate decides how much of the card each frame gets** (0.66 MB/s on
today's core, audio included). On 20 s of a grainy 1987 music video:

| frame rate | per frame | frames rate control had to stabilise harder |
|---|---|---|
| 12.5 fps PAL / 15 fps NTSC | 47–49 KB | none |
| 16.67 fps PAL | 45 KB | 4% |
| 20 fps NTSC | 38 KB | 48% |
| 25 fps PAL / 30 fps NTSC | 25–30 KB | 65–69% |
| 25 or 50 fps at 1.5 MB/s (a core with fast SD access) | 26–54 KB | none |

The app's presets follow this: **Classic** (16.67 / 15 fps), **Balanced**
(25 / 30 fps, the default; fine for computer graphics) and **Fast SPI core**
(50 / 60 fps at 1.5 MB/s, for a future core). Each frame is shown for a whole
number of vblanks. `juggle65 wav FILE.JGL -o FILE.wav` writes a stream's
sound as the MEGA65 plays it.

When the card cannot keep up, rate control keeps parts of the picture from
the previous frame. Since 0.1.4 those parts can be as small as 8×2 pixels
(`--stab-block`; 8×8 before), and still, flat background goes first
(`--focus`, 1 by default). On 20 s of the music video at 25 fps that raised
the PSNR from 30.1 to 31.8 dB at the same data rate and removed most of the
blocks over faces; `juggle65 quality SOURCE FILE.JGL` measures it (PSNR and
how much the error jumps at 8-pixel tile borders).

The app and `juggle65` also smooth the picture before quantising
(**Denoise**, `--denoise`, 3 by default; 0 turns it off). Film grain and
camera noise change nearly every pixel in every frame, which the SD card
cannot carry at 25 fps, so rate control then keeps whole 8×8 tiles from the
previous frame and the picture gets blocky. The denoiser is the encoder's own
(edge-preserving smoothing in space and time), so it works the same with any
FFmpeg. On a 1987 music video, 3 cut the data the video needs by 9% and 6 by
19%; on the clean CG test clip, 3 cut it by 6% with no visible change. Try 6
for grainy footage.

Builds for macOS (Apple silicon), Windows and Linux come from GitHub Actions
(`.github/workflows/app.yml`), each with an LGPL build of FFmpeg inside
(`tools/build_ffmpeg.sh`; it includes the dav1d decoder, so AV1 videos such as
many WebM downloads open too); a tag
`v*` publishes them as a release. The macOS app is not notarised: the first
time, right-click it and choose Open.

To build it yourself: `cd rust && cargo build --release`. It then uses the
FFmpeg on your PATH (or in `$JUGGLE65_FFMPEG_DIR`). After changing
`player/juggle65.asm`, run `python3 tools/export_players.py` so the app embeds
the new player.

## The Python tools

Need Python 3.9+ with numpy, FFmpeg, and ACME (`brew install ffmpeg acme`).
The Xemu tests also use mtools and the `m65rs` tool from MEGA65 Studio.

## Encode

```bash
python3 juggle65.py encode movie.mp4 -o MOVIE.JGL --fps 25 --player
```

This writes `MOVIE.JGL` and a player `MOVIE.PRG` that opens that file. The
encoder decodes the result again and stops with an error if any frame
differs. It also prints how long the player buffers before the first frame,
whether the playback model expects any stalls at the chosen SD rate, and the
lowest SD rate that plays without one.

Options that matter:

| option | default | |
|---|---|---|
| `--fps` | 25 | PAL display: 12.5, 16.67, 25, 50. NTSC: 15, 20, 30, 60 (14.99 … 59.94); `30x`/`60x` exact. The lower the rate, the more of the card each frame gets (see the table above) |
| `--scale` | fit | `fit` (letterbox), `fill` (crop), `stretch` |
| `--codec` | lossless | `cinema`: the lossy codebook codec (Rust `juggle65` and the app only): on a grainy 1987 music video 210 KB/s instead of 491 at about the same PSNR, softer and slightly blocky. Same `.JGL` extension; its files need the Cinema player, which `--player`/`--d81` and `juggle65 player` pick by themselves |
| `--coarseness` | 100 | Cinema: larger = smaller and coarser (40: 331 KB/s, 300: 116 KB/s on that video at 16.67 fps) |
| `--audio-rate`, `--audio-bits`, `--stereo` | 22050, 16, mono | the rate is moved to the nearest one the audio DMA can play exactly (22050 becomes 22018 Hz); `--audio-bits 5` is ADPCM: about as clean as 8-bit at 63% of its size, decoded by the player (about 5–6% of the CPU for 22 kHz mono), and needs a player from 0.1.6 on |
| `--no-audio` | | |
| `--sid FILE.sid [--sid-song N]` | | play a PSID tune (50/60 Hz) during the video; with or without PCM sound |
| `--sd-rate` | 0.66 | MB/s the stream must fit; rate control keeps it under that. An R6 delivers 0.69–0.77 MB/s during playback with the current core |
| `--preroll` | 3 | the most seconds the player may buffer before the first frame |
| `--stabilise`, `--pixel-stabilise` | 4, 2 | how much colour error is accepted to keep a tile or pixel unchanged from the previous frame. 0 = plain quantisation. Rate control raises it where the card cannot keep up |
| `--stabilise-max` | 2 | a tile is kept only if no pixel in it is more than this many times `--stabilise` off (stops small moving details from leaving trails) |
| `--dither` | 8 | ordered dither strength, 0 = none |
| `--palette` | scene | one 256-colour palette per scene, or `global` |
| `--checksums` | off | per-frame checksums, for the verifying player |
| `--duration`, `--start` | | seconds |

`python3 juggle65.py info FILE.JGL` shows the header and what the stream is
made of. `python3 juggle65.py verify FILE.JGL --png DIR` decodes it on the
PC and writes PNGs.

## Play on a MEGA65

1. Copy `MOVIE.JGL` to the SD card's FAT32 partition, in the root (or in
   the folder you mount D81 images from).
2. Put the player on a disk image:
   `python3 juggle65.py d81 MOVIE.D81 MOVIE.PRG`, and copy that next to it.
3. On the MEGA65: `MOUNT "MOVIE.D81"`, `DLOAD "MOVIE"`, `RUN`.

**Space** pauses and resumes; **any other key** stops playback and returns to
BASIC with the program still loaded, so `RUN` plays it again. The player
takes the machine over while it plays (it uses the 128 KB ROM area as its
buffer) and puts everything back on the way out: the ROM, the screen, memory
and the display settings, including PAL/NTSC and CRT emulation, which it
keeps on during playback if you have it switched on. It loops the video
otherwise. Fragmented files are fine (up to 255 runs). It
switches the display to PAL for 25/50 fps streams and to NTSC for 30/60.

The card is slower than most streams at 50 or 60 fps, so the player
buffers: a 128 KB ring in chip RAM, and behind it up to 7 MB of attic RAM
(`$8100000-$87FFFFF`). Before the first frame it reads the amount the
encoder wrote into the header (at most `--preroll` seconds' worth).

Player builds:

```bash
python3 juggle65.py player -o JUGGLE65.PRG --file VIDEO.JGL   # plays VIDEO.JGL
python3 juggle65.py player --verify-build ...  # checks every frame's checksum (needs --checksums)
python3 juggle65.py player --bench ...         # per-frame timings to attic RAM at $8000000
```

### The menu disk

`JUGGLE65.D81` (since 0.2.0; in the downloads, from the app's **Save the menu disk**, or
`juggle65 menu -o JUGGLE65.D81`) plays any `.JGL`, so a video needs no player
of its own. Copy it into a folder of videos on the SD card, then
`MOUNT "JUGGLE65.D81"`, `DLOAD "JUGGLE65"`, `RUN`. It lists the `.JGL` files
in that folder and its sub-folders, with each file's title, length, frame
rate, PAL/NTSC, codec and sound, beside the Juggle65 logo:

| key | |
|---|---|
| cursor up/down, left/right | move, a page at a time |
| RETURN | play the video, or open the folder |
| DEL or ← | the folder above |
| L | loop on/off (off: back to the list at the end) |
| V | switch the screen between PAL and NTSC |
| Q, RUN/STOP or ESC | back to BASIC (`RUN` opens the menu again) |

During playback **Space** pauses and any other key returns to the list.
The title line shows the loop setting and whether the screen is PAL or NTSC;
a video's standard shows in red when the screen is in the other one. A
video switches the screen to its own standard while it plays, and some
monitors take a moment to follow, so the first second can be black while the
sound already plays: press **V** first, wait until the menu is back on your
monitor, then start the video, and it starts with no switch. Quitting puts
BASIC's own standard back. It
works in 40 and 80 columns, needs ROM 920413 (the per-video player runs on
others too) and keeps both players (Lossless and Cinema) in attic RAM at
`$8000000-$802FFFF`. Folders and file headers come from Hyppo DOS: with the
MEGA65's long file names switched off the list shows the short 8.3 names.
macOS's `._` copies are left out.

`acme -f cbm -DSDBENCH=1 -o SDBENCH.PRG player/juggle65.asm` builds a
player that only reads the file through the same SD path, as fast as it
goes, and prints the card's speed. Use it on any large file named
`VIDEO.JGL`.

## Test in Xemu

```bash
python3 tools/xemu_run.py MOVIE.JGL --build verify          # every frame's checksum on the MEGA65 side
python3 tools/xemu_run.py MOVIE.JGL --build bench --throttle 0.742 --shots 4
python3 tools/xemu_run.py MOVIE.JGL --build sdbench
python3 tools/xemu_menu.py LOSSLESS.JGL CINEMA.JGL --sid SID.JGL   # the menu disk, driven by keys
python3 -m unittest discover -s tests
```

The harness clones Xemu's SD card image (copy-on-write; the original is
never written), copies the video onto it, boots a headless Xemu
(`$XEMU`, default the xemu-mcp build, whose CPU and DMA timing match a
MEGA65 R6), runs the player and collects the results. `--throttle` makes
the player behave as if the card delivered that many MB/s (Xemu's own SD
reads are instant). `--fragment N` splits the file into about N+1 pieces on
the card. Only one Xemu runs at a time: several starting together collide on
Xemu's shared `mega65-template.cfg`.

## Licence

Juggle65 is free software under the [MIT licence](LICENSE).

**The players are free to share.** The MEGA65 player programs that Juggle65
writes or ships (the `.PRG` files and the `.D81` disk images holding them,
including the menu disk `JUGGLE65.D81`) may also be used, copied and shared by
anyone, for any purpose, with no conditions: no copyright notice or licence
text has to go with them. They come without warranty, like the rest. Juggle65
claims no rights in the videos you make with it.

The downloads also contain FFmpeg (LGPL) with the dav1d decoder (BSD), and
Rust libraries and fonts under their own licences; the texts are in
`FFMPEG-LICENSE.txt` and `THIRD-PARTY-LICENSES.txt` in each download.

Thanks to the [MEGA65 project](https://github.com/MEGA65): the register values
for the menu's PAL/NTSC switch are the ones its freeze menu uses.

## A Tribute to the Juggler

A big thank you to Eric Graham, whose groundbreaking Amiga Juggler, released in November 1986, inspired this project.

Juggle65 was born in November 2026, exactly 40 years later, bringing the spirit of the original Juggler to the MEGA65.

The Juggler's frames were 320×200, ray-traced at about an hour each. Juggle65 plays 320×200 frames at up to 60 a second.

**40 years later, we're still juggling pixels.**
