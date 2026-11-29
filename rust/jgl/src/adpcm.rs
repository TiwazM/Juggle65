//! Block ADPCM sound: 8 samples in 5 bytes (5 bits a sample).
//!
//! Byte 0 of a block holds the shift (bits 7-4) and the predictor (bits 2-0);
//! bytes 1-4 hold eight 4-bit codes, high nybble first.  A sample is
//!
//! ```text
//!     predict(p, s1, s2) + ((code - 8) << shift)
//! ```
//!
//! where s1 and s2 are the channel's two previous samples.  All arithmetic is
//! 16-bit and wraps, exactly as the player computes it, so the encoder sees
//! the decoder's output bit for bit.  Each channel's state carries across
//! blocks and chunks and starts at zero.
//!
//! The encoder tries every predictor and shift on a block greedily, then
//! searches the three best properly, keeping the 8 best code paths sample by
//! sample (a beam search), and takes the cheapest by squared error, optionally
//! weighed by how long the player takes to decode each predictor.

pub const BLOCK: usize = 8;
pub const BLOCK_BYTES: usize = 5;
pub const PREDICTORS: u8 = 8;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct State {
    pub s1: i16,
    pub s2: i16,
}

/// The step a code adds at a shift.
#[inline]
pub fn delta(shift: u8, code: u8) -> i16 {
    ((code as i32 - 8) << shift) as i16
}

/// Predictors (adds and arithmetic shifts only; d = s1 - s2):
/// 0: 0, 1: s1, 2: s1 + d, 3: s1 + d/2, 4: s1 + d/4, 5: s1 + d/2 + d/4,
/// 6: s1 - s1/8, 7: s1 + d/2 - s2/8.
#[inline]
pub fn predict(p: u8, s1: i16, s2: i16) -> i16 {
    let d = s1.wrapping_sub(s2);
    match p {
        0 => 0,
        1 => s1,
        2 => s1.wrapping_add(d),
        3 => s1.wrapping_add(d >> 1),
        4 => s1.wrapping_add(d >> 2),
        5 => s1.wrapping_add(d >> 1).wrapping_add(d >> 2),
        6 => s1.wrapping_sub(s1 >> 3),
        _ => s1.wrapping_add(d >> 1).wrapping_sub(s2 >> 3),
    }
}

/// Decodes one 5-byte block onto `out`.
pub fn decode_block(b: &[u8], st: &mut State, out: &mut Vec<i16>) {
    let (sh, p) = (b[0] >> 4, b[0] & 7);
    for i in 0..BLOCK {
        let byte = b[1 + i / 2];
        let c = if i & 1 == 0 { byte >> 4 } else { byte & 15 };
        let v = predict(p, st.s1, st.s2).wrapping_add(delta(sh, c));
        st.s2 = st.s1;
        st.s1 = v;
        out.push(v);
    }
}

/// Decodes whole blocks (a short tail is ignored).
pub fn decode(data: &[u8], st: &mut State, out: &mut Vec<i16>) {
    for b in data.chunks_exact(BLOCK_BYTES) {
        decode_block(b, st, out);
    }
}

/// The code nearest to `target` after prediction `pr` whose sample does not
/// wrap (code 8 never does), and that sample.
#[inline]
fn nearest(target: i32, pr: i16, sh: u8) -> u8 {
    let r = target - pr as i32;
    let q = if sh == 0 { r } else { (r + (1 << (sh - 1))) >> sh };
    let mut c = (q + 8).clamp(0, 15);
    loop {
        let v = pr as i32 + ((c - 8) << sh);
        if v > 32767 {
            c -= 1;
        } else if v < -32768 {
            c += 1;
        } else {
            return c as u8;
        }
    }
}

#[inline]
fn sq(a: i32, b: i16) -> i64 {
    let e = (a - b as i32) as i64;
    e * e
}

/// Greedy cost of a block with one predictor and shift; stops early once the
/// cost reaches `cap`.
fn greedy(x: &[i16; BLOCK], st: State, p: u8, sh: u8, cap: i64) -> i64 {
    let (mut s1, mut s2, mut e) = (st.s1, st.s2, 0i64);
    for &t in x {
        let pr = predict(p, s1, s2);
        let v = pr.wrapping_add(delta(sh, nearest(t as i32, pr, sh)));
        e += sq(t as i32, v);
        if e >= cap {
            return i64::MAX;
        }
        s2 = s1;
        s1 = v;
    }
    e
}

const BEAM: usize = 8;

#[derive(Clone, Copy, Default)]
struct Path {
    cost: i64,
    s1: i16,
    s2: i16,
    codes: u32,
}

/// Beam search over one block: the cheapest code path and its cost.
fn beam(x: &[i16; BLOCK], st: State, p: u8, sh: u8) -> Path {
    let mut cur = [Path::default(); BEAM];
    cur[0] = Path {
        cost: 0,
        s1: st.s1,
        s2: st.s2,
        codes: 0,
    };
    let mut ncur = 1;
    let mut cand = [Path::default(); BEAM * 3];
    for (i, &t) in x.iter().enumerate() {
        let mut m = 0;
        for a in &cur[..ncur] {
            let pr = predict(p, a.s1, a.s2);
            let c0 = nearest(t as i32, pr, sh) as i32;
            for c in (c0 - 1).max(0)..=(c0 + 1).min(15) {
                let full = pr as i32 + ((c - 8) << sh);
                if !(-32768..=32767).contains(&full) {
                    continue;
                }
                let v = full as i16;
                cand[m] = Path {
                    cost: a.cost + sq(t as i32, v),
                    s1: v,
                    s2: a.s1,
                    codes: a.codes | (c as u32) << (28 - 4 * i),
                };
                m += 1;
            }
        }
        cand[..m].sort_unstable_by_key(|c| c.cost);
        ncur = m.min(BEAM);
        cur[..ncur].copy_from_slice(&cand[..ncur]);
    }
    cur[0]
}

/// Player cycles to decode a block with each predictor (counted from the
/// assembled player with the R6's instruction timings, which agree with a
/// measurement on an R6 within 3%).
pub const BLOCK_CYCLES: [u32; 8] = [417, 489, 817, 833, 905, 1145, 953, 1297];

/// Player cycles to decode these blocks.
pub fn decode_cycles(data: &[u8]) -> u64 {
    data.chunks_exact(BLOCK_BYTES)
        .map(|b| BLOCK_CYCLES[(b[0] & 7) as usize] as u64)
        .sum()
}

/// Encodes a channel from state `st` (left at the end state).  The length
/// should be a multiple of 8; a short tail is padded with its last sample.
pub fn encode(x: &[i16], st: &mut State) -> Vec<u8> {
    encode_weighted(x, st, 0.0)
}

/// As `encode`, trading quality for decoding time: a block's squared error is
/// weighed by `1 + alpha * cycles / 1000`, so a cheaper predictor wins where it
/// is nearly as good.  `alpha = 0` is `encode`.
pub fn encode_weighted(x: &[i16], st: &mut State, alpha: f64) -> Vec<u8> {
    let w: [f64; 8] = std::array::from_fn(|p| 1.0 + alpha * BLOCK_CYCLES[p] as f64 / 1000.0);
    let mut out = Vec::with_capacity(x.len().div_ceil(BLOCK) * BLOCK_BYTES);
    for blk in x.chunks(BLOCK) {
        let mut b = [*blk.last().unwrap(); BLOCK];
        b[..blk.len()].copy_from_slice(blk);
        // rank every predictor and shift greedily
        let mut top = [(f64::INFINITY, 0u8, 0u8); 3];
        for p in 0..PREDICTORS {
            let wp = w[p as usize];
            for sh in 0..16u8 {
                let cap = if top[2].0.is_finite() {
                    (top[2].0 / wp).ceil() as i64
                } else {
                    i64::MAX
                };
                let c = greedy(&b, *st, p, sh, cap);
                if c == i64::MAX {
                    continue;
                }
                let j = c as f64 * wp;
                if j < top[2].0 {
                    top[2] = (j, p, sh);
                    top.sort_unstable_by(|a, b| a.0.total_cmp(&b.0));
                }
            }
        }
        let mut best = Path::default();
        let mut best_j = f64::INFINITY;
        let (mut bp, mut bs) = (0, 0);
        for &(j, p, sh) in &top {
            if !j.is_finite() {
                continue;
            }
            let r = beam(&b, *st, p, sh);
            let rj = r.cost as f64 * w[p as usize];
            if rj < best_j {
                (best, best_j, bp, bs) = (r, rj, p, sh);
            }
        }
        out.push(bs << 4 | bp);
        out.extend_from_slice(&best.codes.to_be_bytes());
        st.s1 = best.s1;
        st.s2 = best.s2;
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tone(n: usize) -> Vec<i16> {
        (0..n)
            .map(|i| {
                let t = i as f64 / 22018.0;
                (9000.0 * (t * 440.0 * std::f64::consts::TAU).sin()
                    + 4000.0 * (t * 3100.0 * std::f64::consts::TAU).sin()
                    + if i % 977 < 3 { 20000.0 } else { 0.0 }) as i16
            })
            .collect()
    }

    #[test]
    fn decoder_matches_encoder() {
        let x = tone(8 * 500);
        let mut st = State::default();
        let enc = encode(&x, &mut st);
        assert_eq!(enc.len(), 500 * BLOCK_BYTES);
        let mut dst = State::default();
        let mut y = Vec::new();
        decode(&enc, &mut dst, &mut y);
        assert_eq!(dst, st);
        // the encoder tracked the decoder exactly, and the result is close
        let se: f64 = x.iter().zip(&y).map(|(a, b)| ((*a as f64) - (*b as f64)).powi(2)).sum();
        let sx: f64 = x.iter().map(|a| (*a as f64).powi(2)).sum();
        assert!(10.0 * (sx / se).log10() > 25.0, "SNR {}", 10.0 * (sx / se).log10());
    }

    #[test]
    fn weighting_is_exact_and_cheaper() {
        let x = tone(8 * 500);
        assert_eq!(
            encode_weighted(&x, &mut State::default(), 0.0),
            encode(&x, &mut State::default())
        );
        let mut st = State::default();
        let w = encode_weighted(&x, &mut st, 2.0);
        let mut y = Vec::new();
        let mut dst = State::default();
        decode(&w, &mut dst, &mut y);
        assert_eq!(dst, st);
        assert!(decode_cycles(&w) <= decode_cycles(&encode(&x, &mut State::default())));
    }

    #[test]
    fn full_scale_does_not_wrap() {
        let x: Vec<i16> = (0..800)
            .map(|i| if (i / 3) % 2 == 0 { 32767 } else { -32768 })
            .collect();
        let mut st = State::default();
        let enc = encode(&x, &mut st);
        let mut y = Vec::new();
        decode(&enc, &mut State::default(), &mut y);
        let worst = x
            .iter()
            .zip(&y)
            .map(|(a, b)| (*a as i32 - *b as i32).abs())
            .max()
            .unwrap();
        assert!(worst < 20000, "worst error {worst}");
    }

    #[test]
    fn wrapping_predictors() {
        assert_eq!(predict(2, 30000, -30000), 30000i16.wrapping_add(60000u16 as i16));
        assert_eq!(predict(3, -32768, 32767), (-32768i16).wrapping_add(1i16 >> 1));
        assert_eq!(predict(6, -9, 0), -9 - (-9i16 >> 3));
        assert_eq!(delta(15, 9), -32768);
        assert_eq!(delta(15, 8), 0);
        assert_eq!(delta(0, 0), -8);
    }
}
