//! Seeking through snapshots gives the same frames as decoding straight
//! through.  Needs a .JGL: JGL_TEST_FILE=path cargo test -p jgl --test seek -- --ignored
use jgl::refdec::Stream;
use std::sync::Arc;

#[test]
#[ignore]
fn seek_matches_sequential() {
    let path = std::env::var("JGL_TEST_FILE").expect("JGL_TEST_FILE");
    let data = Arc::new(std::fs::read(path).unwrap());
    let mut seq = Stream::new(data.clone()).unwrap();
    let mut frames = Vec::new();
    while let Some((_, rgb)) = seq.next_frame().unwrap() {
        frames.push(rgb);
    }
    let mut s = Stream::new(data).unwrap();
    let mut snaps = Vec::new();
    loop {
        if s.next_index() % 50 == 0 {
            snaps.push(s.snapshot());
        }
        if s.advance().unwrap().is_none() {
            break;
        }
    }
    let n = frames.len() as u32;
    // every frame, visited backwards, so each one needs a snapshot
    for f in (0..n).rev() {
        s.restore(&snaps[(f / 50) as usize]);
        while s.next_index() <= f {
            s.advance().unwrap();
        }
        assert!(s.last_rgb() == frames[f as usize], "frame {f} differs");
    }
}
