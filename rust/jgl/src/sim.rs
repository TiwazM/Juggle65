//! Playback model of the MEGA65 player (mirrors `jgl/sim.py`): SD reads into
//! the chip ring and the attic buffer, the pump between them, decode time per
//! chunk, vblank-aligned flips, stalls.  Time is counted in CPU cycles.

use crate::codec::{CYC_ATTIC, CYC_CHUNK, CYC_SECTOR};
use crate::format::*;

pub const VB_PAL: f64 = 810_000.0;
pub const VB_NTSC: f64 = 675_675.0;
pub const LOW_WATER: f64 = 65536.0;
const STEP: f64 = 81_000.0;
/// Pump bytes per card byte while a read is in flight (fitted to an R6).
pub const KW: f64 = 1.6;
pub const KD: f64 = 1.6;

#[derive(Clone, Copy, Debug)]
pub struct Chunk {
    pub start: usize,
    pub end: usize,
    pub kind: u8,
    pub frame: u32,
    pub cycles: u64,
}

#[derive(Clone, Debug, Default, serde::Serialize)]
pub struct SimResult {
    pub sd_rate: f64,
    pub preroll_s: f64,
    pub stalls: Vec<(u32, f64)>,
    pub stall_s: f64,
    pub late_frames: u32,
    pub max_decode_frac: f64,
    pub min_lead_s: f64,
}

/// A frame rate as a fraction.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Fps {
    pub num: u64,
    pub den: u64,
}

impl Fps {
    pub fn as_f64(&self) -> f64 {
        self.num as f64 / self.den as f64
    }
}

fn gcd(a: u64, b: u64) -> u64 {
    if b == 0 {
        a
    } else {
        gcd(b, a % b)
    }
}

#[derive(Clone, Debug)]
pub struct Model {
    vb: f64,
    rd: f64,
    pump: f64,
    attic: f64,
    ring: f64,
    period_p: u64, // one frame = period_p / period_q cycles (lowest terms)
    period_q: u64,
    total: f64,
    a: f64,
    r: f64,
    consumed: f64,
    pub t: f64,
    flip: Option<(u32, f64)>,
    t0: Option<f64>,
    shift: f64,
    pub frame_start: Option<f64>,
    /// Last frame: cycles to spare before its vblank (None for the first).
    pub lead: Option<f64>,
    pub late: bool,
    pub res: SimResult,
}

impl Model {
    pub fn new(sd_rate: f64, fps: Fps, vb: f64, ring: usize, total: Option<usize>) -> Model {
        let p = CPU_HZ * fps.den;
        let g = gcd(p, fps.num);
        Model {
            vb,
            rd: sd_rate / CPU_HZ as f64,
            pump: 1.0 / CYC_ATTIC,
            attic: ring.saturating_sub(RING_SIZE) as f64,
            ring: ring as f64,
            period_p: p / g,
            period_q: fps.num / g,
            total: total.map_or(f64::INFINITY, |t| t as f64),
            a: 0.0,
            r: 0.0,
            consumed: 0.0,
            t: 0.0,
            flip: None,
            t0: None,
            shift: 0.0,
            frame_start: None,
            lead: None,
            late: false,
            res: SimResult {
                sd_rate,
                min_lead_s: 1e9,
                ..Default::default()
            },
        }
    }

    fn period(&self) -> f64 {
        self.period_p as f64 / self.period_q as f64
    }

    fn limit(&self) -> f64 {
        self.total.min(self.consumed + RING_SIZE as f64 + self.attic)
    }

    fn card(&mut self, dt: f64) {
        let da = (dt * self.rd).min(self.limit() - self.a);
        if da <= 0.0 {
            return;
        }
        if self.r >= self.a - 0.5 {
            self.r += da.min(self.consumed + RING_SIZE as f64 - self.r).max(0.0);
        }
        self.a += da;
    }

    fn wait(&mut self, mut dt: f64) {
        while dt > 0.0 {
            let d = dt.min(STEP);
            let reading = self.a < self.limit() - 0.5;
            self.card(d);
            let rate = if reading {
                self.pump.min(KW * self.rd)
            } else {
                self.pump
            };
            self.r += (d * rate)
                .min(self.a - self.r)
                .min(self.consumed + RING_SIZE as f64 - self.r)
                .max(0.0);
            self.t += d;
            dt -= d;
        }
    }

    fn vb_ceil(&self, x: f64) -> f64 {
        let k = (x / self.vb).floor();
        if k * self.vb >= x {
            k * self.vb
        } else {
            (k + 1.0) * self.vb
        }
    }

    /// Read n stream bytes (default: what fills the ring), then fill the ring.
    pub fn preroll(&mut self, n: Option<usize>) {
        let want = self.total.min(self.ring).min(n.map_or(RING_SIZE as f64, |n| n as f64));
        while self.a < want - 0.5 || (self.r < self.a - 0.5 && self.r < self.consumed + (RING_SIZE - SECTOR) as f64) {
            self.wait(STEP);
        }
        self.res.preroll_s = self.t / CPU_HZ as f64;
    }

    /// Stream bytes in the chip ring ahead of what has been decoded.
    pub fn ring_level(&self) -> f64 {
        self.r - self.consumed
    }

    /// Decode one chunk.  After a FRAME chunk, `lead` and `late` describe it.
    pub fn feed(&mut self, c: &Chunk) {
        let end = c.end as f64;
        while self.r < end - 0.5 {
            if self.a >= self.total && self.r >= self.a - 0.5 {
                break;
            }
            self.wait(STEP.min(8100.0));
        }
        let pic = matches!(c.kind, CH_VIDEO | CH_PALETTE | CH_FRAME | CH_UNITS);
        if pic {
            if let Some((fl, ft)) = self.flip {
                if c.frame >= 1 && fl == c.frame - 1 && ft > self.t {
                    self.wait(ft - self.t);
                }
            }
        }
        if self.frame_start.is_none() && pic {
            self.frame_start = Some(self.t);
        }
        let start = c.start as f64;
        let mut d = (c.cycles + CYC_CHUNK as u64) as f64 + (c.end - c.start) as f64 * CYC_SECTOR as f64 / SECTOR as f64;
        if self.r - start < LOW_WATER && self.a > self.r {
            let mut mv = (LOW_WATER - (self.r - start))
                .min(self.a - self.r)
                .min(start + RING_SIZE as f64 - self.r);
            let k = KD * self.rd;
            if self.a < self.limit() - 0.5 && k * CYC_ATTIC < 1.0 {
                mv = mv.min(k * d / (1.0 - k * CYC_ATTIC));
            }
            if mv > 0.0 {
                self.r += mv;
                d += mv * CYC_ATTIC;
            }
        }
        self.card(d);
        self.t += d;
        self.consumed = end;
        if c.kind != CH_FRAME {
            return;
        }
        let n = c.frame;
        let ready = self.t;
        let fs = self.frame_start.unwrap_or(ready);
        self.res.max_decode_frac = self.res.max_decode_frac.max((ready - fs) / self.period());
        self.frame_start = None;
        self.late = false;
        let Some(t0) = self.t0 else {
            let t0 = self.vb_ceil(ready + 1.0);
            self.t0 = Some(t0);
            self.flip = Some((n, t0));
            self.lead = None;
            return;
        };
        let np = n as u64 * self.period_p;
        let ceil = np.div_ceil(self.period_q) as f64;
        let due = t0 + ceil + self.shift;
        let due_vb = self.vb_ceil(due);
        let lead = due_vb - ready;
        self.lead = Some(lead);
        self.res.min_lead_s = self.res.min_lead_s.min(lead / CPU_HZ as f64);
        if ready <= due_vb {
            self.flip = Some((n, due_vb));
        } else {
            let f = self.vb_ceil(ready);
            self.flip = Some((n, f));
            self.res.stalls.push((n, (f - due_vb) / CPU_HZ as f64));
            self.shift += f - due_vb;
            self.res.late_frames += 1;
            self.late = true;
        }
    }

    pub fn result(mut self) -> SimResult {
        self.res.stall_s = self.shift / CPU_HZ as f64;
        self.res
    }
}

/// The whole stream through the model.
pub fn simulate(
    chunks: &[Chunk],
    sd_rate: f64,
    fps: Fps,
    vb: f64,
    total: Option<usize>,
    preroll: Option<usize>,
) -> SimResult {
    let total = total.unwrap_or_else(|| chunks.last().map_or(0, |c| c.end));
    let mut m = Model::new(sd_rate, fps, vb, BUFFER_SIZE, Some(total));
    m.preroll(preroll);
    for c in chunks {
        m.feed(c);
    }
    m.result()
}

/// Lowest SD rate (bytes/s) with no stalls, or None if even 8 MB/s stalls.
pub fn min_rate(chunks: &[Chunk], fps: Fps, vb: f64, preroll: Option<usize>) -> Option<f64> {
    let (mut lo, mut hi) = (50e3, 8e6);
    if simulate(chunks, hi, fps, vb, None, preroll).late_frames > 0 {
        return None;
    }
    for _ in 0..22 {
        let mid = (lo + hi) / 2.0;
        if simulate(chunks, mid, fps, vb, None, preroll).late_frames > 0 {
            lo = mid;
        } else {
            hi = mid;
        }
    }
    Some(hi)
}

/// Fewest stream bytes (a multiple of 512, at least what fills the chip ring)
/// to read before the first frame so that nothing stalls; None if none up to
/// a full buffer plays.  More preroll is not always better, and the encoder
/// tunes its frames for one preroll (`upto`), so this scans upwards in steps
/// of a quarter of a second of card data with `upto` as the last step, narrows
/// down the first step that plays, and only then looks beyond `upto`.
pub fn min_preroll(
    chunks: &[Chunk],
    sd_rate: f64,
    fps: Fps,
    vb: f64,
    total: usize,
    upto: Option<usize>,
) -> Option<usize> {
    let lo0 = total.min(RING_SIZE);
    let full = total.min(BUFFER_SIZE);
    let upto = upto.map_or(full, |u| (u / SECTOR * SECTOR).clamp(lo0, full));
    let stalls = |n: usize| simulate(chunks, sd_rate, fps, vb, Some(total), Some(n)).late_frames;
    if stalls(lo0) == 0 {
        return Some(lo0);
    }
    let step = ((sd_rate / 4.0) as usize / SECTOR * SECTOR).max(SECTOR);
    let mut lo = lo0;
    let mut found: Option<(usize, usize)> = None;
    for top in [upto, full] {
        let (mut prev, mut n) = (lo, lo);
        while n < top {
            n = ((n + step) / SECTOR * SECTOR).min(top);
            if stalls(n) == 0 {
                found = Some((prev, n));
                break;
            }
            prev = n;
        }
        if found.is_some() {
            break;
        }
        lo = top;
    }
    let (mut a, mut b) = found?;
    while b - a > SECTOR {
        let mid = (a + b) / 2 / SECTOR * SECTOR;
        if mid <= a {
            break;
        }
        if stalls(mid) > 0 {
            a = mid;
        } else {
            b = mid;
        }
    }
    Some(b)
}
