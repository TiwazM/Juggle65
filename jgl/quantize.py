"""RGB -> 256-colour indexed frames.

This is the only lossy stage.  Everything after it (the codec) reproduces
its output exactly.  Three things matter for how well the codec can do:

* palettes per scene (k-means), switched tear-free between two of the
  VIC-IV's palette banks, so one frame never shows a half-loaded palette;
* ordered (Bayer) dithering, which stays put while the picture stays put;
* temporal stabilisation: an 8x8 tile (64 contiguous bytes in the frame
  buffer) or a pixel keeps the index it had in the previous frame when that
  costs at most a set amount of extra error.  Unchanged bytes cost the
  decoder nothing (SKIP/PREV), so this is the main rate-control knob.
"""
import numpy as np

from .format import mega65_colour

# channel weights for colour distance (roughly perceptual)
CW = np.array([0.55, 0.75, 0.40], dtype=np.float32)
BAYER4 = np.array([[0, 8, 2, 10], [12, 4, 14, 6], [3, 11, 1, 9], [15, 7, 13, 5]],
                  dtype=np.float32)


def _nearest(x, c, chunk=32768):
    """Index of the nearest row of c for each row of x (weighted space)."""
    c2 = (c * c).sum(1)
    out = np.empty(len(x), np.int32)
    for i in range(0, len(x), chunk):
        xs = x[i:i + chunk]
        d = c2[None, :] - 2.0 * xs @ c.T
        out[i:i + chunk] = np.argmin(d, axis=1)
    return out


def kmeans_palette(samples, k=256, iters=12, seed=0):
    """samples: (n, 3) uint8 RGB.  Returns (256, 3) uint8, sorted by luma."""
    rng = np.random.default_rng(seed)
    x = samples.astype(np.float32) * CW
    uniq = np.unique(samples, axis=0)
    if len(uniq) <= k:
        pal = np.zeros((k, 3), np.uint8)
        pal[:len(uniq)] = uniq
        return _sort(pal)
    # k-means++ on a subset
    sub = x[rng.choice(len(x), min(len(x), 20000), replace=False)]
    cent = [sub[rng.integers(len(sub))]]
    d = ((sub - cent[0]) ** 2).sum(1)
    for _ in range(1, k):
        tot = d.sum()
        if tot <= 0:
            c = x[rng.integers(len(x))]
        else:
            c = sub[rng.choice(len(sub), p=d / tot)]
        cent.append(c)
        d = np.minimum(d, ((sub - c) ** 2).sum(1))
    c = np.array(cent, np.float32)
    for _ in range(iters):
        a = _nearest(x, c)
        cnt = np.bincount(a, minlength=k).astype(np.float32)
        s = np.zeros_like(c)
        for ch in range(3):
            s[:, ch] = np.bincount(a, weights=x[:, ch], minlength=k)
        empty = cnt == 0
        c[~empty] = s[~empty] / cnt[~empty, None]
        if empty.any():                      # reseed with the worst-fit samples
            err = ((x - c[a]) ** 2).sum(1)
            worst = np.argsort(err)[-int(empty.sum()):]
            c[empty] = x[worst]
    pal = np.clip(np.round(c / CW), 0, 255).astype(np.uint8)
    return _sort(pal)


def _sort(pal):
    luma = pal.astype(np.int32) @ np.array([299, 587, 114])
    return pal[np.argsort(luma, kind="stable")]


class Quantizer:
    """Maps RGB frames to indices for one palette."""

    def __init__(self, pal, dither=8.0):
        self.pal = mega65_colour(pal)                     # what the MEGA65 shows
        self.palw = self.pal.astype(np.float32) * CW
        g = (np.arange(64, dtype=np.float32) * 4 + 2)
        rr, gg, bb = np.meshgrid(g, g, g, indexing="ij")
        grid = np.stack([rr, gg, bb], -1).reshape(-1, 3) * CW
        self.lut = _nearest(grid, self.palw).astype(np.uint8).reshape(64, 64, 64)
        self.dither = float(dither)
        yy, xx = np.mgrid[0:200, 0:320]
        self.doff = ((BAYER4[yy & 3, xx & 3] + 0.5) / 16.0 - 0.5)[..., None] * self.dither

    def map(self, rgb):
        v = rgb.astype(np.float32)
        if self.dither:
            v = v + self.doff
        q = np.clip(v, 0, 255).astype(np.int32) >> 2
        return self.lut[q[..., 0], q[..., 1], q[..., 2]]

    def err(self, rgb, idx):
        d = (rgb.astype(np.float32) * CW) - self.palw[idx]
        return (d * d).sum(-1)

    def stabilise(self, rgb, new, prev, tile_t, pix_t, tile_max=None):
        """Keep the previous index per pixel where the extra squared error is
        within pix_t^2, and per 8x8 tile where the tile's mean extra squared
        error is within tile_t^2 and no pixel's is above tile_max^2.  Without
        the cap a small thing moving through a tile hardly moves the mean and
        stays behind as a ghost."""
        if prev is None or (tile_t <= 0 and pix_t <= 0):
            return new
        e_new = self.err(rgb, new)
        e_old = self.err(rgb, prev)
        out = new.copy()
        if pix_t > 0:
            keep = e_old <= e_new + pix_t * pix_t
            out[keep] = prev[keep]
        if tile_t > 0:
            extra = (e_old - e_new).reshape(25, 8, 40, 8)
            keep_t = extra.mean(axis=(1, 3)) <= tile_t * tile_t
            if tile_max is not None:
                keep_t &= extra.max(axis=(1, 3)) <= tile_max * tile_max
            km = np.repeat(np.repeat(keep_t, 8, 0), 8, 1)
            out[km] = prev[km]
        return out


def scene_cuts(hists, threshold=0.45, min_len=12):
    """Indices of frames starting a new scene, from coarse colour histograms."""
    cuts = [0]
    for i in range(1, len(hists)):
        if i - cuts[-1] < min_len:
            continue
        if np.abs(hists[i] - hists[i - 1]).sum() > threshold:
            cuts.append(i)
    return cuts


def coarse_hist(rgb):
    q = (rgb[::4, ::4] >> 5).reshape(-1, 3).astype(np.int32)
    h = np.bincount(q[:, 0] * 64 + q[:, 1] * 8 + q[:, 2], minlength=512).astype(np.float32)
    return h / h.sum()
