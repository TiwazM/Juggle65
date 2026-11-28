//! Minimal 1581/D81 image writer: a fresh disk holding a few PRG files
//! (mirrors `jgl/d81.py`).  On the MEGA65 the player is LOADed from a mounted
//! D81 while the video sits on the SD card's FAT32 partition next to it.

use anyhow::{bail, Result};

const TRACKS: usize = 80;
const SECTORS: usize = 40;
const SIZE: usize = 256;
const DIR_TRACK: usize = 40;

fn off(t: usize, s: usize) -> usize {
    ((t - 1) * SECTORS + s) * SIZE
}

fn pad16(s: &str) -> [u8; 16] {
    let mut out = [0xA0u8; 16];
    for (i, c) in s.to_ascii_uppercase().bytes().take(16).enumerate() {
        out[i] = if c.is_ascii() { c } else { b'?' };
    }
    out
}

/// files: (name on the disk, PRG bytes).  Returns the image.
pub fn make_d81(files: &[(String, Vec<u8>)], label: &str) -> Result<Vec<u8>> {
    if files.len() > 8 {
        bail!("this writer puts at most 8 files on a disk");
    }
    let disk_id = *b"65";
    let mut img = vec![0u8; TRACKS * SECTORS * SIZE];
    let mut used = std::collections::HashSet::new();
    for s in 0..4 {
        used.insert((DIR_TRACK, s));
    }
    let mut free: std::collections::VecDeque<(usize, usize)> = (1..=TRACKS)
        .filter(|&t| t != DIR_TRACK)
        .flat_map(|t| (0..SECTORS).map(move |s| (t, s)))
        .collect();
    let mut entries = Vec::new();
    for (name, data) in files {
        let chunks: Vec<&[u8]> = if data.is_empty() {
            vec![&[][..]]
        } else {
            data.chunks(254).collect()
        };
        let mut secs = Vec::new();
        for _ in &chunks {
            secs.push(free.pop_front().ok_or_else(|| anyhow::anyhow!("disk full"))?);
        }
        for (k, (chunk, &(t, s))) in chunks.iter().zip(&secs).enumerate() {
            let o = off(t, s);
            if k + 1 < secs.len() {
                img[o] = secs[k + 1].0 as u8;
                img[o + 1] = secs[k + 1].1 as u8;
            } else {
                img[o] = 0;
                img[o + 1] = (chunk.len() + 1) as u8;
            }
            img[o + 2..o + 2 + chunk.len()].copy_from_slice(chunk);
            used.insert((t, s));
        }
        let stem = std::path::Path::new(name)
            .file_stem()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_default();
        entries.push((pad16(&stem), secs[0], secs.len()));
    }
    // header 40/0
    let h = off(DIR_TRACK, 0);
    img[h..h + 4].copy_from_slice(&[DIR_TRACK as u8, 3, 0x44, 0]);
    img[h + 4..h + 20].copy_from_slice(&pad16(label));
    img[h + 20..h + 22].copy_from_slice(&[0xA0, 0xA0]);
    img[h + 22..h + 24].copy_from_slice(&disk_id);
    img[h + 24..h + 29].copy_from_slice(&[0xA0, b'3', b'D', 0xA0, 0xA0]);
    // BAM 40/1 (tracks 1-40) and 40/2 (tracks 41-80)
    for (half, sec) in [(0usize, 1usize), (1, 2)] {
        let b = off(DIR_TRACK, sec);
        if half == 0 {
            img[b..b + 2].copy_from_slice(&[DIR_TRACK as u8, 2]);
        } else {
            img[b..b + 2].copy_from_slice(&[0, 0xFF]);
        }
        img[b + 2..b + 6].copy_from_slice(&[0x44, 0xBB, disk_id[0], disk_id[1]]);
        img[b + 6] = 0xC0;
        img[b + 7] = 0;
        for i in 0..40 {
            let t = half * 40 + i + 1;
            let bits: Vec<u8> = (0..SECTORS)
                .map(|s| if used.contains(&(t, s)) { 0 } else { 1 })
                .collect();
            let e = b + 0x10 + 6 * i;
            img[e] = bits.iter().sum();
            for byte in 0..5 {
                img[e + 1 + byte] = (0..8).map(|j| bits[byte * 8 + j] << j).sum();
            }
        }
    }
    // directory 40/3
    let d = off(DIR_TRACK, 3);
    img[d..d + 2].copy_from_slice(&[0, 0xFF]);
    for (i, (name, (t, s), n)) in entries.iter().enumerate() {
        let e = d + 32 * i;
        img[e + 2] = 0x82;
        img[e + 3] = *t as u8;
        img[e + 4] = *s as u8;
        img[e + 5..e + 21].copy_from_slice(name);
        img[e + 30] = (*n & 0xFF) as u8;
        img[e + 31] = (*n >> 8) as u8;
    }
    Ok(img)
}
