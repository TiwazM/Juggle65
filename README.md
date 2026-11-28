# Juggle65: lossless full-colour video for the stock MEGA65

320×200, 256 colours, 25/30/50/60 fps, PCM sound or a SID tune, streamed
from the SD card as `.JGL` files. The codec reproduces the indexed frames exactly. A
45GS02 player written in ACME runs the decoding mostly on the DMAgic.

| | |
|---|---|
| `juggle65.py` | command-line tool: encode, inspect, verify, build the player, make a D81 |
| `jgl/` | encoder (FFmpeg in, quantiser, frame coder, container, playback model, reference decoder) |
| `player/juggle65.asm` | the MEGA65 player (ACME 0.97) |
| `tools/xemu_run.py` | runs the player in Xemu: verify, benchmark, screenshots, emulated SD card speed |
| `tools/hw_run.py` | runs a player build on a real MEGA65 over the serial monitor and collects its results |
| `tools/synth.py` | synthetic streams for decoder microbenchmarks |
| `tests/` | codec round-trip tests, a test SID tune |
| `DESIGN.md` | format specification, design decisions, measurements |

Needs Python 3.9+ with numpy, FFmpeg, and ACME (`brew install ffmpeg acme`).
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
| `--fps` | 25 | 25, 50 (PAL display); 30, 60 (NTSC: 29.97/59.94); `30x`/`60x` exact. 25 or 30 suit the current core's card speed best: at 50/60 fps busy scenes need rate control, which shows as blocks |
| `--scale` | fit | `fit` (letterbox), `fill` (crop), `stretch` |
| `--audio-rate`, `--audio-bits`, `--stereo` | 22050, 16, mono | the rate is moved to the nearest one the audio DMA can play exactly (22050 becomes 22018 Hz) |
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

The player takes the machine over (it needs the 128 KB ROM area for its
buffer), so press reset when you are done. Any key stops playback. It loops
the video otherwise. Fragmented files are fine (up to 255 runs). It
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

`acme -f cbm -DSDBENCH=1 -o SDBENCH.PRG player/juggle65.asm` builds a
player that only reads the file through the same SD path, as fast as it
goes, and prints the card's speed. Use it on any large file named
`VIDEO.JGL`.

## Test in Xemu

```bash
python3 tools/xemu_run.py MOVIE.JGL --build verify          # every frame's checksum on the MEGA65 side
python3 tools/xemu_run.py MOVIE.JGL --build bench --throttle 0.742 --shots 4
python3 tools/xemu_run.py MOVIE.JGL --build sdbench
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

## A Tribute to the Juggler

A big thank you to Eric Graham, whose groundbreaking Amiga Juggler, released in November 1986, inspired this project.

Juggle65 was born in November 2026, exactly 40 years later, bringing the spirit of the original Juggler to the MEGA65.

The Juggler's frames were 320×200, ray-traced at about an hour each. Juggle65 plays 320×200 frames at up to 60 a second.

**40 years later, we're still juggling pixels.**
