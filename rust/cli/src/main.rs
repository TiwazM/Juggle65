//! juggle65: lossless 320x200x256 video for the stock MEGA65.

use anyhow::{bail, Result};
use clap::{Parser, Subcommand, ValueEnum};
use jgl::encoder::{self, Display, Event, Options, PaletteMode};
use jgl::format::*;
use jgl::media::Scale;
use jgl::player::{build_player, Build};
use std::io::{IsTerminal, Write};
use std::path::{Path, PathBuf};

#[derive(Parser)]
#[command(
    name = "juggle65",
    version,
    about = "Juggle65: lossless 320x200x256 video for the stock MEGA65"
)]
struct Cli {
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Clone, Copy, ValueEnum)]
enum ScaleArg {
    Fit,
    Fill,
    Stretch,
}

#[derive(Clone, Copy, PartialEq, Eq, ValueEnum)]
enum CodecArg {
    /// Exact frames (format version 1/2)
    Lossless,
    /// Lossy codebook coding: far smaller streams, softer picture (version 3, its own player)
    #[value(alias = "codebook")]
    Cinema,
}

#[derive(Clone, Copy, ValueEnum)]
enum PaletteArg {
    Scene,
    Global,
}

#[derive(Clone, Copy, ValueEnum)]
enum DisplayArg {
    Auto,
    Pal,
    Ntsc,
    Any,
}

#[derive(Subcommand)]
enum Cmd {
    /// Encode a video file into a Juggle65 stream
    Encode {
        input: PathBuf,
        #[arg(short, long)]
        output: Option<PathBuf>,
        /// PAL: 12.5, 16.67, 25, 50.  NTSC: 15, 20, 30, 60 (= 14.99 ... 59.94; 30x/60x exact)
        #[arg(long, default_value = "25")]
        fps: String,
        #[arg(long, value_enum, default_value = "fit")]
        scale: ScaleArg,
        /// Displayed width/height of one MEGA65 pixel
        #[arg(long, default_value_t = 1.0)]
        par: f64,
        #[arg(long)]
        start: Option<f64>,
        #[arg(long)]
        duration: Option<f64>,
        #[arg(long, value_enum, default_value = "scene")]
        palette: PaletteArg,
        #[arg(long, default_value_t = 0.45)]
        scene_threshold: f32,
        /// Ordered dither strength, 0 = off
        #[arg(long, default_value_t = 8.0)]
        dither: f32,
        /// Stabilise still, flat background before moving, detailed, central parts (0 = off)
        #[arg(long, default_value_t = 1.0)]
        focus: f32,
        /// Search every offset for exact matches to copy (smaller streams, more decode work)
        #[arg(long)]
        match_search: bool,
        /// Decode cost weight (bytes per 1000 CPU cycles); lower = smaller streams, slower decoding
        #[arg(long, default_value_t = 12.0)]
        lam: f64,
        /// Smallest stabilisation region: 8 (8x8 tiles), 4 (also 8x4) or 2 (also 8x2)
        #[arg(long, default_value_t = 2, value_parser = clap::value_parser!(u8).range(2..=8))]
        stab_block: u8,
        /// Denoise the source first (0 = off; 6 suits film or camera footage)
        #[arg(long, default_value_t = 3.0)]
        denoise: f32,
        /// Picture codec
        #[arg(long, value_enum, default_value_t = CodecArg::Lossless)]
        codec: CodecArg,
        /// Cinema codec: larger = smaller and coarser (100: ~200 KB/s on grainy film at 16.67 fps)
        #[arg(long, visible_alias = "cb-lambda", default_value_t = 100.0)]
        coarseness: f32,
        /// Tile stabilisation threshold
        #[arg(long, default_value_t = 4.0)]
        stabilise: f32,
        #[arg(long, default_value_t = 2.0)]
        pixel_stabilise: f32,
        /// A tile is kept only if no pixel gets worse than this times --stabilise (0 = no cap)
        #[arg(long, default_value_t = 2.0)]
        stabilise_max: f32,
        #[arg(long)]
        no_audio: bool,
        #[arg(long, default_value_t = 22050)]
        audio_rate: u32,
        /// Sound format: 16 or 8 (PCM), or 5 (block ADPCM: 5 bits a sample, played as 16-bit)
        #[arg(long, default_value_t = 16, value_parser = parse_audio_bits)]
        audio_bits: u32,
        #[arg(long)]
        stereo: bool,
        /// PSID tune to play during the video
        #[arg(long)]
        sid: Option<PathBuf>,
        #[arg(long)]
        sid_song: Option<u32>,
        /// SD card read speed to fit, MB/s (an R6 delivers 0.69-0.77 during playback)
        #[arg(long, default_value_t = 0.66)]
        sd_rate: f64,
        /// Longest buffering before playback starts, seconds
        #[arg(long, default_value_t = 3.0)]
        preroll: f64,
        #[arg(long)]
        no_rate_control: bool,
        /// Per-frame checksums for verify players
        #[arg(long)]
        checksums: bool,
        #[arg(long, value_enum, default_value = "auto")]
        display: DisplayArg,
        #[arg(long)]
        title: Option<String>,
        /// Write a JSON report
        #[arg(long)]
        report: Option<PathBuf>,
        /// Also write a player PRG for this file
        #[arg(long)]
        player: bool,
        /// Also write a D81 disk image holding that player
        #[arg(long)]
        d81: bool,
        #[arg(short, long)]
        quiet: bool,
    },
    /// Compare a stream with its source: colour error (PSNR) and blockiness
    Quality {
        source: PathBuf,
        file: PathBuf,
        #[arg(long)]
        start: Option<f64>,
        #[arg(long)]
        duration: Option<f64>,
        #[arg(long, value_enum, default_value = "fit")]
        scale: ScaleArg,
    },
    /// Show a stream's header and what it is made of
    Info { file: PathBuf },
    /// Decode a stream on the PC and check its checksums
    Verify {
        file: PathBuf,
        /// Write PNGs of every --every'th frame into this folder
        #[arg(long)]
        png: Option<PathBuf>,
        #[arg(long, default_value_t = 25)]
        every: u32,
    },
    /// Write a stream's sound to a WAV file (16-bit PCM, as the MEGA65 plays it)
    Wav {
        file: PathBuf,
        #[arg(short, long)]
        output: PathBuf,
    },
    /// Write a player PRG that opens a given file
    Player {
        #[arg(short, long, default_value = "JUGGLE65.PRG")]
        output: PathBuf,
        /// File name the player opens
        #[arg(long, default_value = "VIDEO.JGL")]
        file: String,
        /// Record per-frame timings
        #[arg(long)]
        bench: bool,
        /// Check frame checksums
        #[arg(long)]
        verify_build: bool,
        /// Player for the Cinema codec (found by itself when the file is in the current folder)
        #[arg(long, alias = "codebook")]
        cinema: bool,
    },
    /// Write the menu disk: one player that lists and plays every .JGL in its folder
    Menu {
        /// A .D81 disk image, or the bare program when the name ends in .PRG
        #[arg(short, long, default_value = "JUGGLE65.D81")]
        output: PathBuf,
    },
    /// Put player PRG(s) on a D81 image
    D81 {
        output: PathBuf,
        files: Vec<PathBuf>,
        #[arg(long, default_value = "JUGGLE65")]
        label: String,
    },
}

fn default_output(input: &Path) -> PathBuf {
    let stem: String = input
        .file_stem()
        .map(|s| s.to_string_lossy().to_string())
        .unwrap_or_else(|| "VIDEO".into());
    let mut s: String = stem
        .chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .take(8)
        .collect::<String>()
        .to_uppercase();
    if s.is_empty() {
        s = "VIDEO".into();
    }
    PathBuf::from(format!("{s}.JGL"))
}

fn main() -> Result<()> {
    match Cli::parse().cmd {
        Cmd::Encode {
            input,
            output,
            fps,
            scale,
            par,
            start,
            duration,
            palette,
            scene_threshold,
            dither,
            denoise,
            codec,
            coarseness,
            stab_block,
            focus,
            match_search,
            lam,
            stabilise,
            pixel_stabilise,
            stabilise_max,
            no_audio,
            audio_rate,
            audio_bits,
            stereo,
            sid,
            sid_song,
            sd_rate,
            preroll,
            no_rate_control,
            checksums,
            display,
            title,
            report,
            player,
            d81,
            quiet,
        } => {
            let o = Options {
                fps,
                scale: match scale {
                    ScaleArg::Fit => Scale::Fit,
                    ScaleArg::Fill => Scale::Fill,
                    ScaleArg::Stretch => Scale::Stretch,
                },
                par,
                start,
                duration,
                palette: match palette {
                    PaletteArg::Scene => PaletteMode::Scene,
                    PaletteArg::Global => PaletteMode::Global,
                },
                scene_threshold,
                dither,
                denoise,
                codec: match codec {
                    CodecArg::Lossless => encoder::Codec::Lossless,
                    CodecArg::Cinema => encoder::Codec::Codebook,
                },
                cb_lambda: coarseness,
                stab_block,
                focus,
                match_search,
                lam: lam / 1000.0,
                tile_t: stabilise,
                tile_max: stabilise_max,
                pix_t: pixel_stabilise,
                audio: !no_audio,
                audio_rate,
                audio_channels: if stereo { 2 } else { 1 },
                audio_bits,
                sid,
                sid_song,
                sd_rate: sd_rate * 1e6,
                rate_control: !no_rate_control,
                preroll_s: preroll,
                checksums,
                display: match display {
                    DisplayArg::Auto => Display::Auto,
                    DisplayArg::Pal => Display::Pal,
                    DisplayArg::Ntsc => Display::Ntsc,
                    DisplayArg::Any => Display::Any,
                },
                title: title.unwrap_or_default(),
                ..Options::default()
            };
            let out = output.unwrap_or_else(|| default_output(&input));
            let tty = std::io::stderr().is_terminal();
            let rep = encoder::encode(&input, &out, &o, &mut |e| {
                if quiet {
                    return true;
                }
                match e {
                    Event::Log(s) if tty => eprintln!("\r{s:<70}"),
                    Event::Log(s) => eprintln!("{s}"),
                    Event::Progress { phase, done, total } if tty => {
                        eprint!("\r  {}: {done}/{total}      ", phase.label());
                        let _ = std::io::stderr().flush();
                    }
                    _ => {}
                }
                true
            })?;
            if let Some(p) = report {
                std::fs::write(p, serde_json::to_string_pretty(&rep)?)?;
            }
            if player || d81 {
                let name = out.file_name().unwrap().to_string_lossy().to_uppercase();
                let prg = build_player(&name, Build::Plain, rep.codec == encoder::Codec::Codebook)?;
                let prg_path = out.with_extension("PRG");
                std::fs::write(&prg_path, &prg)?;
                eprintln!("player for {name}: {}", prg_path.display());
                if d81 {
                    let d81_path = out.with_extension("D81");
                    let stem = out.file_stem().unwrap().to_string_lossy().to_uppercase();
                    std::fs::write(&d81_path, jgl::d81::make_d81(&[(stem.clone(), prg)], &stem)?)?;
                    eprintln!("disk image: {}", d81_path.display());
                }
            }
        }
        Cmd::Quality {
            source,
            file,
            start,
            duration,
            scale,
        } => {
            let data = std::sync::Arc::new(std::fs::read(&file)?);
            let mut st = jgl::refdec::Stream::new(data)?;
            let fps = (st.header.fps_num as u64, st.header.fps_den.max(1) as u64);
            let info = jgl::media::probe(&source)?;
            let scale = match scale {
                ScaleArg::Fit => Scale::Fit,
                ScaleArg::Fill => Scale::Fill,
                ScaleArg::Stretch => Scale::Stretch,
            };
            let mut rd = jgl::media::VideoReader::open(&source, fps, &info, scale, 1.0, start, duration, 0.0)?;
            let mut q = Vec::new();
            while let (Some(src), Some((_, dec))) = (rd.next_frame()?, st.next_frame()?) {
                q.push(jgl::quality::compare(&dec, src));
            }
            if q.is_empty() {
                bail!("no frames to compare");
            }
            let mse = q.iter().map(|f| f.mse).sum::<f64>() / q.len() as f64;
            let msec = q.iter().map(|f| f.mse_centre).sum::<f64>() / q.len() as f64;
            let mut b: Vec<f64> = q.iter().map(|f| f.block).collect();
            b.sort_by(|x, y| x.total_cmp(y));
            let mean_b = b.iter().sum::<f64>() / b.len() as f64;
            println!(
                "{} frames: PSNR {:.2} dB (centre {:.2}), blockiness mean {:.3}, worst 5% {:.3}",
                q.len(),
                jgl::quality::psnr(mse),
                jgl::quality::psnr(msec),
                mean_b,
                b[(b.len() * 95 / 100).min(b.len() - 1)]
            );
        }
        Cmd::Info { file } => {
            let data = std::fs::read(&file)?;
            let h = Header::unpack(&data)?;
            let v = serde_json::to_value(&h)?;
            for (k, val) in v.as_object().unwrap() {
                println!("{k:12} {val}");
            }
            let mut tot = std::collections::BTreeMap::new();
            let (mut s, end) = (SECTOR, (SECTOR + h.stream_len as usize).min(data.len()));
            while s + 3 <= end {
                let t = data[s];
                let ln = data[s + 1] as usize | (data[s + 2] as usize) << 8;
                *tot.entry(t).or_insert(0usize) += ln + 3;
                s += 3 + ln;
            }
            for (t, v) in tot {
                let name = match t {
                    CH_VIDEO => "video".to_string(),
                    CH_AUDIO => "audio".to_string(),
                    CH_CBOOK => "codebook".to_string(),
                    CH_UNITS => "units".to_string(),
                    CH_PALETTE => "palette".to_string(),
                    CH_FRAME => "frame".to_string(),
                    CH_SID => "sid".to_string(),
                    CH_END => "end".to_string(),
                    t => format!("{t:#x}"),
                };
                println!("chunks {name:8} {v:10} bytes");
            }
        }
        Cmd::Verify { file, png, every } => {
            let data = std::fs::read(&file)?;
            if let Some(dir) = &png {
                std::fs::create_dir_all(dir)?;
            }
            let mut n = 0;
            jgl::refdec::decode(&data, |e| {
                if let jgl::refdec::Event::Frame { n: f, lin, pal } = e {
                    n += 1;
                    if let Some(dir) = &png {
                        if f % every.max(1) == 0 {
                            let rgb = jgl::refdec::frame_rgb(lin, pal);
                            let file = std::fs::File::create(dir.join(format!("f{f:05}.png")))?;
                            let mut enc = png::Encoder::new(std::io::BufWriter::new(file), W as u32, H as u32);
                            enc.set_color(png::ColorType::Rgb);
                            enc.set_depth(png::BitDepth::Eight);
                            enc.write_header()?.write_image_data(&rgb)?;
                        }
                    }
                }
                Ok(())
            })?;
            println!("{n} frames decoded, stream consistent");
        }
        Cmd::Wav { file, output } => {
            let data = std::fs::read(&file)?;
            let Some(t) = jgl::refdec::audio_track(&data)? else {
                bail!("{} has no sampled sound", file.display());
            };
            let pcm: Vec<u8> = t
                .samples
                .iter()
                .flat_map(|v| ((v * 32768.0).round().clamp(-32768.0, 32767.0) as i16).to_le_bytes())
                .collect();
            let ch = t.channels as u16;
            let mut w = Vec::with_capacity(44 + pcm.len());
            w.extend_from_slice(b"RIFF");
            w.extend_from_slice(&(36 + pcm.len() as u32).to_le_bytes());
            w.extend_from_slice(b"WAVEfmt ");
            w.extend_from_slice(&16u32.to_le_bytes());
            w.extend_from_slice(&1u16.to_le_bytes());
            w.extend_from_slice(&ch.to_le_bytes());
            w.extend_from_slice(&t.rate.to_le_bytes());
            w.extend_from_slice(&(t.rate * 2 * ch as u32).to_le_bytes());
            w.extend_from_slice(&(2 * ch).to_le_bytes());
            w.extend_from_slice(&16u16.to_le_bytes());
            w.extend_from_slice(b"data");
            w.extend_from_slice(&(pcm.len() as u32).to_le_bytes());
            w.extend_from_slice(&pcm);
            std::fs::write(&output, w)?;
            println!(
                "{}: {:.1} s, {} Hz, {} channel(s)",
                output.display(),
                t.samples.len() as f64 / t.channels as f64 / t.rate as f64,
                t.rate,
                t.channels
            );
        }
        Cmd::Player {
            output,
            file,
            bench,
            verify_build,
            cinema,
        } => {
            let build = match (bench, verify_build) {
                (true, true) => bail!("choose --bench or --verify-build"),
                (true, false) => Build::Bench,
                (false, true) => Build::Verify,
                _ => Build::Plain,
            };
            // a file in the current folder tells which codec it uses
            let cb = cinema
                || std::fs::read(&file)
                    .ok()
                    .and_then(|d| Header::unpack(&d[..SECTOR.min(d.len())]).ok())
                    .is_some_and(|h| h.codec == CODEC_CODEBOOK);
            std::fs::write(&output, build_player(&file, build, cb)?)?;
            if cb {
                println!("(Cinema player)");
            }
            println!("{}", output.display());
        }
        Cmd::Menu { output } => {
            let prg = output.extension().is_some_and(|e| e.eq_ignore_ascii_case("prg"));
            let data = if prg {
                jgl::player::MENU.to_vec()
            } else {
                jgl::player::menu_d81()?
            };
            std::fs::write(&output, data)?;
            println!("{}", output.display());
        }
        Cmd::D81 { output, files, label } => {
            let mut list = Vec::new();
            for f in &files {
                list.push((f.file_name().unwrap().to_string_lossy().to_string(), std::fs::read(f)?));
            }
            std::fs::write(&output, jgl::d81::make_d81(&list, &label)?)?;
            println!("{}", output.display());
        }
    }
    Ok(())
}

fn parse_audio_bits(v: &str) -> Result<u32, String> {
    match v {
        "16" | "8" | "5" => Ok(v.parse().unwrap()),
        "adpcm" | "ADPCM" => Ok(5),
        _ => Err("16, 8 or 5 (ADPCM)".into()),
    }
}
