//! Edge-preserving spatial and temporal smoothing of 320x200 RGB frames,
//! before quantising.  Film grain and camera noise change nearly every pixel
//! in every frame, which the MEGA65's SD card cannot carry; smoothing the
//! small differences lets more pixels stay as they were.
//!
//! Each step moves a running value towards the new sample by a weight that
//! depends on how far apart they are: `w(d) = 1 - exp(-(d / s)^2)`.  Small
//! differences (noise) are mostly averaged away, large ones (edges, motion)
//! pass almost unchanged.  Spatially this runs forwards and backwards along
//! rows and then columns (the two directions are averaged, so nothing is
//! shifted); temporally it is a recursive filter against the previous output.

use crate::format::{H, W};
use rayon::prelude::*;

pub struct Denoiser {
    ws: [f32; 256],
    wt: [f32; 256],
    prev: Option<Vec<f32>>,
}

fn table(s: f32) -> [f32; 256] {
    let mut t = [1f32; 256];
    if s > 0.0 {
        for (d, w) in t.iter_mut().enumerate() {
            let x = d as f32 / s;
            *w = 1.0 - (-x * x).exp();
        }
    }
    t
}

#[inline]
fn step(acc: f32, v: f32, w: &[f32; 256]) -> f32 {
    let d = (v - acc).abs().min(255.0) as usize;
    acc + (v - acc) * w[d]
}

impl Denoiser {
    /// strength: spatial; the temporal part is 1.5 times as strong.  0 = off.
    pub fn new(strength: f32) -> Denoiser {
        let s = strength.max(0.0);
        Denoiser {
            ws: table(s),
            wt: table(s * 1.5),
            prev: None,
        }
    }

    /// Smooth one frame (row-major RGB, 3 bytes a pixel) in place.
    pub fn apply(&mut self, rgb: &mut [u8]) {
        let n = W * H;
        let mut plane = vec![0f32; n * 3];
        let src: &[u8] = rgb;
        let ws = &self.ws;
        plane.par_chunks_mut(n).enumerate().for_each(|(c, p)| {
            for i in 0..n {
                p[i] = src[3 * i + c] as f32;
            }
            spatial(p, ws);
        });
        if let Some(prev) = &self.prev {
            for (v, &q) in plane.iter_mut().zip(prev) {
                *v = step(q, *v, &self.wt);
            }
        }
        for c in 0..3 {
            for i in 0..n {
                rgb[3 * i + c] = plane[c * n + i].round().clamp(0.0, 255.0) as u8;
            }
        }
        self.prev = Some(plane);
    }
}

/// Rows, then columns: each smoothed forwards and backwards and averaged.
fn spatial(p: &mut [f32], w: &[f32; 256]) {
    let mut fwd = vec![0f32; W.max(H)];
    for y in 0..H {
        let row = &mut p[y * W..(y + 1) * W];
        let mut a = row[0];
        for x in 0..W {
            a = step(a, row[x], w);
            fwd[x] = a;
        }
        let mut b = row[W - 1];
        for x in (0..W).rev() {
            b = step(b, row[x], w);
            row[x] = 0.5 * (fwd[x] + b);
        }
    }
    for x in 0..W {
        let mut a = p[x];
        for y in 0..H {
            a = step(a, p[y * W + x], w);
            fwd[y] = a;
        }
        let mut b = p[(H - 1) * W + x];
        for y in (0..H).rev() {
            b = step(b, p[y * W + x], w);
            p[y * W + x] = 0.5 * (fwd[y] + b);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keeps_edges_and_flattens_noise() {
        let mut rgb = vec![0u8; W * H * 3];
        let mut seed = 12345u32;
        for y in 0..H {
            for x in 0..W {
                seed = seed.wrapping_mul(1_103_515_245).wrapping_add(12345);
                let noise = ((seed >> 16) % 7) as i32 - 3; // +-3
                let base = if x < W / 2 { 60 } else { 200 };
                for c in 0..3 {
                    rgb[3 * (y * W + x) + c] = (base + noise) as u8;
                }
            }
        }
        let mut d = Denoiser::new(3.0);
        d.apply(&mut rgb);
        let px = |x: usize, y: usize| rgb[3 * (y * W + x)] as i32;
        // the edge stays sharp
        assert!(px(W / 2 - 1, 100) < 80 && px(W / 2, 100) > 180);
        // the noise is mostly gone
        let spread = (10..W / 2 - 10).map(|x| (px(x, 100) - 60).abs()).max().unwrap();
        assert!(spread <= 2, "spread {spread}");
    }

    #[test]
    fn zero_strength_changes_nothing() {
        let mut rgb: Vec<u8> = (0..W * H * 3).map(|i| (i * 31 % 251) as u8).collect();
        let orig = rgb.clone();
        Denoiser::new(0.0).apply(&mut rgb);
        assert_eq!(rgb, orig);
    }
}
