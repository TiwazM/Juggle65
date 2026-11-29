//! The codebook codec (format version 3, header codec byte 1): lossy, in the
//! spirit of Cinepak and the FMV codecs of the early 1990s, for when the card
//! is too slow for the lossless codec or a video should be small.
//!
//! The frame is cut into 2000 units of 8x4 pixels; in the player's FCM layout
//! unit u is the 32 bytes at u * 32 (u = column * 50 + row), so runs of units
//! are contiguous.  A unit is kept (SKIP: the back buffer already holds it;
//! PREV: copied from the front buffer) or coded as two 4x4 halves, each
//!   detailed: four 2x2 patterns from codebook D (4 index bytes)
//!   smooth:   one 2x2 pattern from codebook S, each pixel doubled (1 byte)
//!   raw:      16 palette indices.
//! A pattern is 4 palette indices (top left, top right, bottom left, bottom
//! right).  Both codebooks have 256 entries and are retrained every frame
//! (k-means in RGB, starting from the last frame's); an entry is sent only
//! when it saves more than it costs.  Every choice minimises squared RGB
//! error + lambda x bytes.
//!
//! Chunks:
//!   CH_CBOOK: book (0 = D, 1 = S), then 32 groups: a mask byte (bit k: entry
//!             8g + k follows) and 4 bytes per set bit.
//!   CH_UNITS: runs `TTnnnnnn` (n + 1 units): T = 0 SKIP, 1 PREV, 2 CODED
//!             (per unit a mode byte, left half in bits 1-0 and right in 3-2:
//!             0 detailed, 1 smooth, 2 raw; then the left half's data, then
//!             the right's), 3 = end of chunk.  At most STAGE bytes, the
//!             player's staging buffer.  The unit cursor continues across a
//!             frame's chunks.

use crate::format::*;
use crate::quantize::{Quantizer, Rng};
use anyhow::{bail, Result};
use rayon::prelude::*;

pub const K: usize = 256;
pub const UNITS: usize = 2000;
pub const UNIT_BYTES: usize = 32;
const UH: usize = H / 4;
/// Largest CH_UNITS body (the player stages a chunk in 1 KB of bank 0).
pub const STAGE: usize = 1024;

/// Player cycles (measured in Xemu with R6 timing: the model came within 7%
/// of the bench build and was then raised to match): per CH_UNITS chunk (staging
/// DMA), per byte staged, per run, per PREV run (a DMA job) and per byte it
/// copies, per coded unit, per half by mode, per flush of up to 8 coded units
/// (a DMA job) and per byte flushed; per CH_CBOOK chunk, group and entry.
pub const CYC_UNITS_CHUNK: u64 = 400;
pub const CYC_STAGE_BYTE: f64 = 2.0;
pub const CYC_RUN: u64 = 40;
pub const CYC_PREV_RUN: u64 = 350;
pub const CYC_COPY_BYTE: f64 = 2.0;
pub const CYC_UNIT: u64 = 70;
pub const CYC_HALF: [u64; 3] = [215, 118, 225];
pub const CYC_FLUSH: u64 = 350;
pub const CYC_BOOK_CHUNK: u64 = 200;
pub const CYC_BOOK_GROUP: u64 = 25;
pub const CYC_BOOK_ENTRY: u64 = 90;

/// What the player holds: 2 codebooks of 256 patterns.
#[derive(Clone, PartialEq, Eq)]
pub struct Books {
    pub d: Vec<[u8; 4]>,
    pub s: Vec<[u8; 4]>,
}

impl Default for Books {
    fn default() -> Books {
        Books {
            d: vec![[0; 4]; K],
            s: vec![[0; 4]; K],
        }
    }
}

// ------------------------------------------------------------------ decoder

/// Apply a CH_CBOOK chunk.
pub fn apply_book(body: &[u8], b: &mut Books) -> Result<()> {
    let t = match body.first() {
        Some(0) => &mut b.d,
        Some(1) => &mut b.s,
        _ => bail!("bad codebook chunk"),
    };
    let mut i = 1;
    for g in 0..32 {
        let Some(&m) = body.get(i) else {
            bail!("short codebook chunk")
        };
        i += 1;
        for k in 0..8 {
            if m >> k & 1 != 0 {
                if i + 4 > body.len() {
                    bail!("short codebook chunk");
                }
                t[g * 8 + k].copy_from_slice(&body[i..i + 4]);
                i += 4;
            }
        }
    }
    if i != body.len() {
        bail!("codebook chunk too long");
    }
    Ok(())
}

/// Byte offsets in a unit of a half's four 2x2 quadrants (top left, top
/// right, bottom left, bottom right) and of each quadrant's pixels.
const QUAD: [usize; 4] = [0, 2, 16, 18];
const PIX: [usize; 4] = [0, 1, 8, 9];

fn put_half(unit: &mut [u8], h: usize, mode: u8, data: &[u8], b: &Books) -> Result<usize> {
    let base = h * 4;
    Ok(match mode {
        0 => {
            for q in 0..4 {
                let e = b.d[data[q] as usize];
                for p in 0..4 {
                    unit[base + QUAD[q] + PIX[p]] = e[p];
                }
            }
            4
        }
        1 => {
            let e = b.s[data[0] as usize];
            for q in 0..4 {
                for p in 0..4 {
                    unit[base + QUAD[q] + PIX[p]] = e[q];
                }
            }
            1
        }
        2 => {
            for r in 0..4 {
                unit[base + r * 8..base + r * 8 + 4].copy_from_slice(&data[r * 4..r * 4 + 4]);
            }
            16
        }
        _ => bail!("bad half mode {mode}"),
    })
}

/// Execute a CH_UNITS chunk; `cur` is the unit cursor, returned advanced.
pub fn run_units(body: &[u8], back: &mut [u8], front: &[u8], mut cur: usize, b: &Books) -> Result<usize> {
    let mut i = 0;
    loop {
        let Some(&h) = body.get(i) else {
            bail!("units chunk without an end")
        };
        i += 1;
        let n = (h & 63) as usize + 1;
        match h >> 6 {
            3 => {
                if i != body.len() {
                    bail!("bytes after the end of a units chunk");
                }
                return Ok(cur);
            }
            t => {
                if cur + n > UNITS {
                    bail!("units run past the frame");
                }
                match t {
                    0 => {}
                    1 => back[cur * 32..(cur + n) * 32].copy_from_slice(&front[cur * 32..(cur + n) * 32]),
                    _ => {
                        for u in cur..cur + n {
                            let Some(&m) = body.get(i) else {
                                bail!("short units chunk")
                            };
                            i += 1;
                            let unit = &mut back[u * 32..u * 32 + 32];
                            for h in 0..2 {
                                let mode = m >> (2 * h) & 3;
                                let need = [4, 1, 16, 0][mode as usize];
                                if i + need > body.len() {
                                    bail!("short units chunk");
                                }
                                i += put_half(unit, h, mode, &body[i..], b)?;
                            }
                        }
                    }
                }
                cur += n;
            }
        }
    }
}

// ------------------------------------------------------------------ encoder

type V12 = [f32; 12];

fn d12(a: &V12, b: &V12) -> f32 {
    let mut s = 0.0;
    for i in 0..12 {
        let d = a[i] - b[i];
        s += d * d;
    }
    s
}

fn nearest(v: &V12, cb: &[V12]) -> (usize, f32) {
    let mut best = (0, f32::MAX);
    for (k, c) in cb.iter().enumerate() {
        let d = d12(v, c);
        if d < best.1 {
            best = (k, d);
        }
    }
    best
}

fn nearest_colour(c: [f32; 3], pal: &Palette) -> u8 {
    let mut best = (0, f32::MAX);
    for (i, p) in pal.iter().enumerate() {
        let d = (c[0] - p[0] as f32).powi(2) + (c[1] - p[1] as f32).powi(2) + (c[2] - p[2] as f32).powi(2);
        if d < best.1 {
            best = (i, d);
        }
    }
    best.0 as u8
}

fn rgb_of(e: &[u8; 4], pal: &Palette) -> V12 {
    let mut v = [0f32; 12];
    for p in 0..4 {
        for c in 0..3 {
            v[3 * p + c] = pal[e[p] as usize][c] as f32;
        }
    }
    v
}

/// The 16 pixels (RGB, row-major) of half h of unit u.
fn half_px(src: &[u8], u: usize, h: usize) -> [[f32; 3]; 16] {
    let (ux, uy) = (u / UH, u % UH);
    let mut p = [[0f32; 3]; 16];
    for y in 0..4 {
        for x in 0..4 {
            let i = 3 * ((uy * 4 + y) * W + ux * 8 + h * 4 + x);
            p[y * 4 + x] = [src[i] as f32, src[i + 1] as f32, src[i + 2] as f32];
        }
    }
    p
}

/// Quadrant q of a half as a pattern vector (top left, top right, bottom left, bottom right).
fn quad_v(p: &[[f32; 3]; 16], q: usize) -> V12 {
    let (qx, qy) = ((q & 1) * 2, (q >> 1) * 2);
    let mut v = [0f32; 12];
    for (j, (dx, dy)) in [(0, 0), (1, 0), (0, 1), (1, 1)].iter().enumerate() {
        v[3 * j..3 * j + 3].copy_from_slice(&p[(qy + dy) * 4 + qx + dx]);
    }
    v
}

/// A half averaged down to 2x2.
fn low_v(p: &[[f32; 3]; 16]) -> V12 {
    let mut v = [0f32; 12];
    for q in 0..4 {
        let w = quad_v(p, q);
        for c in 0..3 {
            v[3 * q + c] = (w[c] + w[3 + c] + w[6 + c] + w[9 + c]) / 4.0;
        }
    }
    v
}

fn low_err(p: &[[f32; 3]; 16], c: &V12) -> f32 {
    let mut e = 0.0;
    for q in 0..4 {
        let w = quad_v(p, q);
        for j in 0..4 {
            for k in 0..3 {
                let d = w[3 * j + k] - c[3 * q + k];
                e += d * d;
            }
        }
    }
    e
}

fn kmeans(vs: &[V12], cb: &mut [V12], rounds: usize, rng: &mut Rng) {
    for _ in 0..rounds {
        let asg: Vec<(usize, f32)> = vs.par_iter().map(|v| nearest(v, cb)).collect();
        let mut sum = vec![[0f64; 12]; K];
        let mut n = vec![0usize; K];
        for (v, &(k, _)) in vs.iter().zip(&asg) {
            n[k] += 1;
            for i in 0..12 {
                sum[k][i] += v[i] as f64;
            }
        }
        let mut worst: Vec<usize> = (0..vs.len()).collect();
        worst.sort_unstable_by(|&a, &b| asg[b].1.total_cmp(&asg[a].1).then(a.cmp(&b)));
        let mut wi = 0;
        for k in 0..K {
            if n[k] > 0 {
                for i in 0..12 {
                    cb[k][i] = (sum[k][i] / n[k] as f64) as f32;
                }
            } else if wi < worst.len() {
                cb[k] = vs[worst[wi]];
                wi += 1;
            } else {
                cb[k] = vs[rng.below(vs.len())];
            }
        }
    }
}

/// Encoder state: the training centroids and what the player holds.
#[derive(Clone)]
pub struct Encoder {
    pub books: Books,
    cent_d: Vec<V12>,
    cent_s: Vec<V12>,
    rng: Rng,
}

impl Default for Encoder {
    fn default() -> Encoder {
        Encoder {
            books: Books::default(),
            cent_d: vec![[0.0; 12]; K],
            cent_s: vec![[0.0; 12]; K],
            rng: Rng::new(0x5eed),
        }
    }
}

/// One coded frame.
pub struct Frame {
    /// (chunk type, body, player cycles), in stream order.
    pub chunks: Vec<(u8, Vec<u8>, u64)>,
    /// The frame as the player will have it (FCM order).
    pub lin: Vec<u8>,
    /// Units skipped, copied (PREV), and halves coded detailed, smooth, raw.
    pub stats: [usize; 5],
    /// Codebook entries sent.
    pub entries: usize,
}

/// Retrain one codebook; returns the entries to send.
fn train(
    cent: &mut [V12],
    sent: &mut [[u8; 4]],
    vs: &[V12],
    pal: &Palette,
    lam: f32,
    fresh: bool,
    rng: &mut Rng,
) -> Vec<bool> {
    let mut send = vec![fresh; K];
    if vs.is_empty() {
        if fresh {
            for e in sent.iter_mut() {
                *e = [0; 4];
            }
        }
        return send;
    }
    if fresh {
        let pick = rng.choose(vs.len(), K.min(vs.len()));
        for k in 0..K {
            cent[k] = vs[pick[k % pick.len()]];
        }
    }
    kmeans(vs, cent, if fresh { 8 } else { 3 }, rng);
    let cand: Vec<[u8; 4]> = cent
        .iter()
        .map(|c| std::array::from_fn(|p| nearest_colour([c[3 * p], c[3 * p + 1], c[3 * p + 2]], pal)))
        .collect();
    if fresh {
        sent.copy_from_slice(&cand);
        return send;
    }
    let old: Vec<V12> = sent.iter().map(|e| rgb_of(e, pal)).collect();
    let new: Vec<V12> = cand.iter().map(|e| rgb_of(e, pal)).collect();
    let mut gain = vec![0f32; K];
    for v in vs {
        let (k, _) = nearest(v, cent);
        gain[k] += d12(v, &old[k]) - d12(v, &new[k]);
    }
    for k in 0..K {
        if cand[k] != sent[k] && gain[k] > lam * 4.0 {
            sent[k] = cand[k];
            send[k] = true;
        }
    }
    send
}

fn book_chunk(id: u8, t: &[[u8; 4]], send: &[bool]) -> Option<(Vec<u8>, usize)> {
    let n = send.iter().filter(|&&s| s).count();
    if n == 0 {
        return None;
    }
    let mut b = vec![id];
    for g in 0..32 {
        let mut m = 0u8;
        for k in 0..8 {
            if send[g * 8 + k] {
                m |= 1 << k;
            }
        }
        b.push(m);
        for k in 0..8 {
            if send[g * 8 + k] {
                b.extend_from_slice(&t[g * 8 + k]);
            }
        }
    }
    Some((b, n))
}

/// Builds CH_UNITS chunks with their cycle estimates.
struct Units {
    chunks: Vec<(u8, Vec<u8>, u64)>,
    body: Vec<u8>,
    cyc: f64,
    run: Option<(u8, usize)>, // (type, index of its header byte)
    staged: usize,            // coded units waiting for a flush in this run
}

impl Units {
    fn new() -> Units {
        Units {
            chunks: Vec::new(),
            body: Vec::new(),
            cyc: 0.0,
            run: None,
            staged: 0,
        }
    }
    fn flush_staged(&mut self) {
        if self.staged > 0 {
            self.cyc += CYC_FLUSH as f64 + CYC_COPY_BYTE * (self.staged * 32) as f64;
            self.staged = 0;
        }
    }
    fn end_chunk(&mut self) {
        if self.body.is_empty() {
            return;
        }
        self.flush_staged();
        self.body.push(0xC0);
        let len = self.body.len();
        self.cyc += CYC_UNITS_CHUNK as f64 + CYC_STAGE_BYTE * len as f64;
        self.chunks
            .push((CH_UNITS, std::mem::take(&mut self.body), self.cyc as u64));
        self.cyc = 0.0;
        self.run = None;
    }
    /// One unit of type t (0 skip, 1 prev, 2 coded with these bytes).
    fn add(&mut self, t: u8, data: &[u8]) {
        let fits = |s: &Units, extra: usize| s.body.len() + extra < STAGE;
        let same = matches!(self.run, Some((rt, hi)) if rt == t && (self.body[hi] & 63) < 63);
        if !(same && fits(self, data.len())) {
            if !fits(self, 1 + data.len()) {
                self.end_chunk();
            }
            self.flush_staged(); // the player flushes at the end of each coded run
            self.run = Some((t, self.body.len()));
            self.body.push(t << 6);
            self.cyc += CYC_RUN as f64;
            if t == 1 {
                self.cyc += CYC_PREV_RUN as f64;
            }
        } else {
            let hi = self.run.unwrap().1;
            self.body[hi] += 1;
        }
        match t {
            1 => self.cyc += CYC_COPY_BYTE * 32.0,
            2 => {
                self.cyc += CYC_UNIT as f64;
                for h in 0..2 {
                    self.cyc += CYC_HALF[(data[0] >> (2 * h) & 3) as usize] as f64;
                }
                self.staged += 1;
                if self.staged == 8 {
                    self.flush_staged();
                }
            }
            _ => {}
        }
        self.body.extend_from_slice(data);
    }
}

impl Encoder {
    /// Code one frame.  `src`: 320x200 RGB (row-major); `q`: the scene's
    /// quantiser (no dither); `fresh`: first frame of a scene (nothing may be
    /// kept, both books are sent whole); `front`/`back`: the player's buffers
    /// before this frame (FCM order).  Larger `lam` = smaller, coarser.
    pub fn frame(&mut self, src: &[u8], q: &Quantizer, fresh: bool, front: &[u8], back: &[u8], lam: f32) -> Frame {
        let pal = &q.pal;
        let raw = to_linear(&q.map(src));
        let keep_err: Vec<f32> = (0..UNITS)
            .into_par_iter()
            .map(|u| {
                if fresh {
                    return f32::MAX;
                }
                let (ux, uy) = (u / UH, u % UH);
                let mut e = 0.0;
                for y in 0..4 {
                    for x in 0..8 {
                        let i = (uy * 4 + y) * W + ux * 8 + x;
                        let c = pal[front[u * 32 + y * 8 + x] as usize];
                        for k in 0..3 {
                            let d = src[3 * i + k] as f32 - c[k] as f32;
                            e += d * d;
                        }
                    }
                }
                e
            })
            .collect();
        // train on the units likely to be coded
        let mut vd = Vec::new();
        let mut vs = Vec::new();
        for u in 0..UNITS {
            if keep_err[u] > lam * 6.0 {
                for h in 0..2 {
                    let p = half_px(src, u, h);
                    for qd in 0..4 {
                        vd.push(quad_v(&p, qd));
                    }
                    vs.push(low_v(&p));
                }
            }
        }
        let send_d = train(&mut self.cent_d, &mut self.books.d, &vd, pal, lam, fresh, &mut self.rng);
        let send_s = train(&mut self.cent_s, &mut self.books.s, &vs, pal, lam, fresh, &mut self.rng);
        let mut chunks = Vec::new();
        let mut entries = 0;
        for (id, t, send) in [(0u8, &self.books.d, &send_d), (1, &self.books.s, &send_s)] {
            if let Some((b, n)) = book_chunk(id, t, send) {
                entries += n;
                let cyc = CYC_BOOK_CHUNK + 32 * CYC_BOOK_GROUP + n as u64 * CYC_BOOK_ENTRY;
                chunks.push((CH_CBOOK, b, cyc));
            }
        }
        let cd: Vec<V12> = self.books.d.iter().map(|e| rgb_of(e, pal)).collect();
        let cs: Vec<V12> = self.books.s.iter().map(|e| rgb_of(e, pal)).collect();
        // choose every unit: None = keep, Some(bytes) = coded
        let coded: Vec<Option<Vec<u8>>> = (0..UNITS)
            .into_par_iter()
            .map(|u| {
                let mut out = vec![0u8];
                let mut j = lam;
                for h in 0..2 {
                    let p = half_px(src, u, h);
                    let mut ed = 0.0;
                    let mut dd = [0u8; 4];
                    for qd in 0..4 {
                        let (k, e) = nearest(&quad_v(&p, qd), &cd);
                        ed += e;
                        dd[qd] = k as u8;
                    }
                    let (ks, _) = nearest(&low_v(&p), &cs);
                    let es = low_err(&p, &cs[ks]);
                    let mut er = 0.0;
                    let mut rr = [0u8; 16];
                    for y in 0..4 {
                        for x in 0..4 {
                            let v = raw[u * 32 + y * 8 + h * 4 + x];
                            rr[y * 4 + x] = v;
                            let c = pal[v as usize];
                            for k in 0..3 {
                                er += (p[y * 4 + x][k] - c[k] as f32).powi(2);
                            }
                        }
                    }
                    let opts = [ed + lam * 4.0, es + lam, er + lam * 16.0];
                    let m = (0..3).min_by(|&a, &b| opts[a].total_cmp(&opts[b])).unwrap();
                    j += opts[m];
                    out[0] |= (m as u8) << (2 * h);
                    match m {
                        0 => out.extend_from_slice(&dd),
                        1 => out.push(ks as u8),
                        _ => out.extend_from_slice(&rr),
                    }
                }
                if keep_err[u] + lam / 8.0 <= j {
                    None
                } else {
                    Some(out)
                }
            })
            .collect();
        // build the chunks and the player's result
        let mut lin = back.to_vec();
        let mut un = Units::new();
        let mut stats = [0usize; 5];
        for u in 0..UNITS {
            match &coded[u] {
                None => {
                    if back[u * 32..u * 32 + 32] == front[u * 32..u * 32 + 32] {
                        stats[0] += 1;
                        un.add(0, &[]);
                    } else {
                        stats[1] += 1;
                        un.add(1, &[]);
                        lin[u * 32..u * 32 + 32].copy_from_slice(&front[u * 32..u * 32 + 32]);
                    }
                }
                Some(data) => {
                    un.add(2, data);
                    let mut i = 1;
                    for h in 0..2 {
                        let mode = data[0] >> (2 * h) & 3;
                        stats[2 + mode as usize] += 1;
                        i += put_half(&mut lin[u * 32..u * 32 + 32], h, mode, &data[i..], &self.books).unwrap();
                    }
                }
            }
        }
        un.end_chunk();
        chunks.extend(un.chunks);
        Frame {
            chunks,
            lin,
            stats,
            entries,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn units_round_trip() {
        // a synthetic gradient with a moving square, three frames
        let pal: Palette = std::array::from_fn(|i| [i as u8, (i as u8).wrapping_mul(3), 255 - i as u8]);
        let q = Quantizer::new(&pal, 0.0);
        let mut enc = Encoder::default();
        let mut books = Books::default();
        let mut bufs = [vec![0u8; FB_SIZE], vec![0u8; FB_SIZE]];
        for n in 0..3 {
            let src: Vec<u8> = (0..W * H)
                .flat_map(|i| {
                    let (x, y) = (i % W, i / W);
                    let sq = (40 + 20 * n..80 + 20 * n).contains(&x) && (50..90).contains(&y);
                    if sq {
                        [250, 30, 30]
                    } else {
                        [(x * 255 / W) as u8, (y * 255 / H) as u8, 128]
                    }
                })
                .collect();
            let (bi, fi) = (n & 1, (n + 1) & 1);
            let f = enc.frame(&src, &q, n == 0, &bufs[fi], &bufs[bi], 50.0);
            // decode the chunks as the player would
            let (a, b) = bufs.split_at_mut(1);
            let (back, front) = if bi == 0 {
                (&mut a[0], &b[0])
            } else {
                (&mut b[0], &a[0])
            };
            let mut cur = 0;
            for (t, body, _) in &f.chunks {
                assert!(*t != CH_UNITS || body.len() <= STAGE);
                match *t {
                    CH_CBOOK => apply_book(body, &mut books).unwrap(),
                    CH_UNITS => cur = run_units(body, back, front, cur, &books).unwrap(),
                    _ => unreachable!(),
                }
            }
            assert_eq!(cur, UNITS);
            assert!(books == enc.books);
            assert!(*back == f.lin, "frame {n} differs");
        }
    }
}
