"""PSID (.sid) files: header parsing and placement checks."""
import struct
from dataclasses import dataclass

# Bank-0 memory the player itself occupies (see player/juggle65.asm).  A tune
# must lie entirely in the free ranges.
FREE_RANGES = [(0x0400, 0x1FFF), (0x6000, 0xCFFF), (0xE000, 0xFFF9)]


@dataclass
class Sid:
    name: str
    author: str
    load: int
    init: int
    play: int
    songs: int
    start_song: int
    speed: int          # 0 = 50 Hz (VBI), 1 = 60 Hz (CIA)
    data: bytes

    @property
    def end(self):
        return self.load + len(self.data) - 1


def load(path, song=None):
    raw = open(path, "rb").read()
    magic = raw[:4]
    if magic == b"RSID":
        raise SystemExit(f"{path}: RSID tunes need a real C64 environment; only PSID is supported")
    if magic != b"PSID":
        raise SystemExit(f"{path}: not a PSID file")
    (ver, off, load_a, init, play, songs, start, speed) = struct.unpack(">HHHHHHHI", raw[4:22])
    name = raw[22:54].split(b"\0")[0].decode("latin-1")
    author = raw[54:86].split(b"\0")[0].decode("latin-1")
    data = raw[off:]
    if load_a == 0:
        load_a = data[0] | (data[1] << 8)
        data = data[2:]
    if init == 0:
        init = load_a
    if play == 0:
        raise SystemExit(f"{path}: the tune installs its own interrupt (play address 0); not supported")
    s = (song or start) - 1
    if not 0 <= s < songs:
        raise SystemExit(f"{path}: song {s + 1} out of range 1..{songs}")
    spd = (speed >> min(s, 31)) & 1
    sid = Sid(name, author, load_a, init, play, songs, s, spd, data)
    if not any(a <= sid.load and sid.end <= b for a, b in FREE_RANGES):
        rng = ", ".join(f"${a:04X}-${b:04X}" for a, b in FREE_RANGES)
        raise SystemExit(f"{path}: tune occupies ${sid.load:04X}-${sid.end:04X}; "
                         f"the player leaves {rng} free")
    return sid
