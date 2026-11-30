//! Juggle65 app: encode videos for the MEGA65 with a window.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod audio;

use eframe::egui::{self, Color32, RichText, TextureHandle, TextureOptions, Vec2};
use jgl::encoder::{self, Cancelled, Codec, Display, Event, Options, PaletteMode, Phase, Report};
use jgl::format::{H, W};
use jgl::media::{self, Scale};
use jgl::player::{build_player, Build};
use jgl::refdec::{Snapshot, Stream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{channel, Receiver};
use std::sync::Arc;
use std::time::Instant;

/// The window's icon: assets/icon.png (256 px RGBA, made by tools/logo/render_logo.py).
fn app_icon() -> Option<egui::IconData> {
    let dec = png::Decoder::new(std::io::Cursor::new(&include_bytes!("../assets/icon.png")[..]));
    let mut rd = dec.read_info().ok()?;
    let (w, h) = (rd.info().width, rd.info().height);
    let mut buf = vec![0; (w * h * 4) as usize];
    let info = rd.next_frame(&mut buf).ok()?;
    if info.color_type != png::ColorType::Rgba || info.bit_depth != png::BitDepth::Eight {
        return None;
    }
    Some(egui::IconData {
        rgba: buf,
        width: w,
        height: h,
    })
}

fn main() -> eframe::Result {
    let mut viewport = egui::ViewportBuilder::default()
        .with_title("Juggle65")
        .with_inner_size([1060.0, 720.0])
        .with_min_inner_size([820.0, 560.0])
        .with_drag_and_drop(true);
    if let Some(icon) = app_icon() {
        viewport = viewport.with_icon(Arc::new(icon));
    }
    let options = eframe::NativeOptions {
        viewport,
        ..Default::default()
    };
    eframe::run_native("Juggle65", options, Box::new(|cc| Ok(Box::new(App::new(cc)))))
}

/// What is remembered between runs.
#[derive(serde::Serialize, serde::Deserialize)]
#[serde(default)]
struct Settings {
    opts: Options,
    out_dir: Option<PathBuf>,
    make_player: bool,
    make_d81: bool,
    use_start: bool,
    start: f64,
    use_duration: bool,
    duration: f64,
    /// Presets pick NTSC frame rates
    ntsc: bool,
}

impl Default for Settings {
    fn default() -> Self {
        Settings {
            opts: Options::default(),
            out_dir: None,
            make_player: true,
            make_d81: true,
            use_start: false,
            start: 0.0,
            use_duration: false,
            duration: 10.0,
            ntsc: false,
        }
    }
}

enum Msg {
    Log(String),
    Progress(Phase, usize, usize),
    Preview(usize, Vec<u8>),
    Done(Result<(Report, Vec<PathBuf>), String>),
    Cancelled,
}

struct Job {
    rx: Receiver<Msg>,
    cancel: Arc<AtomicBool>,
    started: Instant,
}

/// A snapshot of the decoder every this many frames, so seeking decodes at most this many.
const SNAP_EVERY: u32 = 50;

/// An encoded file loaded for watching: play, pause, step, scrub.
struct Playback {
    stream: Stream,
    snaps: Vec<Snapshot>,
    frames: u32,
    shown: u32,
    playing: bool,
    next_at: f64,
    name: String,
    /// The file's sound; while playing, its position is the clock.
    audio: Option<audio::Audio>,
    sound_note: String,
}

impl Playback {
    fn open(path: &Path) -> anyhow::Result<Playback> {
        let data = Arc::new(std::fs::read(path)?);
        let (audio, sound_note) = match jgl::refdec::audio_track(&data) {
            Ok(Some(track)) => match audio::Audio::start(track) {
                Ok(a) => (Some(a), String::new()),
                Err(e) => (None, format!("no sound: {e}")),
            },
            Ok(None) => (None, "no sound in this file".into()),
            Err(e) => (None, format!("no sound: {e:#}")),
        };
        let mut stream = Stream::new(data)?;
        let sound_note = if audio.is_none() && stream.header.flags & jgl::format::F_SID != 0 {
            "the SID tune is not played here".to_string()
        } else {
            sound_note
        };
        let mut snaps = Vec::new();
        loop {
            if stream.next_index() % SNAP_EVERY == 0 {
                snaps.push(stream.snapshot());
            }
            if stream.advance()?.is_none() {
                break;
            }
        }
        let frames = stream.next_index();
        if frames == 0 {
            anyhow::bail!("{}: no frames", path.display());
        }
        stream.restore(&snaps[0]);
        let name = path.file_name().unwrap_or_default().to_string_lossy().into_owned();
        Ok(Playback {
            stream,
            snaps,
            frames,
            shown: 0,
            playing: false,
            next_at: 0.0,
            name,
            audio,
            sound_note,
        })
    }

    /// First audio sample of frame n.
    fn sample_of(&self, n: u32) -> u64 {
        let h = &self.stream.header;
        jgl::format::frame_start_sample(n as u64, h.audio_rate as u64, h.fps_num as u64, h.fps_den.max(1) as u64)
    }

    /// The frame that audio sample `pos` belongs to.
    fn frame_at(&self, pos: u64) -> u32 {
        let h = &self.stream.header;
        let per = h.audio_rate as f64 * h.fps_den.max(1) as f64 / h.fps_num.max(1) as f64;
        let mut n = ((pos as f64 / per.max(1e-9)) as u32).min(self.frames - 1);
        while n + 1 < self.frames && self.sample_of(n + 1) <= pos {
            n += 1;
        }
        while n > 0 && self.sample_of(n) > pos {
            n -= 1;
        }
        n
    }

    fn set_playing(&mut self, on: bool) {
        self.playing = on;
        self.next_at = 0.0;
        if let Some(a) = &self.audio {
            if on {
                a.seek(self.sample_of(self.shown));
            }
            a.set_playing(on);
        }
    }

    /// Decode frame n and return its RGB.
    fn seek(&mut self, n: u32) -> anyhow::Result<Vec<u8>> {
        let n = n.min(self.frames - 1);
        let next = self.stream.next_index();
        if !(next <= n && n - next < SNAP_EVERY) {
            let k = ((n / SNAP_EVERY) as usize).min(self.snaps.len() - 1);
            self.stream.restore(&self.snaps[k]);
        }
        while self.stream.next_index() <= n {
            if self.stream.advance()?.is_none() {
                break;
            }
        }
        self.shown = n;
        Ok(self.stream.last_rgb())
    }

    fn fps(&self) -> f64 {
        self.stream.frames_per_second().max(1.0)
    }

    fn time(&self, n: u32) -> String {
        let t = n as f64 / self.fps();
        format!("{}:{:04.1}", (t / 60.0) as u32, t % 60.0)
    }
}

struct App {
    s: Settings,
    input: Option<PathBuf>,
    info: Option<Result<media::Info, String>>,
    out_name: String,
    job: Option<Job>,
    log: Vec<String>,
    progress: Option<(Phase, usize, usize)>,
    preview: Option<TextureHandle>,
    preview_label: String,
    report: Option<Report>,
    written: Vec<PathBuf>,
    error: Option<String>,
    playback: Option<Playback>,
    /// Test switches: JUGGLE65_OPEN=video, JUGGLE65_AUTOENCODE=1,
    /// JUGGLE65_SCREENSHOT=file.png (saved once idle, then the app quits).
    pending_first_frame: bool,
    pending_watch: Option<PathBuf>,
    test_shot: Option<PathBuf>,
    test_encode: bool,
    frames: u64,
    play_started: Option<std::time::Instant>,
    /// Where "Save the menu disk" wrote JUGGLE65.D81, or why it could not.
    menu_note: Option<Result<PathBuf, String>>,
}

const FPS_CHOICES: [(&str, &str); 8] = [
    ("12.5", "12.5 fps · PAL"),
    ("16.67", "16.67 fps · PAL"),
    ("25", "25 fps · PAL"),
    ("50", "50 fps · PAL"),
    ("15", "15 fps · NTSC (14.99)"),
    ("20", "20 fps · NTSC (19.98)"),
    ("30", "30 fps · NTSC (29.97)"),
    ("60", "60 fps · NTSC (59.94)"),
];

/// Presets: (name, PAL rate, NTSC rate, card MB/s, explanation).
const PRESETS: [(&str, &str, &str, f64, &str); 3] = [
    (
        "Classic",
        "16.67",
        "15",
        0.66,
        "16.67 fps (PAL) or 15 fps (NTSC) for today's core: each frame gets 40-45 KB of the card, \
         so even camera footage rarely needs rate control. Smoothest picture, less fluid motion.",
    ),
    (
        "Balanced",
        "25",
        "30",
        0.66,
        "25 fps (PAL) or 30 fps (NTSC) for today's core. Fine for computer graphics and animation; \
         grainy camera footage gets some blocks where rate control has to step in.",
    ),
    (
        "Fast SPI core",
        "50",
        "60",
        1.5,
        "50 fps (PAL) or 60 fps (NTSC) for a core with fast SD card access (about 1.5 MB/s). \
         On today's core such a file would stall.",
    ),
];
const AUDIO_RATES: [u32; 5] = [11025, 16000, 22050, 32000, 44100];

fn short_name(input: &Path) -> String {
    let stem = input
        .file_stem()
        .map(|s| s.to_string_lossy().to_string())
        .unwrap_or_default();
    let mut s: String = stem
        .chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .take(8)
        .collect::<String>()
        .to_uppercase();
    if s.is_empty() {
        s = "VIDEO".into();
    }
    format!("{s}.JGL")
}

fn reveal(path: &Path) {
    #[cfg(target_os = "macos")]
    let _ = std::process::Command::new("open").arg("-R").arg(path).spawn();
    #[cfg(target_os = "windows")]
    let _ = std::process::Command::new("explorer").arg("/select,").arg(path).spawn();
    #[cfg(all(unix, not(target_os = "macos")))]
    let _ = std::process::Command::new("xdg-open")
        .arg(path.parent().unwrap_or(Path::new(".")))
        .spawn();
}

impl App {
    fn new(cc: &eframe::CreationContext<'_>) -> Self {
        let s = cc
            .storage
            .and_then(|st| eframe::get_value(st, eframe::APP_KEY))
            .unwrap_or_default();
        App {
            s,
            input: None,
            info: None,
            out_name: String::new(),
            job: None,
            log: Vec::new(),
            progress: None,
            preview: None,
            preview_label: String::new(),
            report: None,
            written: Vec::new(),
            error: None,
            playback: None,
            pending_first_frame: false,
            pending_watch: std::env::var_os("JUGGLE65_WATCH").map(PathBuf::from),
            test_shot: std::env::var_os("JUGGLE65_SCREENSHOT").map(PathBuf::from),
            test_encode: std::env::var_os("JUGGLE65_AUTOENCODE").is_some(),
            frames: 0,
            play_started: None,
            menu_note: None,
        }
        .with_test_input()
    }

    fn with_test_input(mut self) -> Self {
        if let Some(p) = std::env::var_os("JUGGLE65_OPEN") {
            self.set_input(PathBuf::from(p));
        }
        if let Some(d) = std::env::var_os("JUGGLE65_OUTDIR") {
            self.s.out_dir = Some(PathBuf::from(d));
        }
        self
    }

    fn test_hooks(&mut self, ctx: &egui::Context) {
        self.frames += 1;
        if self.frames == 5 {
            if let Some(n) = std::env::var("JUGGLE65_SEEK").ok().and_then(|v| v.parse().ok()) {
                self.seek_to(ctx, n);
            }
        }
        if self.test_encode && self.frames == 3 {
            self.start(ctx);
            self.test_encode = false;
        }
        // JUGGLE65_PLAYMUTED=seconds: play the watched file muted for that long, then the screenshot
        let play_for: Option<f64> = std::env::var("JUGGLE65_PLAYMUTED").ok().and_then(|v| v.parse().ok());
        if let (Some(_), 8) = (play_for, self.frames) {
            if let Some(pb) = &mut self.playback {
                if let Some(a) = &pb.audio {
                    a.set_muted(true);
                }
                pb.set_playing(true);
            }
            self.play_started = Some(std::time::Instant::now());
        }
        let played = match (play_for, self.play_started) {
            (Some(t), Some(st)) => st.elapsed().as_secs_f64() >= t,
            (Some(_), None) => false,
            _ => true,
        };
        let idle = self.job.is_none() && !self.test_encode && played;
        if idle && self.frames > 20 {
            if let Some(path) = self.test_shot.take() {
                ctx.send_viewport_cmd(egui::ViewportCommand::Screenshot(egui::ScreenshotCallback::new(
                    move |img| {
                        let file = std::fs::File::create(&path).expect("screenshot file");
                        let mut enc =
                            png::Encoder::new(std::io::BufWriter::new(file), img.size[0] as u32, img.size[1] as u32);
                        enc.set_color(png::ColorType::Rgba);
                        enc.set_depth(png::BitDepth::Eight);
                        let bytes: Vec<u8> = img.pixels.iter().flat_map(|c| c.to_array()).collect();
                        enc.write_header()
                            .and_then(|mut w| w.write_image_data(&bytes))
                            .expect("screenshot png");
                        std::process::exit(0);
                    },
                )));
            }
        }
        if self.test_shot.is_some() {
            ctx.request_repaint();
        }
    }

    fn set_input(&mut self, path: PathBuf) {
        self.info = Some(media::probe(&path).map_err(|e| format!("{e:#}")));
        self.pending_first_frame = true;
        self.out_name = short_name(&path);
        if self.s.out_dir.as_ref().map_or(true, |d| !d.is_dir()) {
            self.s.out_dir = path.parent().map(Path::to_path_buf);
        }
        self.input = Some(path);
        self.report = None;
        self.error = None;
        self.playback = None;
        self.progress = None;
    }

    fn out_path(&self) -> Option<PathBuf> {
        let dir = self
            .s
            .out_dir
            .clone()
            .or_else(|| self.input.as_ref()?.parent().map(Path::to_path_buf))?;
        let mut name = self.out_name.trim().to_string();
        if name.is_empty() {
            return None;
        }
        if !name.to_ascii_uppercase().ends_with(".JGL") {
            name.push_str(".JGL");
        }
        Some(dir.join(name))
    }

    fn start(&mut self, ctx: &egui::Context) {
        let (Some(input), Some(out)) = (self.input.clone(), self.out_path()) else {
            return;
        };
        let mut o = self.s.opts.clone();
        o.start = self.s.use_start.then_some(self.s.start);
        o.duration = self.s.use_duration.then_some(self.s.duration);
        let (make_player, make_d81) = (self.s.make_player, self.s.make_d81);
        let (tx, rx) = channel();
        let cancel = Arc::new(AtomicBool::new(false));
        let cancel2 = cancel.clone();
        let ctx = ctx.clone();
        self.log.clear();
        self.report = None;
        self.error = None;
        self.playback = None;
        self.progress = None;
        std::thread::spawn(move || {
            let res = encoder::encode(&input, &out, &o, &mut |e| {
                if cancel2.load(Ordering::Relaxed) {
                    return false;
                }
                let m = match e {
                    Event::Log(s) => Msg::Log(s),
                    Event::Progress { phase, done, total } => Msg::Progress(phase, done, total),
                    Event::Preview { frame, rgb } => Msg::Preview(frame, rgb.to_vec()),
                };
                let _ = tx.send(m);
                ctx.request_repaint();
                true
            });
            let msg = match res {
                Ok(rep) => {
                    let extras = (|| -> anyhow::Result<Vec<PathBuf>> {
                        let mut written = vec![out.clone()];
                        if make_player || make_d81 {
                            let name = out.file_name().unwrap().to_string_lossy().to_uppercase();
                            let prg = build_player(&name, Build::Plain, rep.codec == Codec::Codebook)?;
                            if make_player {
                                let p = out.with_extension("PRG");
                                std::fs::write(&p, &prg)?;
                                written.push(p);
                            }
                            if make_d81 {
                                let stem = out.file_stem().unwrap().to_string_lossy().to_uppercase();
                                let p = out.with_extension("D81");
                                std::fs::write(&p, jgl::d81::make_d81(&[(stem.clone(), prg)], &stem)?)?;
                                written.push(p);
                            }
                        }
                        Ok(written)
                    })();
                    match extras {
                        Ok(w) => Msg::Done(Ok((rep, w))),
                        Err(e) => Msg::Done(Err(format!("{e:#}"))),
                    }
                }
                Err(e) if e.is::<Cancelled>() => Msg::Cancelled,
                Err(e) => Msg::Done(Err(format!("{e:#}"))),
            };
            let _ = tx.send(msg);
            ctx.request_repaint();
        });
        self.job = Some(Job {
            rx,
            cancel,
            started: Instant::now(),
        });
    }

    fn show_rgb(&mut self, ctx: &egui::Context, rgb: &[u8], label: String) {
        let img = egui::ColorImage::from_rgb([W, H], rgb);
        match &mut self.preview {
            Some(t) => t.set(img, TextureOptions::NEAREST),
            None => self.preview = Some(ctx.load_texture("preview", img, TextureOptions::NEAREST)),
        }
        self.preview_label = label;
    }

    /// The source's first frame (a second in, if it is that long), fitted as it will be.
    fn show_first_frame(&mut self, ctx: &egui::Context) {
        let (Some(input), Some(Ok(info))) = (&self.input, &self.info) else {
            return;
        };
        let at = if info.duration > 2.0 { Some(1.0) } else { None };
        let o = &self.s.opts;
        let frame = media::VideoReader::open(input, (25, 1), info, o.scale, o.par, at, Some(1.0), o.denoise)
            .and_then(|mut r| Ok(r.next_frame()?.map(|f| f.to_vec())));
        if let Ok(Some(rgb)) = frame {
            self.show_rgb(ctx, &rgb, "source · before quantising".into());
        }
    }

    fn poll_job(&mut self, ctx: &egui::Context) {
        let Some(job) = &self.job else { return };
        let mut done = None;
        let mut last_preview = None;
        while let Ok(m) = job.rx.try_recv() {
            match m {
                Msg::Log(s) => self.log.push(s),
                Msg::Progress(p, d, t) => self.progress = Some((p, d, t)),
                Msg::Preview(f, rgb) => last_preview = Some((f, rgb)),
                Msg::Done(r) => done = Some(Some(r)),
                Msg::Cancelled => done = Some(None),
            }
        }
        if let Some((f, rgb)) = last_preview {
            let phase = self.progress.map(|p| p.0).unwrap_or(Phase::Analyse);
            let what = if phase == Phase::Analyse {
                "source"
            } else {
                "as it will look"
            };
            self.show_rgb(ctx, &rgb, format!("frame {} · {what}", f + 1));
        }
        if let Some(d) = done {
            self.job = None;
            match d {
                Some(Ok((rep, written))) => {
                    self.report = Some(rep);
                    if let Some(p) = written.first().cloned() {
                        self.load_player(ctx, &p);
                    }
                    self.written = written;
                }
                Some(Err(e)) => self.error = Some(e),
                None => self.log.push("cancelled".into()),
            }
            self.progress = None;
        }
    }

    fn load_player(&mut self, ctx: &egui::Context, path: &Path) {
        match Playback::open(path) {
            Ok(pb) => {
                self.playback = Some(pb);
                self.seek_to(ctx, 0);
            }
            Err(e) => self.error = Some(format!("{e:#}")),
        }
    }

    fn seek_to(&mut self, ctx: &egui::Context, n: u32) {
        self.show_frame(ctx, n, true);
    }

    /// Show frame n; `move_sound`: also move the sound there (not when following it).
    fn show_frame(&mut self, ctx: &egui::Context, n: u32, move_sound: bool) {
        let Some(pb) = &mut self.playback else { return };
        match pb.seek(n) {
            Ok(rgb) => {
                if move_sound {
                    if let Some(a) = &pb.audio {
                        a.seek(pb.sample_of(pb.shown));
                    }
                }
                let note = if pb.sound_note.is_empty() {
                    String::new()
                } else {
                    format!(" ({})", pb.sound_note)
                };
                let label = format!(
                    "{} · frame {} of {} · {}{note}",
                    pb.name,
                    pb.shown + 1,
                    pb.frames,
                    pb.time(pb.shown)
                );
                self.show_rgb(ctx, &rgb, label);
            }
            Err(e) => {
                self.error = Some(format!("playback: {e:#}"));
                pb.playing = false;
            }
        }
    }

    fn tick_playback(&mut self, ctx: &egui::Context) {
        let now = ctx.input(|i| i.time);
        let Some(pb) = &mut self.playback else { return };
        if !pb.playing {
            return;
        }
        if let Some((pos, end, rate)) = pb.audio.as_ref().map(|a| (a.position(), a.at_end(), a.rate())) {
            // the sound is the clock
            let target = pb.frame_at(pos);
            if end {
                pb.set_playing(false);
            }
            let next = pb.sample_of((target + 1).min(pb.frames));
            let wait = (next.saturating_sub(pos) as f64 / rate.max(1) as f64).clamp(0.002, 0.04);
            if target != pb.shown {
                self.show_frame(ctx, target, false);
            }
            ctx.request_repaint_after(std::time::Duration::from_secs_f64(wait));
            return;
        }
        let step = 1.0 / pb.fps();
        if pb.next_at == 0.0 {
            pb.next_at = now;
        }
        let mut target = pb.shown;
        while now >= pb.next_at {
            pb.next_at += step;
            if target + 1 >= pb.frames {
                pb.set_playing(false);
                break;
            }
            target += 1;
        }
        let wait = (pb.next_at - now).max(0.0);
        if target != pb.shown {
            self.seek_to(ctx, target);
        }
        ctx.request_repaint_after(std::time::Duration::from_secs_f64(wait));
    }

    /// Play/pause, step and scrub under the picture; space and the arrow keys too.
    fn player_controls(&mut self, ui: &mut egui::Ui) {
        let ctx = ui.ctx().clone();
        let Some(pb) = &self.playback else { return };
        let (frames, shown, playing) = (pb.frames, pb.shown, pb.playing);
        let mut seek: Option<u32> = None;
        let mut toggle = false;
        let typing = ctx.egui_wants_keyboard_input();
        if !typing {
            ctx.input(|i| {
                if i.key_pressed(egui::Key::Space) {
                    toggle = true;
                }
                if i.key_pressed(egui::Key::ArrowRight) {
                    seek = Some((shown + 1).min(frames - 1));
                }
                if i.key_pressed(egui::Key::ArrowLeft) {
                    seek = Some(shown.saturating_sub(1));
                }
            });
        }
        ui.horizontal(|ui| {
            if ui
                .add_sized([70.0, 24.0], egui::Button::new(if playing { "Pause" } else { "Play" }))
                .clicked()
            {
                toggle = true;
            }
            if ui
                .add_sized([28.0, 24.0], egui::Button::new("<"))
                .on_hover_text("previous frame")
                .clicked()
            {
                seek = Some(shown.saturating_sub(1));
            }
            if ui
                .add_sized([28.0, 24.0], egui::Button::new(">"))
                .on_hover_text("next frame")
                .clicked()
            {
                seek = Some((shown + 1).min(frames - 1));
            }
            let mut pos = shown;
            let w = (ui.available_width() - 230.0).max(80.0);
            ui.spacing_mut().slider_width = w;
            let r = ui.add(egui::Slider::new(&mut pos, 0..=frames - 1).show_value(false));
            if r.changed() {
                seek = Some(pos);
            }
            if let Some(pb) = &self.playback {
                ui.label(RichText::new(format!("{} / {}", pb.time(shown), pb.time(frames - 1))).monospace());
                if let Some(a) = &pb.audio {
                    let mut on = !a.muted();
                    if ui.checkbox(&mut on, "Sound").changed() {
                        a.set_muted(!on);
                    }
                }
            }
        });
        if let Some(pb) = &mut self.playback {
            if toggle {
                let on = !pb.playing;
                if on && pb.shown + 1 >= pb.frames {
                    pb.shown = 0;
                    seek = Some(0);
                }
                pb.set_playing(on);
            }
            if seek.is_some() && toggle == false && pb.playing {
                pb.next_at = 0.0;
            }
        }
        if let Some(n) = seek {
            self.seek_to(&ctx, n);
        }
    }

    fn settings_ui(&mut self, ui: &mut egui::Ui) {
        let busy = self.job.is_some();
        let mut reset = false;
        ui.add_enabled_ui(!busy, |ui| {
            egui::CollapsingHeader::new(RichText::new("Video").strong()).default_open(true).show(ui, |ui| {
                if ui.button("Open video…").clicked() {
                    if let Some(p) = rfd::FileDialog::new()
                        .add_filter("Video", &["mp4", "mkv", "mov", "avi", "webm", "m4v", "mpg", "mpeg", "gif", "wmv", "flv", "ts"])
                        .add_filter("All files", &["*"])
                        .pick_file()
                    {
                        self.set_input(p);
                    }
                }
                if ui.button("Watch a .JGL…").on_hover_text("Play an encoded video in this window").clicked() {
                    if let Some(p) = rfd::FileDialog::new().add_filter("Juggle65 video", &["jgl", "JGL"]).pick_file() {
                        self.pending_watch = Some(p);
                    }
                }
                match (&self.input, &self.info) {
                    (Some(p), Some(Ok(info))) => {
                        ui.label(RichText::new(p.file_name().unwrap_or_default().to_string_lossy()).monospace());
                        let a = info.audio.as_ref().map_or("no sound".to_string(), |a| format!("{} Hz, {} ch", a.rate, a.channels));
                        ui.label(format!("{}×{}, {:.1} s, {} fps, {a}", info.video.w, info.video.h, info.duration, info.video.rate));
                    }
                    (Some(_), Some(Err(e))) => {
                        ui.colored_label(Color32::from_rgb(220, 80, 60), e);
                    }
                    _ => {
                        ui.label("…or drop a video file on this window.");
                    }
                }
            });

            egui::CollapsingHeader::new(RichText::new("Output").strong()).default_open(true).show(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.label("Folder");
                    let shown = self.s.out_dir.as_ref().map_or("(next to the video)".to_string(), |d| d.display().to_string());
                    if ui.button("Choose…").on_hover_text(&shown).clicked() {
                        if let Some(d) = rfd::FileDialog::new().pick_folder() {
                            self.s.out_dir = Some(d);
                        }
                    }
                });
                ui.label(RichText::new(self.s.out_dir.as_ref().map_or(String::new(), |d| d.display().to_string())).small().weak());
                ui.horizontal(|ui| {
                    ui.label("File name");
                    ui.add(egui::TextEdit::singleline(&mut self.out_name).desired_width(140.0));
                });
                ui.checkbox(&mut self.s.make_player, "Player program (.PRG)");
                ui.checkbox(&mut self.s.make_d81, "Disk image with the player (.D81)");
                ui.add_space(4.0);
                let menu_tip = "JUGGLE65.D81: one disk for all your videos. Put it in a folder on the \
                    MEGA65's SD card, MOUNT it, DLOAD \"JUGGLE65\" and RUN: it lists the .JGL files \
                    there (and in folders) and plays the one you pick.";
                if ui.button("Save the menu disk…").on_hover_text(menu_tip).clicked() {
                    let mut dlg = rfd::FileDialog::new().set_file_name("JUGGLE65.D81");
                    if let Some(d) = &self.s.out_dir {
                        dlg = dlg.set_directory(d);
                    }
                    if let Some(p) = dlg.save_file() {
                        self.menu_note = Some(
                            jgl::player::menu_d81()
                                .and_then(|b| Ok(std::fs::write(&p, b)?))
                                .map(|_| p)
                                .map_err(|e| format!("{e:#}")),
                        );
                    }
                }
                match &self.menu_note {
                    Some(Ok(p)) => {
                        ui.label(RichText::new(format!("Saved {}", p.display())).small().weak());
                    }
                    Some(Err(e)) => {
                        ui.colored_label(Color32::from_rgb(220, 80, 60), e);
                    }
                    None => {
                        ui.label(RichText::new("Plays any video in its folder: then the per-video player is not needed.").small().weak());
                    }
                }
            });

            let o = &mut self.s.opts;
            let ntsc = &mut self.s.ntsc;
            egui::CollapsingHeader::new(RichText::new("Picture").strong()).default_open(true).show(ui, |ui| {
                let current = PRESETS.iter().find(|p| {
                    (o.fps == p.1 || o.fps == p.2) && (o.sd_rate / 1e6 - p.3).abs() < 0.005
                });
                ui.horizontal(|ui| {
                    egui::ComboBox::from_label("Preset")
                        .selected_text(current.map_or("Custom", |p| p.0))
                        .show_ui(ui, |ui| {
                            for p in PRESETS {
                                if ui.selectable_label(current.is_some_and(|c| c.0 == p.0), p.0).on_hover_text(p.4).clicked() {
                                    o.fps = if *ntsc { p.2 } else { p.1 }.to_string();
                                    o.sd_rate = p.3 * 1e6;
                                }
                            }
                        });
                    let before = *ntsc;
                    ui.radio_value(ntsc, false, "PAL");
                    ui.radio_value(ntsc, true, "NTSC");
                    if *ntsc != before {
                        if let Some(p) = current {
                            o.fps = if *ntsc { p.2 } else { p.1 }.to_string();
                        }
                    }
                });
                if let Some(p) = current {
                    ui.label(RichText::new(p.4).small().weak());
                }
                ui.horizontal(|ui| {
                    ui.label("Codec");
                    ui.radio_value(&mut o.codec, Codec::Lossless, "Lossless").on_hover_text(
                        "Every frame exactly as quantised: the sharpest picture, the biggest stream. Busy video needs a fast card.",
                    );
                    ui.radio_value(&mut o.codec, Codec::Codebook, "Cinema").on_hover_text(
                        "Lossy, in the style of early-1990s CD-ROM video: often a third to a half of the size, a softer picture. \
                         Same .JGL files; they need the Cinema player, which is written with them. Not compatible with SID tunes at $A000-$AFFF.",
                    );
                });
                if o.codec == Codec::Codebook {
                    ui.add(egui::Slider::new(&mut o.cb_lambda, 20.0..=800.0).logarithmic(true).text("Coarseness"))
                        .on_hover_text("Higher: a smaller stream and a softer, blockier picture. 100 gives about 200 KB/s on grainy film at 16.67 fps. Rate control raises it where the card cannot keep up.");
                }
                let cur = FPS_CHOICES.iter().find(|c| c.0 == o.fps).map_or(o.fps.clone(), |c| c.1.to_string());
                egui::ComboBox::from_label("Frame rate").selected_text(cur).show_ui(ui, |ui| {
                    for (v, label) in FPS_CHOICES {
                        ui.selectable_value(&mut o.fps, v.to_string(), label);
                    }
                });
                egui::ComboBox::from_label("Fit to 320×200")
                    .selected_text(match o.scale {
                        Scale::Fit => "Letterbox",
                        Scale::Fill => "Crop",
                        Scale::Stretch => "Stretch",
                    })
                    .show_ui(ui, |ui| {
                        ui.selectable_value(&mut o.scale, Scale::Fit, "Letterbox");
                        ui.selectable_value(&mut o.scale, Scale::Fill, "Crop");
                        ui.selectable_value(&mut o.scale, Scale::Stretch, "Stretch");
                    });
                ui.horizontal(|ui| {
                    ui.checkbox(&mut self.s.use_start, "Start at");
                    ui.add_enabled(self.s.use_start, egui::DragValue::new(&mut self.s.start).speed(0.1).range(0.0..=36000.0).suffix(" s"));
                });
                ui.horizontal(|ui| {
                    ui.checkbox(&mut self.s.use_duration, "Only");
                    ui.add_enabled(self.s.use_duration, egui::DragValue::new(&mut self.s.duration).speed(0.1).range(0.1..=36000.0).suffix(" s"));
                });
            });

            egui::CollapsingHeader::new(RichText::new("Sound").strong()).default_open(true).show(ui, |ui| {
                ui.checkbox(&mut o.audio, "Sound from the video");
                ui.add_enabled_ui(o.audio, |ui| {
                    egui::ComboBox::from_label("Sample rate").selected_text(format!("{} Hz", o.audio_rate)).show_ui(ui, |ui| {
                        for r in AUDIO_RATES {
                            ui.selectable_value(&mut o.audio_rate, r, format!("{r} Hz"));
                        }
                    });
                    ui.horizontal(|ui| {
                        ui.radio_value(&mut o.audio_bits, 16, "16-bit");
                        ui.radio_value(&mut o.audio_bits, 8, "8-bit");
                        ui.radio_value(&mut o.audio_bits, 5, "ADPCM").on_hover_text(
                            "Compressed to 5 bits a sample: about as clean as 8-bit at under two-thirds of its size. \
                             The player decodes it, which takes about 5–6% of the MEGA65's time for mono at 22 kHz \
                             (11% stereo). Needs a player from Juggle65 0.1.6 on.",
                        );
                        let mut stereo = o.audio_channels == 2;
                        ui.checkbox(&mut stereo, "Stereo");
                        o.audio_channels = if stereo { 2 } else { 1 };
                    });
                });
                ui.horizontal(|ui| {
                    if ui.button("SID tune…").clicked() {
                        if let Some(p) = rfd::FileDialog::new().add_filter("PSID tune", &["sid"]).pick_file() {
                            o.sid = Some(p);
                        }
                    }
                    if o.sid.is_some() && ui.button("Remove").clicked() {
                        o.sid = None;
                        o.sid_song = None;
                    }
                });
                if let Some(p) = &o.sid {
                    ui.label(RichText::new(p.file_name().unwrap_or_default().to_string_lossy()).monospace());
                    ui.horizontal(|ui| {
                        let mut use_song = o.sid_song.is_some();
                        ui.checkbox(&mut use_song, "Song");
                        let mut song = o.sid_song.unwrap_or(1);
                        ui.add_enabled(use_song, egui::DragValue::new(&mut song).range(1..=256));
                        o.sid_song = use_song.then_some(song);
                    });
                }
            });

            egui::CollapsingHeader::new(RichText::new("Fine tuning").strong()).default_open(false).show(ui, |ui| {
                ui.label(RichText::new("The presets set these sensibly; change them only to fine-tune.").small().weak());
                ui.add_enabled(o.codec == Codec::Lossless, egui::Slider::new(&mut o.dither, 0.0..=16.0).text("Dither"));
                ui.add(egui::Slider::new(&mut o.denoise, 0.0..=12.0).text("Denoise")).on_hover_text(
                    "Smooths film grain and camera noise before quantising, so fewer pixels change from frame to frame. \
                     3 suits most videos; try 6 for grainy film or camera footage, 0 for pixel art.",
                );
                ui.horizontal(|ui| {
                    ui.radio_value(&mut o.palette, PaletteMode::Scene, "Palette per scene");
                    ui.radio_value(&mut o.palette, PaletteMode::Global, "One palette");
                });
                ui.separator();
                ui.add_enabled_ui(o.codec == Codec::Lossless, |ui| {
                ui.add(egui::Slider::new(&mut o.tile_t, 0.0..=12.0).text("Stabilise")).on_hover_text(
                    "How much colour error is accepted to keep an 8×8 tile from the previous frame. Lower: better picture, more data. 0 = off.",
                );
                ui.add(egui::Slider::new(&mut o.tile_max, 0.0..=6.0).text("Stabilise cap"))
                    .on_hover_text("A tile is kept only if no pixel in it is more than this many times 'Stabilise' off. Stops trails behind small moving things. 0 = no cap.");
                ui.add(egui::Slider::new(&mut o.pix_t, 0.0..=6.0).text("Pixel stabilise"));
                });
                let mut mb = o.sd_rate / 1e6;
                ui.add(egui::Slider::new(&mut mb, 0.3..=4.0).text("SD card MB/s").fixed_decimals(2))
                    .on_hover_text("How fast the MEGA65 reads the card. An R6 with the current core delivers 0.69-0.77 MB/s; the stream is made to fit this.");
                o.sd_rate = mb * 1e6;
                ui.add(egui::Slider::new(&mut o.preroll_s, 0.0..=8.0).text("Max buffering s"))
                    .on_hover_text("The longest the player may load before the first frame.");
                ui.checkbox(&mut o.rate_control, "Rate control").on_hover_text("Stabilise harder (Cinema: code coarser) where the card cannot keep up.");
                ui.add_enabled_ui(o.codec == Codec::Lossless, |ui| {
                egui::ComboBox::from_label("Smallest kept block")
                    .selected_text(match o.stab_block {
                        8 => "8×8",
                        4 => "8×4",
                        _ => "8×2",
                    })
                    .show_ui(ui, |ui| {
                        ui.selectable_value(&mut o.stab_block, 2, "8×2 (least blocky)");
                        ui.selectable_value(&mut o.stab_block, 4, "8×4");
                        ui.selectable_value(&mut o.stab_block, 8, "8×8 (0.1.3 and before)");
                    })
                    .response
                    .on_hover_text("Where a whole 8×8 tile cannot be kept from the previous frame, its 8×4 halves or 8×2 strips may be. Smaller pieces mean fewer visible blocks when the card cannot keep up.");
                ui.add(egui::Slider::new(&mut o.focus, 0.0..=2.0).text("Background first"))
                    .on_hover_text("When the card cannot keep up, keep still, flat parts of the picture from the previous frame more readily than moving, detailed, central ones. 0 = treat all alike.");
                });
            });

            egui::CollapsingHeader::new(RichText::new("Advanced").strong()).default_open(false).show(ui, |ui| {
                ui.checkbox(&mut o.checksums, "Frame checksums (for the verifying player)");
                egui::ComboBox::from_label("Display")
                    .selected_text(match o.display {
                        Display::Auto => "Auto (PAL for 25/50, NTSC for 30/60)",
                        Display::Pal => "PAL",
                        Display::Ntsc => "NTSC",
                        Display::Any => "Leave as it is",
                    })
                    .show_ui(ui, |ui| {
                        ui.selectable_value(&mut o.display, Display::Auto, "Auto");
                        ui.selectable_value(&mut o.display, Display::Pal, "PAL");
                        ui.selectable_value(&mut o.display, Display::Ntsc, "NTSC");
                        ui.selectable_value(&mut o.display, Display::Any, "Leave as it is");
                    });
                ui.horizontal(|ui| {
                    ui.label("Title");
                    ui.add(egui::TextEdit::singleline(&mut o.title).desired_width(160.0).char_limit(24));
                });
                if ui.button("Reset all settings").clicked() {
                    reset = true;
                }
            });
        });
        if reset {
            self.s = Settings::default();
        }
    }

    fn results_ui(&mut self, ui: &mut egui::Ui) {
        if let Some(e) = &self.error {
            ui.colored_label(Color32::from_rgb(220, 80, 60), e);
        }
        let Some(r) = &self.report else { return };
        let good = r.sim_stalls == 0;
        egui::Grid::new("results")
            .num_columns(2)
            .spacing([16.0, 4.0])
            .show(ui, |ui| {
                ui.label("File");
                ui.label(format!(
                    "{:.2} MB, {} frames, {:.1} s",
                    r.file_bytes as f64 / 1e6,
                    r.frames,
                    r.seconds
                ));
                ui.end_row();
                ui.label("Data rate");
                ui.label(format!(
                    "{:.0} KB/s ({} ratio {:.1}:1)",
                    r.avg_rate / 1e3,
                    if r.codec == Codec::Codebook {
                        "Cinema"
                    } else {
                        "lossless"
                    },
                    r.ratio
                ));
                ui.end_row();
                ui.label("On the MEGA65");
                let txt = if good {
                    format!(
                        "plays without a stall at {:.2} MB/s after {:.1} s of loading",
                        r.sim_rate / 1e6,
                        r.preroll_s
                    )
                } else {
                    format!(
                        "{} stall(s), {:.0} ms in all, at {:.2} MB/s",
                        r.sim_stalls,
                        r.sim_stall_s * 1000.0,
                        r.sim_rate / 1e6
                    )
                };
                ui.colored_label(
                    if good {
                        Color32::from_rgb(60, 170, 90)
                    } else {
                        Color32::from_rgb(220, 150, 40)
                    },
                    txt,
                );
                ui.end_row();
                if r.rate_control_frames > 0 {
                    ui.label("Rate control");
                    ui.label(format!("stabilised harder on {} frames", r.rate_control_frames));
                    ui.end_row();
                }
                ui.label("Encoded in");
                ui.label(format!("{:.0} s, verified frame by frame", r.encode_s));
                ui.end_row();
            });
        ui.horizontal(|ui| {
            if let Some(p) = self.written.first() {
                if ui.button("Show in folder").clicked() {
                    reveal(p);
                }
            }
        });
        if !self.written.is_empty() {
            ui.label(RichText::new("On the MEGA65: copy the .JGL and .D81 to the SD card, then MOUNT the D81, DLOAD and RUN the player. Space pauses; any other key returns to BASIC. Or use the menu disk (Output › Save the menu disk) to pick any video in a folder.").small().weak());
        }
    }
}

impl eframe::App for App {
    fn save(&mut self, storage: &mut dyn eframe::Storage) {
        eframe::set_value(storage, eframe::APP_KEY, &self.s);
    }

    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        self.test_hooks(&ctx);
        if self.pending_first_frame {
            self.pending_first_frame = false;
            self.show_first_frame(&ctx);
        }
        self.poll_job(&ctx);
        self.tick_playback(&ctx);
        if self.job.is_none() {
            let dropped: Vec<PathBuf> =
                ctx.input(|i| i.raw.dropped_files.iter().map(|f| f.path().to_path_buf()).collect());
            if let Some(p) = dropped.into_iter().next() {
                if p.extension().is_some_and(|e| e.eq_ignore_ascii_case("jgl")) {
                    self.load_player(&ctx, &p);
                } else {
                    self.set_input(p);
                }
            }
            if let Some(p) = self.pending_watch.take() {
                self.load_player(&ctx, &p);
            }
        }

        egui::Panel::left("settings")
            .resizable(true)
            .default_size(340.0)
            .min_size(290.0)
            .show(ui, |ui| {
                ui.add_space(6.0);
                ui.heading("Juggle65");
                ui.label(RichText::new("Full-colour video for the MEGA65").weak());
                ui.separator();
                egui::ScrollArea::vertical()
                    .auto_shrink([false, false])
                    .show(ui, |ui| self.settings_ui(ui));
            });

        egui::Panel::bottom("actions").show(ui, |ui| {
            ui.add_space(6.0);
            ui.horizontal(|ui| {
                if let Some(job) = &self.job {
                    if ui.add_sized([120.0, 30.0], egui::Button::new("Cancel")).clicked() {
                        job.cancel.store(true, Ordering::Relaxed);
                    }
                    let (label, frac) = match self.progress {
                        Some((p, d, t)) => (format!("{} {d}/{t}", p.label()), d as f32 / t.max(1) as f32),
                        None => ("Starting…".into(), 0.0),
                    };
                    let el = job.started.elapsed().as_secs();
                    ui.add(
                        egui::ProgressBar::new(frac)
                            .text(format!("{label} · {}:{:02}", el / 60, el % 60))
                            .desired_height(30.0),
                    );
                } else {
                    let ready = self.input.is_some() && matches!(self.info, Some(Ok(_))) && self.out_path().is_some();
                    let b = ui.add_enabled(
                        ready,
                        egui::Button::new(RichText::new("Encode").strong()).min_size(Vec2::new(120.0, 30.0)),
                    );
                    if b.clicked() {
                        self.start(&ctx);
                    }
                    if let Some(p) = self.out_path() {
                        ui.label(
                            RichText::new(format!("Saves {}", p.file_name().unwrap_or_default().to_string_lossy()))
                                .weak(),
                        )
                        .on_hover_text(p.display().to_string());
                    }
                }
            });
            ui.add_space(6.0);
        });

        egui::CentralPanel::default().show(ui, |ui| {
            let avail = ui.available_size();
            let scale = ((avail.x - 8.0) / W as f32)
                .min((avail.y * 0.62) / H as f32)
                .max(1.0)
                .floor()
                .min(4.0);
            let size = Vec2::new(W as f32 * scale, H as f32 * scale);
            ui.vertical_centered(|ui| {
                match &self.preview {
                    Some(t) => {
                        ui.image((t.id(), size));
                    }
                    None => {
                        let (rect, _) = ui.allocate_exact_size(size, egui::Sense::hover());
                        ui.painter().rect_filled(rect, 4.0, Color32::from_gray(24));
                        ui.painter().text(
                            rect.center(),
                            egui::Align2::CENTER_CENTER,
                            "Open or drop a video to start",
                            egui::FontId::proportional(18.0),
                            Color32::from_gray(150),
                        );
                    }
                }
                ui.label(RichText::new(&self.preview_label).small().weak());
            });
            if self.job.is_none() && self.playback.is_some() {
                self.player_controls(ui);
            }
            ui.separator();
            self.results_ui(ui);
            egui::CollapsingHeader::new("Log")
                .default_open(self.report.is_none())
                .show(ui, |ui| {
                    egui::ScrollArea::vertical()
                        .max_height(240.0)
                        .stick_to_bottom(true)
                        .show(ui, |ui| {
                            for l in &self.log {
                                ui.label(RichText::new(l).monospace().size(13.0));
                            }
                        });
                });
        });
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn icon_decodes() {
        let i = super::app_icon().expect("assets/icon.png is a 256 px RGBA PNG");
        assert_eq!((i.width, i.height, i.rgba.len()), (256, 256, 256 * 256 * 4));
    }
}
