//! Dira Stage G2 bounded PNG and baseline JPEG image decoders (Wave 16B).
//!
//! Pure code: `#![forbid(unsafe_code)]`, zero external crates, zero recursion, checked arithmetic.
//! Enforces Plan Section 6 caps:
//! - Dimensions: 1..=1024 px in width and height.
//! - Compressed input: <= 2 MiB.
//! - Decoded output: <= 4 MiB RGBX (`0x00RRGGBB`, 4 bytes/pixel).
//! - PNG inflate: fixed 32 KiB sliding window, strict step budget against zip bombs, CRC32 + Adler-32.
//! - JPEG: baseline `SOF0` (1-component grayscale or 3-component YCbCr 1x1, 2x1, 2x2), progressive `SOF2` refused.
#![forbid(unsafe_code)]
#![allow(dead_code)]

extern crate alloc;

use alloc::vec;
use alloc::vec::Vec;

pub const MAX_DIM: u32 = 1024;
pub const MAX_INPUT_BYTES: usize = 2 * 1024 * 1024;
pub const MAX_DECODED_BYTES: usize = 4 * 1024 * 1024;
const MAX_INFLATE_STEPS: usize = 16 * 1024 * 1024;
const PNG_SIG: [u8; 8] = [137, 80, 78, 71, 13, 10, 26, 10];

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ImgError {
    TooBig,
    Truncated,
    BadFormat,
    BadChecksum,
    Unsupported,
    ZipBomb,
}

/// Decoded image in little-endian RGBX (`0x00RRGGBB`) pixels.
pub struct DecodedImage {
    pub width: u16,
    pub height: u16,
    pub rgbx: Vec<u32>,
}

/// Auto-detect PNG or baseline JPEG and decode into bounded RGBX.
fn b64_val(b: u8) -> Option<u8> {
    match b {
        b'A'..=b'Z' => Some(b - b'A'),
        b'a'..=b'z' => Some(b - b'a' + 26),
        b'0'..=b'9' => Some(b - b'0' + 52),
        b'+' | b'-' => Some(62),
        b'/' | b'_' => Some(63),
        _ => None,
    }
}

/// Bounded RFC 4648 base64 decoder ignoring ASCII whitespace, returning `None` on overflow or malformed padding.
pub fn decode_base64(input: &[u8], max_out: usize) -> Option<Vec<u8>> {
    let est = (input.len() / 4).saturating_mul(3).saturating_add(3).min(max_out).min(65_536);
    let mut out = Vec::with_capacity(est);
    let mut q = [0u8; 4];
    let mut qlen = 0usize;
    let mut pad = 0usize;
    let mut seen_pad = false;
    for &b in input {
        if b.is_ascii_whitespace() {
            continue;
        }
        if b == b'=' {
            if seen_pad && pad >= 2 {
                return None;
            }
            seen_pad = true;
            pad += 1;
            q[qlen] = 0;
            qlen += 1;
        } else {
            if seen_pad {
                return None;
            }
            q[qlen] = b64_val(b)?;
            qlen += 1;
        }
        if qlen == 4 {
            if pad > 2 {
                return None;
            }
            let emit = 3 - pad;
            if out.len().checked_add(emit)? > max_out {
                return None;
            }
            let v = ((q[0] as u32) << 18) | ((q[1] as u32) << 12) | ((q[2] as u32) << 6) | (q[3] as u32);
            if emit >= 1 {
                out.push(((v >> 16) & 0xFF) as u8);
            }
            if emit >= 2 {
                out.push(((v >> 8) & 0xFF) as u8);
            }
            if emit == 3 {
                out.push((v & 0xFF) as u8);
            }
            qlen = 0;
            pad = 0;
        }
    }
    if qlen != 0 {
        return None;
    }
    Some(out)
}

/// Decode `data:image/png;base64,...` or `data:image/jpeg;base64,...` into compressed image bytes.
pub fn decode_data_uri(uri: &[u8], max_out: usize) -> Option<Vec<u8>> {
    if uri.len() < 22 || !uri[..5].eq_ignore_ascii_case(b"data:") {
        return None;
    }
    let comma = uri.iter().position(|&b| b == b',')?;
    let meta = &uri[5..comma];
    let payload = &uri[comma + 1..];
    let mut is_img = false;
    let mut is_b64 = false;
    for part in meta.split(|&b| b == b';') {
        if part.eq_ignore_ascii_case(b"image/png")
            || part.eq_ignore_ascii_case(b"image/jpeg")
            || part.eq_ignore_ascii_case(b"image/jpg")
        {
            is_img = true;
        } else if part.eq_ignore_ascii_case(b"base64") {
            is_b64 = true;
        }
    }
    if !is_img || !is_b64 {
        return None;
    }
    decode_base64(payload, max_out)
}

pub fn decode(data: &[u8]) -> Result<DecodedImage, ImgError> {
    if data.len() > MAX_INPUT_BYTES {
        return Err(ImgError::TooBig);
    }
    if data.len() >= 8 && data[..8] == PNG_SIG {
        return decode_png(data);
    }
    if data.len() >= 2 && data[0] == 0xFF && data[1] == 0xD8 {
        return decode_jpeg(data);
    }
    Err(ImgError::BadFormat)
}

// =========================================================================
// PNG (RFC 2083) + ZLIB (RFC 1950) + DEFLATE (RFC 1951)
// =========================================================================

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

fn adler32(data: &[u8]) -> u32 {
    let (mut s1, mut s2) = (1u32, 0u32);
    for &b in data {
        s1 = (s1 + b as u32) % 65521;
        s2 = (s2 + s1) % 65521;
    }
    (s2 << 16) | s1
}

/// Decode a non-interlaced 8-bit PNG into RGBX.
pub fn decode_png(data: &[u8]) -> Result<DecodedImage, ImgError> {
    if data.len() > MAX_INPUT_BYTES {
        return Err(ImgError::TooBig);
    }
    if data.len() < 8 || data[..8] != PNG_SIG {
        return Err(ImgError::BadFormat);
    }
    let mut pos = 8usize;
    let mut width = 0u32;
    let mut height = 0u32;
    let mut color_type = 0u8;
    let mut seen_ihdr = false;
    let mut seen_iend = false;
    let mut palette = [[0u8; 3]; 256];
    let mut pal_len = 0usize;
    let mut idat = Vec::new();

    while pos < data.len() {
        if pos + 12 > data.len() {
            return Err(ImgError::Truncated);
        }
        let len = u32::from_be_bytes([data[pos], data[pos + 1], data[pos + 2], data[pos + 3]]) as usize;
        let ctype = &data[pos + 4..pos + 8];
        let body_start = pos + 8;
        let body_end = body_start.checked_add(len).ok_or(ImgError::Truncated)?;
        let crc_end = body_end.checked_add(4).ok_or(ImgError::Truncated)?;
        if crc_end > data.len() {
            return Err(ImgError::Truncated);
        }
        let body = &data[body_start..body_end];
        let got_crc = u32::from_be_bytes([data[body_end], data[body_end + 1], data[body_end + 2], data[body_end + 3]]);
        if crc32(&[ctype, body]) != got_crc {
            return Err(ImgError::BadChecksum);
        }
        pos = crc_end;

        if ctype == b"IHDR" {
            if seen_ihdr || body.len() != 13 {
                return Err(ImgError::BadFormat);
            }
            width = u32::from_be_bytes([body[0], body[1], body[2], body[3]]);
            height = u32::from_be_bytes([body[4], body[5], body[6], body[7]]);
            let bit_depth = body[8];
            color_type = body[9];
            let compression = body[10];
            let filter = body[11];
            let interlace = body[12];
            if width == 0 || height == 0 || width > MAX_DIM || height > MAX_DIM {
                return Err(ImgError::TooBig);
            }
            if bit_depth != 8 || compression != 0 || filter != 0 || interlace != 0 {
                return Err(ImgError::Unsupported);
            }
            if !matches!(color_type, 0 | 2 | 3 | 4 | 6) {
                return Err(ImgError::Unsupported);
            }
            seen_ihdr = true;
        } else if ctype == b"PLTE" {
            if body.len() % 3 != 0 || body.len() > 768 {
                return Err(ImgError::BadFormat);
            }
            pal_len = body.len() / 3;
            for i in 0..pal_len {
                palette[i] = [body[i * 3], body[i * 3 + 1], body[i * 3 + 2]];
            }
        } else if ctype == b"IDAT" {
            if !seen_ihdr {
                return Err(ImgError::BadFormat);
            }
            if idat.len().saturating_add(body.len()) > MAX_INPUT_BYTES {
                return Err(ImgError::TooBig);
            }
            idat.extend_from_slice(body);
        } else if ctype == b"IEND" {
            seen_iend = true;
            break;
        }
    }

    if !seen_ihdr || !seen_iend || idat.is_empty() {
        return Err(ImgError::Truncated);
    }

    let bpp: usize = match color_type {
        0 | 3 => 1,
        2 => 3,
        4 => 2,
        6 => 4,
        _ => return Err(ImgError::Unsupported),
    };
    let row_bytes = (width as usize).checked_mul(bpp).ok_or(ImgError::TooBig)?;
    let raw_stride = row_bytes.checked_add(1).ok_or(ImgError::TooBig)?;
    let expected_raw = raw_stride.checked_mul(height as usize).ok_or(ImgError::TooBig)?;
    if expected_raw > MAX_DECODED_BYTES + (height as usize) {
        return Err(ImgError::TooBig);
    }

    let raw = zlib_inflate(&idat, expected_raw)?;
    drop(idat);
    if raw.len() != expected_raw {
        return Err(ImgError::Truncated);
    }

    let npix = (width as usize).checked_mul(height as usize).ok_or(ImgError::TooBig)?;
    if npix.checked_mul(4).ok_or(ImgError::TooBig)? > MAX_DECODED_BYTES {
        return Err(ImgError::TooBig);
    }

    let mut prev = vec![0u8; row_bytes];
    let mut cur = vec![0u8; row_bytes];
    let mut rgbx = vec![0u32; npix];

    for y in 0..height as usize {
        let line = &raw[y * raw_stride..(y + 1) * raw_stride];
        let ftype = line[0];
        let src = &line[1..];
        match ftype {
            0 => cur.copy_from_slice(src),
            1 => {
                for i in 0..row_bytes {
                    let a = if i >= bpp { cur[i - bpp] } else { 0 };
                    cur[i] = src[i].wrapping_add(a);
                }
            }
            2 => {
                for i in 0..row_bytes {
                    cur[i] = src[i].wrapping_add(prev[i]);
                }
            }
            3 => {
                for i in 0..row_bytes {
                    let a = if i >= bpp { cur[i - bpp] as u16 } else { 0 };
                    let b = prev[i] as u16;
                    cur[i] = src[i].wrapping_add(((a + b) >> 1) as u8);
                }
            }
            4 => {
                for i in 0..row_bytes {
                    let a = if i >= bpp { cur[i - bpp] } else { 0 };
                    let b = prev[i];
                    let c = if i >= bpp { prev[i - bpp] } else { 0 };
                    cur[i] = src[i].wrapping_add(paeth(a, b, c));
                }
            }
            _ => return Err(ImgError::BadFormat),
        }

        let row_out = &mut rgbx[y * width as usize..(y + 1) * width as usize];
        for x in 0..width as usize {
            let (r, g, b) = match color_type {
                0 => {
                    let v = cur[x];
                    (v, v, v)
                }
                2 => (cur[x * 3], cur[x * 3 + 1], cur[x * 3 + 2]),
                3 => {
                    let idx = cur[x] as usize;
                    if idx >= pal_len {
                        return Err(ImgError::BadFormat);
                    }
                    let c = palette[idx];
                    (c[0], c[1], c[2])
                }
                4 => {
                    let v = blend_white(cur[x * 2], cur[x * 2 + 1]);
                    (v, v, v)
                }
                6 => {
                    let a = cur[x * 4 + 3];
                    (
                        blend_white(cur[x * 4], a),
                        blend_white(cur[x * 4 + 1], a),
                        blend_white(cur[x * 4 + 2], a),
                    )
                }
                _ => return Err(ImgError::Unsupported),
            };
            row_out[x] = ((r as u32) << 16) | ((g as u32) << 8) | (b as u32);
        }
        prev.copy_from_slice(&cur);
    }

    Ok(DecodedImage {
        width: width as u16,
        height: height as u16,
        rgbx,
    })
}

fn blend_white(c: u8, a: u8) -> u8 {
    let c = c as u32;
    let a = a as u32;
    ((c * a + 255 * (255 - a) + 127) / 255) as u8
}

fn paeth(a: u8, b: u8, c: u8) -> u8 {
    let (a, b, c) = (a as i32, b as i32, c as i32);
    let p = a + b - c;
    let pa = (p - a).abs();
    let pb = (p - b).abs();
    let pc = (p - c).abs();
    if pa <= pb && pa <= pc {
        a as u8
    } else if pb <= pc {
        b as u8
    } else {
        c as u8
    }
}

struct BitReader<'a> {
    data: &'a [u8],
    pos: usize,
    bit_buf: u32,
    bit_cnt: u8,
}

impl<'a> BitReader<'a> {
    fn new(data: &'a [u8]) -> Self {
        Self { data, pos: 0, bit_buf: 0, bit_cnt: 0 }
    }

    fn need(&mut self, n: u8) -> Result<(), ImgError> {
        while self.bit_cnt < n {
            if self.pos >= self.data.len() {
                return Err(ImgError::Truncated);
            }
            self.bit_buf |= (self.data[self.pos] as u32) << self.bit_cnt;
            self.pos += 1;
            self.bit_cnt += 8;
        }
        Ok(())
    }

    fn read_bits(&mut self, n: u8) -> Result<u32, ImgError> {
        if n == 0 {
            return Ok(0);
        }
        self.need(n)?;
        let val = self.bit_buf & ((1u32 << n) - 1);
        self.bit_buf >>= n;
        self.bit_cnt -= n;
        Ok(val)
    }

    fn align_byte(&mut self) {
        let drop = self.bit_cnt & 7;
        self.bit_buf >>= drop;
        self.bit_cnt -= drop;
    }

    fn read_u16_aligned(&mut self) -> Result<u16, ImgError> {
        let lo = self.read_bits(8)? as u16;
        let hi = self.read_bits(8)? as u16;
        Ok(lo | (hi << 8))
    }
}

struct HuffTable {
    counts: [u16; 16],
    syms: [u16; 320],
}

impl HuffTable {
    fn build(lengths: &[u8]) -> Result<Self, ImgError> {
        let mut counts = [0u16; 16];
        for &l in lengths {
            if l > 15 {
                return Err(ImgError::BadFormat);
            }
            if l > 0 {
                counts[l as usize] += 1;
            }
        }
        let mut left = 1i32;
        for bits in 1..=15 {
            left <<= 1;
            left -= counts[bits] as i32;
            if left < 0 {
                return Err(ImgError::BadFormat);
            }
        }
        let mut offs = [0u16; 16];
        let mut acc = 0u16;
        for bits in 1..=15 {
            offs[bits] = acc;
            acc = acc.checked_add(counts[bits]).ok_or(ImgError::BadFormat)?;
        }
        if acc as usize > 320 {
            return Err(ImgError::BadFormat);
        }
        let mut syms = [0u16; 320];
        for (sym, &l) in lengths.iter().enumerate() {
            if l > 0 {
                let idx = offs[l as usize] as usize;
                syms[idx] = sym as u16;
                offs[l as usize] += 1;
            }
        }
        Ok(Self { counts, syms })
    }

    fn decode(&self, br: &mut BitReader<'_>) -> Result<u16, ImgError> {
        let mut code = 0i32;
        let mut first = 0i32;
        let mut index = 0i32;
        for len in 1..=15 {
            code |= br.read_bits(1)? as i32;
            let count = self.counts[len] as i32;
            if code - count < first {
                return Ok(self.syms[(index + (code - first)) as usize]);
            }
            index += count;
            first = (first + count) << 1;
            code <<= 1;
        }
        Err(ImgError::BadFormat)
    }
}

fn zlib_inflate(z: &[u8], max_out: usize) -> Result<Vec<u8>, ImgError> {
    if z.len() < 6 {
        return Err(ImgError::Truncated);
    }
    let cmf = z[0];
    let flg = z[1];
    if (cmf & 0x0F) != 8 || (cmf >> 4) > 7 {
        return Err(ImgError::Unsupported);
    }
    if (((cmf as u16) << 8) | flg as u16) % 31 != 0 {
        return Err(ImgError::BadFormat);
    }
    if (flg & 0x20) != 0 {
        return Err(ImgError::Unsupported); // preset dictionary
    }
    let deflate_slice = &z[2..z.len() - 4];
    let want_adler = u32::from_be_bytes([z[z.len() - 4], z[z.len() - 3], z[z.len() - 2], z[z.len() - 1]]);

    let mut br = BitReader::new(deflate_slice);
    let mut out = Vec::new();
    let mut steps = 0usize;

    let mut fixed_lit_lens = [0u8; 288];
    for i in 0..=143 { fixed_lit_lens[i] = 8; }
    for i in 144..=255 { fixed_lit_lens[i] = 9; }
    for i in 256..=279 { fixed_lit_lens[i] = 7; }
    for i in 280..=287 { fixed_lit_lens[i] = 8; }
    let fixed_dist_lens = [5u8; 32];

    const LEN_BASE: [u16; 29] = [
        3, 4, 5, 6, 7, 8, 9, 10, 11, 13, 15, 17, 19, 23, 27, 31,
        35, 43, 51, 59, 67, 83, 99, 115, 131, 163, 195, 227, 258,
    ];
    const LEN_EXTRA: [u8; 29] = [
        0, 0, 0, 0, 0, 0, 0, 0, 1, 1, 1, 1, 2, 2, 2, 2,
        3, 3, 3, 3, 4, 4, 4, 4, 5, 5, 5, 5, 0,
    ];
    const DIST_BASE: [u16; 30] = [
        1, 2, 3, 4, 5, 7, 9, 13, 17, 25, 33, 49, 65, 97, 129, 193,
        257, 385, 513, 769, 1025, 1537, 2049, 3073, 4097, 6145, 8193, 12289, 16385, 24577,
    ];
    const DIST_EXTRA: [u8; 30] = [
        0, 0, 0, 0, 1, 1, 2, 2, 3, 3, 4, 4, 5, 5, 6, 6,
        7, 7, 8, 8, 9, 9, 10, 10, 11, 11, 12, 12, 13, 13,
    ];
    const CL_ORDER: [usize; 19] = [16, 17, 18, 0, 8, 7, 9, 6, 10, 5, 11, 4, 12, 3, 13, 2, 14, 1, 15];

    loop {
        let bfinal = br.read_bits(1)?;
        let btype = br.read_bits(2)?;
        if btype == 0 {
            br.align_byte();
            let len = br.read_u16_aligned()?;
            let nlen = br.read_u16_aligned()?;
            if len != !nlen {
                return Err(ImgError::BadFormat);
            }
            if out.len().saturating_add(len as usize) > max_out {
                return Err(ImgError::ZipBomb);
            }
            for _ in 0..len {
                out.push(br.read_bits(8)? as u8);
            }
        } else if btype == 1 || btype == 2 {
            let (lit_tab, dist_tab) = if btype == 1 {
                (HuffTable::build(&fixed_lit_lens)?, HuffTable::build(&fixed_dist_lens)?)
            } else {
                let hlit = br.read_bits(5)? as usize + 257;
                let hdist = br.read_bits(5)? as usize + 1;
                let hclen = br.read_bits(4)? as usize + 4;
                if hlit > 286 || hdist > 30 {
                    return Err(ImgError::BadFormat);
                }
                let mut cl_lens = [0u8; 19];
                for i in 0..hclen {
                    cl_lens[CL_ORDER[i]] = br.read_bits(3)? as u8;
                }
                let cl_tab = HuffTable::build(&cl_lens)?;
                let total = hlit + hdist;
                let mut all = [0u8; 320];
                let mut idx = 0usize;
                while idx < total {
                    let sym = cl_tab.decode(&mut br)?;
                    if sym < 16 {
                        all[idx] = sym as u8;
                        idx += 1;
                    } else if sym == 16 {
                        if idx == 0 { return Err(ImgError::BadFormat); }
                        let rep = br.read_bits(2)? as usize + 3;
                        let v = all[idx - 1];
                        if idx + rep > total { return Err(ImgError::BadFormat); }
                        for _ in 0..rep { all[idx] = v; idx += 1; }
                    } else if sym == 17 {
                        let rep = br.read_bits(3)? as usize + 3;
                        if idx + rep > total { return Err(ImgError::BadFormat); }
                        for _ in 0..rep { all[idx] = 0; idx += 1; }
                    } else if sym == 18 {
                        let rep = br.read_bits(7)? as usize + 11;
                        if idx + rep > total { return Err(ImgError::BadFormat); }
                        for _ in 0..rep { all[idx] = 0; idx += 1; }
                    } else {
                        return Err(ImgError::BadFormat);
                    }
                }
                (HuffTable::build(&all[..hlit])?, HuffTable::build(&all[hlit..total])?)
            };

            loop {
                steps += 1;
                if steps > MAX_INFLATE_STEPS {
                    return Err(ImgError::ZipBomb);
                }
                let sym = lit_tab.decode(&mut br)?;
                if sym < 256 {
                    if out.len() >= max_out {
                        return Err(ImgError::ZipBomb);
                    }
                    out.push(sym as u8);
                } else if sym == 256 {
                    break;
                } else {
                    let li = (sym - 257) as usize;
                    if li >= LEN_BASE.len() {
                        return Err(ImgError::BadFormat);
                    }
                    let length = LEN_BASE[li] as usize + br.read_bits(LEN_EXTRA[li])? as usize;
                    let di = dist_tab.decode(&mut br)? as usize;
                    if di >= DIST_BASE.len() {
                        return Err(ImgError::BadFormat);
                    }
                    let dist = DIST_BASE[di] as usize + br.read_bits(DIST_EXTRA[di])? as usize;
                    if dist == 0 || dist > 32_768 || dist > out.len() {
                        return Err(ImgError::BadFormat);
                    }
                    if out.len().saturating_add(length) > max_out {
                        return Err(ImgError::ZipBomb);
                    }
                    for _ in 0..length {
                        let b = out[out.len() - dist];
                        out.push(b);
                    }
                }
            }
        } else {
            return Err(ImgError::BadFormat);
        }
        if bfinal != 0 {
            break;
        }
    }

    if adler32(&out) != want_adler {
        return Err(ImgError::BadChecksum);
    }
    Ok(out)
}

// =========================================================================
// Baseline JPEG (ITU-T T.81 SOF0)
// =========================================================================

const ZIGZAG: [usize; 64] = [
     0,  1,  8, 16,  9,  2,  3, 10,
    17, 24, 32, 25, 18, 11,  4,  5,
    12, 19, 26, 33, 40, 48, 41, 34,
    27, 20, 13,  6,  7, 14, 21, 28,
    35, 42, 49, 56, 57, 50, 43, 36,
    29, 22, 15, 23, 30, 37, 44, 51,
    58, 59, 52, 45, 38, 31, 39, 46,
    53, 60, 61, 54, 47, 55, 62, 63,
];

#[derive(Clone, Copy)]
struct JpegHuff {
    valid: bool,
    counts: [u8; 16],
    syms: [u8; 256],
}

impl JpegHuff {
    const fn empty() -> Self {
        Self { valid: false, counts: [0; 16], syms: [0; 256] }
    }
}

struct JpegBits<'a> {
    data: &'a [u8],
    pos: usize,
    buf: u32,
    cnt: u8,
}

impl<'a> JpegBits<'a> {
    fn new(data: &'a [u8], pos: usize) -> Self {
        Self { data, pos, buf: 0, cnt: 0 }
    }

    fn next_byte(&mut self) -> Result<u8, ImgError> {
        if self.pos >= self.data.len() {
            return Ok(0); // pad trailing bits cleanly at EOI
        }
        let b = self.data[self.pos];
        self.pos += 1;
        if b == 0xFF {
            if self.pos < self.data.len() && self.data[self.pos] == 0x00 {
                self.pos += 1; // byte-stuffed 0xFF
                return Ok(0xFF);
            }
            // Marker encountered (e.g. EOI/RST): rewind and feed 0
            self.pos -= 1;
            return Ok(0);
        }
        Ok(b)
    }

    fn read_bits(&mut self, n: u8) -> Result<u32, ImgError> {
        if n == 0 {
            return Ok(0);
        }
        while self.cnt < n {
            let b = self.next_byte()? as u32;
            self.buf = (self.buf << 8) | b;
            self.cnt += 8;
        }
        self.cnt -= n;
        let v = (self.buf >> self.cnt) & ((1u32 << n) - 1);
        Ok(v)
    }

    fn decode_huff(&mut self, h: &JpegHuff) -> Result<u8, ImgError> {
        if !h.valid {
            return Err(ImgError::BadFormat);
        }
        let mut code = 0i32;
        let mut first = 0i32;
        let mut idx = 0usize;
        for bits in 0..16 {
            code = (code << 1) | (self.read_bits(1)? as i32);
            let c = h.counts[bits] as i32;
            if code - c < first {
                return Ok(h.syms[idx + (code - first) as usize]);
            }
            idx += c as usize;
            first = (first + c) << 1;
        }
        Err(ImgError::BadFormat)
    }

    fn reset_restart(&mut self) {
        self.buf = 0;
        self.cnt = 0;
        if self.pos + 1 < self.data.len() && self.data[self.pos] == 0xFF {
            let m = self.data[self.pos + 1];
            if (0xD0..=0xD7).contains(&m) {
                self.pos += 2;
            }
        }
    }
}

fn jpeg_extend(val: u32, bits: u8) -> i32 {
    if bits == 0 {
        return 0;
    }
    let vt = 1u32 << (bits - 1);
    if val < vt {
        (val as i32) - ((1i32 << bits) - 1)
    } else {
        val as i32
    }
}

#[derive(Clone, Copy)]
struct JpegComp {
    id: u8,
    h_samp: u8,
    v_samp: u8,
    qt_id: u8,
    dc_id: u8,
    ac_id: u8,
    dc_pred: i32,
}

impl JpegComp {
    const fn empty() -> Self {
        Self { id: 0, h_samp: 1, v_samp: 1, qt_id: 0, dc_id: 0, ac_id: 0, dc_pred: 0 }
    }
}

/// Decode a baseline (`SOF0`) JPEG into bounded RGBX.
pub fn decode_jpeg(data: &[u8]) -> Result<DecodedImage, ImgError> {
    if data.len() > MAX_INPUT_BYTES {
        return Err(ImgError::TooBig);
    }
    if data.len() < 4 || data[0] != 0xFF || data[1] != 0xD8 {
        return Err(ImgError::BadFormat);
    }
    let mut pos = 2usize;
    let mut qtables = [[0u16; 64]; 4];
    let mut qt_valid = [false; 4];
    let mut dc_huff = [JpegHuff::empty(); 4];
    let mut ac_huff = [JpegHuff::empty(); 4];
    let mut width = 0u16;
    let mut height = 0u16;
    let mut ncomp = 0usize;
    let mut comps = [JpegComp::empty(); 3];
    let mut restart_interval = 0u16;
    let mut seen_sof = false;

    while pos + 1 < data.len() {
        while pos < data.len() && data[pos] != 0xFF {
            pos += 1;
        }
        while pos < data.len() && data[pos] == 0xFF {
            pos += 1;
        }
        if pos >= data.len() {
            return Err(ImgError::Truncated);
        }
        let marker = data[pos];
        pos += 1;
        if marker == 0xD9 {
            return Err(ImgError::Truncated);
        }
        if marker == 0x01 || (0xD0..=0xD7).contains(&marker) {
            continue;
        }
        if pos + 2 > data.len() {
            return Err(ImgError::Truncated);
        }
        let seg_len = u16::from_be_bytes([data[pos], data[pos + 1]]) as usize;
        if seg_len < 2 || pos + seg_len > data.len() {
            return Err(ImgError::Truncated);
        }
        let seg = &data[pos + 2..pos + seg_len];
        pos += seg_len;

        match marker {
            0xDB => {
                // DQT
                let mut i = 0usize;
                while i < seg.len() {
                    let info = seg[i];
                    let prec = info >> 4;
                    let id = (info & 0x0F) as usize;
                    i += 1;
                    if prec != 0 || id >= 4 || i + 64 > seg.len() {
                        return Err(ImgError::Unsupported);
                    }
                    for k in 0..64 {
                        qtables[id][ZIGZAG[k]] = seg[i + k] as u16;
                    }
                    qt_valid[id] = true;
                    i += 64;
                }
            }
            0xC4 => {
                // DHT
                let mut i = 0usize;
                while i < seg.len() {
                    if i + 17 > seg.len() {
                        return Err(ImgError::Truncated);
                    }
                    let tc = seg[i] >> 4;
                    let th = (seg[i] & 0x0F) as usize;
                    i += 1;
                    if tc > 1 || th >= 4 {
                        return Err(ImgError::BadFormat);
                    }
                    let mut h = JpegHuff::empty();
                    let mut total = 0usize;
                    for b in 0..16 {
                        h.counts[b] = seg[i + b];
                        total += seg[i + b] as usize;
                    }
                    i += 16;
                    if total > 256 || i + total > seg.len() {
                        return Err(ImgError::BadFormat);
                    }
                    h.syms[..total].copy_from_slice(&seg[i..i + total]);
                    h.valid = true;
                    i += total;
                    if tc == 0 { dc_huff[th] = h; } else { ac_huff[th] = h; }
                }
            }
            0xDD => {
                if seg.len() != 2 { return Err(ImgError::BadFormat); }
                restart_interval = u16::from_be_bytes([seg[0], seg[1]]);
            }
            0xC0 => {
                // SOF0 baseline
                if seg.len() < 6 { return Err(ImgError::Truncated); }
                if seg[0] != 8 { return Err(ImgError::Unsupported); }
                height = u16::from_be_bytes([seg[1], seg[2]]);
                width = u16::from_be_bytes([seg[3], seg[4]]);
                ncomp = seg[5] as usize;
                if width == 0 || height == 0 || (width as u32) > MAX_DIM || (height as u32) > MAX_DIM {
                    return Err(ImgError::TooBig);
                }
                if (ncomp != 1 && ncomp != 3) || seg.len() != 6 + ncomp * 3 {
                    return Err(ImgError::Unsupported);
                }
                for c in 0..ncomp {
                    let base = 6 + c * 3;
                    let hv = seg[base + 1];
                    let hs = hv >> 4;
                    let vs = hv & 0x0F;
                    let qid = seg[base + 2];
                    if hs == 0 || hs > 2 || vs == 0 || vs > 2 || qid >= 4 {
                        return Err(ImgError::Unsupported);
                    }
                    comps[c] = JpegComp { id: seg[base], h_samp: hs, v_samp: vs, qt_id: qid, dc_id: 0, ac_id: 0, dc_pred: 0 };
                }
                seen_sof = true;
            }
            0xC2 => return Err(ImgError::Unsupported), // progressive JPEG refused in G2 v1
            0xDA => {
                // SOS: start scan
                if !seen_sof || seg.len() < 1 + ncomp * 2 + 3 {
                    return Err(ImgError::BadFormat);
                }
                if seg[0] as usize != ncomp {
                    return Err(ImgError::Unsupported);
                }
                for c in 0..ncomp {
                    let cid = seg[1 + c * 2];
                    let td_ta = seg[2 + c * 2];
                    let dc = td_ta >> 4;
                    let ac = td_ta & 0x0F;
                    if dc >= 4 || ac >= 4 { return Err(ImgError::BadFormat); }
                    let Some(slot) = comps[..ncomp].iter_mut().find(|x| x.id == cid) else {
                        return Err(ImgError::BadFormat);
                    };
                    slot.dc_id = dc;
                    slot.ac_id = ac;
                }
                for c in 0..ncomp {
                    if !qt_valid[comps[c].qt_id as usize] {
                        return Err(ImgError::BadFormat);
                    }
                }
                let max_h = comps[..ncomp].iter().map(|c| c.h_samp).max().unwrap_or(1) as usize;
                let max_v = comps[..ncomp].iter().map(|c| c.v_samp).max().unwrap_or(1) as usize;
                let mcu_w = max_h * 8;
                let mcu_h = max_v * 8;
                let mcus_x = (width as usize + mcu_w - 1) / mcu_w;
                let mcus_y = (height as usize + mcu_h - 1) / mcu_h;
                let npix = (width as usize).checked_mul(height as usize).ok_or(ImgError::TooBig)?;
                if npix * 4 > MAX_DECODED_BYTES {
                    return Err(ImgError::TooBig);
                }
                let mut rgbx = vec![0u32; npix];
                let mut jb = JpegBits::new(data, pos);
                let mut mcu_done = 0usize;

                for my in 0..mcus_y {
                    for mx in 0..mcus_x {
                        if restart_interval > 0 && mcu_done > 0 && mcu_done % (restart_interval as usize) == 0 {
                            jb.reset_restart();
                            for c in 0..ncomp { comps[c].dc_pred = 0; }
                        }
                        let mut y_blocks = [[0i32; 64]; 4];
                        let mut cb_block = [128i32; 64];
                        let mut cr_block = [128i32; 64];

                        for ci in 0..ncomp {
                            let hs = comps[ci].h_samp as usize;
                            let vs = comps[ci].v_samp as usize;
                            let q = &qtables[comps[ci].qt_id as usize];
                            let dch = &dc_huff[comps[ci].dc_id as usize];
                            let ach = &ac_huff[comps[ci].ac_id as usize];
                            for by in 0..vs {
                                for bx in 0..hs {
                                    let mut coef = [0i32; 64];
                                    let t = jb.decode_huff(dch)?;
                                    if t > 11 { return Err(ImgError::BadFormat); }
                                    let diff = jpeg_extend(jb.read_bits(t)?, t);
                                    comps[ci].dc_pred = comps[ci].dc_pred.saturating_add(diff);
                                    coef[0] = comps[ci].dc_pred.saturating_mul(q[0] as i32);
                                    let mut k = 1usize;
                                    while k < 64 {
                                        let rs = jb.decode_huff(ach)?;
                                        let r = (rs >> 4) as usize;
                                        let s = rs & 0x0F;
                                        if s == 0 {
                                            if r == 15 { k += 16; continue; }
                                            break;
                                        }
                                        k += r;
                                        if k >= 64 { return Err(ImgError::BadFormat); }
                                        let v = jpeg_extend(jb.read_bits(s)?, s);
                                        let zz = ZIGZAG[k];
                                        coef[zz] = v.saturating_mul(q[zz] as i32);
                                        k += 1;
                                    }
                                    let pixels = idct_8x8(&coef);
                                    if ci == 0 {
                                        y_blocks[by * hs + bx] = pixels;
                                    } else if ci == 1 {
                                        cb_block = pixels;
                                    } else {
                                        cr_block = pixels;
                                    }
                                }
                            }
                        }

                        // Write MCU into RGBX output
                        let y_hs = comps[0].h_samp as usize;
                        for py in 0..mcu_h {
                            let gy = my * mcu_h + py;
                            if gy >= height as usize { break; }
                            for px in 0..mcu_w {
                                let gx = mx * mcu_w + px;
                                if gx >= width as usize { break; }
                                let bx = (px / 8).min(y_hs - 1);
                                let by = (py / 8).min(comps[0].v_samp as usize - 1);
                                let yv = y_blocks[by * y_hs + bx][(py & 7) * 8 + (px & 7)];
                                let (r, g, b) = if ncomp == 1 {
                                    let v = yv.clamp(0, 255) as u8;
                                    (v, v, v)
                                } else {
                                    let cx = (px * 8) / mcu_w;
                                    let cy = (py * 8) / mcu_h;
                                    let cb = cb_block[cy * 8 + cx] - 128;
                                    let cr = cr_block[cy * 8 + cx] - 128;
                                    let r = (yv + ((cr * 359) >> 8)).clamp(0, 255) as u8;
                                    let g = (yv - ((cb * 88 + cr * 183) >> 8)).clamp(0, 255) as u8;
                                    let b = (yv + ((cb * 454) >> 8)).clamp(0, 255) as u8;
                                    (r, g, b)
                                };
                                rgbx[gy * width as usize + gx] = ((r as u32) << 16) | ((g as u32) << 8) | (b as u32);
                            }
                        }
                        mcu_done += 1;
                    }
                }
                return Ok(DecodedImage { width, height, rgbx });
            }
            _ => {}
        }
    }
    Err(ImgError::Truncated)
}

/// Fixed-point 2D separable 8x8 inverse DCT (exact integer cosine table scaled by 1024).
fn idct_8x8(coef: &[i32; 64]) -> [i32; 64] {
    // cos((2x+1)*u*pi/16) * (u==0 ? 1/sqrt(2) : 1) * 1024 / 2
    const C: [[i32; 8]; 8] = [
        [362,  502,  473,  426,  362,  284,  196,  100],
        [362,  426,  196, -100, -362, -502, -473, -284],
        [362,  284, -196, -502, -362,  100,  473,  426],
        [362,  100, -473, -284,  362,  426, -196, -502],
        [362, -100, -473,  284,  362, -426, -196,  502],
        [362, -284, -196,  502, -362, -100,  473, -426],
        [362, -426,  196,  100, -362,  502, -473,  284],
        [362, -502,  473, -426,  362, -284,  196, -100],
    ];
    let mut tmp = [0i32; 64];
    for y in 0..8 {
        for x in 0..8 {
            let mut sum = 0i64;
            for u in 0..8 {
                sum += coef[y * 8 + u] as i64 * C[x][u] as i64;
            }
            tmp[y * 8 + x] = (sum >> 10) as i32;
        }
    }
    let mut out = [0i32; 64];
    for y in 0..8 {
        for x in 0..8 {
            let mut sum = 0i64;
            for v in 0..8 {
                sum += tmp[v * 8 + x] as i64 * C[y][v] as i64;
            }
            out[y * 8 + x] = (((sum >> 10) as i32) + 128).clamp(0, 255);
        }
    }
    out
}
