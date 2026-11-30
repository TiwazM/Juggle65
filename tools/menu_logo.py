#!/usr/bin/env python3
"""The menu's logo: the app icon as four 16-colour VIC-IV sprites.

  menu_logo.py [--preview PNG]      writes player/menu_logo.bin

The icon (rust/gui/assets/icon.png) is scaled to 64 x 64 and cut into four
strips 16 pixels wide, one per sprite.  A 16-colour sprite takes its colours
from 16 palette entries of its own (sprite n: entries n*16 to n*16+15) and
leaves the pixel value equal to its colour register transparent, here 0, so
each strip gets 15 colours of its own.  Edge pixels are blended over the
menu's background colour (BG below, the same as in player/menu.asm).

menu_logo.bin: 4 x 512 bytes of sprite data (64 rows of 8 bytes, the left
pixel in the high nybble), then 64 palette entries for sprites 4-7 as red,
green and blue arrays (64 bytes each) in the MEGA65's register format
(nybbles swapped).  menu.asm includes it; it is committed, so building the
players needs no Python imaging library.
"""
import argparse
import os

import numpy as np
from PIL import Image

HERE = os.path.dirname(os.path.abspath(__file__))
ROOT = os.path.dirname(HERE)
ICON = os.path.join(ROOT, "rust", "gui", "assets", "icon.png")
OUT = os.path.join(ROOT, "player", "menu_logo.bin")
BG = (16, 30, 82)                 # the menu's background (palette entry $3E in menu.asm)
SIZE, STRIP = 64, 16
SAT = 1.25                        # colour boost


def kmeans(x, k, iters=40):
    """k colours for the pixels x (n x 3), weighted by how the eye sees them."""
    w = np.array([0.30, 0.59, 0.11]) ** 0.5
    y = x * w
    rng = np.random.default_rng(1)
    c = y[rng.choice(len(y), 1)]
    while len(c) < min(k, len(np.unique(y, axis=0))):            # k-means++ start
        d = ((y[:, None] - c[None]) ** 2).sum(-1).min(1)
        c = np.vstack([c, y[rng.choice(len(y), 1, p=d / d.sum())]])
    for _ in range(iters):
        lab = ((y[:, None] - c[None]) ** 2).sum(-1).argmin(1)
        c = np.array([y[lab == j].mean(0) if (lab == j).any() else c[j] for j in range(len(c))])
    lab = ((y[:, None] - c[None]) ** 2).sum(-1).argmin(1)
    return np.clip(c / w + 0.5, 0, 255).astype(np.uint8), lab


def swap(v):
    return ((v & 0x0F) << 4) | (v >> 4)


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--preview", help="also write a PNG of the result, 4x")
    a = ap.parse_args()
    im = Image.open(ICON).convert("RGBA").resize((SIZE, SIZE), Image.LANCZOS)
    px = np.asarray(im).astype(float)
    alpha = px[..., 3:4] / 255
    grey = px[..., :3].mean(axis=2, keepdims=True)                  # a little more colour at this size
    vivid = np.clip(grey + (px[..., :3] - grey) * SAT, 0, 255)
    rgb = vivid * alpha + np.array(BG, float) * (1 - alpha)          # edges over the background
    solid = px[..., 3] >= 64
    data = bytearray()
    pal = np.zeros((4, 16, 3), np.uint8)
    out = np.zeros((SIZE, SIZE, 3), np.uint8)
    out[:] = BG
    for s in range(SIZE // STRIP):
        part = np.clip(rgb[:, s * STRIP:(s + 1) * STRIP] + 0.5, 0, 255).astype(np.uint8)
        mask = solid[:, s * STRIP:(s + 1) * STRIP]
        colours, labels = kmeans(part[mask].astype(float), 15)
        idx = np.zeros(mask.shape, np.uint8)
        idx[mask] = labels + 1                                       # 1..15; 0 is transparent
        pal[s, 1:1 + len(colours)] = colours
        for y in range(SIZE):
            row = idx[y]
            data += bytes((int(row[2 * i]) << 4) | int(row[2 * i + 1]) for i in range(STRIP // 2))
        shown = np.where(mask[..., None], pal[s][idx], np.array(BG, np.uint8))
        out[:, s * STRIP:(s + 1) * STRIP] = shown
    assert len(data) == 4 * 512
    for c in range(3):
        data += bytes(swap(int(v)) for v in pal[:, :, c].reshape(-1))
    open(OUT, "wb").write(data)
    print(OUT, len(data))
    if a.preview:
        Image.fromarray(out).resize((SIZE * 4, SIZE * 4), Image.NEAREST).save(a.preview)
        print(a.preview)


if __name__ == "__main__":
    main()
