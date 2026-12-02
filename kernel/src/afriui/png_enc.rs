//! Bounded lossless RGB8 PNG + zlib/DEFLATE encoder for AfriShot, AfriRec, and Picha (W17-D).
//!
//! Pure code: `#![forbid(unsafe_code)]`, zero external crates, zero recursion, checked arithmetic.
//! Emits standard RFC 2083 PNG (`color_type = 2`, 8-bit RGB, Sub filter) wrapped in RFC 1950 zlib
//! using RFC 1951 Fixed Huffman + hashed LZ77 compression, so desktop/editor captures stay small
//! enough (`<= 16_384` B) for `vfs::write_full`.

#![forbid(unsafe_code)]

use alloc::vec;
use alloc::vec::Vec;

const PNG_SIG: [u8; 8] = [137, 80, 78, 71, 13, 10, 26, 10];

/// IEEE 802.3 CRC-32 over one or more slices (for PNG chunks).
fn crc32(parts: &[&[u8]]) -> u32 {
    let mut crc = 0xFFFF_FFFFu32;
    for part in parts {
        for &b in *part {
            crc ^= b as u32;
            for _ in 0..8 {
                let mask = (crc & 1).wrapping_neg();
                crc = (crc >> 1) ^ (0xEDB8_8320 & mask);
            }
        }
    }
    !crc
}

/// RFC 1950 Adler-32 checksum.
fn adler32(data: &[u8]) -> u32 {
    const MOD_ADLER: u32 = 65521;
    let mut s1 = 1u32;
    let mut s2 = 0u32;
    for &b in data {
        s1 = (s1 + b as u32) % MOD_ADLER;
        s2 = (s2 + s1) % MOD_ADLER;
    }
    (s2 << 16) | s1
}

fn push_chunk(out: &mut Vec<u8>, tag: &[u8; 4], body: &[u8]) {
    out.extend_from_slice(&(body.len() as u32).to_be_bytes());
    out.extend_from_slice(tag);
    out.extend_from_slice(body);
    let c = crc32(&[tag.as_slice(), body]);
    out.extend_from_slice(&c.to_be_bytes());
}

struct BitWriter {
    bytes: Vec<u8>,
    bit_buf: u64,
    bit_cnt: u8,
}

impl BitWriter {
    fn new(cap: usize) -> Self {
        Self {
            bytes: Vec::with_capacity(cap),
            bit_buf: 0,
            bit_cnt: 0,
        }
    }

    #[inline]
    fn write_bits_lsb(&mut self, val: u32, nbits: u8) {
        self.bit_buf |= (val as u64) << self.bit_cnt;
        self.bit_cnt += nbits;
        while self.bit_cnt >= 8 {
            self.bytes.push((self.bit_buf & 0xFF) as u8);
            self.bit_buf >>= 8;
            self.bit_cnt -= 8;
        }
    }

    #[inline]
    fn write_huff_msb(&mut self, code: u32, nbits: u8) {
        let mut rev = 0u32;
        for i in 0..nbits {
            if (code >> i) & 1 != 0 {
                rev |= 1 << (nbits - 1 - i);
            }
        }
        self.write_bits_lsb(rev, nbits);
    }

    fn finish_byte(&mut self) {
        if self.bit_cnt > 0 {
            self.bytes.push((self.bit_buf & 0xFF) as u8);
            self.bit_buf = 0;
            self.bit_cnt = 0;
        }
    }
}

fn emit_fixed_literal(bw: &mut BitWriter, sym: u16) {
    if sym <= 143 {
        bw.write_huff_msb(0x30 + sym as u32, 8);
    } else if sym <= 255 {
        bw.write_huff_msb(0x190 + (sym as u32 - 144), 9);
    } else if sym <= 279 {
        bw.write_huff_msb(sym as u32 - 256, 7);
    } else {
        bw.write_huff_msb(0xC0 + (sym as u32 - 280), 8);
    }
}

const LEN_BASE: [u16; 29] = [
    3, 4, 5, 6, 7, 8, 9, 10, 11, 13, 15, 17, 19, 23, 27, 31, 35, 43, 51, 59, 67, 83, 99, 115,
    131, 163, 195, 227, 258,
];
const LEN_EXTRA: [u8; 29] = [
    0, 0, 0, 0, 0, 0, 0, 0, 1, 1, 1, 1, 2, 2, 2, 2, 3, 3, 3, 3, 4, 4, 4, 4, 5, 5, 5, 5, 0,
];
const DIST_BASE: [u16; 30] = [
    1, 2, 3, 4, 5, 7, 9, 13, 17, 25, 33, 49, 65, 97, 129, 193, 257, 385, 513, 769, 1025, 1537,
    2049, 3073, 4097, 6145, 8193, 12289, 16385, 24577,
];
const DIST_EXTRA: [u8; 30] = [
    0, 0, 0, 0, 1, 1, 2, 2, 3, 3, 4, 4, 5, 5, 6, 6, 7, 7, 8, 8, 9, 9, 10, 10, 11, 11, 12, 12, 13, 13,
];

fn emit_match(bw: &mut BitWriter, len: usize, dist: usize) {
    let mut li = 0usize;
    while li + 1 < LEN_BASE.len() && (LEN_BASE[li + 1] as usize) <= len {
        li += 1;
    }
    emit_fixed_literal(bw, 257 + li as u16);
    if LEN_EXTRA[li] > 0 {
        bw.write_bits_lsb((len - LEN_BASE[li] as usize) as u32, LEN_EXTRA[li]);
    }
    let mut di = 0usize;
    while di + 1 < DIST_BASE.len() && (DIST_BASE[di + 1] as usize) <= dist {
        di += 1;
    }
    bw.write_huff_msb(di as u32, 5);
    if DIST_EXTRA[di] > 0 {
        bw.write_bits_lsb((dist - DIST_BASE[di] as usize) as u32, DIST_EXTRA[di]);
    }
}

/// Compress `raw` using RFC 1950 zlib + RFC 1951 DEFLATE Fixed Huffman + hashed LZ77.
fn deflate_zlib(raw: &[u8]) -> Vec<u8> {
    let mut bw = BitWriter::new(raw.len() / 3 + 64);
    bw.bytes.push(0x78);
    bw.bytes.push(0x01);
    bw.write_bits_lsb(1, 1); // BFINAL = 1
    bw.write_bits_lsb(1, 2); // BTYPE = 01 (Fixed Huffman)

    const HASH_BITS: usize = 12;
    const HASH_SZ: usize = 1 << HASH_BITS;
    let mut head = vec![u32::MAX; HASH_SZ];

    let hash3 = |s: &[u8]| -> usize {
        let v = ((s[0] as usize) << 10) ^ ((s[1] as usize) << 5) ^ (s[2] as usize);
        (v.wrapping_mul(0x9E37_79B1usize) >> (32 - HASH_BITS)) & (HASH_SZ - 1)
    };

    let n = raw.len();
    let mut pos = 0usize;
    while pos < n {
        let mut best_len = 0usize;
        let mut best_dist = 0usize;
        if pos + 3 <= n {
            // Check 1-byte/3-byte immediate run first for solid/filtered fills, then hash candidate.
            if pos >= 3 && raw[pos - 3..pos] == raw[pos..pos + 3] {
                let mut m = 3usize;
                let max_m = (n - pos).min(258);
                while m < max_m && raw[pos - 3 + (m % 3)] == raw[pos + m] {
                    m += 1;
                }
                best_len = m;
                best_dist = 3;
            }
            if pos >= 1 && raw[pos - 1] == raw[pos] {
                let mut m = 1usize;
                let max_m = (n - pos).min(258);
                while m < max_m && raw[pos + m] == raw[pos - 1] {
                    m += 1;
                }
                if m >= 3 && m > best_len {
                    best_len = m;
                    best_dist = 1;
                }
            }
            let h = hash3(&raw[pos..pos + 3]);
            let prev = head[h];
            head[h] = pos as u32;
            if prev != u32::MAX {
                let p = prev as usize;
                let dist = pos - p;
                if (1..=32768).contains(&dist) && raw[p..p + 3] == raw[pos..pos + 3] {
                    let mut m = 3usize;
                    let max_m = (n - pos).min(258);
                    while m < max_m && raw[p + m] == raw[pos + m] {
                        m += 1;
                    }
                    if m > best_len {
                        best_len = m;
                        best_dist = dist;
                    }
                }
            }
        }
        if best_len >= 3 {
            emit_match(&mut bw, best_len, best_dist);
            let limit = (pos + best_len).min(n.saturating_sub(2));
            for k in (pos + 1)..limit {
                head[hash3(&raw[k..k + 3])] = k as u32;
            }
            pos += best_len;
        } else {
            emit_fixed_literal(&mut bw, raw[pos] as u16);
            pos += 1;
        }
    }

    emit_fixed_literal(&mut bw, 256); // EOB
    bw.finish_byte();
    bw.bytes.extend_from_slice(&adler32(raw).to_be_bytes());
    bw.bytes
}

/// Encode a clipped `0x00RRGGBB` region sampled every `step` pixels as a valid RGB8 PNG.
pub fn encode_region(
    px: &[u32],
    stride: usize,
    x0: usize,
    y0: usize,
    w: usize,
    h: usize,
    step: usize,
) -> Option<(Vec<u8>, usize, usize)> {
    let step = step.max(1);
    if w == 0 || h == 0 || stride == 0 {
        return None;
    }
    let out_w = w.div_ceil(step).clamp(1, 1024);
    let out_h = h.div_ceil(step).clamp(1, 1024);
    let row_bytes = 1usize.checked_add(out_w.checked_mul(3)?)?;
    let raw_len = row_bytes.checked_mul(out_h)?;
    let mut raw = Vec::with_capacity(raw_len);
    for oy in 0..out_h {
        let sy = y0.saturating_add(oy * step);
        raw.push(1); // PNG Sub filter
        let mut pr = 0u8;
        let mut pg = 0u8;
        let mut pb = 0u8;
        for ox in 0..out_w {
            let sx = x0.saturating_add(ox * step);
            let idx = sy.saturating_mul(stride).saturating_add(sx);
            let v = px.get(idx).copied().unwrap_or(0);
            let r = ((v >> 16) & 0xFF) as u8;
            let g = ((v >> 8) & 0xFF) as u8;
            let b = (v & 0xFF) as u8;
            raw.push(r.wrapping_sub(pr));
            raw.push(g.wrapping_sub(pg));
            raw.push(b.wrapping_sub(pb));
            pr = r;
            pg = g;
            pb = b;
        }
    }
    let idat = deflate_zlib(&raw);
    drop(raw);
    let mut png = Vec::with_capacity(64 + idat.len());
    png.extend_from_slice(&PNG_SIG);
    let mut ihdr = [0u8; 13];
    ihdr[0..4].copy_from_slice(&(out_w as u32).to_be_bytes());
    ihdr[4..8].copy_from_slice(&(out_h as u32).to_be_bytes());
    ihdr[8] = 8; // 8-bit
    ihdr[9] = 2; // RGB
    push_chunk(&mut png, b"IHDR", &ihdr);
    push_chunk(&mut png, b"IDAT", &idat);
    push_chunk(&mut png, b"IEND", &[]);
    Some((png, out_w, out_h))
}

/// Encode `px` region while downsampling cleanly if needed so output fits in `<= max_bytes`.
pub fn encode_region_capped(
    px: &[u32],
    stride: usize,
    x0: usize,
    y0: usize,
    w: usize,
    h: usize,
    max_bytes: usize,
) -> Option<(Vec<u8>, usize, usize)> {
    const STEPS: [usize; 10] = [1, 2, 3, 4, 6, 8, 12, 16, 24, 32];
    let mut last_small = None;
    for &step in &STEPS {
        if w.div_ceil(step) > 1024 || h.div_ceil(step) > 1024 {
            continue;
        }
        if let Some((png, ow, oh)) = encode_region(px, stride, x0, y0, w, h, step) {
            if png.len() <= max_bytes {
                return Some((png, ow, oh));
            }
            if ow <= 32 || oh <= 32 {
                last_small = Some((png, ow, oh));
                break;
            }
        }
    }
    last_small.filter(|(png, _, _)| png.len() <= max_bytes)
}
