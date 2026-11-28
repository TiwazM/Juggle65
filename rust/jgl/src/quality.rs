//! How close an encoded frame is to its source: colour error (PSNR) and
//! blockiness, i.e. how much the error jumps at 8-pixel tile borders
//! compared with everywhere else (1.0: no tile grid to see).

use crate::format::{H, W};

#[derive(Clone, Copy, Debug, Default)]
pub struct FrameQuality {
    /// Mean squared error over R, G and B.
    pub mse: f64,
    /// ... in the central half (x 80-239, y 50-149), where faces usually are.
    pub mse_centre: f64,
    /// Mean error step across tile borders / mean error step elsewhere.
    pub block: f64,
}

/// Both frames: 320x200 RGB, row-major.
pub fn compare(dec: &[u8], src: &[u8]) -> FrameQuality {
    let n = W * H;
    let mut sq = 0f64;
    let mut sqc = 0f64;
    let mut e = vec![0f32; n];
    for i in 0..n {
        let mut ye = 0f32;
        let centre = (80..240).contains(&(i % W)) && (50..150).contains(&(i / W));
        for (c, w) in [0.299f32, 0.587, 0.114].iter().enumerate() {
            let d = dec[3 * i + c] as f32 - src[3 * i + c] as f32;
            sq += (d * d) as f64;
            if centre {
                sqc += (d * d) as f64;
            }
            ye += w * d;
        }
        e[i] = ye;
    }
    let (mut bsum, mut bn, mut isum, mut inn) = (0f64, 0u32, 0f64, 0u32);
    for y in 0..H {
        for x in 0..W - 1 {
            let d = (e[y * W + x + 1] - e[y * W + x]).abs() as f64;
            if x % 8 == 7 {
                bsum += d;
                bn += 1;
            } else {
                isum += d;
                inn += 1;
            }
        }
    }
    for y in 0..H - 1 {
        for x in 0..W {
            let d = (e[(y + 1) * W + x] - e[y * W + x]).abs() as f64;
            if y % 8 == 7 {
                bsum += d;
                bn += 1;
            } else {
                isum += d;
                inn += 1;
            }
        }
    }
    let interior = isum / inn.max(1) as f64;
    let border = bsum / bn.max(1) as f64;
    FrameQuality {
        mse: sq / (3 * n) as f64,
        mse_centre: sqc / (3 * 160 * 100) as f64,
        block: if interior > 1e-6 { border / interior } else { 1.0 },
    }
}

pub fn psnr(mse: f64) -> f64 {
    if mse <= 0.0 {
        99.0
    } else {
        10.0 * (255.0 * 255.0 / mse).log10()
    }
}
