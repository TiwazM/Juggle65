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
// the codebook codec's player (assembled with CODEBOOK=1)
const PLAIN_CB: &[u8] = include_bytes!("../players/PLAYERCB.PRG");
const VERIFY_CB: &[u8] = include_bytes!("../players/VERIFYCB.PRG");
const BENCH_CB: &[u8] = include_bytes!("../players/BENCHCB.PRG");
const DEFAULT_NAME: &[u8] = b"VIDEO.JGL";
const NAME_FIELD: usize = 64;

/// The menu (player/menu.asm, with both players inside): lists the .JGL files
/// of an SD card folder and plays any of them, so one disk serves every video.
pub const MENU: &[u8] = include_bytes!("../players/JUGGLE65.PRG");

/// A D81 holding the menu as "JUGGLE65".
pub fn menu_d81() -> Result<Vec<u8>> {
    crate::d81::make_d81(&[("JUGGLE65".to_string(), MENU.to_vec())], "JUGGLE65")
}

/// A player PRG that opens `filename` (a plain name in the same folder);
/// `codebook`: for a file made with the codebook codec.
pub fn build_player(filename: &str, build: Build, codebook: bool) -> Result<Vec<u8>> {
    let name = filename.to_ascii_uppercase();
    if name.is_empty() || name.len() > 62 || name.contains('/') || name.contains('\\') || !name.is_ascii() {
        bail!("file name must be a plain ASCII name of up to 62 characters");
    }
    let mut data = match (build, codebook) {
        (Build::Plain, false) => PLAIN,
        (Build::Verify, false) => VERIFY,
        (Build::Bench, false) => BENCH,
        (Build::Plain, true) => PLAIN_CB,
        (Build::Verify, true) => VERIFY_CB,
        (Build::Bench, true) => BENCH_CB,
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
        let p = build_player("movie.jgl", Build::Plain, false).unwrap();
        assert!(p.windows(9).any(|w| w == b"MOVIE.JGL"));
        assert!(!p.windows(9).any(|w| w == b"VIDEO.JGL"));
        assert_eq!(p.len(), PLAIN.len());
        let c = build_player("movie.jgl", Build::Bench, true).unwrap();
        assert!(c.windows(9).any(|w| w == b"MOVIE.JGL"));
        assert_ne!(c, build_player("movie.jgl", Build::Bench, false).unwrap());
    }

    #[test]
    fn menu_holds_both_players() {
        // BASIC line at $2001: BANK 0:SYS $6000 (the menu)
        assert_eq!(&MENU[..2], &[0x01, 0x20]);
        assert!(MENU[2..40].windows(6).any(|w| w == b" $6000"));
        // the players' entry code: the Lossless one at $2020, the Cinema one
        // stored at $8000 (its $2001); later code differs from the per-file builds
        let code = 2 + 0x2020 - 0x2001;
        assert_eq!(&MENU[code..code + 12], &PLAIN[code..code + 12]);
        let cb = 2 + 0x8000 - 0x2001 + 0x1f;
        assert_eq!(&MENU[cb..cb + 12], &PLAIN_CB[code..code + 12]);
        assert!(MENU.windows(9).filter(|w| *w == b"VIDEO.JGL").count() == 2);
        let d = menu_d81().unwrap();
        assert_eq!(d.len(), 819_200);
    }
}
