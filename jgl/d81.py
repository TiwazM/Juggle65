"""Minimal 1581/D81 image writer: a fresh disk holding a few PRG files.

On the MEGA65 the player is LOADed from a mounted D81, while the video
file itself sits on the SD card's FAT32 partition next to it.
"""
import os

TRACKS, SECTORS, SIZE = 80, 40, 256
DIR_TRACK = 40


def _off(t, s):
    return ((t - 1) * SECTORS + s) * SIZE


def petscii_name(name):
    n = os.path.splitext(os.path.basename(name))[0].upper()[:16]
    return n.encode("ascii", "replace").ljust(16, b"\xa0")


def make_d81(out, files, label="JUGGLE65", disk_id=b"65"):
    img = bytearray(TRACKS * SECTORS * SIZE)
    used = {(DIR_TRACK, s) for s in range(4)}
    free = [(t, s) for t in range(1, TRACKS + 1) if t != DIR_TRACK for s in range(SECTORS)]
    entries = []
    for path in files:
        data = open(path, "rb").read()
        chunks = [data[i:i + 254] for i in range(0, len(data), 254)] or [b""]
        secs = [free.pop(0) for _ in chunks]
        for k, (chunk, (t, s)) in enumerate(zip(chunks, secs)):
            o = _off(t, s)
            if k + 1 < len(secs):
                img[o], img[o + 1] = secs[k + 1]
            else:
                img[o], img[o + 1] = 0, len(chunk) + 1
            img[o + 2:o + 2 + len(chunk)] = chunk
            used.add((t, s))
        entries.append((petscii_name(path), secs[0], len(secs)))
    if len(entries) > 8:
        raise SystemExit("this writer puts at most 8 files on a disk")
    # header 40/0
    h = _off(DIR_TRACK, 0)
    img[h:h + 4] = bytes([DIR_TRACK, 3, 0x44, 0])
    img[h + 4:h + 20] = label.upper().encode("ascii")[:16].ljust(16, b"\xa0")
    img[h + 20:h + 22] = b"\xa0\xa0"
    img[h + 22:h + 24] = disk_id
    img[h + 24:h + 29] = b"\xa0" + b"3D" + b"\xa0\xa0"
    # BAM 40/1 (tracks 1-40) and 40/2 (tracks 41-80)
    for half, sec in ((0, 1), (1, 2)):
        b = _off(DIR_TRACK, sec)
        img[b:b + 2] = bytes([DIR_TRACK, 2]) if half == 0 else bytes([0, 0xFF])
        img[b + 2:b + 6] = bytes([0x44, 0xBB]) + disk_id
        img[b + 6], img[b + 7] = 0xC0, 0
        for i in range(40):
            t = half * 40 + i + 1
            bits = [0 if (t, s) in used else 1 for s in range(SECTORS)]
            e = b + 0x10 + 6 * i
            img[e] = sum(bits)
            for byte in range(5):
                img[e + 1 + byte] = sum(bits[byte * 8 + j] << j for j in range(8))
    # directory 40/3
    d = _off(DIR_TRACK, 3)
    img[d:d + 2] = bytes([0, 0xFF])
    for i, (name, (t, s), n) in enumerate(entries):
        e = d + 32 * i
        img[e + 2] = 0x82
        img[e + 3], img[e + 4] = t, s
        img[e + 5:e + 21] = name
        img[e + 30], img[e + 31] = n & 0xFF, n >> 8
    with open(out, "wb") as f:
        f.write(img)
