"""Juggle65 container and bitstream definitions, shared by the encoder, the
reference decoder and (by hand, see player/juggle65.asm) the MEGA65 player.

File layout
-----------
  sector 0 (512 bytes)  header, see HEADER_FMT
  from byte 512         the chunk stream

The player reads the file with raw SD sector reads into a 128 KB ring in
chip RAM ($20000-$3FFFF).  Stream offset s (file offset s+512) lands at ring
address RING_BASE + (s mod RING_SIZE).  When the ring is full, sectors wait in
a 7 MB buffer in attic RAM (ATTIC_BASE + s mod ATTIC_SIZE) and move into the
ring as it frees up.  The header's preroll is how many stream bytes the player
reads before the first frame.

Chunk = type (1 byte) + body length (2 bytes LE) + body.

Frame buffers are VIC-IV full-colour (FCM) 8x8 tiles laid out column-major:
byte offset of pixel (x, y) = (x>>3)*1600 + y*8 + (x&7).  An 8-pixel-wide
strip is 1600 contiguous bytes and every 8x8 tile is 64 contiguous bytes.
"""
import struct

import numpy as np

W, H = 320, 200
FB_SIZE = W * H                 # 64000
STRIP = 8 * H                   # 1600 bytes per 8-pixel column strip

# --- chip RAM layout used by the player (keep in sync with player/juggle65.asm)
RING_BASE = 0x20000
RING_SIZE = 0x20000             # 128 KB stream ring in banks 2-3
ATTIC_BASE = 0x8100000          # attic RAM stream buffer (bench records at $8000000)
ATTIC_SIZE = 0x700000           # 7 MB
BUFFER_SIZE = RING_SIZE + ATTIC_SIZE   # how far reading can run ahead of decoding
FB_A = 0x40000
FB_B = 0x50000
AUDIO_RING_BYTES = 0x6000       # per channel, 24 KB (bank 1)
CHUNK_MAX = 8192                # max chunk body
SECTOR = 512

# --- chunk types
CH_VIDEO = 0x01
CH_AUDIO = 0x02
CH_PALETTE = 0x03
CH_FRAME = 0x04
CH_SID = 0x05
CH_CBOOK = 0x06                 # codebook codec (version 3, header byte $4B = 1):
CH_UNITS = 0x07                 # see rust/jgl/src/cbook.rs
CH_END = 0xFF

# --- video ops: header byte OOOLLLLL
OP_SKIP, OP_LIT, OP_FILL, OP_PREV, OP_MOVE, OP_MASK, OP_SELF, OP_EXT = range(8)
EXT_END = 0                     # end of the ops in this chunk
OP_NAMES = ["SKIP", "LIT", "FILL", "PREV", "MOVE", "MASK", "SELF", "EXT"]

# --- header flags
F_AUDIO = 0x01
F_STEREO = 0x02
F_AUDIO16 = 0x04
F_SID = 0x08
F_CHECKSUM = 0x10
F_NTSC = 0x20                   # player switches the display to NTSC (60 Hz)
F_PAL = 0x40                    # player switches the display to PAL (50 Hz)
F_ADPCM = 0x80                  # audio chunks hold block ADPCM (version 2; the Rust
                                # encoder writes it, see rust/jgl/src/adpcm.rs)

MAGIC = b"JUGL"
VERSION = 1                     # files with F_ADPCM are version 2
CPU_HZ = 40_500_000

# Header, little-endian, at these offsets (the player reads them directly):
#  $00 magic "JUGL"   $04 version     $05 flags      $06 fps_num   $08 fps_den
#  $0A frames (4)     $0E audio_rate  $12 audio_freq register (4)
#  $16 audio_lead     $17 stream_len  $1B preroll    $1F chunk_max (2)
#  $21 sid_load (2)   $23 sid_init    $25 sid_play   $27 sid_song  $28 sid_speed
#  $29 sid_len (2)    $2B title (24)
#  $43 clk_q (4)  $47 clk_r (2)  $49 clk_n (2): one frame = clk_q + clk_r/clk_n CPU cycles
HEADER_FMT = "<4sBBHHIIIBIIHHHHBBH24sIHH"
HEADER_SIZE = struct.calcsize(HEADER_FMT)


def len_hdr_size(n):
    return 1 if n <= 29 else (2 if n <= 285 else 3)


def op_header(op, n):
    """Header bytes for an op of length n (1..65535)."""
    assert 1 <= n <= 0xFFFF, n
    if n <= 29:
        return bytes([(op << 5) | n])
    if n <= 285:
        return bytes([(op << 5) | 30, n - 30])
    return bytes([(op << 5) | 31, n & 0xFF, n >> 8])


def to_linear(img):
    """(200, 320) uint8 image -> 64000-byte column-major FCM order."""
    return np.ascontiguousarray(img.reshape(H, 40, 8).transpose(1, 0, 2)).reshape(-1)


def from_linear(lin):
    return np.ascontiguousarray(lin.reshape(40, H, 8).transpose(1, 0, 2)).reshape(H, W)


def checksum(lin):
    """Fletcher-like 2x32-bit sum over the frame buffer as little-endian
    dwords; exactly what the player computes in verify builds."""
    d = np.frombuffer(np.ascontiguousarray(lin).tobytes(), dtype="<u4").astype(np.uint64)
    s1 = np.cumsum(d) & 0xFFFFFFFF
    s2 = int(np.sum(s1)) & 0xFFFFFFFF
    return int(s1[-1]), s2


def palette_regs(pal):
    """(256, 3) uint8 RGB -> 768 bytes of MEGA65 palette register values
    (red block, green block, blue block).  Registers hold the value with
    its nybbles swapped; bit 4 of red is a flag, so red has 7 bits."""
    def swap(v):
        return ((v & 0x0F) << 4) | (v >> 4)
    pal = np.asarray(pal, dtype=np.uint8)
    r = swap(pal[:, 0] & 0xFE) & 0xEF
    g = swap(pal[:, 1])
    b = swap(pal[:, 2])
    return bytes(r.astype(np.uint8)) + bytes(g.astype(np.uint8)) + bytes(b.astype(np.uint8))


def regs_to_palette(regs):
    regs = np.frombuffer(regs, dtype=np.uint8)
    def swap(v):
        return ((v & 0x0F) << 4) | (v >> 4)
    r = swap(regs[0:256] & 0xEF)
    g = swap(regs[256:512])
    b = swap(regs[512:768])
    return np.stack([r, g, b], axis=1).astype(np.uint8)


def mega65_colour(pal):
    """The colour the MEGA65 actually shows for an RGB palette entry."""
    pal = np.asarray(pal, dtype=np.uint8).copy()
    pal[:, 0] &= 0xFE
    return pal


def audio_freq_reg(rate):
    """Audio DMA frequency register: sample rate = reg * CPU_HZ / 2^24."""
    return int(round(rate * (1 << 24) / CPU_HZ))


def pick_audio_rate(target, max_ppm=1.0):
    """(rate, reg): a register value near target whose real rate is within
    max_ppm of a whole number of Hz, so audio resampled to that integer rate
    cannot drift audibly against the CPU-locked video clock (1 ppm = 3.6 ms
    an hour)."""
    f0 = audio_freq_reg(target)
    best = None
    for f in range(max(1, f0 - 2000), f0 + 2001):
        r = f * CPU_HZ / (1 << 24)
        ppm = abs(r - round(r)) / r * 1e6
        if ppm <= max_ppm and (best is None or abs(r - target) < best[0]):
            best = (abs(r - target), int(round(r)), f)
    if best is None:
        return int(round(f0 * CPU_HZ / (1 << 24))), f0
    return best[1], best[2]


def frame_clock(fps_num, fps_den):
    """One frame in CPU cycles as (q, r, n): q + r/n."""
    tot = CPU_HZ * fps_den
    return tot // fps_num, tot % fps_num, fps_num


def pack_header(**k):
    return struct.pack(
        HEADER_FMT, MAGIC, VERSION, k["flags"], k["fps_num"], k["fps_den"],
        k["frames"], k["audio_rate"], k["audio_freq"], k["audio_lead"],
        k["stream_len"], k["preroll"], k["chunk_max"], k["sid_load"],
        k["sid_init"], k["sid_play"], k["sid_song"], k["sid_speed"],
        k["sid_len"], k["title"].encode("ascii", "replace")[:24].ljust(24, b"\0"),
        k["clk_q"], k["clk_r"], k["clk_n"])


def unpack_header(b):
    f = struct.unpack(HEADER_FMT, b[:HEADER_SIZE])
    keys = ["magic", "version", "flags", "fps_num", "fps_den", "frames",
            "audio_rate", "audio_freq", "audio_lead", "stream_len", "preroll",
            "chunk_max", "sid_load", "sid_init", "sid_play", "sid_song",
            "sid_speed", "sid_len", "title", "clk_q", "clk_r", "clk_n"]
    h = dict(zip(keys, f))
    if h["magic"] != MAGIC:
        raise ValueError("not a Juggle65 file")
    h["title"] = h["title"].rstrip(b"\0").decode("ascii", "replace")
    return h


def frame_start_sample(n, rate, fps_num, fps_den):
    """First audio sample of video frame n (audio is the master clock)."""
    return (n * rate * fps_den) // fps_num
