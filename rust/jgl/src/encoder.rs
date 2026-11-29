//! The Juggle65 encoder: video file in, `.JGL` stream out (mirrors
//! `jgl/encoder.py`).  Reports progress and preview frames through a
//! callback, which can cancel the run by returning false.

use crate::codec::{self, EncParams};
use crate::format::*;
use crate::media::{self, Scale, VideoReader};
use crate::quantize::{self, Quantizer, Rng};
use crate::sim::{self, Chunk, Fps, Model};
use crate::{adpcm, cbook, psid, refdec};
use anyhow::{anyhow, bail, Result};
use rayon::prelude::*;
use std::collections::BTreeMap;
use std::hash::{DefaultHasher, Hasher};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

/// Rate control: a frame must be ready at least this part of a period early...
pub const LEAD_MIN: f64 = 0.1;
/// ... with at least this much left in the chip ring.
pub const RING_LOW: f64 = 32768.0;

/// Player cost of ADPCM sound (measured on an R6 and in Xemu): each audio
/// chunk, and each piece of up to ADPCM_PIECE blocks of one channel (staged in
/// and copied out by DMA: ~1490 cycles); the blocks themselves cost what their
/// predictors cost (`adpcm::BLOCK_CYCLES`).
pub const ADPCM_CHUNK_CYC: u64 = 600;
pub const ADPCM_PIECE: u64 = 16;
pub const ADPCM_PIECE_CYC: u64 = 1500;
/// How much the ADPCM encoder favours predictors the player decodes quickly
/// (`adpcm::encode_weighted`): 2 saves about 16% of the decoding time for
/// 0.4 dB of segmental SNR (measured on 45 s of a pop song).
pub const ADPCM_ALPHA: f64 = 2.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum PaletteMode {
    /// One 256-colour palette per scene.
    Scene,
    /// One palette for the whole video.
    Global,
}

/// The picture codec.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum Codec {
    /// Exact reproduction of the quantised frames (format version 1/2).
    #[default]
    Lossless,
    /// "Cinema": lossy codebook coding (`cbook`, format version 3): far smaller streams.
    Codebook,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum Display {
    /// PAL for 25/50 fps, NTSC for 30/60.
    Auto,
    Pal,
    Ntsc,
    /// Leave the display as it is.
    Any,
}

#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct Options {
    /// "25", "50", "30" (29.97), "60" (59.94), "30x", "60x" or a number.
    pub fps: String,
    pub scale: Scale,
    /// Displayed width/height of one MEGA65 pixel.
    pub par: f64,
    pub start: Option<f64>,
    pub duration: Option<f64>,
    pub palette: PaletteMode,
    pub scene_threshold: f32,
    pub dither: f32,
    /// Temporal stabilisation (RGB units) for 8x8 tiles ...
    pub tile_t: f32,
    /// ... and no kept pixel worse than this times tile_t (0 = no cap).
    pub tile_max: f32,
    pub pix_t: f32,
    pub audio: bool,
    pub audio_rate: u32,
    pub audio_channels: u32,
    pub audio_bits: u32,
    pub audio_lead_s: f64,
    pub sid: Option<PathBuf>,
    pub sid_song: Option<u32>,
    /// SD card speed the stream must fit, bytes a second.
    pub sd_rate: f64,
    pub rate_control: bool,
    /// Longest buffering before the first frame, seconds.
    pub preroll_s: f64,
    pub checksums: bool,
    pub display: Display,
    pub title: String,
    pub lam: f64,
    /// When the card cannot keep up, stabilise still, flat background before moving,
    /// detailed, central parts (0 = treat all alike; 1, the default, loosens the
    /// thresholds of the less important half of the tiles up to 4x).
    pub focus: f32,
    /// Search every offset for exact matches to copy (MOVE/SELF): smaller streams, more decode work.
    pub match_search: bool,
    /// Smallest stabilisation region: 8 (whole 8x8 tiles), 4 (also 8x4 halves) or 2 (also 8x2).
    pub stab_block: u8,
    /// Denoise the source before quantising (0 = off; 3 by default, 6 for film or camera footage).
    pub denoise: f32,
    pub codec: Codec,
    /// Codebook codec: squared RGB error worth one byte (larger = smaller, coarser;
    /// 100 gives about 200 KB/s on grainy film at 16.67 fps).
    pub cb_lambda: f32,
}

impl Default for Options {
    fn default() -> Self {
        Options {
            fps: "25".into(),
            scale: Scale::Fit,
            par: 1.0,
            start: None,
            duration: None,
            palette: PaletteMode::Scene,
            scene_threshold: 0.45,
            dither: 8.0,
            tile_t: 4.0,
            tile_max: 2.0,
            pix_t: 2.0,
            audio: true,
            audio_rate: 22050,
            audio_channels: 1,
            audio_bits: 16,
            audio_lead_s: 0.25,
            sid: None,
            sid_song: None,
            sd_rate: 660_000.0,
            rate_control: true,
            preroll_s: 3.0,
            checksums: false,
            display: Display::Auto,
            title: String::new(),
            codec: Codec::Lossless,
            cb_lambda: 100.0,
            lam: 0.012,
            denoise: 3.0,
            stab_block: 2,
            focus: 1.0,
            match_search: false,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Phase {
    Analyse,
    Palettes,
    Audio,
    Encode,
    Verify,
    Model,
}

impl Phase {
    pub fn label(&self) -> &'static str {
        match self {
            Phase::Analyse => "Finding scenes",
            Phase::Palettes => "Building palettes",
            Phase::Audio => "Reading audio",
            Phase::Encode => "Encoding",
            Phase::Verify => "Verifying",
            Phase::Model => "Checking playback",
        }
    }
}

pub enum Event<'a> {
    Log(String),
    Progress {
        phase: Phase,
        done: usize,
        total: usize,
    },
    /// A frame as it will look (320x200 RGB, row-major).
    Preview {
        frame: usize,
        rgb: &'a [u8],
    },
}

/// Returned (as the error) when the callback cancels the run.
#[derive(Debug)]
pub struct Cancelled;

impl std::fmt::Display for Cancelled {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "cancelled")
    }
}

impl std::error::Error for Cancelled {}

#[derive(Clone, Debug, Default, serde::Serialize)]
pub struct Report {
    pub output: PathBuf,
    pub codec: Codec,
    pub frames: usize,
    pub seconds: f64,
    pub fps: f64,
    pub display: String,
    pub file_bytes: usize,
    pub video_bytes: usize,
    pub ratio: f64,
    pub avg_rate: f64,
    pub peak_frame: usize,
    pub avg_frame: f64,
    pub max_decode_cycles: u64,
    pub avg_decode_cycles: f64,
    pub ops: BTreeMap<String, u64>,
    pub rate_control_frames: usize,
    pub rate_control_levels: Vec<usize>,
    pub sim_rate: f64,
    pub sim_stalls: usize,
    pub sim_stall_s: f64,
    pub min_sd_rate: Option<f64>,
    pub preroll_s: f64,
    pub max_decode_frac: f64,
    pub scenes: usize,
    pub encode_s: f64,
}

impl Report {
    /// The same summary lines the Python encoder prints.
    pub fn summary(&self) -> Vec<String> {
        vec![
            format!(
                "wrote {}: {:.2} MB, {} frames, {:.1} s, {} ratio {:.2}:1 (video)",
                self.output.display(),
                self.file_bytes as f64 / 1e6,
                self.frames,
                self.seconds,
                if self.codec == Codec::Codebook { "Cinema" } else { "lossless" },
                self.ratio
            ),
            format!(
                "  average {:.0} KB/s, peak frame {:.1} KB, decode max {:.0}% of a frame",
                self.avg_rate / 1e3,
                self.peak_frame as f64 / 1024.0,
                self.max_decode_cycles as f64 / (CPU_HZ as f64 / self.fps) * 100.0
            ),
            format!("  verified: all {} frames decode bit-exactly", self.frames),
            format!(
                "  at {:.2} MB/s: {:.1} s of buffering, then {} stall(s), {:.0} ms; lowest SD rate without stalls: {:.2} MB/s; rate control touched {} frames",
                self.sim_rate / 1e6,
                self.preroll_s,
                self.sim_stalls,
                self.sim_stall_s * 1000.0,
                self.min_sd_rate.unwrap_or(0.0) / 1e6,
                self.rate_control_frames
            ),
        ]
    }
}

fn gcd(a: u64, b: u64) -> u64 {
    if b == 0 {
        a
    } else {
        gcd(b, a % b)
    }
}

/// "25", "30" (29.97), "60x" (exactly 60), "23.976", "24000/1001" ...
pub fn parse_fps(s: &str) -> Result<Fps> {
    let s = s.trim();
    let (num, den) = match s {
        "25" => (25, 1),
        "50" => (50, 1),
        "30" | "29.97" => (30000, 1001),
        "12.5" => (25, 2),
        "16.67" | "16.7" => (50, 3),
        "15" | "14.99" => (15000, 1001),
        "20" | "19.98" => (20000, 1001),
        "60" | "59.94" => (60000, 1001),
        "30x" => (30, 1),
        "60x" => (60, 1),
        _ => {
            if let Some((a, b)) = s.split_once('/') {
                (a.trim().parse::<u64>()?, b.trim().parse::<u64>()?)
            } else if let Some((i, f)) = s.split_once('.') {
                let den = 10u64.pow(f.len() as u32);
                (i.parse::<u64>().unwrap_or(0) * den + f.parse::<u64>()?, den)
            } else {
                (s.parse::<u64>()?, 1)
            }
        }
    };
    if num == 0 || den == 0 {
        bail!("bad frame rate {s}");
    }
    let g = gcd(num, den);
    let (num, den) = (num / g, den / g);
    if num > 65535 || den > 65535 {
        bail!("frame rate {s} cannot be stored exactly");
    }
    Ok(Fps { num, den })
}

pub fn display_for(fps: Fps, d: Display) -> Display {
    match d {
        Display::Auto => {
            if fps.num > 50 * fps.den || fps.den == 1001 || (fps.num == 30 && fps.den == 1) {
                Display::Ntsc
            } else {
                Display::Pal
            }
        }
        d => d,
    }
}

fn frame_hash(lin: &[u8]) -> u64 {
    let mut h = DefaultHasher::new();
    h.write(lin);
    h.finish()
}

/// Encode `input` to `output`.
pub fn encode(input: &Path, output: &Path, o: &Options, ev: &mut dyn FnMut(Event) -> bool) -> Result<Report> {
    let t_start = Instant::now();
    macro_rules! emit {
        ($e:expr) => {
            if !ev($e) {
                return Err(Cancelled.into());
            }
        };
    }
    macro_rules! log {
        ($($t:tt)*) => { emit!(Event::Log(format!($($t)*))) };
    }
    let fps = parse_fps(&o.fps)?;
    log!("ffmpeg: {}", media::tool("ffmpeg")?.display());
    let info = media::probe(input)?;
    let display = display_for(fps, o.display);
    let vb = if display == Display::Ntsc {
        sim::VB_NTSC
    } else {
        sim::VB_PAL
    };
    let refresh = CPU_HZ as f64 / vb;
    if fps.as_f64() > refresh + 0.01 {
        log!(
            "warning: {:.2} fps is faster than the display ({refresh:.2} Hz); frames cannot all be shown",
            fps.as_f64()
        );
    }
    let span = o.duration.unwrap_or((info.duration - o.start.unwrap_or(0.0)).max(0.0));
    let est = ((span * fps.as_f64()).ceil() as usize).max(1);
    let mut last_preview = Instant::now() - Duration::from_secs(1);

    // ---------------- pass 1: scenes and palettes
    log!("pass 1: scenes and palettes ({:.3} fps, {:?})", fps.as_f64(), o.scale);
    let mut hists: Vec<Vec<f32>> = Vec::new();
    let mut samples: Vec<Vec<[u8; 3]>> = Vec::new();
    let mut ffmpeg_errors = String::new();
    {
        let mut rd = VideoReader::open(
            input,
            (fps.num, fps.den),
            &info,
            o.scale,
            o.par,
            o.start,
            o.duration,
            o.denoise,
        )?;
        while let Some(rgb) = rd.next_frame()? {
            hists.push(quantize::coarse_hist(rgb));
            let mut s = Vec::with_capacity(2000);
            for y in (0..H).step_by(4) {
                for x in (0..W).step_by(8) {
                    let i = 3 * (y * W + x);
                    s.push([rgb[i], rgb[i + 1], rgb[i + 2]]);
                }
            }
            samples.push(s);
            let n = hists.len();
            if n % 10 == 0 {
                emit!(Event::Progress {
                    phase: Phase::Analyse,
                    done: n,
                    total: est.max(n)
                });
            }
            if last_preview.elapsed() > Duration::from_millis(200) {
                last_preview = Instant::now();
                emit!(Event::Preview { frame: n - 1, rgb });
            }
        }
        if hists.is_empty() {
            ffmpeg_errors = rd.errors();
        }
    }
    let nframes = hists.len();
    if nframes == 0 {
        if ffmpeg_errors.is_empty() {
            bail!("no frames decoded");
        }
        bail!("no frames decoded; FFmpeg says: {ffmpeg_errors}");
    }
    let cuts = match o.palette {
        PaletteMode::Global => vec![0],
        PaletteMode::Scene => quantize::scene_cuts(&hists, o.scene_threshold, 12),
    };
    let mut bounds = cuts.clone();
    bounds.push(nframes);
    let nscenes = cuts.len();
    let mut palettes: Vec<Palette> = Vec::with_capacity(nscenes);
    let batch = rayon::current_num_threads().max(1);
    emit!(Event::Progress {
        phase: Phase::Palettes,
        done: 0,
        total: nscenes
    });
    for first in (0..nscenes).step_by(batch) {
        let last = (first + batch).min(nscenes);
        let pals: Vec<Palette> = (first..last)
            .into_par_iter()
            .map(|k| {
                let mut s: Vec<[u8; 3]> = samples[bounds[k]..bounds[k + 1]].concat();
                if s.len() > 150_000 {
                    let mut rng = Rng::new(k as u64);
                    s = rng.choose(s.len(), 150_000).into_iter().map(|i| s[i]).collect();
                }
                quantize::kmeans_palette(&s, 12, 0)
            })
            .collect();
        palettes.extend(pals);
        emit!(Event::Progress {
            phase: Phase::Palettes,
            done: last,
            total: nscenes
        });
    }
    drop(samples);
    let mut scene_of = vec![0usize; nframes];
    for k in 0..nscenes {
        scene_of[bounds[k]..bounds[k + 1]].fill(k);
    }
    log!("  {nframes} frames, {nscenes} scene palette(s)");

    // ---------------- audio
    let mut flags: u8 = 0;
    let mut aud16: Vec<i16> = Vec::new();
    let mut aud8: Vec<i8> = Vec::new();
    let mut adp: Vec<Vec<u8>> = Vec::new();
    let has_audio = o.audio && info.audio.is_some();
    let (mut rate, mut freq_reg, mut lead) = (0u32, 0u32, 0usize);
    let ch = o.audio_channels.clamp(1, 2) as usize;
    // 5 = block ADPCM (5 bits a sample), decoded by the player to 16 bits
    let adpcm = o.audio_bits == 5;
    let bits = if o.audio_bits == 8 { 8 } else { 16 };
    if has_audio {
        emit!(Event::Progress {
            phase: Phase::Audio,
            done: 0,
            total: 1
        });
        (rate, freq_reg) = pick_audio_rate(o.audio_rate, 1.0);
        let mut a = media::audio_pcm(input, rate, ch as u32, o.start, o.duration)?;
        let need = frame_start_sample(nframes as u64, rate as u64, fps.num, fps.den) as usize * ch;
        a.resize(need, 0);
        if adpcm {
            adp = (0..ch)
                .into_par_iter()
                .map(|c| {
                    let x: Vec<i16> = a.iter().skip(c).step_by(ch).copied().collect();
                    adpcm::encode_weighted(&x, &mut adpcm::State::default(), ADPCM_ALPHA)
                })
                .collect();
            flags |= F_ADPCM;
        } else if bits == 16 {
            aud16 = a;
        } else {
            aud8 = media::to_8bit(&a, 1);
        }
        flags |= F_AUDIO;
        if ch == 2 {
            flags |= F_STEREO;
        }
        if bits == 16 {
            flags |= F_AUDIO16;
        }
        let bps = bits / 8;
        let ring_samples = AUDIO_RING_BYTES / bps;
        let per_frame = rate as f64 * fps.den as f64 / fps.num as f64;
        lead = ((o.audio_lead_s * fps.as_f64()).ceil() as usize).max(2);
        lead = lead.min(((ring_samples as f64 / per_frame) as usize).saturating_sub(4));
        if lead < 2 {
            bail!("audio ring too small for this rate/fps");
        }
        let fmt = if adpcm {
            "ADPCM".to_string()
        } else {
            format!("{bits} bit")
        };
        log!("  audio {rate} Hz, {ch} ch, {fmt}, lead {lead} frames");
    }
    // sound of samples [s0, s1) (ADPCM: multiples of 8, whole blocks)
    let audio_body = |s0: usize, s1: usize| -> Vec<u8> {
        if !has_audio || s1 <= s0 {
            return Vec::new();
        }
        let mut out = Vec::with_capacity((s1 - s0) * ch * 2);
        if adpcm {
            let (b0, b1) = (
                s0 / adpcm::BLOCK * adpcm::BLOCK_BYTES,
                s1 / adpcm::BLOCK * adpcm::BLOCK_BYTES,
            );
            for c in &adp {
                out.extend_from_slice(&c[b0..b1]);
            }
            return out;
        }
        for c in 0..ch {
            for s in s0..s1 {
                if bits == 16 {
                    out.extend_from_slice(&aud16[s * ch + c].to_le_bytes());
                } else {
                    out.push(aud8[s * ch + c] as u8);
                }
            }
        }
        out
    };
    let fsample = |n: usize| frame_start_sample(n.min(nframes) as u64, rate as u64, fps.num, fps.den) as usize;
    // where frame n's sound starts in the stream (ADPCM: rounded down to a block)
    let asample = |n: usize| {
        if adpcm {
            fsample(n) / adpcm::BLOCK * adpcm::BLOCK
        } else {
            fsample(n)
        }
    };
    // player cycles for an audio chunk: a DMA copy, or the decoder
    let audio_cycles = |body: &[u8]| -> u64 {
        if adpcm {
            let blocks = (body.len() / adpcm::BLOCK_BYTES) as u64;
            let pieces = blocks.div_ceil(ADPCM_PIECE) + (ch as u64 - 1);
            ADPCM_CHUNK_CYC + pieces * ADPCM_PIECE_CYC + adpcm::decode_cycles(body)
        } else {
            200 + body.len() as u64 * 2
        }
    };

    let sid = match &o.sid {
        Some(p) => {
            let s = psid::load(p, o.sid_song)?;
            if o.codec == Codec::Codebook
                && s.load as u32 <= psid::CB_RESERVED.1 as u32
                && s.end() >= psid::CB_RESERVED.0 as u32
            {
                bail!(
                    "{}: tune occupies ${:04X}-${:04X}; the Cinema player needs ${:04X}-${:04X}",
                    p.display(),
                    s.load,
                    s.end(),
                    psid::CB_RESERVED.0,
                    psid::CB_RESERVED.1
                );
            }
            flags |= F_SID;
            log!(
                "  SID '{}' by {}: ${:04X}-${:04X}, init ${:04X}, play ${:04X}, song {}, {} Hz",
                s.name,
                s.author,
                s.load,
                s.end(),
                s.init,
                s.play,
                s.start_song + 1,
                if s.speed == 1 { 60 } else { 50 }
            );
            Some(s)
        }
        None => None,
    };
    if o.checksums {
        flags |= F_CHECKSUM;
    }
    match display {
        Display::Ntsc => flags |= F_NTSC,
        Display::Pal => flags |= F_PAL,
        _ => {}
    }

    // ---------------- pass 2: quantise and encode
    log!("pass 2: quantise and encode");
    let mut stream: Vec<u8> = Vec::new();
    let mut chunks: Vec<Chunk> = Vec::new();
    let put = |stream: &mut Vec<u8>, chunks: &mut Vec<Chunk>, kind: u8, body: &[u8], frame: usize, cycles: u64| {
        let st = stream.len();
        stream.push(kind);
        stream.extend_from_slice(&(body.len() as u16).to_le_bytes());
        stream.extend_from_slice(body);
        chunks.push(Chunk {
            start: st,
            end: stream.len(),
            kind,
            frame: frame as u32,
            cycles,
        });
    };
    if let Some(s) = &sid {
        for piece in s.data.chunks(CHUNK_MAX) {
            put(&mut stream, &mut chunks, CH_SID, piece, 0, 30 + piece.len() as u64 * 2);
        }
    }
    let bps_all = (bits / 8) * ch;
    if has_audio {
        let (s0, s1) = (0, asample(lead));
        let step = if adpcm {
            CHUNK_MAX / (adpcm::BLOCK_BYTES * ch) * adpcm::BLOCK
        } else {
            (CHUNK_MAX / bps_all) & !1
        };
        let mut a = s0;
        while a < s1 {
            let b = s1.min(a + step);
            let body = audio_body(a, b);
            put(&mut stream, &mut chunks, CH_AUDIO, &body, 0, audio_cycles(&body));
            a = b;
        }
    }

    let mut bufs = [vec![0u8; FB_SIZE], vec![0u8; FB_SIZE]];
    let mut prev_idx: Option<Vec<u8>> = None;
    let mut prev_src: Option<Vec<u8>> = None;
    let mut q: Option<Quantizer> = None;
    let mut q_scene = usize::MAX;
    let mut hashes: Vec<u64> = Vec::with_capacity(nframes);
    let mut stats_bytes: Vec<usize> = Vec::with_capacity(nframes);
    let mut stats_cycles: Vec<u64> = Vec::with_capacity(nframes);
    let mut op_tot: BTreeMap<String, u64> = BTreeMap::new();
    // rate control: a leaky bucket of how far reading is ahead of decoding ...
    let pre_max = (RING_SIZE as f64).max(o.preroll_s * o.sd_rate);
    let mut level = pre_max.min(BUFFER_SIZE as f64);
    let per_frame_in = o.sd_rate / fps.as_f64();
    let period_cyc = CPU_HZ as f64 / fps.as_f64();
    let sd_cyc = per_frame_in / SECTOR as f64 * codec::CYC_SECTOR as f64 + per_frame_in * codec::CYC_ATTIC;
    let budget = 0.85 * period_cyc - sd_cyc;
    let margin = (2 * CHUNK_MAX) as f64;
    let t_levels: Vec<f32> = if o.tile_t > 0.0 {
        [1.0, 2.0, 4.0, 8.0, 16.0, 1e6].iter().map(|m| o.tile_t * m).collect()
    } else {
        vec![0.0]
    };
    let mut rc_hits = 0usize;
    let mut rc_levels = vec![0usize; t_levels.len()];
    // ... and the playback model itself, frame by frame
    let planned_preroll = (pre_max.min(BUFFER_SIZE as f64) as usize) / SECTOR * SECTOR;
    let mut model = Model::new(o.sd_rate, fps, vb, BUFFER_SIZE, None);
    model.preroll(Some(planned_preroll));
    let mut fed = 0usize;
    let mut cbe = cbook::Encoder::default();
    let mut q0: Option<Quantizer> = None;
    if o.codec == Codec::Codebook {
        rc_levels.resize(rc_levels.len().max(5), 0);
    }

    let mut rd = VideoReader::open(
        input,
        (fps.num, fps.den),
        &info,
        o.scale,
        o.par,
        o.start,
        o.duration,
        o.denoise,
    )?;
    let mut n = 0usize;
    while n < nframes {
        let Some(rgb) = rd.next_frame()? else { break };
        let rgb = rgb.to_vec();
        let sc = scene_of[n];
        let new_pal = sc != q_scene;
        if new_pal {
            q = Some(Quantizer::new(&palettes[sc], o.dither));
            q_scene = sc;
        }
        let qz = q.as_ref().unwrap();
        if o.codec == Codec::Codebook {
            if new_pal {
                q0 = Some(Quantizer::new(&palettes[sc], 0.0));
            }
            let q0r = q0.as_ref().unwrap();
            level = (BUFFER_SIZE as f64).min(level + per_frame_in);
            let (bi, fi) = (n & 1, (n + 1) & 1);
            let abody = audio_body(asample(n + lead), asample(n + lead + 1));
            let fixed = if abody.is_empty() { 0 } else { 3 + abody.len() }
                + if new_pal { 3 + 768 } else { 0 }
                + 3
                + if o.checksums { 8 } else { 0 };
            let ntries = if o.rate_control { 5 } else { 1 };
            let mut chosen = None;
            for ti in 0..ntries {
                let mut e = cbe.clone();
                let lam = o.cb_lambda * (1u32 << ti) as f32;
                let f = e.frame(&rgb, q0r, new_pal, &bufs[fi], &bufs[bi], lam);
                let size = fixed + f.chunks.iter().map(|c| 3 + c.1.len()).sum::<usize>();
                let fits = ti == ntries - 1
                    || (size as f64 <= level - margin && {
                        let mut m = model.clone();
                        for c in &chunks[fed..] {
                            m.feed(c);
                        }
                        let mut p = stream.len();
                        let mut parts: Vec<(u8, usize, u64)> = Vec::new();
                        if !abody.is_empty() {
                            parts.push((CH_AUDIO, abody.len(), audio_cycles(&abody)));
                        }
                        if new_pal {
                            parts.push((CH_PALETTE, 768, 2500));
                        }
                        for (t, b, cyc) in &f.chunks {
                            parts.push((*t, b.len(), *cyc));
                        }
                        parts.push((CH_FRAME, if o.checksums { 8 } else { 0 }, 40));
                        for (kind, blen, cyc) in parts {
                            m.feed(&Chunk {
                                start: p,
                                end: p + 3 + blen,
                                kind,
                                frame: n as u32,
                                cycles: cyc,
                            });
                            p += 3 + blen;
                        }
                        m.lead.map_or(true, |l| {
                            !m.late && l >= LEAD_MIN * period_cyc && m.ring_level() >= RING_LOW
                        })
                    });
                if fits {
                    chosen = Some((ti, e, f, size));
                    break;
                }
            }
            let (ti, e, f, size) = chosen.ok_or_else(|| anyhow!("internal: no frame chosen"))?;
            cbe = e;
            if ti > 0 {
                rc_hits += 1;
            }
            rc_levels[ti] += 1;
            level -= size as f64;
            if !abody.is_empty() {
                put(&mut stream, &mut chunks, CH_AUDIO, &abody, n, audio_cycles(&abody));
            }
            if new_pal {
                put(&mut stream, &mut chunks, CH_PALETTE, &palette_regs(&qz.pal), n, 2500);
            }
            let mut cyc = 0u64;
            for (t, b, c) in &f.chunks {
                put(&mut stream, &mut chunks, *t, b, n, *c);
                cyc += c;
            }
            let (s1, s2) = checksum(&f.lin);
            let fbody: Vec<u8> = if o.checksums {
                [s1.to_le_bytes(), s2.to_le_bytes()].concat()
            } else {
                Vec::new()
            };
            put(&mut stream, &mut chunks, CH_FRAME, &fbody, n, 40);
            for c in &chunks[fed..] {
                model.feed(c);
            }
            fed = chunks.len();
            hashes.push(frame_hash(&f.lin));
            stats_bytes.push(size);
            stats_cycles.push(cyc);
            for (k, v) in [
                "units kept",
                "units copied",
                "halves detailed",
                "halves smooth",
                "halves raw",
            ]
            .iter()
            .zip(f.stats)
            {
                *op_tot.entry(k.to_string()).or_insert(0) += v as u64;
            }
            *op_tot.entry("codebook entries".into()).or_insert(0) += f.entries as u64;
            if last_preview.elapsed() > Duration::from_millis(150) {
                last_preview = Instant::now();
                emit!(Event::Preview {
                    frame: n,
                    rgb: &refdec::frame_rgb(&f.lin, Some(&palette_regs(&qz.pal))),
                });
            }
            bufs[bi] = f.lin;
            n += 1;
            if n % 5 == 0 || n == nframes {
                emit!(Event::Progress {
                    phase: Phase::Encode,
                    done: n,
                    total: nframes
                });
            }
            continue;
        }
        let fresh = qz.map(&rgb);
        let weights = quantize::focus_weights(&rgb, prev_src.as_deref(), o.focus);
        level = (BUFFER_SIZE as f64).min(level + per_frame_in);
        let (bi, fi) = (n & 1, (n + 1) & 1);
        let abody = audio_body(asample(n + lead), asample(n + lead + 1));
        let fixed = if abody.is_empty() { 0 } else { 3 + abody.len() }
            + if new_pal { 3 + 768 } else { 0 }
            + 3
            + if o.checksums { 8 } else { 0 };
        let ntries = if o.rate_control && !new_pal { t_levels.len() } else { 1 };
        let mut lam = o.lam;
        let mut chosen = None;
        for ti in 0..ntries {
            let tt = t_levels[ti];
            let pix = if ti == 0 { o.pix_t } else { o.pix_t * (ti + 1) as f32 };
            let tmax = if o.tile_max > 0.0 { Some(tt * o.tile_max) } else { None };
            let idx = qz.stabilise(
                &rgb,
                &fresh,
                prev_idx.as_deref(),
                tt,
                pix,
                tmax,
                o.stab_block as usize,
                Some(&weights),
            );
            let t = to_linear(&idx);
            let enc = |lam: f64| {
                codec::encode_frame(
                    &t,
                    &bufs[bi],
                    &bufs[fi],
                    &EncParams {
                        lam,
                        search: o.match_search,
                        ..Default::default()
                    },
                )
            };
            let (mut ops, mut st) = enc(lam);
            while st.cycles as f64 > budget && lam < 1.0 {
                lam *= 2.0;
                (ops, st) = enc(lam);
            }
            let bodies = codec::ops_to_chunks(&codec::finalize_masks(ops, &bufs[bi]), CHUNK_MAX);
            let size = fixed + bodies.iter().map(|b| 3 + b.len()).sum::<usize>();
            let last = ti == ntries - 1;
            let fits = last
                || (size as f64 <= level - margin && {
                    if ntries == 1 {
                        true
                    } else {
                        // run the frame through a copy of the model
                        let mut m = model.clone();
                        for c in &chunks[fed..] {
                            m.feed(c);
                        }
                        let mut p = stream.len();
                        let mut parts: Vec<(u8, usize, u64)> = Vec::new();
                        if !abody.is_empty() {
                            parts.push((CH_AUDIO, abody.len(), audio_cycles(&abody)));
                        }
                        if new_pal {
                            parts.push((CH_PALETTE, 768, 2500));
                        }
                        let tot = bodies.iter().map(|b| b.len()).sum::<usize>().max(1) as u64;
                        for b in &bodies {
                            parts.push((CH_VIDEO, b.len(), st.cycles * b.len() as u64 / tot));
                        }
                        parts.push((CH_FRAME, if o.checksums { 8 } else { 0 }, 40));
                        for (kind, blen, cyc) in parts {
                            m.feed(&Chunk {
                                start: p,
                                end: p + 3 + blen,
                                kind,
                                frame: n as u32,
                                cycles: cyc,
                            });
                            p += 3 + blen;
                        }
                        m.lead.map_or(true, |l| {
                            !m.late && l >= LEAD_MIN * period_cyc && m.ring_level() >= RING_LOW
                        })
                    }
                });
            if fits {
                chosen = Some((ti, idx, t, bodies, st, size));
                break;
            }
        }
        let (ti, idx, t, bodies, st, size) = chosen.ok_or_else(|| anyhow!("internal: no frame chosen"))?;
        if ti > 0 {
            rc_hits += 1;
        }
        rc_levels[ti] += 1;
        level -= size as f64;
        if !abody.is_empty() {
            put(&mut stream, &mut chunks, CH_AUDIO, &abody, n, audio_cycles(&abody));
        }
        if new_pal {
            put(&mut stream, &mut chunks, CH_PALETTE, &palette_regs(&qz.pal), n, 2500);
        }
        let tot = bodies.iter().map(|b| b.len()).sum::<usize>().max(1) as u64;
        for b in &bodies {
            put(
                &mut stream,
                &mut chunks,
                CH_VIDEO,
                b,
                n,
                st.cycles * b.len() as u64 / tot,
            );
        }
        let (s1, s2) = checksum(&t);
        let fbody: Vec<u8> = if o.checksums {
            [s1.to_le_bytes(), s2.to_le_bytes()].concat()
        } else {
            Vec::new()
        };
        put(&mut stream, &mut chunks, CH_FRAME, &fbody, n, 40);
        for c in &chunks[fed..] {
            model.feed(c);
        }
        fed = chunks.len();
        hashes.push(frame_hash(&t));
        bufs[bi] = t;
        stats_bytes.push(size);
        stats_cycles.push(st.cycles);
        for (k, v) in &st.ops {
            *op_tot.entry(k.to_string()).or_insert(0) += *v as u64;
        }
        if last_preview.elapsed() > Duration::from_millis(150) {
            last_preview = Instant::now();
            let mut prgb = Vec::with_capacity(FB_SIZE * 3);
            for &i in &idx {
                prgb.extend_from_slice(&qz.pal[i as usize]);
            }
            emit!(Event::Preview { frame: n, rgb: &prgb });
        }
        prev_idx = Some(idx);
        prev_src = Some(rgb.clone());
        n += 1;
        if n % 5 == 0 || n == nframes {
            emit!(Event::Progress {
                phase: Phase::Encode,
                done: n,
                total: nframes
            });
        }
    }
    drop(rd);
    let nframes = hashes.len();
    put(&mut stream, &mut chunks, CH_END, &[], nframes, 0);

    // preroll: the fewest bytes to read before the first frame with no stall
    emit!(Event::Progress {
        phase: Phase::Model,
        done: 0,
        total: 3
    });
    let total = stream.len();
    let preroll = sim::min_preroll(&chunks, o.sd_rate, fps, vb, total, Some(planned_preroll)).unwrap_or_else(|| {
        let p = (total as f64).min(pre_max) as usize / SECTOR * SECTOR;
        if p == 0 {
            total.min(RING_SIZE)
        } else {
            p
        }
    });
    let (q_, r_, n_) = frame_clock(fps.num as u32, fps.den as u32);
    let title = if o.title.is_empty() {
        input
            .file_name()
            .map(|s| s.to_string_lossy().chars().take(24).collect())
            .unwrap_or_default()
    } else {
        o.title.clone()
    };
    let hdr = Header {
        version: VERSION,
        flags,
        fps_num: fps.num as u16,
        fps_den: fps.den as u16,
        frames: nframes as u32,
        audio_rate: rate,
        audio_freq: freq_reg,
        audio_lead: lead as u8,
        stream_len: stream.len() as u32,
        preroll: preroll as u32,
        chunk_max: CHUNK_MAX as u16,
        sid_load: sid.as_ref().map_or(0, |s| s.load),
        sid_init: sid.as_ref().map_or(0, |s| s.init),
        sid_play: sid.as_ref().map_or(0, |s| s.play),
        sid_song: sid.as_ref().map_or(0, |s| s.start_song),
        sid_speed: sid.as_ref().map_or(0, |s| s.speed),
        sid_len: sid.as_ref().map_or(0, |s| s.data.len() as u16),
        title,
        clk_q: q_,
        clk_r: r_ as u16,
        clk_n: n_ as u16,
        codec: if o.codec == Codec::Codebook {
            CODEC_CODEBOOK
        } else {
            CODEC_LOSSLESS
        },
    };
    let mut data = hdr.pack();
    data.resize(SECTOR, 0);
    data.extend_from_slice(&stream);
    data.resize(data.len().div_ceil(SECTOR) * SECTOR, 0); // the player never reads past the file
    std::fs::write(output, &data)?;

    // ---------------- verify: decode the file and compare every frame
    let mut ok = 0usize;
    let mut cancelled = false;
    refdec::decode(&data, |e| {
        if let refdec::Event::Frame { n, lin, .. } = e {
            if frame_hash(lin) != hashes[n as usize] {
                bail!("VERIFY FAILED: frame {n} does not match");
            }
            ok += 1;
            if ok % 50 == 0
                && !ev(Event::Progress {
                    phase: Phase::Verify,
                    done: ok,
                    total: nframes,
                })
            {
                cancelled = true;
                bail!(Cancelled);
            }
        }
        Ok(())
    })
    .map_err(|e| if cancelled { anyhow::Error::new(Cancelled) } else { e })?;
    if ok != nframes {
        bail!("VERIFY FAILED: decoded {ok} of {nframes} frames");
    }

    emit!(Event::Progress {
        phase: Phase::Model,
        done: 1,
        total: 3
    });
    let r = sim::simulate(&chunks, o.sd_rate, fps, vb, None, Some(preroll));
    emit!(Event::Progress {
        phase: Phase::Model,
        done: 2,
        total: 3
    });
    let mr = sim::min_rate(&chunks, fps, vb, Some(preroll));
    emit!(Event::Progress {
        phase: Phase::Model,
        done: 3,
        total: 3
    });
    let secs = nframes as f64 / fps.as_f64();
    let vid: usize = chunks
        .iter()
        .filter(|c| matches!(c.kind, CH_VIDEO | CH_FRAME | CH_PALETTE | CH_CBOOK | CH_UNITS))
        .map(|c| c.end - c.start)
        .sum();
    let report = Report {
        output: output.to_path_buf(),
        codec: o.codec,
        frames: nframes,
        seconds: secs,
        fps: fps.as_f64(),
        display: format!("{display:?}").to_lowercase(),
        file_bytes: data.len(),
        video_bytes: vid,
        ratio: (nframes * FB_SIZE) as f64 / vid.max(1) as f64,
        avg_rate: stream.len() as f64 / secs,
        peak_frame: stats_bytes.iter().copied().max().unwrap_or(0),
        avg_frame: stats_bytes.iter().sum::<usize>() as f64 / nframes.max(1) as f64,
        max_decode_cycles: stats_cycles.iter().copied().max().unwrap_or(0),
        avg_decode_cycles: stats_cycles.iter().sum::<u64>() as f64 / nframes.max(1) as f64,
        ops: op_tot,
        rate_control_frames: rc_hits,
        rate_control_levels: rc_levels,
        sim_rate: o.sd_rate,
        sim_stalls: r.stalls.len(),
        sim_stall_s: r.stall_s,
        min_sd_rate: mr,
        preroll_s: r.preroll_s,
        max_decode_frac: r.max_decode_frac,
        scenes: nscenes,
        encode_s: t_start.elapsed().as_secs_f64(),
    };
    for line in report.summary() {
        log!("{line}");
    }
    Ok(report)
}
