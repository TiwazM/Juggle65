//! PSID (.sid) files: header parsing and placement checks (mirrors `jgl/psid.py`).

use anyhow::{bail, Result};
use std::path::Path;

/// Bank-0 memory the player leaves free; a tune must lie in one range.
pub const FREE_RANGES: [(u16, u16); 3] = [(0x0400, 0x1FFF), (0x6000, 0xCFFF), (0xE000, 0xFFF9)];
/// ... except this, which the codebook codec's player uses (codebooks and buffers).
pub const CB_RESERVED: (u16, u16) = (0xA000, 0xAFFF);

#[derive(Clone, Debug)]
pub struct Sid {
    pub name: String,
    pub author: String,
    pub load: u16,
    pub init: u16,
    pub play: u16,
    pub songs: u16,
    pub start_song: u8,
    /// 0 = 50 Hz (VBI), 1 = 60 Hz (CIA)
    pub speed: u8,
    pub data: Vec<u8>,
}

impl Sid {
    pub fn end(&self) -> u32 {
        self.load as u32 + self.data.len() as u32 - 1
    }
}

fn latin1(b: &[u8]) -> String {
    b.iter().take_while(|&&c| c != 0).map(|&c| c as char).collect()
}

pub fn load(path: &Path, song: Option<u32>) -> Result<Sid> {
    let raw = std::fs::read(path)?;
    let p = path.display();
    if raw.len() < 0x7C {
        bail!("{p}: too short for a SID file");
    }
    match &raw[0..4] {
        b"RSID" => bail!("{p}: RSID tunes need a real C64 environment; only PSID is supported"),
        b"PSID" => {}
        _ => bail!("{p}: not a PSID file"),
    }
    let be16 = |o: usize| u16::from_be_bytes([raw[o], raw[o + 1]]);
    let off = be16(6) as usize;
    let mut load_a = be16(8);
    let mut init = be16(10);
    let play = be16(12);
    let songs = be16(14);
    let start = be16(16);
    let speed = u32::from_be_bytes([raw[18], raw[19], raw[20], raw[21]]);
    let name = latin1(&raw[22..54]);
    let author = latin1(&raw[54..86]);
    if off > raw.len() {
        bail!("{p}: bad data offset");
    }
    let mut data = raw[off..].to_vec();
    if load_a == 0 {
        if data.len() < 2 {
            bail!("{p}: no data");
        }
        load_a = data[0] as u16 | (data[1] as u16) << 8;
        data.drain(0..2);
    }
    if init == 0 {
        init = load_a;
    }
    if play == 0 {
        bail!("{p}: the tune installs its own interrupt (play address 0); not supported");
    }
    let s = song.unwrap_or(start as u32) as i64 - 1;
    if s < 0 || s >= songs as i64 {
        bail!("{p}: song {} out of range 1..{songs}", s + 1);
    }
    let spd = ((speed >> (s.min(31) as u32)) & 1) as u8;
    let sid = Sid {
        name,
        author,
        load: load_a,
        init,
        play,
        songs,
        start_song: s as u8,
        speed: spd,
        data,
    };
    if !FREE_RANGES
        .iter()
        .any(|&(a, b)| a as u32 <= sid.load as u32 && sid.end() <= b as u32)
    {
        let rng: Vec<String> = FREE_RANGES.iter().map(|(a, b)| format!("${a:04X}-${b:04X}")).collect();
        bail!(
            "{p}: tune occupies ${:04X}-${:04X}; the player leaves {} free",
            sid.load,
            sid.end(),
            rng.join(", ")
        );
    }
    Ok(sid)
}
