//! FFmpeg input (mirrors `jgl/media.py`): probing, 320x200 RGB frames at a
//! fixed rate, PCM audio.  FFmpeg runs as a separate program: the copy
//! shipped next to the app if there is one, else the one on the PATH.

use crate::format::{H, W};
use crate::quantize::Rng;
use anyhow::{anyhow, bail, Context, Result};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};

#[cfg(windows)]
const EXE: &str = ".exe";
#[cfg(not(windows))]
const EXE: &str = "";

/// Where to find `ffmpeg`/`ffprobe`: $JUGGLE65_FFMPEG_DIR, next to this
/// program (or in the macOS app bundle's Resources), then the PATH.
pub fn tool(name: &str) -> Result<PathBuf> {
    let file = format!("{name}{EXE}");
    let mut dirs: Vec<PathBuf> = Vec::new();
    if let Some(d) = std::env::var_os("JUGGLE65_FFMPEG_DIR") {
        dirs.push(PathBuf::from(d));
    }
    if let Ok(exe) = std::env::current_exe() {
        if let Some(d) = exe.parent() {
            dirs.push(d.to_path_buf());
            dirs.push(d.join("ffmpeg"));
            dirs.push(d.join("../Resources"));
        }
    }
    if let Some(path) = std::env::var_os("PATH") {
        dirs.extend(std::env::split_paths(&path));
    }
    // common install places that GUI apps on macOS do not have on their PATH
    for d in ["/opt/homebrew/bin", "/usr/local/bin", "/opt/local/bin", "/usr/bin"] {
        dirs.push(PathBuf::from(d));
    }
    for d in dirs {
        let p = d.join(&file);
        if p.is_file() {
            return Ok(p);
        }
    }
    bail!("{name} not found: put FFmpeg next to Juggle65 or install it (e.g. brew install ffmpeg)")
}

fn command(name: &str) -> Result<Command> {
    let mut c = Command::new(tool(name)?);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        c.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    }
    c.stdin(Stdio::null());
    Ok(c)
}

#[derive(Clone, Debug)]
pub struct VideoInfo {
    pub w: u32,
    pub h: u32,
    pub sar: (u32, u32),
    pub rate: String,
}

#[derive(Clone, Debug)]
pub struct AudioInfo {
    pub rate: u32,
    pub channels: u32,
}

#[derive(Clone, Debug)]
pub struct Info {
    pub video: VideoInfo,
    pub audio: Option<AudioInfo>,
    pub duration: f64,
}

/// FFmpeg's messages for an error report: each distinct line once, at most
/// six of them (a broken stream can repeat the same complaint for every frame).
pub fn summarize_errors(text: &str) -> String {
    const MAX: usize = 6;
    let mut seen = std::collections::HashSet::new();
    let lines: Vec<&str> = text
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && seen.insert(*l))
        .collect();
    let mut out = lines[..lines.len().min(MAX)].join("\n");
    if lines.len() > MAX {
        out += &format!("\n(and {} more)", lines.len() - MAX);
    }
    out
}

pub fn probe(path: &Path) -> Result<Info> {
    let out = command("ffprobe")?
        .args(["-v", "error", "-show_streams", "-show_format", "-of", "json"])
        .arg(path)
        .output()
        .context("running ffprobe")?;
    if !out.status.success() {
        bail!(
            "ffprobe failed on {}:\n{}",
            path.display(),
            summarize_errors(&String::from_utf8_lossy(&out.stderr))
        );
    }
    let j: serde_json::Value = serde_json::from_slice(&out.stdout)?;
    let num = |v: &serde_json::Value| -> f64 {
        v.as_str()
            .and_then(|s| s.parse().ok())
            .or_else(|| v.as_f64())
            .unwrap_or(0.0)
    };
    let mut duration = num(&j["format"]["duration"]);
    let mut video = None;
    let mut audio = None;
    for s in j["streams"].as_array().cloned().unwrap_or_default() {
        match s["codec_type"].as_str() {
            Some("video") if video.is_none() => {
                let sar = s["sample_aspect_ratio"].as_str().unwrap_or("1:1");
                let mut it = sar.split(':').map(|v| v.parse::<u32>().unwrap_or(0));
                let (n, d) = (it.next().unwrap_or(1), it.next().unwrap_or(1));
                let sar = if n == 0 || d == 0 { (1, 1) } else { (n, d) };
                video = Some(VideoInfo {
                    w: s["width"].as_u64().unwrap_or(0) as u32,
                    h: s["height"].as_u64().unwrap_or(0) as u32,
                    sar,
                    rate: s["r_frame_rate"].as_str().unwrap_or("0/1").to_string(),
                });
                if duration == 0.0 {
                    duration = num(&s["duration"]);
                }
            }
            Some("audio") if audio.is_none() => {
                audio = Some(AudioInfo {
                    rate: num(&s["sample_rate"]) as u32,
                    channels: s["channels"].as_u64().unwrap_or(0) as u32,
                });
            }
            _ => {}
        }
    }
    let video = video.ok_or_else(|| anyhow!("{}: no video stream", path.display()))?;
    if video.w == 0 || video.h == 0 {
        bail!("{}: video stream without a size", path.display());
    }
    Ok(Info { video, audio, duration })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum Scale {
    Fit,
    Fill,
    Stretch,
}

/// FFmpeg filter producing 320x200: letterbox (Fit), crop (Fill) or
/// stretch.  par = displayed width/height of one MEGA65 pixel.
pub fn scale_filter(info: &Info, mode: Scale, par: f64) -> String {
    let v = &info.video;
    let dar = v.w as f64 * v.sar.0 as f64 / v.sar.1 as f64 / v.h as f64;
    let a = dar / par;
    let (wf, hf) = (W as f64, H as f64);
    let even = |x: f64| ((x / 2.0).round_ties_even() as i64 * 2).max(2);
    match mode {
        Scale::Stretch => format!("scale={W}:{H}:flags=lanczos"),
        Scale::Fit => {
            let (w, h) = if a >= wf / hf {
                (W as i64, even(wf / a))
            } else {
                (even(hf * a), H as i64)
            };
            format!(
                "scale={w}:{h}:flags=lanczos+accurate_rnd,pad={W}:{H}:{}:{}:black",
                (W as i64 - w) / 2,
                (H as i64 - h) / 2
            )
        }
        Scale::Fill => {
            let (w, h) = if a >= wf / hf {
                (even(hf * a), H as i64)
            } else {
                (W as i64, even(wf / a))
            };
            format!(
                "scale={w}:{h}:flags=lanczos+accurate_rnd,crop={W}:{H}:{}:{}",
                (w - W as i64) / 2,
                (h - H as i64) / 2
            )
        }
    }
}

/// Frames of 320x200 RGB (row-major, 3 bytes a pixel) at a fixed rate.
pub struct VideoReader {
    child: Child,
    buf: Vec<u8>,
    stderr: std::sync::Arc<std::sync::Mutex<String>>,
    denoise: Option<crate::denoise::Denoiser>,
}

impl VideoReader {
    pub fn open(
        path: &Path,
        fps: (u64, u64),
        info: &Info,
        mode: Scale,
        par: f64,
        start: Option<f64>,
        duration: Option<f64>,
        denoise: f32,
    ) -> Result<VideoReader> {
        let vf = format!("fps={}/{},{},format=rgb24", fps.0, fps.1, scale_filter(info, mode, par));
        let mut c = command("ffmpeg")?;
        c.args(["-v", "error", "-nostdin"]);
        if let Some(s) = start {
            c.args(["-ss", &s.to_string()]);
        }
        c.arg("-i").arg(path);
        if let Some(d) = duration {
            c.args(["-t", &d.to_string()]);
        }
        c.args(["-an", "-vf", &vf, "-f", "rawvideo", "-pix_fmt", "rgb24", "-"]);
        c.stdout(Stdio::piped()).stderr(Stdio::piped());
        let mut child = c.spawn().context("starting ffmpeg")?;
        // collect FFmpeg's messages, so a failure can say why
        let stderr = std::sync::Arc::new(std::sync::Mutex::new(String::new()));
        if let Some(mut e) = child.stderr.take() {
            let sink = stderr.clone();
            std::thread::spawn(move || {
                let mut s = String::new();
                let _ = e.read_to_string(&mut s);
                if let Ok(mut g) = sink.lock() {
                    *g = s;
                }
            });
        }
        Ok(VideoReader {
            child,
            buf: vec![0u8; W * H * 3],
            stderr,
            denoise: (denoise > 0.0).then(|| crate::denoise::Denoiser::new(denoise)),
        })
    }

    /// What FFmpeg reported (once it has finished), shortened.
    pub fn errors(&mut self) -> String {
        let _ = self.child.wait();
        for _ in 0..50 {
            if let Ok(g) = self.stderr.lock() {
                if !g.is_empty() {
                    return summarize_errors(&g);
                }
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        String::new()
    }

    /// The next frame, or None at the end.
    pub fn next_frame(&mut self) -> Result<Option<&[u8]>> {
        let out = self
            .child
            .stdout
            .as_mut()
            .ok_or_else(|| anyhow!("ffmpeg has no output"))?;
        let mut got = 0;
        while got < self.buf.len() {
            let n = out.read(&mut self.buf[got..])?;
            if n == 0 {
                return Ok(None);
            }
            got += n;
        }
        if let Some(d) = &mut self.denoise {
            d.apply(&mut self.buf);
        }
        Ok(Some(&self.buf))
    }
}

impl Drop for VideoReader {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// Interleaved 16-bit PCM resampled to `rate`.
pub fn audio_pcm(path: &Path, rate: u32, channels: u32, start: Option<f64>, duration: Option<f64>) -> Result<Vec<i16>> {
    let run = |resampler: Option<&str>| -> Result<std::process::Output> {
        let mut c = command("ffmpeg")?;
        c.args(["-v", "error", "-nostdin"]);
        if let Some(s) = start {
            c.args(["-ss", &s.to_string()]);
        }
        c.arg("-i").arg(path);
        if let Some(d) = duration {
            c.args(["-t", &d.to_string()]);
        }
        c.args(["-vn", "-ac", &channels.to_string(), "-ar", &rate.to_string()]);
        if let Some(r) = resampler {
            c.args(["-af", r]);
        }
        c.args(["-f", "s16le", "-acodec", "pcm_s16le", "-"]);
        Ok(c.output()?)
    };
    // the SoX resampler if this FFmpeg has it, else FFmpeg's own at high quality
    let mut out = run(Some("aresample=resampler=soxr:precision=28"))?;
    if !out.status.success() {
        out = run(Some("aresample=filter_size=64:phase_shift=12:cutoff=0.97"))?;
    }
    if !out.status.success() {
        bail!(
            "ffmpeg audio decode failed:\n{}",
            summarize_errors(&String::from_utf8_lossy(&out.stderr))
        );
    }
    Ok(out
        .stdout
        .chunks_exact(2)
        .map(|b| i16::from_le_bytes([b[0], b[1]]))
        .collect())
}

/// int16 -> int8 with TPDF dither.
pub fn to_8bit(a: &[i16], seed: u64) -> Vec<i8> {
    let mut rng = Rng::new(seed);
    a.iter()
        .map(|&v| {
            let d = (rng.below(256) as i32 - 128) + (rng.below(256) as i32 - 128);
            ((v as i32 + d + 128) >> 8).clamp(-128, 127) as i8
        })
        .collect()
}

#[cfg(test)]
mod summary_tests {
    use super::summarize_errors;

    #[test]
    fn repeated_lines_are_shown_once() {
        let mut t = String::new();
        for _ in 0..40 {
            t += "[av1 @ 0x1] Your platform doesn't support hardware accelerated AV1 decoding.\n";
            t += "[av1 @ 0x1] Failed to get pixel format.\n";
        }
        assert_eq!(
            summarize_errors(&t),
            "[av1 @ 0x1] Your platform doesn't support hardware accelerated AV1 decoding.\n\
             [av1 @ 0x1] Failed to get pixel format."
        );
        let many: String = (0..10).map(|i| format!("line {i}\n")).collect();
        assert!(summarize_errors(&many).ends_with("line 5\n(and 4 more)"));
    }
}
