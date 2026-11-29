//! Grapheme clusters (UAX #29, extended grapheme clusters, Unicode 16.0.0): where one user-perceived letter ends
//! and the next begins, for every script at once. The cell window's `cell_put_text` (AFR-0001 7.6 call 69,
//! DIRA_CELLTEXT_PLAN.md) puts one cluster in a cell; the desk's wrapping and the language check may use it too.
//! Script-blind by design (the scripts engineer's ruling): a Devanagari conjunct is one cluster through rule GB9c
//! (Indic_Conjunct_Break), not through the Devanagari shaper's syllables; an emoji ZWJ sequence through GB11.
//! The tables are generated (tools/face/cluster_src.py, cluster_data.rs); fuzz-host's tests/grapheme.rs runs all of
//! Unicode's GraphemeBreakTest.txt against this file.
//!
//! Pure code: no kernel calls, no `unsafe`, no allocation.
#![forbid(unsafe_code)]
#![allow(dead_code)]

use super::cluster_data::PROPS;

// Grapheme_Cluster_Break values (cluster_src.py's GCB order)
pub const G_OTHER: u8 = 0;
pub const G_CR: u8 = 1;
pub const G_LF: u8 = 2;
pub const G_CONTROL: u8 = 3;
pub const G_EXTEND: u8 = 4;
pub const G_ZWJ: u8 = 5;
pub const G_RI: u8 = 6;
pub const G_PREPEND: u8 = 7;
pub const G_SPACINGMARK: u8 = 8;
pub const G_L: u8 = 9;
pub const G_V: u8 = 10;
pub const G_T: u8 = 11;
pub const G_LV: u8 = 12;
pub const G_LVT: u8 = 13;
// Indic_Conjunct_Break values
const INCB_LINKER: u8 = 1;
const INCB_CONSONANT: u8 = 2;
const INCB_EXTEND: u8 = 3;

/// The packed properties of `cp` (0 for the default: Other, no InCB, not pictographic, one cell).
pub fn props(cp: u32) -> u8 {
    let (mut lo, mut hi) = (0usize, PROPS.len());
    while lo < hi {
        let mid = (lo + hi) / 2;
        let (a, b, v) = PROPS[mid];
        if cp < a {
            hi = mid;
        } else if cp > b {
            lo = mid + 1;
        } else {
            return v;
        }
    }
    0
}

fn gcb(p: u8) -> u8 {
    p & 0x0F
}
fn incb(p: u8) -> u8 {
    (p >> 4) & 3
}
fn pictographic(p: u8) -> bool {
    p & 0x40 != 0
}

/// Two cells for this code point (East_Asian_Width W or F).
pub fn wide(cp: u32) -> bool {
    props(cp) & 0x80 != 0
}

/// How many code points of `cps` the extended grapheme cluster that starts at `cps[0]` takes: at least 1 for a slice
/// that is not empty, 0 for an empty one. Rules GB3 to GB13 and GB9c of UAX #29 (Unicode 16.0.0).
pub fn cluster_len(cps: &[u32]) -> usize {
    let Some(&first) = cps.first() else { return 0 };
    let mut prev = props(first);
    // GB12/13: how many Regional_Indicators end the cluster so far
    let mut ri = if gcb(prev) == G_RI { 1usize } else { 0 };
    // GB11: the cluster so far ends in ExtPict Extend* (ep), or in ExtPict Extend* ZWJ (ep_zwj)
    let mut ep = pictographic(prev);
    let mut ep_zwj = false;
    // GB9c: the cluster so far ends in Consonant [Extend Linker]* (cons), with a Linker among them (link)
    let mut cons = incb(prev) == INCB_CONSONANT;
    let mut link = false;
    let mut i = 1;
    while i < cps.len() {
        let cur = props(cps[i]);
        if breaks(prev, cur, ri, ep_zwj, cons && link) {
            break;
        }
        // the state, with `cur` now inside the cluster
        ri = if gcb(cur) == G_RI { ri + 1 } else { 0 };
        if pictographic(cur) {
            ep = true;
            ep_zwj = false;
        } else if ep && gcb(cur) == G_EXTEND {
            ep_zwj = false;
        } else if ep && gcb(cur) == G_ZWJ {
            ep = false;
            ep_zwj = true;
        } else {
            ep = false;
            ep_zwj = false;
        }
        match incb(cur) {
            INCB_CONSONANT => {
                cons = true;
                link = false;
            }
            INCB_LINKER if cons => link = true,
            INCB_EXTEND if cons => {}
            _ => {
                cons = false;
                link = false;
            }
        }
        prev = cur;
        i += 1;
    }
    i
}

/// Is there a boundary between `prev` and `cur`? `ri`: the Regional_Indicators ending at `prev`; `ep_zwj`: the
/// cluster ends in ExtPict Extend* ZWJ; `conjunct`: it ends in an InCB Consonant [Extend Linker]* with a Linker.
fn breaks(prev: u8, cur: u8, ri: usize, ep_zwj: bool, conjunct: bool) -> bool {
    let (a, b) = (gcb(prev), gcb(cur));
    if a == G_CR && b == G_LF {
        return false; // GB3
    }
    if matches!(a, G_CR | G_LF | G_CONTROL) || matches!(b, G_CR | G_LF | G_CONTROL) {
        return true; // GB4, GB5
    }
    if a == G_L && matches!(b, G_L | G_V | G_LV | G_LVT) {
        return false; // GB6
    }
    if matches!(a, G_LV | G_V) && matches!(b, G_V | G_T) {
        return false; // GB7
    }
    if matches!(a, G_LVT | G_T) && b == G_T {
        return false; // GB8
    }
    if matches!(b, G_EXTEND | G_ZWJ) {
        return false; // GB9
    }
    if b == G_SPACINGMARK {
        return false; // GB9a
    }
    if a == G_PREPEND {
        return false; // GB9b
    }
    if conjunct && incb(cur) == INCB_CONSONANT {
        return false; // GB9c
    }
    if ep_zwj && pictographic(cur) {
        return false; // GB11
    }
    if a == G_RI && b == G_RI && ri % 2 == 1 {
        return false; // GB12, GB13
    }
    true // GB999
}

/// The next code point of UTF-8 `s` from byte `*i`, moving `*i` past it; an ill-formed sequence is U+FFFD and takes
/// the maximal subpart (one to three bytes), as the Unicode Standard's "U+FFFD substitution of maximal subparts".
pub fn next_cp(s: &[u8], i: &mut usize) -> u32 {
    let b0 = s[*i] as u32;
    *i += 1;
    let (need, min, lo, hi, mut cp) = match b0 {
        0x00..=0x7F => return b0,
        0xC2..=0xDF => (1, 0x80, 0x80, 0xBF, b0 & 0x1F),
        0xE0 => (2, 0x800, 0xA0, 0xBF, b0 & 0x0F),
        0xE1..=0xEC | 0xEE..=0xEF => (2, 0x800, 0x80, 0xBF, b0 & 0x0F),
        0xED => (2, 0x800, 0x80, 0x9F, b0 & 0x0F),
        0xF0 => (3, 0x10000, 0x90, 0xBF, b0 & 0x07),
        0xF1..=0xF3 => (3, 0x10000, 0x80, 0xBF, b0 & 0x07),
        0xF4 => (3, 0x10000, 0x80, 0x8F, b0 & 0x07),
        _ => return 0xFFFD,
    };
    let _ = min;
    for k in 0..need {
        let Some(&b) = s.get(*i) else { return 0xFFFD };
        let (l, h) = if k == 0 { (lo, hi) } else { (0x80, 0xBF) };
        if (b as u32) < l || (b as u32) > h {
            return 0xFFFD; // the bad byte starts the next sequence
        }
        cp = (cp << 6) | (b as u32 & 0x3F);
        *i += 1;
    }
    cp
}

/// Decode UTF-8 `s` into `out` (U+FFFD for ill-formed bytes), with each code point's byte offset in `at`; the count.
/// Stops when `out` is full.
pub fn decode(s: &[u8], out: &mut [u32], at: &mut [u16]) -> usize {
    let (mut i, mut n) = (0usize, 0usize);
    while i < s.len() && n < out.len() && n < at.len() {
        at[n] = i as u16;
        out[n] = next_cp(s, &mut i);
        n += 1;
    }
    n
}

/// Decoded colour-run header from `cell_put_text` (`AFR-0001` 7.6 call 69).
pub struct TextRuns {
    pub nruns: usize,
    pub runs: [(usize, u8); 64],
    pub n: usize,
}

/// Parse and check a `cell_put_text` buffer (`nruns` u16, `nruns` `(len u16, role u16)` runs, UTF-8 text), decoding its
/// code points into `cps` and byte offsets into `at`. Refuses `len` outside 2..=1024, `nruns` outside 1..=64, runs
/// that do not cover `text` exactly, or a run boundary inside a code point's bytes.
pub fn parse_text_runs<'a>(buf: &'a [u8], cps: &mut [u32], at: &mut [u16]) -> Result<(TextRuns, &'a [u8]), ()> {
    let rd = |o: usize| u16::from_le_bytes([buf[o], buf[o + 1]]) as usize;
    if buf.len() < 2 || buf.len() > 1024 {
        return Err(());
    }
    let nruns = rd(0);
    if !(1..=64).contains(&nruns) || buf.len() < 2 + 4 * nruns {
        return Err(());
    }
    let text = &buf[2 + 4 * nruns..];
    let mut runs = [(0usize, 0u8); 64];
    let mut total = 0usize;
    for k in 0..nruns {
        let len = rd(2 + 4 * k);
        runs[k] = (len, rd(4 + 4 * k) as u8);
        total = total.checked_add(len).ok_or(())?;
    }
    if total != text.len() {
        return Err(());
    }
    let n = decode(text, cps, at);
    let (mut end, mut j) = (0usize, 0usize);
    for &(len, _) in runs[..nruns].iter() {
        end += len;
        while j < n && (at[j] as usize) < end {
            j += 1;
        }
        if end != text.len() && (j >= n || at[j] as usize != end) {
            return Err(());
        }
    }
    Ok((TextRuns { nruns, runs, n }, text))
}

/// The role whose run holds byte offset `off`.
pub fn role_at(runs: &[(usize, u8)], off: usize) -> u8 {
    let mut end = 0usize;
    for &(len, role) in runs {
        end += len;
        if off < end {
            return role;
        }
    }
    0
}

/// Write a cluster's normalized valid UTF-8 bytes into `out` (converting ill-formed input sequences to U+FFFD from `cps`).
/// Returns `None` if the result does not fit in `out`.
pub fn cluster_utf8(raw: &[u8], cps: &[u32], out: &mut [u8]) -> Option<usize> {
    if core::str::from_utf8(raw).is_ok() {
        if raw.len() > out.len() {
            return None;
        }
        out[..raw.len()].copy_from_slice(raw);
        return Some(raw.len());
    }
    let mut used = 0usize;
    let mut tmp = [0u8; 4];
    for &cp in cps {
        let ch = char::from_u32(cp).unwrap_or('\u{FFFD}');
        let s = ch.encode_utf8(&mut tmp).as_bytes();
        if used + s.len() > out.len() {
            return None;
        }
        out[used..used + s.len()].copy_from_slice(s);
        used += s.len();
    }
    Some(used)
}
