#!/usr/bin/env python3
"""Ray-traced Juggle65 logo: three mirror spheres juggled in an arc over a
checkerboard (an original take on the ray-tracing showpieces of the 1980s).

    render_logo.py OUTDIR [--size 1024] [--styles a,b]   concept tiles per style
    render_logo.py --export rust/gui/assets               the app's icon files

--export renders the "rainbow" style (and "rainbow_small" for 32 px and
below) and writes juggle65.icns (macOS, via iconutil), juggle65.ico
(Windows), icon.png (256 px, the window icon), juggle65.png (512 px, Linux)
and logo.png (256 px macOS-style tile, for the README).
"""
import argparse
import os

import numpy as np
from PIL import Image, ImageDraw, ImageFilter

EPS = 1e-4


def norm(v):
    return v / np.linalg.norm(v, axis=-1, keepdims=True)


def smoothstep(a, b, x):
    t = np.clip((x - a) / (b - a), 0, 1)
    return t * t * (3 - 2 * t)


class Scene:
    def __init__(self, style):
        self.s = style
        self.spheres = [(np.array(c, float), r) for c, r in style["spheres"]]
        self.sun = norm(np.array(style["sun"], float))

    def sky(self, d):
        s = self.s
        t = np.clip(d[:, 1:2] * s.get("sky_k", 1.6) + s.get("sky_b", 0.15), 0, 1) ** s.get("sky_pow", 1.0)
        c = (1 - t) * np.array(s["sky_low"]) + t * np.array(s["sky_high"])
        # the sun's glow
        g = np.clip(d @ self.sun, 0, 1)[:, None]
        return c + np.array(s["sun_col"]) * (g ** 64 * 1.5 + g ** 8 * 0.15)

    def hit_spheres(self, o, d):
        best = np.full(len(o), np.inf)
        idx = np.full(len(o), -1)
        for k, (c, r) in enumerate(self.spheres):
            oc = o - c
            b = np.einsum("ij,ij->i", oc, d)
            cc = np.einsum("ij,ij->i", oc, oc) - r * r
            disc = b * b - cc
            ok = disc > 0
            t = np.where(ok, -b - np.sqrt(np.maximum(disc, 0)), np.inf)
            t = np.where(t > EPS, t, np.inf)
            m = t < best
            best[m] = t[m]
            idx[m] = k
        return best, idx

    def shadow(self, p, rng):
        """Soft shadow factor (1 = lit) from a few jittered sun rays."""
        lit = np.zeros(len(p))
        n = self.s.get("shadow_rays", 6)
        for _ in range(n):
            j = norm(self.sun + rng.normal(0, 0.05, (len(p), 3)))
            t, _ = self.hit_spheres(p + j * EPS * 10, j)
            lit += np.isinf(t)
        return lit / n

    def floor(self, p, d, depth, rng):
        s = self.s
        sz = s["checker"]
        chk = ((np.floor(p[:, 0] / sz) + np.floor(p[:, 2] / sz)) % 2)[:, None]
        base = chk * np.array(s["floor_a"]) + (1 - chk) * np.array(s["floor_b"])
        # fade the far squares into one colour (no aliasing at the horizon)
        dist = np.linalg.norm(p - self.eye, axis=1)[:, None]
        fade = smoothstep(s["fade"][0], s["fade"][1], dist)
        base = base * (1 - fade) + fade * (np.array(s["floor_a"]) + np.array(s["floor_b"])) / 2
        sh = self.shadow(p, rng)[:, None]
        # contact darkening under each sphere
        ao = np.ones((len(p), 1))
        for c, r in self.spheres:
            dxz = np.hypot(p[:, 0] - c[0], p[:, 2] - c[2])[:, None]
            h = c[1] - r
            ao *= 1 - 0.35 * np.exp(-(dxz / (r * 1.1)) ** 2) * np.exp(-h / r)
        col = base * (0.35 + 0.65 * sh) * ao
        refl = s.get("floor_refl", 0.0)
        if refl > 0 and depth > 0:
            r = d * np.array([1, -1, 1])
            col = col * (1 - refl) + refl * self.trace(p + np.array([0, EPS, 0]), r, depth - 1, rng)
        return col

    def trace(self, o, d, depth, rng):
        out = np.zeros((len(o), 3))
        ts, si = self.hit_spheres(o, d)
        tp = np.where(d[:, 1] < -1e-6, -o[:, 1] / np.minimum(d[:, 1], -1e-6), np.inf)
        tp = np.where(tp > EPS, tp, np.inf)
        sph = ts < tp
        flo = (~sph) & np.isfinite(tp)
        sky = ~(sph | flo)
        out[sky] = self.sky(d[sky])
        if flo.any():
            p = o[flo] + d[flo] * tp[flo, None]
            out[flo] = self.floor(p, d[flo], depth, rng)
        if sph.any():
            s = self.s
            p = o[sph] + d[sph] * ts[sph, None]
            c = np.stack([self.spheres[k][0] for k in si[sph]])
            n = norm(p - c)
            dd = d[sph]
            r = dd - 2 * np.einsum("ij,ij->i", dd, n)[:, None] * n
            tints = np.array(s["tints"])[si[sph]]
            fres = 0.75 + 0.25 * (1 - np.abs(np.einsum("ij,ij->i", dd, n)))[:, None] ** 3
            if depth > 0:
                refl = self.trace(p + n * EPS * 10, r, depth - 1, rng)
            else:
                refl = self.sky(r)
            spec = np.clip(np.einsum("ij,j->i", r, self.sun), 0, 1)[:, None] ** 400 * 3
            dif = s.get("diffuse", 0.0) * (0.3 + 0.7 * np.clip(n @ self.sun, 0, 1))[:, None]
            out[sph] = tints * (refl * fres * (1 - s.get("diffuse", 0.0)) + dif) + spec * np.array(s["sun_col"])
        return out

    def render(self, size, ss=2, seed=1):
        s = self.s
        rng = np.random.default_rng(seed)
        self.eye = np.array(s["eye"], float)
        fwd = norm(np.array(s["look"], float) - self.eye)
        right = norm(np.cross(np.array([0, 1.0, 0]), fwd))
        up = np.cross(fwd, right)
        n = size * ss
        f = np.tan(np.radians(s["fov"] / 2))
        ys, xs = np.mgrid[0:n, 0:n]
        u = ((xs + 0.5) / n * 2 - 1) * f
        v = (1 - (ys + 0.5) / n * 2) * f
        d = norm(u.reshape(-1, 1) * right + v.reshape(-1, 1) * up + fwd)
        o = np.broadcast_to(self.eye, d.shape).copy()
        img = np.zeros((n * n, 3))
        step = 1 << 18
        for a in range(0, n * n, step):
            img[a:a + step] = self.trace(o[a:a + step], d[a:a + step], s.get("depth", 4), rng)
        img = img.reshape(n, n, 3)
        img = 1 - np.exp(-img * s.get("exposure", 1.2))            # soft tone curve
        img = np.clip(img, 0, 1) ** (1 / 2.2)
        im = Image.fromarray((img * 255 + 0.5).astype(np.uint8))
        return im.resize((size, size), Image.LANCZOS)


def tile(img, size, inner_frac=824 / 1024, radius_frac=185 / 1024, shadow=True):
    """A rounded-square app tile; the defaults are macOS's proportions (824 of
    1024, radius 185); Windows and Linux icons fill more of the square."""
    canvas = Image.new("RGBA", (size, size), (0, 0, 0, 0))
    inner = round(size * inner_frac)
    off = (size - inner) // 2
    rad = round(size * radius_frac)
    content = img.resize((inner, inner), Image.LANCZOS).convert("RGBA")
    mask = Image.new("L", (inner * 4, inner * 4), 0)
    ImageDraw.Draw(mask).rounded_rectangle([0, 0, inner * 4 - 1, inner * 4 - 1], rad * 4, fill=255)
    mask = mask.resize((inner, inner), Image.LANCZOS)
    if shadow:
        sh = Image.new("L", (size, size), 0)
        sh.paste(mask, (off, off + round(size * 0.012)))
        sh = sh.filter(ImageFilter.GaussianBlur(size * 0.012))
        canvas.paste(Image.new("RGBA", (size, size), (0, 0, 0, 90)), (0, 0), sh)
    canvas.paste(content, (off, off), mask)
    return canvas


def pixelate(img, n, colours):
    """The look of the MEGA65 output: n x n pixels, a small palette, ordered dither."""
    small = img.resize((n, n), Image.LANCZOS)
    a = np.asarray(small).astype(float)
    bayer = np.array([[0, 8, 2, 10], [12, 4, 14, 6], [3, 11, 1, 9], [15, 7, 13, 5]]) / 16 - 0.5
    a = a + bayer[np.arange(n)[:, None] % 4, np.arange(n)[None, :] % 4][..., None] * 12
    pal_img = Image.fromarray(np.clip(a, 0, 255).astype(np.uint8)).quantize(colours, dither=Image.NONE)
    return pal_img.convert("RGB").resize(img.size, Image.NEAREST)


# three balls along a juggling arc: rising on the left, at the top, falling on the right
JUGGLE = [((-1.2, 0.95, 0.0), 0.74), ((0.05, 2.3, 0.25), 0.74), ((1.25, 1.3, -0.1), 0.74)]
EYE, LOOK, FOV = (0.0, 1.7, -4.7), (0.05, 1.45, 0.0), 46

STYLES = {
    # bright studio daylight: teal and cream squares, blue sky
    "studio": dict(
        spheres=JUGGLE,
        sun=(-0.5, 0.75, -0.45), sun_col=(1.0, 0.95, 0.85),
        sky_low=(0.55, 0.72, 0.92), sky_high=(0.04, 0.16, 0.52),
        floor_a=(0.95, 0.90, 0.78), floor_b=(0.05, 0.45, 0.50), checker=0.7, fade=(9, 30),
        tints=[(0.95, 0.95, 0.97)] * 3, eye=EYE, look=LOOK, fov=FOV,
        floor_refl=0.0, exposure=1.3),
    # modern dusk: the sun just behind the horizon, a dark glossy floor with magenta squares
    "night": dict(
        spheres=JUGGLE,
        sun=(0.0, 0.06, 1.0), sun_col=(1.0, 0.5, 0.25),
        sky_low=(0.75, 0.16, 0.22), sky_high=(0.004, 0.004, 0.03), sky_k=4.0, sky_b=0.02, sky_pow=0.6,
        floor_a=(0.30, 0.02, 0.32), floor_b=(0.004, 0.004, 0.012), checker=0.7, fade=(8, 26),
        tints=[(1.0, 0.88, 0.95), (0.92, 0.95, 1.0), (0.88, 1.0, 0.96)], eye=EYE,
        look=LOOK, fov=FOV, floor_refl=0.4, exposure=0.9),
    # the chosen one: red, gold and blue chrome over a grey checkerboard
    "rainbow": dict(
        spheres=JUGGLE,
        sun=(-0.4, 0.8, -0.5), sun_col=(1.0, 0.97, 0.9),
        sky_low=(0.95, 0.88, 0.78), sky_high=(0.10, 0.24, 0.62), sky_k=2.2, sky_b=0.05,
        floor_a=(0.92, 0.92, 0.92), floor_b=(0.12, 0.12, 0.14), checker=0.7, fade=(9, 30),
        tints=[(1.0, 0.32, 0.24), (1.0, 0.80, 0.28), (0.35, 0.70, 1.0)], eye=EYE,
        look=LOOK, fov=50, floor_refl=0.0, exposure=1.3, shadow_rays=24, diffuse=0.22),
    # the same for 16 and 32 px: bigger squares, more contrast, no far floor detail
    "rainbow_small": dict(
        spheres=JUGGLE,
        sun=(-0.4, 0.8, -0.5), sun_col=(1.0, 0.97, 0.9),
        sky_low=(0.55, 0.65, 0.85), sky_high=(0.06, 0.14, 0.40), sky_k=2.2, sky_b=0.05,
        floor_a=(0.80, 0.80, 0.82), floor_b=(0.30, 0.30, 0.34), checker=3.0, fade=(5, 9),
        tints=[(1.0, 0.25, 0.18), (1.0, 0.78, 0.18), (0.25, 0.62, 1.0)], eye=(0.0, 1.7, -4.2),
        look=(0.05, 1.55, 0.0), fov=50, floor_refl=0.0, exposure=1.4, shadow_rays=8, depth=2,
        diffuse=0.35),
}


def export(outdir):
    import shutil
    import subprocess
    import tempfile

    os.makedirs(outdir, exist_ok=True)
    full = Scene(STYLES["rainbow"]).render(1024)
    small = Scene(STYLES["rainbow_small"]).render(512)

    def mac(px):              # macOS: the template's margins at every size
        src = small if px <= 32 else full
        return tile(src, 1024).resize((px, px), Image.LANCZOS)

    def flat(px):             # Windows, Linux, the window: fill more of the square
        t = tile(small, 1024, 0.98, 0.16, False) if px <= 32 else tile(full, 1024, 0.94, 0.20, False)
        return t.resize((px, px), Image.LANCZOS)

    with tempfile.TemporaryDirectory() as td:
        iconset = os.path.join(td, "juggle65.iconset")
        os.makedirs(iconset)
        for base in (16, 32, 128, 256, 512):
            mac(base).save(os.path.join(iconset, f"icon_{base}x{base}.png"))
            mac(base * 2).save(os.path.join(iconset, f"icon_{base}x{base}@2x.png"))
        if shutil.which("iconutil"):
            subprocess.run(["iconutil", "-c", "icns", iconset, "-o", os.path.join(outdir, "juggle65.icns")],
                           check=True)
        else:
            print("iconutil not found (macOS only): juggle65.icns not written")
    sizes = [16, 24, 32, 48, 64, 128, 256]
    imgs = [flat(px) for px in sizes]
    imgs[-1].save(os.path.join(outdir, "juggle65.ico"), format="ICO", sizes=[(p, p) for p in sizes],
                  append_images=imgs[:-1])
    flat(256).save(os.path.join(outdir, "icon.png"))
    flat(512).save(os.path.join(outdir, "juggle65.png"))
    mac(256).save(os.path.join(outdir, "logo.png"))
    print("icons written to", outdir)


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("outdir", nargs="?")
    ap.add_argument("--size", type=int, default=1024)
    ap.add_argument("--styles", default="studio,night,rainbow")
    ap.add_argument("--export", metavar="DIR")
    a = ap.parse_args()
    if a.export:
        export(a.export)
        return
    os.makedirs(a.outdir, exist_ok=True)
    for name in a.styles.split(","):
        img = Scene(STYLES[name]).render(a.size)
        img.save(os.path.join(a.outdir, f"{name}_square.png"))
        t = tile(img, a.size)
        t.save(os.path.join(a.outdir, f"{name}_icon.png"))
        tile(pixelate(img, 64, 32), a.size).save(os.path.join(a.outdir, f"{name}_pixel_icon.png"))
        # how it reads small: 16, 32, 64, 128 px, each shown at 2x
        strip = Image.new("RGBA", (2 * (16 + 32 + 64 + 128) + 50, 2 * 128 + 20), (40, 40, 44, 255))
        x = 10
        for s in (16, 32, 64, 128):
            sm = t.resize((s, s), Image.LANCZOS).resize((2 * s, 2 * s), Image.NEAREST)
            strip.paste(sm, (x, 10 + 2 * 128 - 2 * s), sm)
            x += 2 * s + 10
        strip.save(os.path.join(a.outdir, f"{name}_small.png"))
        print(name, "done")


if __name__ == "__main__":
    main()
