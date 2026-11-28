//! Sound for the player: a file's PCM track through the default output
//! device.  The track's play position is the playback clock: the picture
//! shows the frame that this position belongs to, so the two cannot drift.

use anyhow::{anyhow, bail, Result};
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use jgl::refdec::AudioTrack;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;

const ONE: f64 = 4_294_967_296.0; // positions are 32.32 fixed point, in source samples

struct Shared {
    track: AudioTrack,
    frames: u64,
    pos: AtomicU64,
    playing: AtomicBool,
    muted: AtomicBool,
}

pub struct Audio {
    shared: Arc<Shared>,
    _stream: cpal::Stream,
}

impl Audio {
    /// Open the default output device for `track`; starts paused at 0.
    pub fn start(track: AudioTrack) -> Result<Audio> {
        if track.samples.is_empty() || track.channels == 0 {
            bail!("no samples");
        }
        let frames = (track.samples.len() / track.channels) as u64;
        let shared = Arc::new(Shared {
            track,
            frames,
            pos: AtomicU64::new(0),
            playing: AtomicBool::new(false),
            muted: AtomicBool::new(false),
        });
        let host = cpal::default_host();
        let device = host
            .default_output_device()
            .ok_or_else(|| anyhow!("no audio output device"))?;
        let supported = device.default_output_config()?;
        let config = supported.config();
        let stream = match supported.sample_format() {
            cpal::SampleFormat::F32 => build::<f32>(&device, &config, shared.clone())?,
            cpal::SampleFormat::I16 => build::<i16>(&device, &config, shared.clone())?,
            cpal::SampleFormat::U16 => build::<u16>(&device, &config, shared.clone())?,
            cpal::SampleFormat::I32 => build::<i32>(&device, &config, shared.clone())?,
            cpal::SampleFormat::F64 => build::<f64>(&device, &config, shared.clone())?,
            f => bail!("audio output format {f:?} not supported"),
        };
        stream.play()?;
        Ok(Audio {
            shared,
            _stream: stream,
        })
    }

    pub fn set_playing(&self, on: bool) {
        self.shared.playing.store(on, Ordering::Relaxed);
    }

    pub fn set_muted(&self, on: bool) {
        self.shared.muted.store(on, Ordering::Relaxed);
    }

    pub fn muted(&self) -> bool {
        self.shared.muted.load(Ordering::Relaxed)
    }

    /// Move to source sample `n`.
    pub fn seek(&self, n: u64) {
        self.shared
            .pos
            .store(n.min(self.shared.frames) << 32, Ordering::Relaxed);
    }

    /// The current position in source samples.
    pub fn position(&self) -> u64 {
        self.shared.pos.load(Ordering::Relaxed) >> 32
    }

    /// True once the whole track has played.
    pub fn at_end(&self) -> bool {
        self.position() + 1 >= self.shared.frames
    }

    pub fn rate(&self) -> u32 {
        self.shared.track.rate
    }
}

fn build<T>(device: &cpal::Device, config: &cpal::StreamConfig, s: Arc<Shared>) -> Result<cpal::Stream>
where
    T: cpal::SizedSample + cpal::FromSample<f32>,
{
    let out_ch = config.channels as usize;
    let step = (s.track.rate as f64 / config.sample_rate as f64 * ONE) as u64;
    let src_ch = s.track.channels;
    let stream = device.build_output_stream(
        config,
        move |data: &mut [T], _: &cpal::OutputCallbackInfo| {
            let playing = s.playing.load(Ordering::Relaxed);
            let gain = if s.muted.load(Ordering::Relaxed) { 0.0 } else { 1.0 };
            let start = s.pos.load(Ordering::Relaxed);
            let mut pos = start;
            let smp = &s.track.samples;
            for frame in data.chunks_mut(out_ch.max(1)) {
                let i = (pos >> 32) as usize;
                let (l, r) = if playing && (i as u64) + 1 < s.frames {
                    // linear interpolation to the device's rate
                    let f = (pos & 0xFFFF_FFFF) as f32 / ONE as f32;
                    let at = |k: usize, c: usize| smp[k * src_ch + c.min(src_ch - 1)];
                    let l = at(i, 0) + (at(i + 1, 0) - at(i, 0)) * f;
                    let r = at(i, 1) + (at(i + 1, 1) - at(i, 1)) * f;
                    pos += step;
                    (l * gain, r * gain)
                } else {
                    (0.0, 0.0)
                };
                match frame.len() {
                    1 => frame[0] = T::from_sample(0.5 * (l + r)),
                    _ => {
                        for (c, out) in frame.iter_mut().enumerate() {
                            *out = T::from_sample(match c {
                                0 => l,
                                1 => r,
                                _ => 0.0,
                            });
                        }
                    }
                }
            }
            if pos != start {
                // keep a seek that happened while this buffer was filled
                let _ = s.pos.compare_exchange(start, pos, Ordering::Relaxed, Ordering::Relaxed);
            }
        },
        |e| eprintln!("audio: {e}"),
        None,
    )?;
    Ok(stream)
}
