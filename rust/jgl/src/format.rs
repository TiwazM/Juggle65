//! Juggle65 container and bitstream definitions (see DESIGN.md and
//! `jgl/format.py`, which this mirrors).
//!
//! Sector 0 of a `.JGL` file is the header; the chunk stream starts at byte
//! 512.  A chunk is a type byte, a 2-byte little-endian body length and the
//! body.  Frame buffers are VIC-IV full-colour 8x8 tiles laid out column-major:
//! the byte of pixel (x, y) is at `(x>>3)*1600 + y*8 + (x&7)`.

use anyhow::{bail, Result};

pub const W: usize = 320;
pub const H: usize = 200;
pub const FB_SIZE: usize = W * H;
pub const STRIP: usize = 8 * H;

pub const RING_SIZE: usize = 0x20000;
pub const ATTIC_SIZE: usize = 0x70_0000;
pub const BUFFER_SIZE: usize = RING_SIZE + ATTIC_SIZE;
pub const AUDIO_RING_BYTES: usize = 0x6000;
pub const CHUNK_MAX: usize = 8192;
pub const SECTOR: usize = 512;

pub const CH_VIDEO: u8 = 0x01;
pub const CH_AUDIO: u8 = 0x02;
pub const CH_PALETTE: u8 = 0x03;
pub const CH_FRAME: u8 = 0x04;
pub const CH_SID: u8 = 0x05;
/// Codebook codec (version 3): a codebook update, and the frame's units.
pub const CH_CBOOK: u8 = 0x06;
pub const CH_UNITS: u8 = 0x07;
pub const CH_END: u8 = 0xFF;

pub const OP_SKIP: u8 = 0;
pub const OP_LIT: u8 = 1;
pub const OP_FILL: u8 = 2;
pub const OP_PREV: u8 = 3;
pub const OP_MOVE: u8 = 4;
pub const OP_MASK: u8 = 5;
pub const OP_SELF: u8 = 6;
pub const OP_EXT: u8 = 7;
pub const EXT_END: u8 = 0;
pub const OP_NAMES: [&str; 8] = ["SKIP", "LIT", "FILL", "PREV", "MOVE", "MASK", "SELF", "EXT"];

pub const F_AUDIO: u8 = 0x01;
pub const F_STEREO: u8 = 0x02;
pub const F_AUDIO16: u8 = 0x04;
pub const F_SID: u8 = 0x08;
pub const F_CHECKSUM: u8 = 0x10;
pub const F_NTSC: u8 = 0x20;
pub const F_PAL: u8 = 0x40;
/// Audio chunks hold block ADPCM (see `adpcm`), played as 16-bit; such files
/// are version 2.
pub const F_ADPCM: u8 = 0x80;

pub const MAGIC: &[u8; 4] = b"JUGL";
/// The newest format version (2: block ADPCM sound, 3: the codebook codec).
/// A file gets the lowest version that covers it, so older players read what
/// they can.
pub const VERSION: u8 = 3;
/// Header byte `$4B`: the picture codec.
pub const CODEC_LOSSLESS: u8 = 0;
pub const CODEC_CODEBOOK: u8 = 1;
pub const CPU_HZ: u64 = 40_500_000;
pub const HEADER_SIZE: usize = 76;

pub fn len_hdr_size(n: usize) -> usize {
    if n <= 29 {
        1
    } else if n <= 285 {
        2
    } else {
        3
    }
}

/// Header bytes of an op of length n (1..=65535).
pub fn op_header(op: u8, n: usize, out: &mut Vec<u8>) {
    debug_assert!((1..=0xFFFF).contains(&n));
    if n <= 29 {
        out.push((op << 5) | n as u8);
    } else if n <= 285 {
        out.push((op << 5) | 30);
        out.push((n - 30) as u8);
    } else {
        out.push((op << 5) | 31);
        out.push((n & 0xFF) as u8);
        out.push((n >> 8) as u8);
    }
}

/// Row-major 320x200 image -> column-major FCM order.
pub fn to_linear(img: &[u8]) -> Vec<u8> {
    let mut lin = vec![0u8; FB_SIZE];
    for y in 0..H {
        for x in 0..W {
            lin[(x >> 3) * STRIP + y * 8 + (x & 7)] = img[y * W + x];
        }
    }
    lin
}

pub fn from_linear(lin: &[u8]) -> Vec<u8> {
    let mut img = vec![0u8; FB_SIZE];
    for y in 0..H {
        for x in 0..W {
            img[y * W + x] = lin[(x >> 3) * STRIP + y * 8 + (x & 7)];
        }
    }
    img
}

/// Fletcher-like 2x32-bit sum over the frame buffer as little-endian dwords:
/// exactly what the player computes in verify builds.
pub fn checksum(lin: &[u8]) -> (u32, u32) {
    let mut s1: u32 = 0;
    let mut s2: u32 = 0;
    for c in lin.chunks_exact(4) {
        s1 = s1.wrapping_add(u32::from_le_bytes([c[0], c[1], c[2], c[3]]));
        s2 = s2.wrapping_add(s1);
    }
    (s1, s2)
}

pub type Palette = [[u8; 3]; 256];

fn swap(v: u8) -> u8 {
    v.rotate_left(4)
}

/// 768 bytes of MEGA65 palette registers (red, green, blue blocks; nybbles
/// swapped; bit 4 of red is a flag, so red has 7 bits).
pub fn palette_regs(pal: &Palette) -> Vec<u8> {
    let mut out = Vec::with_capacity(768);
    out.extend(pal.iter().map(|c| swap(c[0] & 0xFE) & 0xEF));
    out.extend(pal.iter().map(|c| swap(c[1])));
    out.extend(pal.iter().map(|c| swap(c[2])));
    out
}

pub fn regs_to_palette(regs: &[u8]) -> Palette {
    let mut pal = [[0u8; 3]; 256];
    for i in 0..256 {
        pal[i] = [swap(regs[i] & 0xEF), swap(regs[256 + i]), swap(regs[512 + i])];
    }
    pal
}

/// The colour the MEGA65 actually shows for an RGB palette entry.
pub fn mega65_colour(pal: &Palette) -> Palette {
    let mut p = *pal;
    for c in p.iter_mut() {
        c[0] &= 0xFE;
    }
    p
}

/// Audio DMA frequency register: sample rate = reg * CPU_HZ / 2^24.
pub fn audio_freq_reg(rate: u32) -> u32 {
    (rate as f64 * (1u64 << 24) as f64 / CPU_HZ as f64).round_ties_even() as u32
}

/// (rate, reg): a register value near `target` whose real rate is within
/// `max_ppm` of a whole number of Hz, so audio resampled to that rate cannot
/// drift against the CPU-locked video clock.
pub fn pick_audio_rate(target: u32, max_ppm: f64) -> (u32, u32) {
    let f0 = audio_freq_reg(target) as i64;
    let mut best: Option<(f64, u32, u32)> = None;
    for f in (f0 - 2000).max(1)..=f0 + 2000 {
        let r = f as f64 * CPU_HZ as f64 / (1u64 << 24) as f64;
        let ppm = (r - r.round_ties_even()).abs() / r * 1e6;
        let dist = (r - target as f64).abs();
        if ppm <= max_ppm && best.map_or(true, |b| dist < b.0) {
            best = Some((dist, r.round_ties_even() as u32, f as u32));
        }
    }
    match best {
        Some((_, r, f)) => (r, f),
        None => (
            (f0 as f64 * CPU_HZ as f64 / (1u64 << 24) as f64).round_ties_even() as u32,
            f0 as u32,
        ),
    }
}

/// One frame in CPU cycles as (q, r, n): q + r/n.
pub fn frame_clock(fps_num: u32, fps_den: u32) -> (u32, u32, u32) {
    let tot = CPU_HZ * fps_den as u64;
    ((tot / fps_num as u64) as u32, (tot % fps_num as u64) as u32, fps_num)
}

/// First audio sample of video frame n.
pub fn frame_start_sample(n: u64, rate: u64, fps_num: u64, fps_den: u64) -> u64 {
    n * rate * fps_den / fps_num
}

#[derive(Clone, Debug, Default, serde::Serialize)]
pub struct Header {
    pub version: u8,
    pub flags: u8,
    pub fps_num: u16,
    pub fps_den: u16,
    pub frames: u32,
    pub audio_rate: u32,
    pub audio_freq: u32,
    pub audio_lead: u8,
    pub stream_len: u32,
    pub preroll: u32,
    pub chunk_max: u16,
    pub sid_load: u16,
    pub sid_init: u16,
    pub sid_play: u16,
    pub sid_song: u8,
    pub sid_speed: u8,
    pub sid_len: u16,
    pub title: String,
    pub clk_q: u32,
    pub clk_r: u16,
    pub clk_n: u16,
    pub codec: u8,
}

impl Header {
    /// The lowest format version that covers this file.
    pub fn min_version(&self) -> u8 {
        if self.codec != CODEC_LOSSLESS {
            3
        } else if self.flags & F_ADPCM != 0 {
            2
        } else {
            1
        }
    }

    pub fn pack(&self) -> Vec<u8> {
        let mut b = Vec::with_capacity(HEADER_SIZE);
        b.extend_from_slice(MAGIC);
        b.push(self.min_version());
        b.push(self.flags);
        b.extend_from_slice(&self.fps_num.to_le_bytes());
        b.extend_from_slice(&self.fps_den.to_le_bytes());
        b.extend_from_slice(&self.frames.to_le_bytes());
        b.extend_from_slice(&self.audio_rate.to_le_bytes());
        b.extend_from_slice(&self.audio_freq.to_le_bytes());
        b.push(self.audio_lead);
        b.extend_from_slice(&self.stream_len.to_le_bytes());
        b.extend_from_slice(&self.preroll.to_le_bytes());
        b.extend_from_slice(&self.chunk_max.to_le_bytes());
        b.extend_from_slice(&self.sid_load.to_le_bytes());
        b.extend_from_slice(&self.sid_init.to_le_bytes());
        b.extend_from_slice(&self.sid_play.to_le_bytes());
        b.push(self.sid_song);
        b.push(self.sid_speed);
        b.extend_from_slice(&self.sid_len.to_le_bytes());
        let mut t: Vec<u8> = self
            .title
            .chars()
            .map(|c| if c.is_ascii() { c as u8 } else { b'?' })
            .collect();
        t.truncate(24);
        t.resize(24, 0);
        b.extend_from_slice(&t);
        b.extend_from_slice(&self.clk_q.to_le_bytes());
        b.extend_from_slice(&self.clk_r.to_le_bytes());
        b.extend_from_slice(&self.clk_n.to_le_bytes());
        b.push(self.codec);
        debug_assert_eq!(b.len(), HEADER_SIZE);
        b
    }

    pub fn unpack(b: &[u8]) -> Result<Header> {
        if b.len() < HEADER_SIZE || &b[0..4] != MAGIC {
            bail!("not a Juggle65 file");
        }
        if b[4] > VERSION {
            bail!("made by a newer Juggle65 (format version {})", b[4]);
        }
        let u16_ = |o: usize| u16::from_le_bytes([b[o], b[o + 1]]);
        let u32_ = |o: usize| u32::from_le_bytes([b[o], b[o + 1], b[o + 2], b[o + 3]]);
        let title_raw = &b[43..67];
        let end = title_raw.iter().position(|&c| c == 0).unwrap_or(24);
        Ok(Header {
            version: b[4],
            flags: b[5],
            fps_num: u16_(6),
            fps_den: u16_(8),
            frames: u32_(10),
            audio_rate: u32_(14),
            audio_freq: u32_(18),
            audio_lead: b[22],
            stream_len: u32_(23),
            preroll: u32_(27),
            chunk_max: u16_(31),
            sid_load: u16_(33),
            sid_init: u16_(35),
            sid_play: u16_(37),
            sid_song: b[39],
            sid_speed: b[40],
            sid_len: u16_(41),
            title: String::from_utf8_lossy(&title_raw[..end]).into_owned(),
            clk_q: u32_(67),
            clk_r: u16_(71),
            clk_n: u16_(73),
            codec: b[75],
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn linear_round_trip() {
        let img: Vec<u8> = (0..FB_SIZE).map(|i| (i * 7 % 251) as u8).collect();
        assert_eq!(from_linear(&to_linear(&img)), img);
    }

    #[test]
    fn version_follows_adpcm() {
        let mut h = Header::default();
        assert_eq!(h.pack()[4], 1);
        h.flags = F_AUDIO | F_AUDIO16 | F_ADPCM;
        let b = h.pack();
        assert_eq!(b[4], 2);
        assert_eq!(Header::unpack(&b).unwrap().version, 2);
        let mut newer = b.clone();
        newer[4] = VERSION + 1;
        assert!(Header::unpack(&newer).is_err());
    }

    #[test]
    fn audio_rate_matches_python() {
        // jgl.format.pick_audio_rate(22050) == (22018, 9121)
        assert_eq!(pick_audio_rate(22050, 1.0), (22018, 9121));
        assert_eq!(pick_audio_rate(44100, 1.0), (44106, 18271));
        assert_eq!(pick_audio_rate(11025, 1.0), (11044, 4575));
    }

    #[test]
    fn header_round_trip() {
        let h = Header {
            flags: 0x55,
            fps_num: 25,
            fps_den: 1,
            frames: 1234,
            title: "Test".into(),
            clk_q: 1620000,
            ..Default::default()
        };
        let p = h.pack();
        assert_eq!(p.len(), HEADER_SIZE);
        let u = Header::unpack(&p).unwrap();
        assert_eq!(
            (u.flags, u.fps_num, u.frames, u.title.as_str(), u.clk_q),
            (0x55, 25, 1234, "Test", 1620000)
        );
    }
}
