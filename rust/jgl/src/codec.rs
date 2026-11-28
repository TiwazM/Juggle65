//! Frame encoder: turns an indexed frame into Juggle65 video ops (mirrors
//! `jgl/codec.py`; see its docstring for the op semantics).
//!
//! The parser is greedy with a cost of `bytes + lam * decode_cycles`; lam
//! trades stream size for decode time and is raised when a frame would
//! exceed its decode-cycle budget.

use crate::format::*;
use std::collections::BTreeMap;

// Decode cost model (CPU cycles at 40.5 MHz), measured with the player.
pub fn op_cyc(op: u8) -> u32 {
    match op {
        OP_SKIP => 125,
        OP_FILL | OP_PREV => 295,
        OP_MOVE | OP_SELF => 354,
        OP_LIT => 575,
        OP_MASK => 597,
        _ => 0,
    }
}
pub const CYC_PIECE: u32 = 120;
pub const CYC_CHUNK: u32 = 400;
pub const CYC_SECTOR: u32 = 1900;
pub const CYC_ATTIC: f64 = 20.5;
pub const DMA_PIECE: usize = 1024;

pub fn op_cycles(op: u8, n: usize) -> u32 {
    if op == OP_SKIP {
        return op_cyc(OP_SKIP);
    }
    let pieces = n.div_ceil(DMA_PIECE) as u32;
    op_cyc(op) + if op == OP_FILL { 1 } else { 2 } * n as u32 + (pieces.max(1) - 1) * CYC_PIECE
}

fn arg_bytes(op: u8) -> usize {
    match op {
        OP_FILL => 1,
        OP_MOVE | OP_SELF => 2,
        _ => 0,
    }
}

pub fn op_bytes(op: u8, n: usize) -> usize {
    len_hdr_size(n)
        + match op {
            OP_LIT => n,
            OP_MASK => 1 + n,
            _ => arg_bytes(op),
        }
}

/// One op: `arg` is the fill value, the MOVE/SELF offset or the MASK
/// transparent value; `data` holds LIT/MASK bytes.
#[derive(Clone, Debug, PartialEq)]
pub struct Op {
    pub op: u8,
    pub n: usize,
    pub arg: i32,
    pub data: Vec<u8>,
}

impl Op {
    fn new(op: u8, n: usize, arg: i32) -> Op {
        Op {
            op,
            n,
            arg,
            data: Vec::new(),
        }
    }
}

#[derive(Clone, Debug)]
pub struct EncParams {
    pub lam: f64,
    pub max_move: usize,
    pub max_self: usize,
    pub use_mask: bool,
    pub mask_gap: usize,
    pub min_count: usize,
}

impl Default for EncParams {
    fn default() -> Self {
        EncParams {
            lam: 0.012,
            max_move: 3,
            max_self: 3,
            use_mask: true,
            mask_gap: 12,
            min_count: 192,
        }
    }
}

#[derive(Clone, Debug, Default)]
pub struct FrameStats {
    pub ops: BTreeMap<&'static str, u32>,
    pub nbytes: usize,
    pub cycles: u64,
    pub nops: usize,
}

/// r[i] = number of consecutive true values starting at i.
fn run_lengths(mask: &[bool]) -> Vec<u32> {
    let n = mask.len();
    let mut r = vec![0u32; n];
    let mut run = 0u32;
    for i in (0..n).rev() {
        run = if mask[i] { run + 1 } else { 0 };
        r[i] = run;
    }
    r
}

/// m[i] = a[i] == b[i+d] (false where i+d is outside).
fn shifted_eq(a: &[u8], b: &[u8], d: isize) -> Vec<bool> {
    let n = a.len() as isize;
    (0..n)
        .map(|i| {
            let j = i + d;
            j >= 0 && j < n && a[i as usize] == b[j as usize]
        })
        .collect()
}

fn move_candidates() -> Vec<isize> {
    let mut v: Vec<isize> = (-24..=24).filter(|&k| k != 0).map(|k| 8 * k).collect();
    for s in [-2isize, -1, 1, 2] {
        for k in -6..=6isize {
            v.push(s * STRIP as isize + 8 * k);
        }
    }
    v.sort();
    v.dedup();
    v
}

const SELF_CANDIDATES: [isize; 8] = [
    8,
    16,
    24,
    64,
    STRIP as isize - 8,
    STRIP as isize,
    STRIP as isize + 8,
    2 * STRIP as isize,
];

/// Ops turning back buffer `b` into target `t`, with front buffer `f`.
pub fn encode_frame(t: &[u8], b: &[u8], f: &[u8], prm: &EncParams) -> (Vec<Op>, FrameStats) {
    let n = FB_SIZE;
    let lam = prm.lam;
    let eq_b: Vec<bool> = (0..n).map(|i| t[i] == b[i]).collect();
    if eq_b.iter().all(|&x| x) {
        return (Vec::new(), FrameStats::default());
    }
    // candidates: (op, d, runs)
    let mut cands: Vec<(u8, isize, Vec<u32>)> = Vec::new();
    cands.push((OP_SKIP, 0, run_lengths(&eq_b)));
    let eq_f: Vec<bool> = (0..n).map(|i| t[i] == f[i]).collect();
    cands.push((OP_PREV, 0, run_lengths(&eq_f)));
    let same_next: Vec<bool> = (0..n - 1).map(|i| t[i] == t[i + 1]).collect();
    let rl = run_lengths(&same_next);
    let mut fill = vec![1u32; n];
    for i in 0..n - 1 {
        fill[i] += rl[i];
    }
    cands.push((OP_FILL, 0, fill));

    let work: Vec<bool> = (0..n).map(|i| !eq_b[i] && !eq_f[i]).collect();
    if work.iter().filter(|&&x| x).count() > prm.min_count {
        let cand_d = move_candidates();
        let mut scores: Vec<(usize, isize)> = Vec::new();
        for &d in &cand_d {
            let m = shifted_eq(t, f, d);
            let c = (0..n).filter(|&i| work[i] && m[i]).count();
            if c >= prm.min_count {
                scores.push((c, d));
            }
        }
        scores.sort_by(|a, b| b.cmp(a)); // descending (count, offset), like sorted(reverse=True)
        for &(_, d) in scores.iter().take(prm.max_move) {
            cands.push((OP_MOVE, d, run_lengths(&shifted_eq(t, f, d))));
        }
        let mut sscores: Vec<(usize, isize, Vec<bool>)> = Vec::new();
        for &d in &SELF_CANDIDATES {
            let m = shifted_eq(t, t, -d); // t[i] == t[i-d]
            let c = (0..n).filter(|&i| work[i] && m[i]).count();
            if c >= prm.min_count {
                sscores.push((c, d, m));
            }
        }
        sscores.sort_by(|a, b| b.0.cmp(&a.0)); // stable, by count only
        for (_, d, m) in sscores.into_iter().take(prm.max_self) {
            let runs = run_lengths(&m).into_iter().map(|r| r.min(d as u32)).collect();
            cands.push((OP_SELF, d, runs));
        }
    }

    // savings of each candidate versus coding the same bytes as literals
    let lit_unit = 1.0 + 2.0 * lam;
    let mut best_s = vec![-1e9f64; n];
    let mut best_k = vec![-1i16; n];
    for (k, (op, _d, runs)) in cands.iter().enumerate() {
        let arg = arg_bytes(*op) as f64;
        let per = if *op == OP_FILL { 1.0 } else { 2.0 };
        let base = op_cyc(*op) as f64;
        for i in 0..n {
            let r = runs[i];
            if r == 0 {
                continue;
            }
            let l = r as f64;
            let hdr = if l <= 29.0 {
                1.0
            } else if l <= 285.0 {
                2.0
            } else {
                3.0
            };
            let cyc = if *op == OP_SKIP {
                base
            } else {
                base + per * l + ((l / DMA_PIECE as f64).ceil() - 1.0).max(0.0) * CYC_PIECE as f64
            };
            let s = l * lit_unit - hdr - arg - lam * cyc;
            if s > best_s[i] {
                best_s[i] = s;
                best_k[i] = k as i16;
            }
        }
    }

    // splitting a literal run costs a new header and an extra op
    let split_pen = 1.0 + lam * op_cyc(OP_LIT) as f64;
    let ok: Vec<bool> = best_s.iter().map(|&s| s > split_pen).collect();
    let mut next_ok = vec![n; n + 1];
    for i in (0..n).rev() {
        next_ok[i] = if ok[i] { i } else { next_ok[i + 1] };
    }

    let mut ops: Vec<Op> = Vec::new();
    let mut i = 0;
    while i < n {
        if ok[i] {
            let (op, d, runs) = &cands[best_k[i] as usize];
            let l = (runs[i] as usize).min(n - i);
            let o = match *op {
                OP_FILL => Op::new(OP_FILL, l, t[i] as i32),
                OP_MOVE | OP_SELF => Op::new(*op, l, *d as i32),
                _ => Op::new(*op, l, 0),
            };
            ops.push(o);
            i += l;
            continue;
        }
        let j = next_ok[i];
        ops.push(Op::new(OP_LIT, j - i, 0));
        i = j;
    }

    let mut ops = merge_literals(ops);
    while ops.last().is_some_and(|o| o.op == OP_SKIP) {
        ops.pop();
    }
    if prm.use_mask {
        ops = masks(ops, t, prm, lam);
    }
    let ops = attach_data(ops, t);
    let mut st = FrameStats::default();
    for o in &ops {
        *st.ops.entry(OP_NAMES[o.op as usize]).or_insert(0) += 1;
        st.nbytes += op_bytes(o.op, o.n);
        st.cycles += op_cycles(o.op, o.n) as u64;
        st.nops += 1;
    }
    (ops, st)
}

fn merge_literals(ops: Vec<Op>) -> Vec<Op> {
    let mut out: Vec<Op> = Vec::with_capacity(ops.len());
    for o in ops {
        if o.op == OP_LIT {
            if let Some(last) = out.last_mut() {
                if last.op == OP_LIT {
                    last.n += o.n;
                    continue;
                }
            }
        }
        out.push(o);
    }
    out
}

/// Merge LIT (SKIP<=gap LIT)+ windows into MASK ops where cheaper.
fn masks(ops: Vec<Op>, t: &[u8], prm: &EncParams, lam: f64) -> Vec<Op> {
    let mut starts = Vec::with_capacity(ops.len());
    let mut p = 0;
    for o in &ops {
        starts.push(p);
        p += o.n;
    }
    let n = ops.len();
    let mut out = Vec::with_capacity(n);
    let mut i = 0;
    while i < n {
        if ops[i].op != OP_LIT {
            out.push(ops[i].clone());
            i += 1;
            continue;
        }
        let mut j = i;
        while j + 2 < n && ops[j + 1].op == OP_SKIP && ops[j + 1].n <= prm.mask_gap && ops[j + 2].op == OP_LIT {
            j += 2;
        }
        if j == i {
            out.push(ops[i].clone());
            i += 1;
            continue;
        }
        let a = starts[i];
        let b = starts[j] + ops[j].n;
        let sep_bytes: usize = ops[i..=j].iter().map(|o| op_bytes(o.op, o.n)).sum();
        let sep_cyc: u64 = ops[i..=j].iter().map(|o| op_cycles(o.op, o.n) as u64).sum();
        let mut used = [false; 256];
        for k in (i..=j).step_by(2) {
            for &v in &t[starts[k]..starts[k] + ops[k].n] {
                used[v as usize] = true;
            }
        }
        let free = used.iter().position(|&u| !u);
        let mbytes = op_bytes(OP_MASK, b - a) as f64;
        let mcyc = op_cycles(OP_MASK, b - a) as f64;
        match free {
            Some(fv) if mbytes + lam * mcyc < sep_bytes as f64 + lam * sep_cyc as f64 => {
                out.push(Op::new(OP_MASK, b - a, fv as i32));
                i = j + 1;
            }
            _ => {
                out.push(ops[i].clone());
                i += 1;
            }
        }
    }
    out
}

fn attach_data(mut ops: Vec<Op>, t: &[u8]) -> Vec<Op> {
    let mut p = 0;
    for o in ops.iter_mut() {
        if o.op == OP_LIT || o.op == OP_MASK {
            o.data = t[p..p + o.n].to_vec();
        }
        p += o.n;
    }
    ops
}

/// MASK data: bytes that need no write become the transparent value.
pub fn finalize_masks(mut ops: Vec<Op>, b: &[u8]) -> Vec<Op> {
    let mut p = 0;
    for o in ops.iter_mut() {
        if o.op == OP_MASK {
            let tv = o.arg as u8;
            for k in 0..o.n {
                if o.data[k] == b[p + k] {
                    o.data[k] = tv;
                } else {
                    debug_assert!(o.data[k] != tv);
                }
            }
        }
        p += o.n;
    }
    ops
}

fn op_to_bytes(o: &Op, out: &mut Vec<u8>) {
    op_header(o.op, o.n, out);
    match o.op {
        OP_LIT => out.extend_from_slice(&o.data),
        OP_FILL => out.push(o.arg as u8),
        OP_MOVE => out.extend_from_slice(&((o.arg as i16) as u16).to_le_bytes()),
        OP_SELF => out.extend_from_slice(&(o.arg as u16).to_le_bytes()),
        OP_MASK => {
            out.push(o.arg as u8);
            out.extend_from_slice(&o.data);
        }
        _ => {}
    }
}

fn op_len(o: &Op) -> usize {
    op_bytes(o.op, o.n)
}

const END_OP: u8 = (OP_EXT << 5) | EXT_END;

/// Pack ops into VIDEO chunk bodies (each ends with EXT END).
pub fn ops_to_chunks(ops: &[Op], chunk_max: usize) -> Vec<Vec<u8>> {
    let mut bodies = Vec::new();
    let mut cur: Vec<u8> = Vec::new();
    let cap = chunk_max - 1;
    let mut q: Vec<Op> = ops.iter().rev().cloned().collect();
    while let Some(o) = q.pop() {
        let blen = op_len(&o);
        if cur.len() + blen <= cap {
            op_to_bytes(&o, &mut cur);
            continue;
        }
        let room = cap - cur.len();
        if o.op == OP_LIT || o.op == OP_MASK {
            let extra = if o.op == OP_MASK { 1 } else { 0 };
            let k = room as isize - 3 - extra;
            if k >= 32 {
                let k = k as usize;
                let a = Op {
                    op: o.op,
                    n: k,
                    arg: o.arg,
                    data: o.data[..k].to_vec(),
                };
                let rest = Op {
                    op: o.op,
                    n: o.n - k,
                    arg: o.arg,
                    data: o.data[k..].to_vec(),
                };
                op_to_bytes(&a, &mut cur);
                q.push(rest);
                cur.push(END_OP);
                bodies.push(std::mem::take(&mut cur));
                continue;
            }
        }
        cur.push(END_OP);
        bodies.push(std::mem::take(&mut cur));
        q.push(o);
    }
    if !cur.is_empty() {
        cur.push(END_OP);
        bodies.push(cur);
    }
    bodies
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::refdec::run_ops;

    fn rng(seed: &mut u64) -> u64 {
        *seed ^= *seed << 13;
        *seed ^= *seed >> 7;
        *seed ^= *seed << 17;
        *seed
    }

    fn round_trip(t: &[u8], b: &[u8], f: &[u8], prm: &EncParams) {
        let (ops, _) = encode_frame(t, b, f, prm);
        let ops = finalize_masks(ops, b);
        let mut back = b.to_vec();
        let mut cur = 0;
        for body in ops_to_chunks(&ops, CHUNK_MAX) {
            assert!(body.len() <= CHUNK_MAX);
            cur = run_ops(&body, &mut back, f, cur).unwrap();
        }
        assert!(back == t, "round trip failed");
    }

    #[test]
    fn round_trips() {
        let mut s = 0x1234_5678_9abc_def0u64;
        let noise: Vec<u8> = (0..FB_SIZE).map(|_| rng(&mut s) as u8).collect();
        let zeros = vec![0u8; FB_SIZE];
        round_trip(&noise, &zeros, &zeros, &EncParams::default());
        // sparse changes
        let mut sparse = noise.clone();
        for _ in 0..3000 {
            let i = (rng(&mut s) as usize) % FB_SIZE;
            sparse[i] = rng(&mut s) as u8;
        }
        round_trip(&sparse, &noise, &noise, &EncParams::default());
        // motion: the front buffer shifted by one strip and 8 pixels down
        let img: Vec<u8> = (0..FB_SIZE).map(|i| ((i / 320) * 3 + (i % 320) / 5) as u8).collect();
        let f = to_linear(&img);
        let mut moved = vec![0u8; FB_SIZE];
        for y in 0..H {
            for x in 0..W {
                let sx = (x + 8) % W;
                let sy = (y + 3) % H;
                moved[y * W + x] = img[sy * W + sx];
            }
        }
        round_trip(&to_linear(&moved), &noise, &f, &EncParams::default());
        // fills and extreme lambdas
        let mut fills = vec![7u8; FB_SIZE];
        fills[1000..9000].fill(3);
        for lam in [0.0, 0.012, 1.0] {
            round_trip(
                &fills,
                &noise,
                &zeros,
                &EncParams {
                    lam,
                    ..Default::default()
                },
            );
            round_trip(
                &sparse,
                &noise,
                &noise,
                &EncParams {
                    lam,
                    ..Default::default()
                },
            );
        }
    }
}
