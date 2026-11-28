//! The MEGA65 player, assembled from `player/juggle65.asm` by
//! `tools/export_players.py` and embedded here; the file name it opens is
//! patched in (mirrors `jgl/player.py`, which assembles with ACME instead).

use anyhow::{bail, Result};

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum Build {
    /// Normal playback.
    Plain,
    /// Checks every frame's checksum (needs a stream encoded with checksums).
    Verify,
    /// Records per-frame timings in attic RAM at $8000000.
    Bench,
}

const PLAIN: &[u8] = include_bytes!("../players/PLAYER.PRG");
const VERIFY: &[u8] = include_bytes!("../players/VERIFY.PRG");
const BENCH: &[u8] = include_bytes!("../players/BENCH.PRG");
const DEFAULT_NAME: &[u8] = b"VIDEO.JGL";
const NAME_FIELD: usize = 64;

/// A player PRG that opens `filename` (a plain name in the same folder).
pub fn build_player(filename: &str, build: Build) -> Result<Vec<u8>> {
    let name = filename.to_ascii_uppercase();
    if name.is_empty() || name.len() > 62 || name.contains('/') || name.contains('\\') || !name.is_ascii() {
        bail!("file name must be a plain ASCII name of up to 62 characters");
    }
    let mut data = match build {
        Build::Plain => PLAIN,
        Build::Verify => VERIFY,
        Build::Bench => BENCH,
    }
    .to_vec();
    let off = data
        .windows(DEFAULT_NAME.len())
        .position(|w| w == DEFAULT_NAME)
        .expect("player has a file name field");
    let mut field = name.into_bytes();
    field.resize(NAME_FIELD, 0);
    data[off..off + NAME_FIELD].copy_from_slice(&field);
    Ok(data)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn patches_name() {
        let p = build_player("movie.jgl", Build::Plain).unwrap();
        assert!(p.windows(9).any(|w| w == b"MOVIE.JGL"));
        assert!(!p.windows(9).any(|w| w == b"VIDEO.JGL"));
        assert_eq!(p.len(), PLAIN.len());
    }
}
