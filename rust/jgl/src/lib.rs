//! Juggle65: lossless 320x200x256 video for the stock MEGA65.
//!
//! The encoder library behind the `juggle65` command-line tool and the
//! Juggle65 app.  It is a port of the Python encoder in the same repository
//! (`jgl/`); the file format is described in DESIGN.md.

pub mod adpcm;
pub mod cbook;
pub mod codec;
pub mod d81;
pub mod denoise;
pub mod encoder;
pub mod format;
pub mod media;
pub mod player;
pub mod psid;
pub mod quality;
pub mod quantize;
pub mod refdec;
pub mod sim;

pub use encoder::{encode, Event, Options, Report};
