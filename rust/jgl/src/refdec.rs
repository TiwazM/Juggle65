//! Reference decoder: the player's semantics, used to prove that a stream
//! reconstructs the indexed frames exactly (mirrors `jgl/refdec.py`).

use crate::format::*;
use anyhow::{bail, Result};

pub enum Event<'a> {
    /// Frame n is complete: the frame buffer (linear order) and the palette
    /// registers in force (None before the first PALETTE chunk).
    Frame {
        n: u32,
        lin: &'a [u8],
        pal: Option<&'a [u8]>,
    },
    Audio(&'a [u8]),
    Sid(&'a [u8]),
}

/// Execute the ops of one VIDEO chunk body; returns the new cursor.
pub fn run_ops(body: &[u8], back: &mut [u8], front: &[u8], mut cur: usize) -> Result<usize> {
    let mut i = 0;
    loop {
        if i >= body.len() {
            bail!("VIDEO chunk without EXT END");
        }
        let h = body[i];
        i += 1;
        let op = h >> 5;
        let l = (h & 31) as usize;
        if op == OP_EXT {
            if l as u8 == EXT_END {
                return Ok(cur);
            }
            bail!("unknown EXT {l}");
        }
        if l == 0 {
            bail!("reserved length 0");
        }
        let n = if l <= 29 {
            l
        } else if l == 30 {
            i += 1;
            30 + body[i - 1] as usize
        } else {
            i += 2;
            body[i - 2] as usize | (body[i - 1] as usize) << 8
        };
        if cur + n > FB_SIZE {
            bail!("op runs past the frame (cursor {cur}, n {n})");
        }
        match op {
            OP_SKIP => {}
            OP_LIT => {
                back[cur..cur + n].copy_from_slice(&body[i..i + n]);
                i += n;
            }
            OP_FILL => {
                back[cur..cur + n].fill(body[i]);
                i += 1;
            }
            OP_PREV => back[cur..cur + n].copy_from_slice(&front[cur..cur + n]),
            OP_MOVE => {
                let d = i16::from_le_bytes([body[i], body[i + 1]]) as isize;
                i += 2;
                let s = cur as isize + d;
                if s < 0 || s as usize + n > FB_SIZE {
                    bail!("MOVE source outside the frame");
                }
                back[cur..cur + n].copy_from_slice(&front[s as usize..s as usize + n]);
            }
            OP_MASK => {
                let t = body[i];
                i += 1;
                for k in 0..n {
                    let v = body[i + k];
                    if v != t {
                        back[cur + k] = v;
                    }
                }
                i += n;
            }
            OP_SELF => {
                let d = u16::from_le_bytes([body[i], body[i + 1]]) as usize;
                i += 2;
                if d < n || cur < d {
                    bail!("SELF with overlap or before the frame");
                }
                back.copy_within(cur - d..cur - d + n, cur);
            }
            _ => unreachable!(),
        }
        cur += n;
    }
}

/// Decode a whole file, calling `on` for every event.  Checks frame checksums
/// when the stream carries them.
pub fn decode(data: &[u8], mut on: impl FnMut(Event) -> Result<()>) -> Result<Header> {
    let hdr = Header::unpack(&data[..SECTOR.min(data.len())])?;
    let mut s = SECTOR;
    let end = (SECTOR + hdr.stream_len as usize).min(data.len());
    let mut bufs = [vec![0u8; FB_SIZE], vec![0u8; FB_SIZE]];
    let mut frame: u32 = 0;
    let mut cur = 0usize;
    let mut pal: Option<&[u8]> = None;
    let mut books = crate::cbook::Books::default();
    while s < end {
        if s + 3 > data.len() {
            bail!("truncated chunk header at {s}");
        }
        let t = data[s];
        let ln = data[s + 1] as usize | (data[s + 2] as usize) << 8;
        if s + 3 + ln > data.len() {
            bail!("truncated chunk at {s}");
        }
        let body = &data[s + 3..s + 3 + ln];
        s += 3 + ln;
        match t {
            CH_VIDEO => {
                let (a, b) = bufs.split_at_mut(1);
                let (back, front) = if frame & 1 == 0 {
                    (&mut a[0], &b[0])
                } else {
                    (&mut b[0], &a[0])
                };
                cur = run_ops(body, back, front, cur)?;
            }
            CH_CBOOK => crate::cbook::apply_book(body, &mut books)?,
            CH_UNITS => {
                let (a, b) = bufs.split_at_mut(1);
                let (back, front) = if frame & 1 == 0 {
                    (&mut a[0], &b[0])
                } else {
                    (&mut b[0], &a[0])
                };
                cur = crate::cbook::run_units(body, back, front, cur, &books)?;
            }
            CH_AUDIO => on(Event::Audio(body))?,
            CH_PALETTE => pal = Some(body),
            CH_FRAME => {
                let back = &bufs[(frame & 1) as usize];
                if ln >= 8 && hdr.flags & F_CHECKSUM != 0 {
                    let s1 = u32::from_le_bytes([body[0], body[1], body[2], body[3]]);
                    let s2 = u32::from_le_bytes([body[4], body[5], body[6], body[7]]);
                    if (s1, s2) != checksum(back) {
                        bail!("checksum mismatch in frame {frame}");
                    }
                }
                on(Event::Frame {
                    n: frame,
                    lin: back,
                    pal,
                })?;
                frame += 1;
                cur = 0;
            }
            CH_SID => on(Event::Sid(body))?,
            CH_END => break,
            _ => bail!("unknown chunk type {t:#x} at {}", s - 3 - ln),
        }
    }
    Ok(hdr)
}

/// RGB (row-major, 3 bytes a pixel) of a decoded frame.
pub fn frame_rgb(lin: &[u8], pal_regs: Option<&[u8]>) -> Vec<u8> {
    let pal = pal_regs.map(regs_to_palette).unwrap_or([[0u8; 3]; 256]);
    let img = from_linear(lin);
    let mut rgb = Vec::with_capacity(FB_SIZE * 3);
    for &i in &img {
        rgb.extend_from_slice(&pal[i as usize]);
    }
    rgb
}

/// Frame-by-frame decoding of a whole file, for previews and playback.
pub struct Stream {
    data: std::sync::Arc<Vec<u8>>,
    pub header: Header,
    pos: usize,
    end: usize,
    bufs: [Vec<u8>; 2],
    frame: u32,
    cur: usize,
    pal: Option<Vec<u8>>,
    books: crate::cbook::Books,
}

/// The decoder's whole state before some frame, for seeking.
#[derive(Clone)]
pub struct Snapshot {
    pos: usize,
    frame: u32,
    cur: usize,
    bufs: [Vec<u8>; 2],
    pal: Option<Vec<u8>>,
    books: crate::cbook::Books,
}

impl Snapshot {
    /// The frame decoded next after restoring this.
    pub fn frame(&self) -> u32 {
        self.frame
    }
}

impl Stream {
    pub fn new(data: std::sync::Arc<Vec<u8>>) -> Result<Stream> {
        let header = Header::unpack(&data[..SECTOR.min(data.len())])?;
        let end = (SECTOR + header.stream_len as usize).min(data.len());
        Ok(Stream {
            data,
            header,
            pos: SECTOR,
            end,
            bufs: [vec![0u8; FB_SIZE], vec![0u8; FB_SIZE]],
            frame: 0,
            cur: 0,
            pal: None,
            books: Default::default(),
        })
    }

    pub fn rewind(&mut self) {
        self.pos = SECTOR;
        self.frame = 0;
        self.cur = 0;
        self.pal = None;
        self.bufs = [vec![0u8; FB_SIZE], vec![0u8; FB_SIZE]];
        self.books = Default::default();
    }

    pub fn frames_per_second(&self) -> f64 {
        self.header.fps_num as f64 / self.header.fps_den.max(1) as f64
    }

    /// The frame that is decoded next.
    pub fn next_index(&self) -> u32 {
        self.frame
    }

    pub fn snapshot(&self) -> Snapshot {
        Snapshot {
            pos: self.pos,
            frame: self.frame,
            cur: self.cur,
            bufs: self.bufs.clone(),
            pal: self.pal.clone(),
            books: self.books.clone(),
        }
    }

    pub fn restore(&mut self, s: &Snapshot) {
        self.pos = s.pos;
        self.frame = s.frame;
        self.cur = s.cur;
        self.bufs = s.bufs.clone();
        self.pal = s.pal.clone();
        self.books = s.books.clone();
    }

    /// Decode up to the end of the next frame; returns its number, or None at the end.
    pub fn advance(&mut self) -> Result<Option<u32>> {
        while self.pos + 3 <= self.end {
            let s = self.pos;
            let t = self.data[s];
            let ln = self.data[s + 1] as usize | (self.data[s + 2] as usize) << 8;
            if s + 3 + ln > self.data.len() {
                bail!("truncated chunk at {s}");
            }
            self.pos += 3 + ln;
            let body = &self.data[s + 3..s + 3 + ln];
            match t {
                CH_VIDEO => {
                    let (a, b) = self.bufs.split_at_mut(1);
                    let (back, front) = if self.frame & 1 == 0 {
                        (&mut a[0], &b[0])
                    } else {
                        (&mut b[0], &a[0])
                    };
                    self.cur = run_ops(body, back, front, self.cur)?;
                }
                CH_CBOOK => crate::cbook::apply_book(body, &mut self.books)?,
                CH_UNITS => {
                    let (a, b) = self.bufs.split_at_mut(1);
                    let (back, front) = if self.frame & 1 == 0 {
                        (&mut a[0], &b[0])
                    } else {
                        (&mut b[0], &a[0])
                    };
                    self.cur = crate::cbook::run_units(body, back, front, self.cur, &self.books)?;
                }
                CH_PALETTE => self.pal = Some(body.to_vec()),
                CH_FRAME => {
                    let n = self.frame;
                    self.frame += 1;
                    self.cur = 0;
                    return Ok(Some(n));
                }
                CH_END => break,
                _ => {}
            }
        }
        Ok(None)
    }

    /// RGB of the frame decoded last (black before the first).
    pub fn last_rgb(&self) -> Vec<u8> {
        let n = self.frame.saturating_sub(1);
        frame_rgb(&self.bufs[(n & 1) as usize], self.pal.as_deref())
    }

    /// The next frame as (number, 320x200 RGB), or None at the end.
    pub fn next_frame(&mut self) -> Result<Option<(u32, Vec<u8>)>> {
        Ok(self.advance()?.map(|n| (n, self.last_rgb())))
    }
}

/// A file's PCM sound as one track.
pub struct AudioTrack {
    /// Samples a second (the header's audio rate).
    pub rate: u32,
    pub channels: usize,
    /// Interleaved, -1..1.
    pub samples: Vec<f32>,
}

/// The sampled sound of a file, None if it has none.  Audio chunks hold
/// consecutive samples (stereo: the left block, then the right block), as
/// PCM or as ADPCM blocks; frame n starts at `frame_start_sample(n, rate,
/// fps_num, fps_den)` (ADPCM: rounded down to a block of 8).
pub fn audio_track(data: &[u8]) -> Result<Option<AudioTrack>> {
    let hdr = Header::unpack(&data[..SECTOR.min(data.len())])?;
    if hdr.flags & F_AUDIO == 0 || hdr.audio_rate == 0 {
        return Ok(None);
    }
    let channels = if hdr.flags & F_STEREO != 0 { 2 } else { 1 };
    let bytes = if hdr.flags & F_AUDIO16 != 0 { 2 } else { 1 };
    let sample = |b: &[u8], i: usize| -> f32 {
        if bytes == 2 {
            i16::from_le_bytes([b[2 * i], b[2 * i + 1]]) as f32 / 32768.0
        } else {
            b[i] as i8 as f32 / 128.0
        }
    };
    let adpcm = hdr.flags & F_ADPCM != 0;
    let mut st = [crate::adpcm::State::default(); 2];
    let mut dec: [Vec<i16>; 2] = [Vec::new(), Vec::new()];
    let mut samples = Vec::new();
    let (mut s, end) = (SECTOR, (SECTOR + hdr.stream_len as usize).min(data.len()));
    while s + 3 <= end {
        let t = data[s];
        let ln = data[s + 1] as usize | (data[s + 2] as usize) << 8;
        if s + 3 + ln > data.len() {
            bail!("truncated chunk at {s}");
        }
        let body = &data[s + 3..s + 3 + ln];
        s += 3 + ln;
        match t {
            CH_AUDIO if adpcm => {
                let half = ln / channels;
                for c in 0..channels {
                    dec[c].clear();
                    crate::adpcm::decode(&body[c * half..(c + 1) * half], &mut st[c], &mut dec[c]);
                }
                for i in 0..dec[0].len() {
                    for c in 0..channels {
                        samples.push(dec[c][i] as f32 / 32768.0);
                    }
                }
            }
            CH_AUDIO => {
                let n = ln / (bytes * channels);
                let block = n * bytes;
                for i in 0..n {
                    samples.push(sample(body, i));
                    if channels == 2 {
                        samples.push(sample(&body[block..], i));
                    }
                }
            }
            CH_END => break,
            _ => {}
        }
    }
    Ok(Some(AudioTrack {
        rate: hdr.audio_rate,
        channels,
        samples,
    }))
}
