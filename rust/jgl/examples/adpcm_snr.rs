//! Block ADPCM quality and speed on raw mono s16le sound:
//!     cargo run --release -p jgl --example adpcm_snr -- ref.raw [alpha [out.raw]]
use jgl::adpcm;

fn main() {
    let a: Vec<String> = std::env::args().collect();
    let raw = std::fs::read(&a[1]).unwrap();
    let x: Vec<i16> = raw.chunks_exact(2).map(|c| i16::from_le_bytes([c[0], c[1]])).collect();
    let x = &x[..x.len() / 8 * 8];
    let t0 = std::time::Instant::now();
    let alpha: f64 = a.get(2).map_or(0.0, |v| v.parse().unwrap());
    let enc = adpcm::encode_weighted(x, &mut adpcm::State::default(), alpha);
    let dt = t0.elapsed().as_secs_f64();
    let mut y = Vec::new();
    adpcm::decode(&enc, &mut adpcm::State::default(), &mut y);
    let (mut se, mut sx, mut seg, mut nseg) = (0f64, 0f64, 0f64, 0);
    for (xs, ys) in x.chunks(512).zip(y.chunks(512)) {
        let fx: f64 = xs.iter().map(|&v| (v as f64).powi(2)).sum();
        let fe: f64 = xs.iter().zip(ys).map(|(&a, &b)| (a as f64 - b as f64).powi(2)).sum();
        sx += fx;
        se += fe;
        if fx > 512.0 * 100.0 * 100.0 {
            let s = if fe > 0.0 { 10.0 * (fx / fe).log10() } else { 60.0 };
            seg += s.clamp(-10.0, 60.0);
            nseg += 1;
        }
    }
    let mut hist = [0usize; 8];
    for b in enc.chunks(5) {
        hist[(b[0] & 7) as usize] += 1;
    }
    println!(
        "{} samples, {} bytes ({:.2} bits/sample), SNR {:.1} dB, segSNR {:.1} dB, encode {:.2} s ({:.0}x real time at 22018 Hz)",
        x.len(),
        enc.len(),
        enc.len() as f64 * 8.0 / x.len() as f64,
        10.0 * (sx / se).log10(),
        seg / nseg as f64,
        dt,
        x.len() as f64 / 22018.0 / dt
    );
    println!(
        "alpha {alpha}: player decode {:.1} cycles a sample; predictor use: {hist:?}",
        adpcm::decode_cycles(&enc) as f64 / x.len() as f64
    );
    if let Some(o) = a.get(3) {
        std::fs::write(o, y.iter().flat_map(|v| v.to_le_bytes()).collect::<Vec<u8>>()).unwrap();
    }
}
