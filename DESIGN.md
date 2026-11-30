# Juggle65: design, format and measurements

## What it had to do

320×200 in 256 colours, lossless relative to the indexed frames, at least
30 fps (ideally 50/60) on a stock MEGA65, streamed from the SD card at an
assumed 2 MB/s, with PCM sound or a SID tune, a player in ACME, no custom
core. Decode speed comes before compression ratio, and the encoder may be
as slow as it likes.

## What the hardware offers

These facts come from the MEGA65 user guide and the mega65-core VHDL (`viciv.vhdl`,
`gs4510.vhdl`, `sdcardio.vhdl`, Hyppo's `sdfat.asm`). They shaped everything below.

* **SD card.** The card is driven in SPI x1 mode at 20 MHz, so **2 MB/s is the ceiling,
  not a conservative figure**. The guide reports 1–1.7 MB/s for real cards. There is no
  multi-sector read. There is one 512-byte sector buffer at `$FFD6E00`, and a normal
  program may DMA from it once `$D689` bit 7 selects it. The controller sits idle
  until the buffer has been copied out. `$D681-$D684` can be read back, so after one
  Hyppo `readfile` they hold the absolute sector number of the file's first sector.
* **DMAgic.** Fill costs 1 cycle per byte and copy 2, plus about 25 cycles for an
  enhanced job list. It has per-job options for MB selection, **transparency** (bytes
  equal to a value are not written) and skip rates. The modulo/rectangle mode is parsed
  but not implemented in the core. Options persist through a chained list. Jobs cannot be
  interrupted; audio DMA keeps running.
* **VIC-IV full-colour text mode (FCM).** With 16-bit character numbers, each of the
  40×25 cells points at a 64-byte 8×8 tile anywhere in chip RAM (tile number × 64).
  If the tiles are laid out column by column, every 8-pixel strip is 1,600
  contiguous bytes and every tile is 64 contiguous bytes. Two details matter: **pixel
  `$00` is a background pixel** (colour `$D021`), and **pixel `$FF` takes its colour
  from colour RAM**. The player sets `$D021 = 0` and every colour RAM byte to `$FF`,
  so all 256 values show their own palette entry.
* **Palettes.** There are four banks of 256. `$D070` chooses separately which bank is
  shown and which one the `$D100-$D3FF` registers write to, so a new palette can be
  loaded into the hidden bank and shown with a single register write. The registers
  hold nybble-swapped values; bit 4 of red is a flag, so red has 7 bits. **`$D030`
  bit 2 must be set**: when clear, colours 0–15 come from bank 3 (the fixed C64
  colours) whatever bank is selected.
* **Clocks.** The CPU's 40.5 MHz and the 27 MHz pixel clock come from one PLL. A PAL
  frame (864×625 pixels) is exactly 810,000 CPU cycles and an NTSC frame (858×525)
  exactly 675,675, so on paper the vertical blank is an exact clock. The audio DMA
  advances by `freq / 2^24` samples a CPU cycle, so it would be locked to the same
  clock. **In practice an R6 in PAL mode draws 624 lines a frame, not 625** (0.16% fast;
  see *On a MEGA65 R6*), and the audio DMA can drop samples under heavy DMA load, so the
  player measures the sound position instead of trusting either.
* **Audio DMA.** There are four channels: 0/1 go left, 2/3 right, and each has a
  volume for the opposite side. 8- or 16-bit signed samples are read from chip RAM,
  looping over `[base, top)`, with only the low 16 bits of the address compared.
* **Memory.** There is 384 KB of chip RAM. Banks 2–3 (the C65 ROM image) become RAM
  after Hyppo's ROM write-enable call. Attic RAM (HyperRAM) is 8 MB but slow: a DMA
  copy out of it costs about 16.5 cycles a byte, over 8× chip RAM. Decoding from it
  would cost more than it saves, so the decoder never reads it. It serves only as a
  second buffer level behind the ring (below), because the card is slower than most
  50/60 fps streams.

## Architecture

```
SD card ──SPI 20 MHz──> sector buffer ──DMA 512 B──> 128 KB stream ring (banks 2-3)
                              │                          ▲
                              └─DMA 512 B─> 7 MB attic ──┘ pump (DMA, when the
                                            buffer          player has time)
                                                         │
                         CPU parses op headers ──────────┤
                                                         ▼
                   DMAgic executes ops: fill / copy from ring / copy from the
                   front buffer / masked copy / copy within the back buffer
                                                         │
                                                         ▼
     back buffer (bank 4 or 5, 64000 B FCM tiles) ──flip in the raster IRQ──> screen
     audio chunks ──DMA (ADPCM: CPU decode)──> audio rings (bank 1) ──audio DMA──> DAC/HDMI
```

**Decoding is done by the DMAgic.** Literal pixels are copied from the stream ring by
DMA at 2 cycles a byte. An entropy coder would need tens of CPU cycles a byte and could
not keep up at 50/60 fps. The CPU only reads 1–4 header bytes per op and fills in a DMA
job template. Every op works on a contiguous run of bytes in the column-major FCM
layout, which suits linear DMA jobs: static backgrounds become long runs, letterbox bars
cost nothing, and vertical motion is a constant offset.

**Double buffering against frame N−2.** Frame N is decoded into the back buffer,
which still holds frame N−2. Ops refer to that content (SKIP is free), to the front
buffer, which holds frame N−1 (PREV/MOVE), and to the part of frame N already decoded
(SELF). The encoder simulates both buffers exactly, so referencing N−2 costs nothing.

**The master clock is the vertical blank.** The raster interrupt (line 254) adds the
display's exact cycles per frame to a clock and flips when the next frame is due. If
that frame is not decoded yet, the clock stops and the audio DMA frequency is set to 0;
both resume together. The encoder picks an audio rate whose DMA register value gives a
rate within 1 ppm of a whole number of Hz (22050 is requested, 22018 is used) and
resamples to it.

**The sound follows the picture.** The display's real frame period can differ from the
nominal one, so at every vertical blank where the clock moves, the player also advances
the position the sound should have reached (bytes per frame worked out once with the
hardware multiplier, in 16.16 fixed point), reads audio channel 0's real position and
sets the sound rate to nominal − error / 8, at most 0.8% off: a time constant of about
2 s and a steady error of about 100 bytes (3 ms). A start-up calibration (timing a
silent fast channel over 128 frames) was tried first; it overcorrected on the R6,
because a fast channel loses samples under load. 30 and 60 fps are encoded at 29.97/59.94 and the player
switches the display to NTSC. 25 and 50 fps are encoded for PAL.

**Lossy step separate from the codec.** The quantiser (per-scene k-means palette,
ordered dither, temporal stabilisation) is the only lossy part. Stabilisation keeps an
8×8 tile or a pixel from the previous frame when that costs little colour error: for a
tile, when the mean extra error is small *and* no pixel in it is far off
(`--stabilise-max`; without that cap a small object moving across a still tile was left
behind, which showed as ghosting on the R6). Kept
bytes are almost free to decode (SKIP/PREV), so this is the rate-control knob: if a
frame would overflow the playback model's buffer at the chosen SD rate, the encoder
re-quantises it with stronger stabilisation. Whatever indexed frames come out, the
codec reproduces them exactly, and the encoder proves it by decoding its own output.

## File format (versions 1 to 3)

Files have the extension `.JGL`. Sector 0 is the header (all little-endian); the chunk
stream starts at byte 512.

| offset | size | field |
|---|---|---|
| `$00` | 4 | `"JUGL"` |
| `$04` | 1 | version: 3 with the codebook codec, else 2 when the sound is ADPCM, else 1; each file gets the lowest version that covers it, so older players read what they can |
| `$05` | 1 | flags: 1 audio, 2 stereo, 4 16-bit audio, 8 SID, `$10` checksums, `$20` NTSC display, `$40` PAL display, `$80` ADPCM sound (with 4: played as 16-bit) |
| `$06` | 2+2 | frame rate numerator / denominator |
| `$0A` | 4 | frame count |
| `$0E` | 4 | audio rate (Hz, informational) |
| `$12` | 4 | audio DMA frequency register value (24 bit) |
| `$16` | 1 | audio lead, in frames |
| `$17` | 4 | stream length in bytes |
| `$1B` | 4 | preroll: bytes the player reads before the first frame |
| `$1F` | 2 | largest chunk body |
| `$21` | 2+2+2+1+1+2 | SID load, init, play address, song, speed (0 = 50 Hz, 1 = 60 Hz), length |
| `$2B` | 24 | title |
| `$43` | 4+2+2 | one frame = `q + r/n` CPU cycles |
| `$4B` | 1 | picture codec: 0 lossless, 1 codebook (version 3) |

A chunk is a type byte, a 2-byte body length (at most 8,192) and the body:

| type | body |
|---|---|
| `$01` video | ops, ended by EXT END; a frame's cursor continues across its video chunks |
| `$02` audio | samples (stereo: all left, then all right) for the frame `lead` frames ahead; with ADPCM, whole blocks (below) |
| `$03` palette | 768 bytes: red, green, blue register values; shown with the next frame |
| `$04` frame | end of frame; with checksums, two 32-bit sums of the frame buffer |
| `$05` SID | tune data, copied to the load address in order |
| `$06` codebook | codebook codec: a codebook update (below) |
| `$07` units | codebook codec: runs of 8×4 units, at most 1 KB (below) |
| `$FF` end | |

Op header byte `OOOLLLLL`: L = 1–29 is the length, L = 30 means 30 + the next byte,
and L = 31 means a 16-bit length follows. The cursor `p` starts at 0 for each frame.

### ADPCM sound (version 2)

Block ADPCM: 8 samples in 5 bytes, 5 bits a sample (`rust/jgl/src/adpcm.rs` is the
reference). Byte 0 holds the shift (bits 7–4) and the predictor (bits 2–0); bytes 1–4
hold eight 4-bit codes, high nybble first. A sample is

    predict(p, s1, s2) + ((code − 8) << shift)

with s1, s2 the channel's two previous samples, all in 16 bits with wrap-around, so the
encoder sees the player's output bit for bit. With d = s1 − s2 and arithmetic shifts,
the predictors are 0: 0, 1: s1, 2: s1 + d, 3: s1 + d/2, 4: s1 + d/4, 5: s1 + d/2 + d/4,
6: s1 − s1/8, 7: s1 + d/2 − s2/8. Each channel's state starts at zero and carries
across blocks and chunks. A frame's sound starts at its first sample rounded down to a
multiple of 8, so every chunk holds whole blocks. The encoder tries every predictor
and shift greedily, then searches the best three properly with a beam of 8 code paths
and keeps the one with the least squared error, weighed by how long the player takes
to decode the predictor (from 52 cycles a sample for predictor 0 to 162 for
predictor 7): a block's error counts 1 + 2 × cycles / 1000 times, so a cheaper
predictor wins where it is nearly as good.

Measured on 45 s of a 1987 pop song at 22,018 Hz (segmental SNR, the mean over 512-sample
slices, so quiet passages count as much as loud ones): 32.2 dB for 13.8 KB/s mono (32.6 dB
without the weighing, at 16% more decoding time), against 32.3 dB for dithered 8-bit PCM
(22 KB/s) and 25.5 dB for standard IMA ADPCM (11 KB/s).
On a 20 s stereo clip the sound took 27.5 KB/s instead of 88. The encoder runs at about
100× real time per channel.

| op | args | effect | measured cost (cycles) |
|---|---|---|---|
| 0 SKIP | | `p += n` | 125 |
| 1 LIT | n bytes | `back[p..] = data` (DMA from the ring) | 575 + 2n |
| 2 FILL | value | `back[p..] = value` | 295 + n |
| 3 PREV | | `back[p..] = front[p..]` | 295 + 2n |
| 4 MOVE | d (s16) | `back[p..] = front[p+d..]` | 354 + 2n |
| 5 MASK | t, n bytes | like LIT, but bytes equal to t are not written (DMA transparency) | 597 + 2n |
| 6 SELF | d (u16) | `back[p..] = back[p−d..]`, n ≤ d | 354 + 2n |
| 7 EXT | L = 0 | end of the ops in this chunk | |

Ops longer than 1 KB run as 1 KB DMA pieces with the SD controller serviced in between,
each further piece costing about 120 cycles. An SD sector costs about 1,600–2,000 cycles.

### Cinema: the codebook codec (version 3)

A second, lossy picture codec (called Cinema in the app and `--codec cinema`) for when the card is too slow for the lossless one or
a video should be small, in the spirit of Cinepak and the CD-ROM video codecs of the
early 1990s (Origin's Wing Commander III codec, which prompted it, turned out to be
a close cousin of the lossless codec: its low data rate came from footage shot for it).
`rust/jgl/src/cbook.rs` is the reference; it needs its own player build (`CODEBOOK=1`).

* **Units.** The frame is 2000 units of 8×4 pixels. In the FCM layout unit u (column ×
  50 + row) is the 32 bytes at u × 32, so runs of units are contiguous memory. A unit is
  skipped (the back buffer already holds it), copied from the front buffer, or coded as
  two 4×4 halves:
  *detailed*, four 2×2 patterns from codebook D (4 index bytes);
  *smooth*, one 2×2 pattern from codebook S with each pixel doubled (1 byte);
  *raw*, 16 palette indices.
* **Codebooks.** D and S hold 256 patterns of 4 palette indices each. The encoder
  retrains both every frame (k-means in RGB on the units it is likely to code, starting
  from the last frame's) and sends an entry only when the better match saves more than
  its 4 bytes cost; a scene's first frame sends both whole.
* **Choices.** Every unit and half takes whatever costs least in squared RGB error +
  λ × bytes (`--coarseness`, 100 by default; the app's *Coarseness*). Rate control
  doubles λ (up to 16×) where the card or the CPU cannot keep up.
* **Chunks.** `$06`: the book (0 = D, 1 = S), then 32 groups of a mask byte and 4 bytes
  per set bit. `$07`: runs `TTnnnnnn` of n + 1 units: T = 0 skip, 1 copy, 2 coded (per
  unit a mode byte, left half in bits 1–0 and right in 3–2: 0 detailed, 1 smooth, 2 raw;
  then the left half's data, then the right's), 3 = end of chunk. The unit cursor
  continues across a frame's units chunks.

On the first 20 s of the 1987 music video at 16.67 fps (`juggle65 quality`, against the
source):

| codec | video | PSNR | blockiness |
|---|---|---|---|
| lossless | 491 KB/s | 36.1 dB | 1.03 |
| lossless, squeezed to fit a 0.30 MB/s card | 342 KB/s | 30.3 dB (vs the denoised source) | 1.13 |
| codebook, λ 40 | 331 KB/s | 37.9 dB | 1.15 |
| codebook, λ 100 (default) | 210 KB/s | 36.7 dB | 1.19 |
| codebook, λ 300 | 116 KB/s | 35.1 dB | 1.26 |

The codebook picture is softer and shows faint 2×2 and 4×4 steps (the blockiness above
1), with no dither pattern; the lossless one squeezed to the same rate freezes whole
tiles instead, so moving things smear and lag. At λ 100 the units were 41% skipped and
10% copied; coded halves 45% detailed, 36% smooth, 19% raw.

## Encoder

`jgl/encoder.py`. FFmpeg decodes, converts the frame rate and scales (`fit`, `fill`,
`stretch`). A first pass finds scene cuts from coarse histograms and builds a k-means
palette per scene (weighted RGB, sorted by luma, red reduced to 7 bits). The second pass
quantises with a 64³ lookup table and 4×4 Bayer dither, then stabilises against the
previous frame. The frame coder (`jgl/codec.py`) computes, with numpy, the run length
of every op kind at every position: SKIP, PREV, FILL, the best 3 MOVE offsets from a
search over vertical and 8-pixel horizontal shifts, and the best 3 SELF offsets. A
greedy parse then picks the op with the best saving in `bytes + λ·cycles`. Literal runs
broken by short skips are merged into MASK ops where that is cheaper, and λ is raised
until the frame fits its decode budget; that budget includes the pump's cost for the
frame's bytes (`CYC_ATTIC`, 20.5 cycles a byte). Rate control uses a leaky bucket of the
whole buffer (ring and attic, 7.1 MB) at the chosen SD rate, starting at the preroll
amount (`--preroll`, 3 s of card data by default). Counting bytes is not enough: with
megabytes waiting in the attic a run of 23 KB frames at 50 fps still stalled on the R6,
because every byte then costs 16.5 cycles of pump on top of decoding. So each candidate
frame is also run through the playback model (`sim.Model`, fed one chunk at a time): it
must be ready at least 10% of a frame early and leave 32 KB in the chip ring, or the
next stabilisation level is tried. `jgl/sim.py` then replays the whole stream against
the player's timing (ring and attic, SD rate, decode cost per chunk, the pump's limits,
vblank-aligned flips), picks the shortest preroll without a stall for the header, and
reports any stalls that remain and the lowest SD rate that plays without one. More
preroll is not always better (the attic stays in use longer), so that search scans
upwards and tries the preroll rate control planned for before anything longer. Finally `jgl/refdec.py`, which
implements the player's exact semantics, decodes the file and every frame is compared
with the quantiser's output.

## Player

`player/juggle65.asm`, about 3,000 lines of ACME, 5 KB of code.

* **Startup, while BASIC is still intact.** Hyppo `setname`/`findfile`/`openfile`/`readfile`
  read sector 0 of the file and the header; `$D681` gives its absolute sector. The player
  reads the MBR and each FAT32 boot sector itself to find the partition and cluster, then
  follows the FAT chain to build up to 255 extents. Errors print a message and return to
  BASIC.
* **Takeover.** First the player notes BASIC's machine state (stack pointer, CPU port,
  VIC registers, DMA and audio settings, CIA control registers, and which interrupts
  the KERNAL uses: the raster line where its interrupt flag comes up, and which CIA
  sources fire with IR set) and copies everything playback will overwrite to attic RAM
  (`$80C0000-$80FC7FF`): the ROM in banks 2–3, bank 1 up to `$1DFFF`, 2 KB of colour
  RAM, bank 0 outside the player (`$0000-$1FFF`, `$6000-$FFFF`, where a SID tune may
  load), and palette banks 0–1 (to `$4300`). Then: no MAP, `$01 = $35`, `$D030 = $04`,
  banks 2–3 write-enabled, own IRQ/NMI vectors. The display is set to FCM 40×25 with
  16-bit characters, two screen maps in bank 1 and colour RAM `$00,$FF`, and to PAL or
  NTSC as the stream asks; CRT emulation (`$D054` bit 5) and smoothing (bit 3) are kept
  as the user set them. Audio DMA channels 0 and 2 get their rings (24 KB each) in
  bank 1. A Hyppo trap may move the DMA list address registers, so they are set again
  after each one.
* **Keys.** Space toggles a pause: the vblank interrupt stops the clock and flips, the
  PCM sound frequency goes to 0 (as in a stall, so the sound sync sees nothing
  missing), a SID tune's play calls stop and its volume goes to 0 (back to 15 on
  resume; a tune that sets its filters only now and then has them off until it next
  does). Any other key, or an error, returns to BASIC.
* **Back to BASIC.** Sound and interrupts off, the saved memory copied back, ROM
  write protection on again (writing `$D641`, Hyppo's memory trap, with A = 0), DMA, audio and VIC registers
  restored (VIC-II/III ones with hot registers on, then the VIC-IV layout exactly), and
  last bank 0's low 8 KB, which holds the stack, with no stack use until the stack
  pointer is BASIC's again. The player then returns from BASIC's `SYS` call, whose RAM
  trampoline (`$039D` in ROM 920413) restores BASIC's memory map. Before that the
  player sets the map the KERNAL gave the call (it keeps it at `$011C`; used only when
  the trampoline's code is recognised) and returns just after the KERNAL's raster
  interrupt line, so no interrupt arrives before BASIC's map is back. An error message
  is printed through the KERNAL. Checked in Xemu: ROM, bank 1, colour RAM and bank 0
  above `$6000` identical afterwards, `RUN` plays again, `DIR` works, the cursor
  blinks.
* **Streaming.** A sector read is issued and decoding continues. Whenever the decoder
  polls (each op, each 1 KB DMA piece, every wait loop) and the controller is idle, one
  DMA job copies the finished sector out and the next read is issued at once. The sector
  goes straight into the ring when the attic buffer is empty and the ring has room,
  otherwise to the attic (`$8100000-$87FFFFF`, 7 MB, used as a ring at the stream offset
  modulo 7 MB). Chunks are decoded only once wholly in the ring and released when done.
* **The pump** copies the attic's oldest data back into the ring by DMA. Attic reads cost
  about 16.5 cycles a byte, so it runs where the time is free: in the wait loops (for the
  next vblank or for data) whenever the ring has room, in 1 KB steps; while a sector read
  is in flight only in 512-byte steps within 4 raster lines of the read being issued, so
  a finished sector never waits long for its copy; and during decoding only when the ring
  is less than half full. Everything is 512-byte aligned, so attic addresses are a 64 KB
  block index plus the offset's bits 8–15.
* **Preroll.** Before the first frame the player reads the header's preroll byte count
  (or until the file is read), then pumps until the ring is full.
* **Frame handling.** The VIDEO, PALETTE and FRAME chunks of frame N wait until frame N−1
  is on screen (the back buffer is then free). FRAME marks the frame ready and the raster
  interrupt flips the screen map and the palette bank. Audio chunks are written ahead
  without waiting.
* **ADPCM.** Each audio chunk is decoded a channel at a time in pieces of up to 16
  blocks: one DMA job stages the compressed piece in `$5D00`, the CPU decodes it into
  256 bytes at `$5C00`, and one or two DMA jobs copy those into the ring. The decoder
  (`$4900-$4EFF`) has a loop per predictor, two samples per code byte, with the newer
  sample alternating between two base-page words so nothing is copied; the step comes
  from two 256-byte tables indexed by shift × 16 + code (`$5A00`, `$5B00`). On the
  45GS02 a memory access costs 3–6 cycles and a register one 1, so the predictors are
  written to keep intermediate bytes in A and X. A predictor costs 52–162 cycles a
  sample; with the encoder's weighing the music video averages 90 in Xemu with R6
  timing (110 without it, 112 on an R6), plus about 12 for the DMA work: about 5.5% of
  the CPU for 22 kHz mono, 11% for stereo, 22% for 44 kHz stereo. The encoder's timing
  model charges each block what its predictor costs.
* **Codebook builds** (`CODEBOOK=1`, PLAYERCB/VERIFYCB/BENCHCB.PRG) replace the op
  decoder with the codebook decoder; streaming, sound, sync, keys and the return to BASIC
  are shared. A units chunk is staged by DMA in `$A800` (1 KB); the CPU builds coded units
  in a 256-byte buffer at `$AC00` (a 4-byte pattern is 4 loads and 4 stores) and one DMA
  job per 8 units, or per run end, copies them into the back buffer; a copy run is one
  DMA job from the front buffer. Codebook chunks are read byte by byte into 8 page-wide
  tables at `$A000-$A7FF` (byte k of entry e at base + k × 256 + e). The SD reader is
  polled between runs and after each copy (it uses Y, which holds the buffer offset while
  units are built). Xemu: 16.7 ms a frame on average and 28.7 ms at most at λ 100
  (16.67 fps: 60 ms a frame), within 7% of the encoder's model. A SID tune may not use
  `$A000-$AFFF` with this player; the encoder checks.
* **SID.** CIA 1 timer A calls the tune's play routine at 50 or 60 Hz. The tune runs with
  base page `$00` and the player with `$5F00`, so the tune's zero page is its own. A tune
  must fit in `$0400-$1FFF`, `$6000-$CFFF` or `$E000-$FFF9` (the encoder checks).
* **Builds.** `VERIFY` checks every frame's checksum. `BENCH` writes a 16-byte record per
  frame to attic RAM. `THROTTLE` emulates a card of a given speed in Xemu. `SDBENCH`
  only streams the file and prints the speed.
* **The menu** (`player/menu.asm`, `JUGGLE65.PRG` on `JUGGLE65.D81`). One program for
  every video: the Lossless player at `$2001-$5EFF`, the menu and its logo at
  `$6000-$7FFF`, the Cinema player stored at `$8000-$BEFF`, 40.7 KB in all. Both players are `UNIVERSAL=1` builds:
  the BASIC line is `SYS $6000`, the KERNAL's SYS trampoline is looked for one return
  address further up the stack (the menu calls the player with JSR from the top of its
  own stack), errors are left in `$5F5E` for the menu to show instead of being printed,
  and the end of the video either loops or returns, by a byte the menu writes after the
  file name (`uloop`). Other builds are byte-identical to before. At its first start the
  menu copies both players and a 16-bit sum of each to attic RAM (`$8002001`,
  `$8012001`; mark `J65M` at `$8020000`), so its memory from `$8000` can then hold the
  directory (224 entries of 64 bytes) and work areas. To play, it copies the
  right player to `$2001` (by the header: version 3 with codec 1 is Cinema), checks its
  sum, writes the name and loop byte and calls `$2020`. The player saves bank 0 above
  `$6000` at its takeover and puts it back, so the menu and its lists survive playback,
  SID tunes included. The menu runs under BASIC's SYS map (RAM to `$BFFF`, KERNAL at
  `$E000`), prints through the KERNAL (40 or 80 columns; the C65 `SCREEN` call returns
  the last column and row, not counts), reads keys with GETIN and uses no zero page.
  Hyppo DOS: `opendir`/`readdir`/`closedir` list a folder (the entry is copied to a page
  that must be `$00-$7E`; `$7F` is refused), `setname`/`findfile`/`chdir` change folder,
  `openfile`/`readfile` read a header. At the start it walks up with `..`, finding each
  folder's name in its parent by first cluster, to show the full path, and comes back
  down by name. Hyppo traps and its DMA jobs leave BASIC's DMA list address as it was.
  The hardware multiplier's output follows its inputs at once: copy it before writing
  them again.
  Its look: while it is on the screen it sets palette entries 3, 8, 10, 11, 12 and 15
  of the text palette bank (deep blue background and border in entries `$3E`/`$3F`, a
  gold selection bar, which is reversed text in colour 8) and shows the app's logo,
  64 × 64, as four 16-colour sprites (4-7, 16 pixels wide with 8 bytes a row,
  extended height 64, 16-bit sprite pointers; sprite n takes its colours from palette
  entries n × 16 to n × 16 + 15 and leaves pixel value 0 transparent, so each 16-pixel
  strip has 15 colours of its own). `tools/menu_logo.py` makes `player/menu_logo.bin`
  from the app icon (k-means per strip, a little more saturation). The list rows
  beside the logo end at three quarters of the width. Entries `0-$7F` and the VIC
  registers it changes are saved first and put back when it quits. The player keeps
  the palette through a video, but its return through the VIC-II hot registers resets
  the sprite pointer address, so the menu sets its sprites again afterwards. The
  pointer table is 16-byte aligned (Xemu, at least, ignores the low 4 bits).
  **V** switches the screen between PAL and NTSC from the menu, with the values the
  freezer's video switch uses (PAL: `$D06F`=0, `$D072`=0, borders `$D048`=`$68`,
  `$D04A`=`$F8`, text `$D04E`=`$68`; NTSC: `$D06F`=`$87`, `$D072`=`$18`, `$2A`,
  `$B9`, `$2A`; CIA time of day at 50 or 60 Hz), keeping `$D058` (writing `$D06F`
  resets it). The monitor catches up while the list is on the screen; the player
  then finds the machine in the video's standard and does not switch, so picture and
  sound start together. The player puts back the standard it found, so the menu's
  choice holds between videos; quitting restores BASIC's. Hyppo's transfer page is
  `$5F00`, the player's base page (free while the menu runs; Hyppo takes only pages
  `$00-$7E`, and the menu reads the player's error code there before it next uses
  the page).

## Verification (Xemu, xemu-mcp build with R6-accurate CPU and DMA timing)

| test | result |
|---|---|
| encoder self-check (all streams) | every frame identical after decoding the file |
| codec unit tests | random noise, sparse changes, motion, fills, extreme λ: round-trip exact |
| checksums on the MEGA65 side | 3085/3085 frames (50 fps clip), 899/899 (60 fps), 250/250 (25 fps): 0 mismatches |
| screen output | screenshots at 5 points, including a palette switch: identical to the reference, pixel for pixel |
| fragmented file | 121 extents: all frames exact |
| audio rings | bytes written equal the stream's audio, mono 16-bit and stereo 8-bit, across wraps |
| codebook codec | verify build: 333/333 frame checksums (20 s, 16.67 fps, λ 100, ADPCM sound); 3 screenshots identical to the reference decoder pixel for pixel; bench build: no stalls |
| ADPCM sound | snapshots of both rings (12,288 samples each, mid-stream and at the end) equal the Rust decoder's output: 16.67 fps stereo and 25 fps mono; all checksums pass. Bench build: 0 stalls for 22 kHz stereo at 16.67 fps and mono at 25 fps; 3 stalled vblanks in 375 frames for 44 kHz stereo at 25 fps |
| SID | play routine called exactly 100 times in 100 PAL frames |
| real user path | MOUNT the D81, DLOAD, RUN: finds the video next to the image and plays |
| missing file | prints "JUGGLE65: VIDEO FILE NOT FOUND IN THIS DIRECTORY", back to BASIC |
| menu disk (`tools/xemu_menu.py`) | started by CHDIR, MOUNT, DLOAD, RUN from a sub-folder: full path found; folders up and down, long names, `._` and other files hidden; Lossless, Cinema and SID videos play and return at the end or on a key; loop on restarts; a file cut short shows the player's error, a non-video is refused; V switches PAL/NTSC, a PAL video played from NTSC leaves the screen NTSC, Q restores BASIC's standard; Q to BASIC, RUN again, 40 columns, DIR afterwards: 28 checks |

## Benchmarks

The test material is a 62-second capture of a 3D demo (720×480, 57 fps, stereo AAC),
encoded with default settings.

| stream | lossless ratio (video) | average rate | SD rate needed (model) |
|---|---|---|---|
| 25 fps, 10 s, 16-bit mono audio | 10.8 : 1 | 193 KB/s | 0.34 MB/s |
| 50 fps, 62 s | 4.9 : 1 | 695 KB/s | 1.36 MB/s |
| 59.94 fps, 15 s | 4.3 : 1 | 945 KB/s | 1.22 MB/s |

**Decoding** (time from the back buffer becoming free to the frame being ready;
2 CIA reads a frame):

| stream | mean | 99th percentile | worst | frame time |
|---|---|---|---|---|
| 25 fps | 5.2 ms | — | 13.9 ms | 40 ms |
| 50 fps | 4.7 ms | 6.7 ms | 8.9 ms | 20 ms |
| 59.94 fps | 5.3 ms | — | 7.0 ms | 16.7 ms |

**SD transfer** (`SDBENCH` build, the whole 42.9 MB file):

| card | result |
|---|---|
| Xemu's instant card (the player's own cost) | 10.2 MB/s: about 2,000 CPU cycles a sector |
| emulated 2.0 MB/s card | 1.80 MB/s: the controller waits while each sector is copied out |

**Playback** (frames shown / vblanks on which a due frame was not ready):

| stream | instant SD | 2.0 MB/s card | 1.5 MB/s card |
|---|---|---|---|
| 50 fps, 62 s | 3085 / 0 | 3085 / 0 | 3085 / 5 |
| 59.94 fps, 15 s | | 899 / 0 | |
| 25 fps, 10 s | 250 / 0 | 250 / 0 | |

## On a MEGA65 R6

Run with `tools/hw_run.py` (the MegaGus 1.2 core, a standard SDHC card, clips in the
card's `JUGGLE65` folder).

* Every frame's checksum matched at 25, 50 and 59.94 fps and with a SID tune; the NTSC
  switch works; decode times are within about 5% of Xemu's.
* **The card reads 0.742 MB/s** (`SDBENCH`): single-sector reads (CMD17) over SPI at
  about 20 MHz, the only kind the current core does. During playback it delivered
  0.77 MB/s in light stretches and 0.695 MB/s in heavy ones, where finished sectors
  wait for a decode or pump step to end.
* **DMA costs measured on the machine** (CIA ticks around 64 KB copies): attic → chip
  16.5 cycles a byte, chip → attic 10.0, SD buffer → attic 3,100 cycles a sector,
  SD buffer → chip 1,570. The model's `CYC_ATTIC` (20.5) is 16.5 plus the difference.
* **The 62 s 50 fps clip**, 3,085 frames over 3,318 vblanks or more:

| player | stalled vblanks |
|---|---|
| chip ring only (128 KB) | 483 (model: 475) |
| attic buffer, pump in 512-byte steps in the first 4 lines of a read | 91, all while 3–5 MB waited in the attic |
| pump in 256-byte steps through the first 6 lines | 28 (model: 20) |
| same player, clip re-encoded with per-frame model checks for 0.66 MB/s | 6 |
| decoder polls kept cheap (same clip) | 3, while the ring ran dry in one heavy stretch |
| re-encoded with the model's pump factor fitted to that run (1.6) | **0** (also through a full pass of the normal player) |

  The second row is why the pump now works in 256-byte steps through the first 6 of
  the ~9 raster lines a read takes, and why rate control runs the model per frame.
  The 15 s 59.94 fps clip, encoded the same way, stalled on 7 of 929 vblanks: frames that
  took 16.8–17.3 ms, where the model said 13–15.6. The attic version had made every
  decoder poll during a read work out the ring level and the lines since the read
  started (about 150 cycles, against 575 for a typical op), so now that is decided once
  per read. With that, the 60 fps clip played with no stall (worst frame 14.6 ms), and
  the 50 fps clip's last 3 stalls fit a pump that moves 1.6 bytes per card byte while a
  read is in flight rather than 2, so the model now uses 1.6 (`KW`, `KD`). Encoding with
  it costs no measurable rate (646 KB/s either way), and that encode played with no stall,
  no frame waiting for data and the slowest frame at 16.7 ms of its 20.
* **At this card speed 25 fps looks better than 50.** The same 62 s clip at 25 fps needs
  no rate control at 0.66 MB/s (it would play from 0.54), so the stabilisation default
  could go down from 6 / max 3 to 4 / max 2 (no kept pixel more than 8 colour units off;
  596 instead of 502 KB/s). It played with no stall and shows far fewer artefacts than
  the 50 fps version, whose fast rotations ran at 2–4× stabilisation (kept tiles up to
  72 units off, seen as blocks). On an NTSC machine a 25 fps stream switches the display
  to 50 Hz while it plays; 30 fps (561 KB/s) is the choice for a display that only takes
  60 Hz.
* **An R6's PAL display runs 0.16% fast**: 624 lines a frame, not 625. Counting
  frames as 810,000 cycles, the picture ran ahead of the sound until, after about 56 s
  of a 16.67 fps clip, the 24 KB sound ring was lapped and the sound broke up. Logging
  the audio DMA position against the player's write position every 0.7 s through 85 s of
  that clip (`hw_run.py --audio-watch`):

| player | sound gap (bytes written − played) |
|---|---|
| frames counted as nominal | grows 68 bytes/s (16,232–23,562): laps the ring in about a minute |
| start-up calibration of the sound rate | shrinks 175 bytes/s (256–24,470): overcorrected |
| sound follows the picture (closed loop) | **+0.6 bytes/s (14,954–17,968): flat** |

  The loop settled on a rate register of 9135.6 for a nominal 9121 within 5 s and held
  it: a ratio of 1.0016007, within 2 ppm of 625 / 624. The sound plays 3 cents sharp.
* **An R6's NTSC display draws 526 lines a frame, not 525** (59.826 Hz): on a 90 s
  29.97 fps 16-bit stereo clip the sound loop settled at 9103.6 for a nominal 9121, a
  ratio of 0.998097 = 525/526 (3 cents flat). No stalls, the gap steady at the 8-frame
  lead (11–13 KB), and the two channels' play positions moved apart by about 7 bytes in
  90 s, so steering channel 0 alone keeps channel 2 too.
* **The full 3:32 clip twice through** (16.67 fps, 7.3 minutes, the 32-bit cycle clock
  wrapping every 106 s): no stalls, the sound gap flat in each pass (−0.08 and
  +0.59 bytes/s); at the loop restart the rate starts again from nominal and is back at
  9135–9136 within 4 s.
* **Forced stalls** (the same clip with the card held to 0.40 MB/s by the `THROTTLE`
  build: 30% of all vblanks stalled): the sound rate read 9134–9136 whenever the sound
  ran, as without stalls, and never moved towards its ±0.8% limit. A stall stops the
  clock and the sound together, so the loop sees no error from it.
* **Back to BASIC on the R6**: after each of these runs a key returned to `READY.`, the
  player had recognised the ROM's `SYS` trampoline, the 128 KB of ROM read back
  identical, and `$D054` (with CRT emulation on, `$60`) and `$D06F` (`$87`: the machine
  starts in NTSC) were as before.
* **NTSC on an R6 has no raster lines 0–7**: the VIC-II counter runs from about 8 to 262.
  A wait for line 0 hangs (the bench build's DMA probe did); the player waits for line
  100 instead.
* **ADPCM sound** (60 s of the music video, 16.67 fps, 22 kHz stereo ADPCM before the
  encoder weighed decoding time, PAL, card root; 75 s watched, through one loop
  restart): no stalls; the decoder took 112 cycles
  a sample (Xemu: 110) and the DMA work 1,491 cycles a piece (Xemu: 1,482), so 125
  cycles a sample in all. The sound sync behaved as with PCM: rate 9134–9136, left and
  right locked. By ear it sounded right.
* **Codebook codec** (the same 60 s at 16.67 fps, λ 100, 22 kHz stereo ADPCM: 289 KB/s,
  17 MB instead of 33; bench build, card root): all 1000 frames, no stalls; decoding took
  19.4 ms a frame on average and 31.3 ms at most (the encoder's model: 18.6 and 30.3),
  none over the 40 ms a 25 fps frame has; sound rate 9134–9136, left and right locked.
  On the screen it looked right.

## Xemu notes (found while measuring)

* Xemu's own SD reads are instant, so card speeds have to be emulated (`THROTTLE`).
* Audio DMA in Xemu advances from the host's audio callback, not in emulated time. This
  is one reason the vertical blank, not the audio position, is the master clock.
* **Polling CIA 2's timer in a tight loop misbehaves in this Xemu build**: the program
  slows down and the timer loses time. Two reads a frame are exact. The bench build
  therefore reads it twice a frame and uses the raster counter for nothing.
* The VIC-II raster counter (`$D012`) does not advance uniformly through the vertical
  blank in Xemu, so it is no stopwatch either.
* Xemu applies the `$D030` palette-ROM rule only to bank 0; the core applies it to every
  bank.
* Several Xemu instances starting at once collide on the shared
  `mega65-template.cfg` (an error dialog); the harness runs one at a time.

## Limits, and what to check on a real MEGA65

* The menu disk ran on an R6 (MegaGus 1.2 core, ROM 920413, NTSC, long file names on):
  the card's root listed with folders and long names, the logo, the info line with a
  PAL video's standard in coral on the NTSC screen, V switching the screen, and several
  videos played one after another. The 8.3 listing (long names off) is untested.

* Card speed: streams are encoded for 0.66 MB/s by default (`--sd-rate`), a little under
  the 0.69–0.77 MB/s an R6 delivers during playback with the current core. Run the `SDBENCH` build to measure a card; a
  core with faster SD access would let `--sd-rate` go up.
* PAL/NTSC switching through `$D06F`, and the timing on non-standard cores (for
  example a 720p HDMI build).
* Sound is checked as data in Xemu (ring contents, register set-up) and for drift on
  an R6 in PAL mode (85 s, see *On a MEGA65 R6*); NTSC timing on an R6 is not measured
  yet, but the sound loop does not depend on it. Mono PCM uses channel 0 sent to both sides. A mono SID tune writes only the left SID
  pair.
* ADPCM sound is checked bit for bit in Xemu, and timed and heard on an R6 (*On a MEGA65 R6*).
* The codebook codec is checked in Xemu (every frame, screenshots) and played on an R6
  (60 s, no stalls); its verify build has not been run on an R6.
* PSID only (no RSID or tunes that install their own interrupt), and illegal NMOS
  opcodes will not run on the 45GS02.
* The return to BASIC is checked in Xemu (ROM 920413) and on an R6. Another ROM version's `SYS`
  trampoline is not recognised; the player then returns without restoring the KERNAL's
  map itself (safe, by the timing above) but prints no error message after the
  takeover.
* Full-screen motion that is not vertical or 8-pixel horizontal costs literal bytes.
  A column-copy op (DMA skip rate 8) could handle any horizontal shift. The format keeps
  room for it in the EXT op.
