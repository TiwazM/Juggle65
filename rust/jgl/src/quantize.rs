//! RGB -> 256-colour indexed frames: the only lossy stage (mirrors
//! `jgl/quantize.py`).  Palettes per scene (k-means), ordered dither, and
//! temporal stabilisation (a pixel or an 8x8 tile keeps its previous index
//! when that costs little extra error; unchanged bytes are free to decode).

use crate::format::{mega65_colour, Palette, H, W};
use rayon::prelude::*;

/// Channel weights for colour distance (roughly perceptual).
pub const CW: [f32; 3] = [0.55, 0.75, 0.40];
const BAYER4: [[f32; 4]; 4] = [
    [0., 8., 2., 10.],
    [12., 4., 14., 6.],
    [3., 11., 1., 9.],
    [15., 7., 13., 5.],
];

/// Small deterministic PRNG (xoshiro256**).
#[derive(Clone)]
pub struct Rng([u64; 4]);

impl Rng {
    pub fn new(seed: u64) -> Rng {
        let mut z = seed;
        let mut s = [0u64; 4];
        for v in s.iter_mut() {
            z = z.wrapping_add(0x9E37_79B9_7F4A_7C15);
            let mut x = z;
            x = (x ^ (x >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
            x = (x ^ (x >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
            *v = x ^ (x >> 31);
        }
        Rng(s)
    }
    pub fn next_u64(&mut self) -> u64 {
        let s = &mut self.0;
        let r = s[1].wrapping_mul(5).rotate_left(7).wrapping_mul(9);
        let t = s[1] << 17;
        s[2] ^= s[0];
        s[3] ^= s[1];
        s[1] ^= s[2];
        s[0] ^= s[3];
        s[2] ^= t;
        s[3] = s[3].rotate_left(45);
        r
    }
    pub fn below(&mut self, n: usize) -> usize {
        (self.next_u64() % n as u64) as usize
    }
    pub fn unit(&mut self) -> f64 {
        (self.next_u64() >> 11) as f64 / (1u64 << 53) as f64
    }
    /// k distinct indices out of n (partial Fisher-Yates).
    pub fn choose(&mut self, n: usize, k: usize) -> Vec<usize> {
        let mut idx: Vec<usize> = (0..n).collect();
        let k = k.min(n);
        for i in 0..k {
            let j = i + self.below(n - i);
            idx.swap(i, j);
        }
        idx.truncate(k);
        idx
    }
}

type V3 = [f32; 3];

fn weighted(c: [u8; 3]) -> V3 {
    [c[0] as f32 * CW[0], c[1] as f32 * CW[1], c[2] as f32 * CW[2]]
}

fn d2(a: &V3, b: &V3) -> f32 {
    let (x, y, z) = (a[0] - b[0], a[1] - b[1], a[2] - b[2]);
    x * x + y * y + z * z
}

/// Index of the nearest centre for each point (weighted space).
fn nearest(x: &[V3], c: &[V3]) -> Vec<u32> {
    let c2: Vec<f32> = c.iter().map(|v| v[0] * v[0] + v[1] * v[1] + v[2] * v[2]).collect();
    x.par_iter()
        .map(|p| {
            let mut best = f32::INFINITY;
            let mut bi = 0u32;
            for (k, v) in c.iter().enumerate() {
                let d = c2[k] - 2.0 * (p[0] * v[0] + p[1] * v[1] + p[2] * v[2]);
                if d < best {
                    best = d;
                    bi = k as u32;
                }
            }
            bi
        })
        .collect()
}

fn sort_by_luma(mut pal: Vec<[u8; 3]>) -> Palette {
    pal.sort_by_key(|c| c[0] as i32 * 299 + c[1] as i32 * 587 + c[2] as i32 * 114); // stable
    let mut out = [[0u8; 3]; 256];
    out.copy_from_slice(&pal[..256]);
    out
}

/// 256-colour palette for RGB samples, sorted by luma.
pub fn kmeans_palette(samples: &[[u8; 3]], iters: usize, seed: u64) -> Palette {
    const K: usize = 256;
    let mut uniq: Vec<[u8; 3]> = samples.to_vec();
    uniq.sort();
    uniq.dedup();
    if uniq.len() <= K {
        uniq.resize(K, [0, 0, 0]);
        return sort_by_luma(uniq);
    }
    let mut rng = Rng::new(seed);
    let x: Vec<V3> = samples.iter().map(|&c| weighted(c)).collect();
    // k-means++ on a subset
    let sub: Vec<V3> = rng.choose(x.len(), 20000).into_iter().map(|i| x[i]).collect();
    let mut cent: Vec<V3> = vec![sub[rng.below(sub.len())]];
    let mut d: Vec<f32> = sub.iter().map(|p| d2(p, &cent[0])).collect();
    for _ in 1..K {
        let tot: f64 = d.iter().map(|&v| v as f64).sum();
        let c = if tot <= 0.0 {
            x[rng.below(x.len())]
        } else {
            let target = rng.unit() * tot;
            let mut acc = 0.0;
            let mut pick = sub.len() - 1;
            for (i, &v) in d.iter().enumerate() {
                acc += v as f64;
                if acc > target {
                    pick = i;
                    break;
                }
            }
            sub[pick]
        };
        cent.push(c);
        for (dv, p) in d.iter_mut().zip(&sub) {
            *dv = dv.min(d2(p, &c));
        }
    }
    for _ in 0..iters {
        let a = nearest(&x, &cent);
        let mut cnt = vec![0f64; K];
        let mut s = vec![[0f64; 3]; K];
        for (p, &k) in x.iter().zip(&a) {
            let k = k as usize;
            cnt[k] += 1.0;
            for ch in 0..3 {
                s[k][ch] += p[ch] as f64;
            }
        }
        let mut empty = Vec::new();
        for k in 0..K {
            if cnt[k] > 0.0 {
                for ch in 0..3 {
                    cent[k][ch] = (s[k][ch] / cnt[k]) as f32;
                }
            } else {
                empty.push(k);
            }
        }
        if !empty.is_empty() {
            // reseed with the worst-fit samples
            let mut err: Vec<(f32, usize)> = x
                .iter()
                .zip(&a)
                .enumerate()
                .map(|(i, (p, &k))| (d2(p, &cent[k as usize]), i))
                .collect();
            err.sort_by(|p, q| p.0.total_cmp(&q.0));
            for (e, k) in empty.iter().enumerate() {
                cent[*k] = x[err[err.len() - 1 - e].1];
            }
        }
    }
    let pal: Vec<[u8; 3]> = cent
        .iter()
        .map(|c| {
            let mut o = [0u8; 3];
            for ch in 0..3 {
                o[ch] = (c[ch] / CW[ch]).round_ties_even().clamp(0.0, 255.0) as u8;
            }
            o
        })
        .collect();
    sort_by_luma(pal)
}

/// Maps RGB frames to indices for one palette.
pub struct Quantizer {
    pub pal: Palette,
    palw: Vec<V3>,
    lut: Vec<u8>, // 64^3
    doff: Vec<f32>,
}

impl Quantizer {
    pub fn new(pal: &Palette, dither: f32) -> Quantizer {
        let pal = mega65_colour(pal);
        let palw: Vec<V3> = pal.iter().map(|&c| weighted(c)).collect();
        let grid: Vec<V3> = (0..64 * 64 * 64)
            .map(|i| {
                let (r, g, b) = (i >> 12, (i >> 6) & 63, i & 63);
                [
                    (r * 4 + 2) as f32 * CW[0],
                    (g * 4 + 2) as f32 * CW[1],
                    (b * 4 + 2) as f32 * CW[2],
                ]
            })
            .collect();
        let lut = nearest(&grid, &palw).into_iter().map(|v| v as u8).collect();
        let mut doff = vec![0f32; W * H];
        for y in 0..H {
            for x in 0..W {
                doff[y * W + x] = ((BAYER4[y & 3][x & 3] + 0.5) / 16.0 - 0.5) * dither;
            }
        }
        Quantizer { pal, palw, lut, doff }
    }

    /// rgb: 320x200x3, row-major -> indices, row-major.
    pub fn map(&self, rgb: &[u8]) -> Vec<u8> {
        (0..W * H)
            .map(|i| {
                let o = self.doff[i];
                let q = |v: u8| ((v as f32 + o).clamp(0.0, 255.0) as usize) >> 2;
                let (r, g, b) = (q(rgb[3 * i]), q(rgb[3 * i + 1]), q(rgb[3 * i + 2]));
                self.lut[(r << 12) | (g << 6) | b]
            })
            .collect()
    }

    /// Weighted squared error of each pixel against its index.
    pub fn err(&self, rgb: &[u8], idx: &[u8]) -> Vec<f32> {
        (0..W * H)
            .map(|i| {
                let p = weighted([rgb[3 * i], rgb[3 * i + 1], rgb[3 * i + 2]]);
                d2(&p, &self.palw[idx[i] as usize])
            })
            .collect()
    }

    /// Keep the previous index per pixel where the extra squared error is
    /// within pix_t^2, and per 8x8 tile where the tile's mean extra squared
    /// error is within tile_t^2 and no pixel's is above tile_max^2.
    pub fn stabilise(
        &self,
        rgb: &[u8],
        new: &[u8],
        prev: Option<&[u8]>,
        tile_t: f32,
        pix_t: f32,
        tile_max: Option<f32>,
        block: usize,
        weights: Option<&[f32]>,
    ) -> Vec<u8> {
        let Some(prev) = prev else { return new.to_vec() };
        if tile_t <= 0.0 && pix_t <= 0.0 {
            return new.to_vec();
        }
        let e_new = self.err(rgb, new);
        let e_old = self.err(rgb, prev);
        let mut out = new.to_vec();
        if pix_t > 0.0 {
            for i in 0..W * H {
                if e_old[i] <= e_new[i] + pix_t * pix_t {
                    out[i] = prev[i];
                }
            }
        }
        if tile_t > 0.0 {
            // keep a whole 8x8 tile if it can; if not, its 8x4 halves (block <= 4) and
            // then their 8x2 strips (block 2) on their own: each is one run of bytes
            let t2 = tile_t * tile_t;
            let cap = tile_max.map(|m| m * m);
            let try_keep = |y0: usize, rows: usize, x0: usize, out: &mut Vec<u8>| -> bool {
                let mut sum = 0f32;
                let mut mx = f32::NEG_INFINITY;
                for y in y0..y0 + rows {
                    for x in x0..x0 + 8 {
                        let e = e_old[y * W + x] - e_new[y * W + x];
                        sum += e;
                        mx = mx.max(e);
                    }
                }
                let w = weights.map_or(1.0, |w| w[(y0 / 8) * (W / 8) + x0 / 8]);
                let keep = sum / (rows * 8) as f32 <= t2 * w && cap.map_or(true, |c| mx <= c * w);
                if keep {
                    for y in y0..y0 + rows {
                        let r = y * W + x0;
                        out[r..r + 8].copy_from_slice(&prev[r..r + 8]);
                    }
                }
                keep
            };
            for ty in 0..H / 8 {
                for tx in 0..W / 8 {
                    let (y0, x0) = (ty * 8, tx * 8);
                    if try_keep(y0, 8, x0, &mut out) || block > 4 {
                        continue;
                    }
                    for h in [0, 4] {
                        if try_keep(y0 + h, 4, x0, &mut out) || block > 2 {
                            continue;
                        }
                        for q in [0, 2] {
                            try_keep(y0 + h + q, 2, x0, &mut out);
                        }
                    }
                }
            }
        }
        out
    }
}

/// Per-tile weights for the stabilisation thresholds (40 x 25, geometric mean 1):
/// tiles that move, have contrast or sit near the centre get a lower threshold
/// (they update), flat still background a higher one (it is kept first).
/// focus: 0 = all 1; 1 = moderate; 2 = strong.
pub fn focus_weights(rgb: &[u8], prev: Option<&[u8]>, focus: f32) -> Vec<f32> {
    let (tw, th) = (W / 8, H / 8);
    let n = tw * th;
    if focus <= 0.0 {
        return vec![1.0; n];
    }
    let y = |p: &[u8], i: usize| 0.299 * p[3 * i] as f32 + 0.587 * p[3 * i + 1] as f32 + 0.114 * p[3 * i + 2] as f32;
    let mut mot = vec![0f32; n];
    let mut con = vec![0f32; n];
    for ty in 0..th {
        for tx in 0..tw {
            let (mut m, mut c) = (0f32, 0f32);
            for yy in ty * 8..ty * 8 + 8 {
                for xx in tx * 8..tx * 8 + 8 {
                    let i = yy * W + xx;
                    let v = y(rgb, i);
                    if let Some(p) = prev {
                        m += (v - y(p, i)).abs();
                    }
                    if xx + 1 < W {
                        c += (y(rgb, i + 1) - v).abs();
                    }
                    if yy + 1 < H {
                        c += (y(rgb, i + W) - v).abs();
                    }
                }
            }
            mot[ty * tw + tx] = m / 64.0;
            con[ty * tw + tx] = c / 64.0;
        }
    }
    let mean = |v: &[f32]| v.iter().sum::<f32>() / v.len() as f32 + 1e-3;
    let (mm, mc) = (mean(&mot), mean(&con));
    let mut w: Vec<f32> = (0..n)
        .map(|k| {
            let (tx, ty) = ((k % tw) as f32 + 0.5, (k / tw) as f32 + 0.5);
            let dx = (tx - tw as f32 / 2.0) / (tw as f32 / 2.0);
            let dy = (ty - th as f32 / 2.0) / (th as f32 / 2.0);
            let centre = 1.0 - (dx * dx + dy * dy).sqrt().min(1.0);
            let imp = (0.6 * mot[k] / mm + 0.4 * con[k] / mc) * (0.75 + 0.5 * centre) + 0.05;
            imp.powf(-focus).clamp(0.25, 4.0)
        })
        .collect();
    // the more important half keeps the normal threshold; only the rest is
    // stabilised more readily (up to 4x)
    let mut sorted = w.clone();
    sorted.sort_by(|a, b| a.total_cmp(b));
    let median = sorted[n / 2];
    w.iter_mut().for_each(|v| *v = (*v / median).clamp(1.0, 4.0));
    w
}

/// Indices of frames starting a new scene, from coarse colour histograms.
pub fn scene_cuts(hists: &[Vec<f32>], threshold: f32, min_len: usize) -> Vec<usize> {
    let mut cuts = vec![0];
    for i in 1..hists.len() {
        if i - cuts.last().unwrap() < min_len {
            continue;
        }
        let d: f32 = hists[i].iter().zip(&hists[i - 1]).map(|(a, b)| (a - b).abs()).sum();
        if d > threshold {
            cuts.push(i);
        }
    }
    cuts
}

/// 512-bin histogram of every 4th pixel of every 4th row (3 bits a channel).
pub fn coarse_hist(rgb: &[u8]) -> Vec<f32> {
    let mut h = vec![0f32; 512];
    let mut n = 0f32;
    for y in (0..H).step_by(4) {
        for x in (0..W).step_by(4) {
            let i = 3 * (y * W + x);
            let k = ((rgb[i] >> 5) as usize) * 64 + ((rgb[i + 1] >> 5) as usize) * 8 + (rgb[i + 2] >> 5) as usize;
            h[k] += 1.0;
            n += 1.0;
        }
    }
    h.iter_mut().for_each(|v| *v /= n);
    h
}
