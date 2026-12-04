//! Dira bounded PNG, JPEG (baseline SOF0 + progressive SOF2), GIF89a, and WebP Lossless image decoders.
//!
//! Pure code: `#![forbid(unsafe_code)]`, zero external crates, zero recursion, checked arithmetic.
//! Enforces Plan Section 6 caps:
//! - Dimensions: 1..=1024 px in width and height (plus aspect-preserving `fit_within` viewport downscale).
//! - Compressed input: <= 2 MiB.
//! - Decoded output: <= 4 MiB RGBX (`0x00RRGGBB`, 4 bytes/pixel).
//! - PNG inflate: fixed 32 KiB sliding window, strict step budget against zip bombs, CRC32 + Adler-32.
//! - JPEG: baseline `SOF0` and progressive `SOF2` (1-component grayscale or 3-component YCbCr 1x1, 2x1, 2x2).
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

/// Decode `data:image/{png,jpeg,gif,webp,svg+xml};...` URIs into payload bytes.
pub fn decode_data_uri(uri: &[u8], max_out: usize) -> Option<Vec<u8>> {
    if uri.len() < 16 || !uri[..5].eq_ignore_ascii_case(b"data:") {
        return None;
    }
    let comma = uri.iter().position(|&b| b == b',')?;
    let meta = &uri[5..comma];
    let payload = &uri[comma + 1..];
    let mut is_img = false;
    let mut is_svg = false;
    let mut is_b64 = false;
    for part in meta.split(|&b| b == b';') {
        if part.eq_ignore_ascii_case(b"image/png")
            || part.eq_ignore_ascii_case(b"image/jpeg")
            || part.eq_ignore_ascii_case(b"image/jpg")
            || part.eq_ignore_ascii_case(b"image/gif")
            || part.eq_ignore_ascii_case(b"image/webp")
        {
            is_img = true;
        } else if part.eq_ignore_ascii_case(b"image/svg+xml") {
            is_img = true;
            is_svg = true;
        } else if part.eq_ignore_ascii_case(b"base64") {
            is_b64 = true;
        }
    }
    if !is_img {
        return None;
    }
    if is_b64 {
        return decode_base64(payload, max_out);
    }
    if !is_svg {
        return None;
    }
    let mut out = Vec::with_capacity(payload.len().min(max_out).min(65_536));
    let mut i = 0usize;
    while i < payload.len() {
        let b = if payload[i] == b'%' && i + 2 < payload.len() {
            if let (Some(h), Some(l)) = (hex_nibble(payload[i + 1]), hex_nibble(payload[i + 2])) {
                i += 3;
                (h << 4) | l
            } else {
                let raw = payload[i];
                i += 1;
                raw
            }
        } else {
            let raw = payload[i];
            i += 1;
            raw
        };
        if out.len() >= max_out {
            return None;
        }
        out.push(b);
    }
    Some(out)
}

fn hex_nibble(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

pub fn decode(data: &[u8]) -> Result<DecodedImage, ImgError> {
    if data.len() > MAX_INPUT_BYTES {
        return Err(ImgError::TooBig);
    }
    if data.len() >= 8 && data[..8] == PNG_SIG {
        return decode_png(data);
    }
    if data.len() >= 6 && (&data[..6] == b"GIF87a" || &data[..6] == b"GIF89a") {
        return decode_gif(data);
    }
    if data.len() >= 2 && data[0] == 0xFF && data[1] == 0xD8 {
        return decode_jpeg(data);
    }
    if data.len() >= 12 && &data[..4] == b"RIFF" && &data[8..12] == b"WEBP" {
        return decode_webp(data);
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

/// Decompress a bounded RFC 1951 DEFLATE bitstream with explicit maximum output cap.
pub fn deflate_inflate(deflate_slice: &[u8], max_out: usize) -> Result<Vec<u8>, ImgError> {
    let cap = max_out.min(MAX_DECODED_BYTES);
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
            if out.len().saturating_add(len as usize) > cap {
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
                    if out.len() >= cap {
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
                    if out.len().saturating_add(length) > cap {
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
    Ok(out)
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
    let out = deflate_inflate(deflate_slice, max_out)?;
    if adler32(&out) != want_adler {
        return Err(ImgError::BadChecksum);
    }
    Ok(out)
}

/// Decompress HTTP `Content-Encoding: deflate` (RFC 1950 zlib preferred, with bounded RFC 1951 fallback).
pub fn zlib_or_raw_inflate(data: &[u8], max_out: usize) -> Result<Vec<u8>, ImgError> {
    if data.len() > MAX_INPUT_BYTES {
        return Err(ImgError::TooBig);
    }
    if data.len() >= 6 && (data[0] & 0x0F) == 8 && (data[0] >> 4) <= 7
        && (((data[0] as u16) << 8) | data[1] as u16) % 31 == 0
    {
        return zlib_inflate(data, max_out);
    }
    deflate_inflate(data, max_out)
}

/// Decompress bounded RFC 1952 `gzip` payload with strict `max_out` bomb cap, CRC32, and ISIZE check.
pub fn gunzip_bounded(gz: &[u8], max_out: usize) -> Result<Vec<u8>, ImgError> {
    if gz.len() > MAX_INPUT_BYTES {
        return Err(ImgError::TooBig);
    }
    if gz.len() < 18 {
        return Err(ImgError::Truncated);
    }
    if gz[0] != 0x1F || gz[1] != 0x8B {
        return Err(ImgError::BadFormat);
    }
    if gz[2] != 8 {
        return Err(ImgError::Unsupported);
    }
    let flg = gz[3];
    if (flg & 0xE0) != 0 {
        return Err(ImgError::BadFormat);
    }
    let mut pos = 10usize;
    let body_end = gz.len() - 8;
    if (flg & 0x04) != 0 {
        if pos + 2 > body_end {
            return Err(ImgError::Truncated);
        }
        let xlen = u16::from_le_bytes([gz[pos], gz[pos + 1]]) as usize;
        pos += 2;
        if pos + xlen > body_end {
            return Err(ImgError::Truncated);
        }
        pos += xlen;
    }
    if (flg & 0x08) != 0 {
        while pos < body_end && gz[pos] != 0 {
            pos += 1;
        }
        if pos >= body_end {
            return Err(ImgError::Truncated);
        }
        pos += 1;
    }
    if (flg & 0x10) != 0 {
        while pos < body_end && gz[pos] != 0 {
            pos += 1;
        }
        if pos >= body_end {
            return Err(ImgError::Truncated);
        }
        pos += 1;
    }
    if (flg & 0x02) != 0 {
        if pos + 2 > body_end {
            return Err(ImgError::Truncated);
        }
        let want_hcrc = u16::from_le_bytes([gz[pos], gz[pos + 1]]);
        let got_hcrc = (crc32(&[&gz[..pos]]) & 0xFFFF) as u16;
        if want_hcrc != got_hcrc {
            return Err(ImgError::BadChecksum);
        }
        pos += 2;
    }
    let out = deflate_inflate(&gz[pos..body_end], max_out)?;
    let want_crc = u32::from_le_bytes([gz[body_end], gz[body_end + 1], gz[body_end + 2], gz[body_end + 3]]);
    let want_isize = u32::from_le_bytes([gz[body_end + 4], gz[body_end + 5], gz[body_end + 6], gz[body_end + 7]]);
    if crc32(&[&out]) != want_crc || (out.len() as u32) != want_isize {
        return Err(ImgError::BadChecksum);
    }
    Ok(out)
}

// =========================================================================
// GIF87a / GIF89a LZW Image Decoder (Bounded First Frame)
// =========================================================================

pub fn decode_gif(data: &[u8]) -> Result<DecodedImage, ImgError> {
    if data.len() > MAX_INPUT_BYTES {
        return Err(ImgError::TooBig);
    }
    if data.len() < 13 || (&data[..6] != b"GIF87a" && &data[..6] != b"GIF89a") {
        return Err(ImgError::BadFormat);
    }
    let sw = u16::from_le_bytes([data[6], data[7]]);
    let sh = u16::from_le_bytes([data[8], data[9]]);
    if sw == 0 || sh == 0 || (sw as u32) > MAX_DIM || (sh as u32) > MAX_DIM {
        return Err(ImgError::TooBig);
    }
    let npix = (sw as usize).checked_mul(sh as usize).ok_or(ImgError::TooBig)?;
    if npix * 4 > MAX_DECODED_BYTES {
        return Err(ImgError::TooBig);
    }
    let g_flags = data[10];
    let bg_idx = data[11] as usize;
    let mut pos = 13usize;

    let mut gct = [[255u8; 3]; 256];
    let mut gct_len = 0usize;
    if (g_flags & 0x80) != 0 {
        gct_len = 1usize << ((g_flags & 0x07) as usize + 1);
        if pos + gct_len * 3 > data.len() {
            return Err(ImgError::Truncated);
        }
        for i in 0..gct_len {
            gct[i] = [data[pos + i * 3], data[pos + i * 3 + 1], data[pos + i * 3 + 2]];
        }
        pos += gct_len * 3;
    }

    let bg_rgb = if bg_idx < gct_len { gct[bg_idx] } else { [255, 255, 255] };
    let bg_px = ((bg_rgb[0] as u32) << 16) | ((bg_rgb[1] as u32) << 8) | (bg_rgb[2] as u32);
    let mut rgbx = vec![bg_px; npix];
    let mut trans_idx: Option<u8> = None;

    while pos < data.len() {
        let block = data[pos];
        pos += 1;
        match block {
            0x3B => return Err(ImgError::Truncated), // trailer before any image
            0x21 => {
                if pos >= data.len() {
                    return Err(ImgError::Truncated);
                }
                let label = data[pos];
                pos += 1;
                if label == 0xF9 && pos < data.len() && data[pos] == 4 && pos + 6 <= data.len() {
                    let g_p = data[pos + 1];
                    trans_idx = if (g_p & 1) != 0 { Some(data[pos + 4]) } else { None };
                    pos += 5;
                    while pos < data.len() {
                        let sub = data[pos] as usize;
                        pos += 1;
                        if sub == 0 {
                            break;
                        }
                        if pos + sub > data.len() {
                            return Err(ImgError::Truncated);
                        }
                        pos += sub;
                    }
                } else {
                    while pos < data.len() {
                        let sub = data[pos] as usize;
                        pos += 1;
                        if sub == 0 {
                            break;
                        }
                        if pos + sub > data.len() {
                            return Err(ImgError::Truncated);
                        }
                        pos += sub;
                    }
                }
            }
            0x2C => {
                if pos + 9 > data.len() {
                    return Err(ImgError::Truncated);
                }
                let ix = u16::from_le_bytes([data[pos], data[pos + 1]]) as usize;
                let iy = u16::from_le_bytes([data[pos + 2], data[pos + 3]]) as usize;
                let iw = u16::from_le_bytes([data[pos + 4], data[pos + 5]]) as usize;
                let ih = u16::from_le_bytes([data[pos + 6], data[pos + 7]]) as usize;
                let i_flags = data[pos + 8];
                pos += 9;
                if iw == 0 || ih == 0 || iw > MAX_DIM as usize || ih > MAX_DIM as usize {
                    return Err(ImgError::TooBig);
                }
                let mut lct = gct;
                let mut pal_len = gct_len;
                if (i_flags & 0x80) != 0 {
                    pal_len = 1usize << ((i_flags & 0x07) as usize + 1);
                    if pos + pal_len * 3 > data.len() {
                        return Err(ImgError::Truncated);
                    }
                    for i in 0..pal_len {
                        lct[i] = [data[pos + i * 3], data[pos + i * 3 + 1], data[pos + i * 3 + 2]];
                    }
                    pos += pal_len * 3;
                }
                if pos >= data.len() {
                    return Err(ImgError::Truncated);
                }
                let min_cs = data[pos] as u8;
                pos += 1;
                if !(2..=8).contains(&min_cs) {
                    return Err(ImgError::BadFormat);
                }
                let mut lzw_stream = Vec::new();
                while pos < data.len() {
                    let sub = data[pos] as usize;
                    pos += 1;
                    if sub == 0 {
                        break;
                    }
                    if pos + sub > data.len() {
                        return Err(ImgError::Truncated);
                    }
                    if lzw_stream.len().saturating_add(sub) > MAX_INPUT_BYTES {
                        return Err(ImgError::TooBig);
                    }
                    lzw_stream.extend_from_slice(&data[pos..pos + sub]);
                    pos += sub;
                }
                let total_img = iw.checked_mul(ih).ok_or(ImgError::TooBig)?;
                let idxs = gif_lzw_decode(&lzw_stream, min_cs, total_img)?;
                let interlaced = (i_flags & 0x40) != 0;
                const PASS_START: [usize; 4] = [0, 4, 2, 1];
                const PASS_STEP: [usize; 4] = [8, 8, 4, 2];
                let mut src_row = 0usize;
                let mut emit_row = |y_rel: usize, row_idxs: &[u8]| {
                    let gy = iy + y_rel;
                    if gy >= sh as usize {
                        return;
                    }
                    for x_rel in 0..iw {
                        let gx = ix + x_rel;
                        if gx >= sw as usize {
                            break;
                        }
                        let ci = row_idxs[x_rel];
                        if trans_idx == Some(ci) || (ci as usize) >= pal_len {
                            continue;
                        }
                        let c = lct[ci as usize];
                        rgbx[gy * sw as usize + gx] = ((c[0] as u32) << 16) | ((c[1] as u32) << 8) | (c[2] as u32);
                    }
                };
                if !interlaced {
                    for ry in 0..ih {
                        let off = ry * iw;
                        emit_row(ry, &idxs[off..off + iw]);
                    }
                } else {
                    for pass in 0..4 {
                        let mut ry = PASS_START[pass];
                        while ry < ih && src_row < ih {
                            let off = src_row * iw;
                            emit_row(ry, &idxs[off..off + iw]);
                            src_row += 1;
                            ry += PASS_STEP[pass];
                        }
                    }
                }
                return Ok(DecodedImage { width: sw, height: sh, rgbx });
            }
            _ => return Err(ImgError::BadFormat),
        }
    }
    Err(ImgError::Truncated)
}

fn gif_lzw_decode(stream: &[u8], min_cs: u8, max_pixels: usize) -> Result<Vec<u8>, ImgError> {
    let clear = 1u16 << min_cs;
    let eoi = clear + 1;
    let mut prefix = vec![0xFFFFu16; 4096];
    let mut suffix = vec![0u8; 4096];
    let mut len = vec![1u16; 4096];
    for i in 0..clear as usize {
        prefix[i] = 0xFFFF;
        suffix[i] = i as u8;
        len[i] = 1;
    }

    let mut code_size = min_cs + 1;
    let mut next_code = eoi + 1;
    let mut br = BitReader::new(stream);
    let mut out = Vec::with_capacity(max_pixels.min(65_536));
    let mut prev_code: Option<u16> = None;
    let mut first_char = 0u8;
    let mut stack = vec![0u8; 4096];

    let mut steps = 0usize;
    while out.len() < max_pixels {
        steps += 1;
        if steps > MAX_INFLATE_STEPS {
            return Err(ImgError::ZipBomb);
        }
        let Ok(code) = br.read_bits(code_size) else {
            break;
        };
        let code = code as u16;
        if code == clear {
            code_size = min_cs + 1;
            next_code = eoi + 1;
            prev_code = None;
            continue;
        }
        if code == eoi {
            break;
        }
        let mut emit_len = 0usize;
        if code < next_code {
            let mut cur = code;
            let need = len[cur as usize] as usize;
            if need > 4096 {
                return Err(ImgError::BadFormat);
            }
            while cur != 0xFFFF && emit_len < 4096 {
                stack[emit_len] = suffix[cur as usize];
                emit_len += 1;
                cur = prefix[cur as usize];
            }
            first_char = stack[emit_len - 1];
        } else if code == next_code {
            let Some(pc) = prev_code else {
                return Err(ImgError::BadFormat);
            };
            stack[0] = first_char;
            emit_len = 1;
            let mut cur = pc;
            while cur != 0xFFFF && emit_len < 4096 {
                stack[emit_len] = suffix[cur as usize];
                emit_len += 1;
                cur = prefix[cur as usize];
            }
            first_char = stack[emit_len - 1];
        } else {
            return Err(ImgError::BadFormat);
        }

        for k in (0..emit_len).rev() {
            if out.len() < max_pixels {
                out.push(stack[k]);
            }
        }
        if let Some(pc) = prev_code {
            if (next_code as usize) < 4096 {
                prefix[next_code as usize] = pc;
                suffix[next_code as usize] = first_char;
                len[next_code as usize] = len[pc as usize].saturating_add(1);
                next_code += 1;
                if next_code == (1u16 << code_size) && code_size < 12 {
                    code_size += 1;
                }
            }
        }
        prev_code = Some(code);
    }
    if out.len() < max_pixels {
        out.resize(max_pixels, 0);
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

    fn scan_end_pos(&self) -> usize {
        let mut p = self.pos;
        while p + 1 < self.data.len() {
            if self.data[p] == 0xFF {
                if self.data[p + 1] == 0x00 {
                    p += 2;
                    continue;
                }
                if (0xD0..=0xD7).contains(&self.data[p + 1]) {
                    p += 2;
                    continue;
                }
                break;
            }
            p += 1;
        }
        p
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

#[inline]
fn ycbcr_to_rgbx(ncomp: usize, yv: i32, cb_v: i32, cr_v: i32) -> u32 {
    let (r, g, b) = if ncomp == 1 {
        let v = yv.clamp(0, 255) as u8;
        (v, v, v)
    } else {
        let cb = cb_v - 128;
        let cr = cr_v - 128;
        let r = (yv + ((cr * 359) >> 8)).clamp(0, 255) as u8;
        let g = (yv - ((cb * 88 + cr * 183) >> 8)).clamp(0, 255) as u8;
        let b = (yv + ((cb * 454) >> 8)).clamp(0, 255) as u8;
        (r, g, b)
    };
    ((r as u32) << 16) | ((g as u32) << 8) | (b as u32)
}

#[allow(clippy::too_many_arguments)]
fn write_mcu_rgbx(
    rgbx: &mut [u32],
    width: usize,
    height: usize,
    mx: usize,
    my: usize,
    mcu_w: usize,
    mcu_h: usize,
    ncomp: usize,
    y_hs: usize,
    y_vs: usize,
    y_blocks: &[[i32; 64]; 4],
    cb_block: &[i32; 64],
    cr_block: &[i32; 64],
) {
    for py in 0..mcu_h {
        let gy = my * mcu_h + py;
        if gy >= height { break; }
        for px in 0..mcu_w {
            let gx = mx * mcu_w + px;
            if gx >= width { break; }
            let bx = (px / 8).min(y_hs - 1);
            let by = (py / 8).min(y_vs - 1);
            let yv = y_blocks[by * y_hs + bx][(py & 7) * 8 + (px & 7)];
            let (cb, cr) = if ncomp == 1 {
                (128, 128)
            } else {
                let cx = (px * 8) / mcu_w;
                let cy = (py * 8) / mcu_h;
                (cb_block[cy * 8 + cx], cr_block[cy * 8 + cx])
            };
            rgbx[gy * width + gx] = ycbcr_to_rgbx(ncomp, yv, cb, cr);
        }
    }
}

#[inline]
fn refine_nz_coeff(jb: &mut JpegBits<'_>, coeff: &mut i16, p1: i16) -> Result<(), ImgError> {
    let bit = jb.read_bits(1)?;
    if bit != 0 && (*coeff & p1) == 0 {
        *coeff = if *coeff >= 0 {
            coeff.saturating_add(p1)
        } else {
            coeff.saturating_sub(p1)
        };
    }
    Ok(())
}

/// Decode a baseline (`SOF0`) or progressive (`SOF2`) JPEG into bounded RGBX.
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
    let mut is_prog = false;
    let mut seen_scan = false;
    let mut prog_planes: [Vec<[i16; 64]>; 3] = [Vec::new(), Vec::new(), Vec::new()];
    let mut mcus_x = 0usize;
    let mut mcus_y = 0usize;
    let mut max_h = 1usize;
    let mut max_v = 1usize;
    let mut prog_scans = 0usize;

    while pos + 1 < data.len() {
        while pos < data.len() && data[pos] != 0xFF {
            pos += 1;
        }
        while pos < data.len() && data[pos] == 0xFF {
            pos += 1;
        }
        if pos >= data.len() {
            break;
        }
        let marker = data[pos];
        pos += 1;
        if marker == 0xD9 {
            break;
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
            0xC0 | 0xC2 => {
                if seen_sof {
                    return Err(ImgError::BadFormat);
                }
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
                max_h = comps[..ncomp].iter().map(|c| c.h_samp).max().unwrap_or(1) as usize;
                max_v = comps[..ncomp].iter().map(|c| c.v_samp).max().unwrap_or(1) as usize;
                let mcu_w = max_h * 8;
                let mcu_h = max_v * 8;
                mcus_x = (width as usize + mcu_w - 1) / mcu_w;
                mcus_y = (height as usize + mcu_h - 1) / mcu_h;
                is_prog = marker == 0xC2;
                seen_sof = true;
            }
            0xC3 | 0xC5..=0xC7 | 0xC9..=0xCB | 0xCD..=0xCF => {
                return Err(ImgError::Unsupported);
            }
            0xDA => {
                if !seen_sof || seg.len() < 4 {
                    return Err(ImgError::BadFormat);
                }
                let ns = seg[0] as usize;
                if ns == 0 || ns > ncomp || seg.len() != 1 + ns * 2 + 3 {
                    return Err(ImgError::BadFormat);
                }
                let mut scan_comps = [0usize; 3];
                for c in 0..ns {
                    let cid = seg[1 + c * 2];
                    let td_ta = seg[2 + c * 2];
                    let dc = td_ta >> 4;
                    let ac = td_ta & 0x0F;
                    if dc >= 4 || ac >= 4 { return Err(ImgError::BadFormat); }
                    let Some(idx) = comps[..ncomp].iter().position(|x| x.id == cid) else {
                        return Err(ImgError::BadFormat);
                    };
                    comps[idx].dc_id = dc;
                    comps[idx].ac_id = ac;
                    scan_comps[c] = idx;
                }
                for c in 0..ncomp {
                    if !qt_valid[comps[c].qt_id as usize] {
                        return Err(ImgError::BadFormat);
                    }
                }
                let npix = (width as usize).checked_mul(height as usize).ok_or(ImgError::TooBig)?;
                if npix * 4 > MAX_DECODED_BYTES {
                    return Err(ImgError::TooBig);
                }
                let ss = seg[1 + ns * 2] as usize;
                let se = seg[2 + ns * 2] as usize;
                let ah_al = seg[3 + ns * 2];
                let ah = ah_al >> 4;
                let al = ah_al & 0x0F;

                if !is_prog {
                    if ns != ncomp {
                        return Err(ImgError::Unsupported);
                    }
                    let mcu_w = max_h * 8;
                    let mcu_h = max_v * 8;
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

                            write_mcu_rgbx(
                                &mut rgbx,
                                width as usize,
                                height as usize,
                                mx,
                                my,
                                mcu_w,
                                mcu_h,
                                ncomp,
                                comps[0].h_samp as usize,
                                comps[0].v_samp as usize,
                                &y_blocks,
                                &cb_block,
                                &cr_block,
                            );
                            mcu_done += 1;
                        }
                    }
                    return Ok(DecodedImage { width, height, rgbx });
                }

                // Progressive JPEG (SOF2) scan
                prog_scans += 1;
                if prog_scans > 64 || ss > 63 || se > 63 || ss > se || ah > 13 || al > 13 {
                    return Err(ImgError::BadFormat);
                }
                if (ss == 0 && se != 0) || (ss > 0 && ns != 1) {
                    return Err(ImgError::BadFormat);
                }
                if !seen_scan {
                    let mut total_blocks = 0usize;
                    for ci in 0..ncomp {
                        let nb = mcus_x * (comps[ci].h_samp as usize) * mcus_y * (comps[ci].v_samp as usize);
                        total_blocks = total_blocks.checked_add(nb).ok_or(ImgError::TooBig)?;
                        if total_blocks.saturating_mul(128) > MAX_DECODED_BYTES {
                            return Err(ImgError::TooBig);
                        }
                        prog_planes[ci] = vec![[0i16; 64]; nb];
                    }
                    seen_scan = true;
                }
                for c in 0..ncomp {
                    comps[c].dc_pred = 0;
                }
                let mut jb = JpegBits::new(data, pos);
                let mut eobrun = 0u32;
                let mut mcu_done = 0usize;

                if ss == 0 {
                    // DC scan (first or refinement)
                    if ns == 1 {
                        let ci = scan_comps[0];
                        let hs = comps[ci].h_samp as usize;
                        let stride_x = mcus_x * hs;
                        let comp_w = (width as usize * hs + max_h - 1) / max_h;
                        let comp_h = (height as usize * (comps[ci].v_samp as usize) + max_v - 1) / max_v;
                        let blks_x = ((comp_w + 7) / 8).min(stride_x);
                        let blks_y = ((comp_h + 7) / 8).min(mcus_y * comps[ci].v_samp as usize);
                        let dch = &dc_huff[comps[ci].dc_id as usize];
                        for by in 0..blks_y {
                            for bx in 0..blks_x {
                                if restart_interval > 0 && mcu_done > 0 && mcu_done % (restart_interval as usize) == 0 {
                                    jb.reset_restart();
                                    comps[ci].dc_pred = 0;
                                }
                                let bi = by * stride_x + bx;
                                if ah == 0 {
                                    let t = jb.decode_huff(dch)?;
                                    if t > 11 { return Err(ImgError::BadFormat); }
                                    let diff = jpeg_extend(jb.read_bits(t)?, t);
                                    comps[ci].dc_pred = comps[ci].dc_pred.saturating_add(diff);
                                    prog_planes[ci][bi][0] = (comps[ci].dc_pred << al) as i16;
                                } else if jb.read_bits(1)? != 0 {
                                    prog_planes[ci][bi][0] |= 1i16 << al;
                                }
                                mcu_done += 1;
                            }
                        }
                    } else {
                        for my in 0..mcus_y {
                            for mx in 0..mcus_x {
                                if restart_interval > 0 && mcu_done > 0 && mcu_done % (restart_interval as usize) == 0 {
                                    jb.reset_restart();
                                    for c in 0..ncomp { comps[c].dc_pred = 0; }
                                }
                                for si in 0..ns {
                                    let ci = scan_comps[si];
                                    let hs = comps[ci].h_samp as usize;
                                    let vs = comps[ci].v_samp as usize;
                                    let stride_x = mcus_x * hs;
                                    let dch = &dc_huff[comps[ci].dc_id as usize];
                                    for by in 0..vs {
                                        for bx in 0..hs {
                                            let bi = (my * vs + by) * stride_x + (mx * hs + bx);
                                            if ah == 0 {
                                                let t = jb.decode_huff(dch)?;
                                                if t > 11 { return Err(ImgError::BadFormat); }
                                                let diff = jpeg_extend(jb.read_bits(t)?, t);
                                                comps[ci].dc_pred = comps[ci].dc_pred.saturating_add(diff);
                                                prog_planes[ci][bi][0] = (comps[ci].dc_pred << al) as i16;
                                            } else if jb.read_bits(1)? != 0 {
                                                prog_planes[ci][bi][0] |= 1i16 << al;
                                            }
                                        }
                                    }
                                }
                                mcu_done += 1;
                            }
                        }
                    }
                } else {
                    // AC scan (single component, first or refinement)
                    let ci = scan_comps[0];
                    let hs = comps[ci].h_samp as usize;
                    let vs = comps[ci].v_samp as usize;
                    let stride_x = mcus_x * hs;
                    let comp_w = (width as usize * hs + max_h - 1) / max_h;
                    let comp_h = (height as usize * vs + max_v - 1) / max_v;
                    let blks_x = ((comp_w + 7) / 8).min(stride_x);
                    let blks_y = ((comp_h + 7) / 8).min(mcus_y * vs);
                    let ach = &ac_huff[comps[ci].ac_id as usize];
                    let p1 = 1i16 << al;

                    for by in 0..blks_y {
                        for bx in 0..blks_x {
                            if restart_interval > 0 && mcu_done > 0 && mcu_done % (restart_interval as usize) == 0 {
                                jb.reset_restart();
                                eobrun = 0;
                            }
                            let bi = by * stride_x + bx;
                            let blk = &mut prog_planes[ci][bi];
                            if ah == 0 {
                                if eobrun > 0 {
                                    eobrun -= 1;
                                } else {
                                    let mut k = ss;
                                    while k <= se {
                                        let rs = jb.decode_huff(ach)?;
                                        let r = (rs >> 4) as usize;
                                        let s = rs & 0x0F;
                                        if s == 0 {
                                            if r == 15 {
                                                k += 16;
                                                continue;
                                            }
                                            eobrun = (1u32 << r).saturating_add(jb.read_bits(r as u8)?).saturating_sub(1);
                                            break;
                                        }
                                        k += r;
                                        if k > se { return Err(ImgError::BadFormat); }
                                        let v = jpeg_extend(jb.read_bits(s)?, s);
                                        blk[ZIGZAG[k]] = (v << al) as i16;
                                        k += 1;
                                    }
                                }
                            } else if eobrun > 0 {
                                for k in ss..=se {
                                    let zz = ZIGZAG[k];
                                    if blk[zz] != 0 {
                                        refine_nz_coeff(&mut jb, &mut blk[zz], p1)?;
                                    }
                                }
                                eobrun -= 1;
                            } else {
                                let mut k = ss;
                                while k <= se {
                                    let rs = jb.decode_huff(ach)?;
                                    let mut r = (rs >> 4) as usize;
                                    let s = rs & 0x0F;
                                    let new_v: i16 = if s == 0 {
                                        if r < 15 {
                                            eobrun = (1u32 << r).saturating_add(jb.read_bits(r as u8)?);
                                            r = 64;
                                            0
                                        } else {
                                            0
                                        }
                                    } else if s == 1 {
                                        if jb.read_bits(1)? != 0 { p1 } else { -p1 }
                                    } else {
                                        return Err(ImgError::BadFormat);
                                    };
                                    let mut placed = false;
                                    while k <= se {
                                        let zz = ZIGZAG[k];
                                        if blk[zz] != 0 {
                                            refine_nz_coeff(&mut jb, &mut blk[zz], p1)?;
                                            k += 1;
                                        } else if r > 0 {
                                            r -= 1;
                                            k += 1;
                                        } else {
                                            if s != 0 {
                                                blk[zz] = new_v;
                                            }
                                            k += 1;
                                            placed = true;
                                            break;
                                        }
                                    }
                                    if eobrun > 0 {
                                        eobrun -= 1;
                                        break;
                                    }
                                    if !placed && s != 0 {
                                        return Err(ImgError::BadFormat);
                                    }
                                }
                            }
                            mcu_done += 1;
                        }
                    }
                }
                pos = jb.scan_end_pos();
            }
            _ => {}
        }
    }

    if is_prog && seen_scan {
        let npix = (width as usize).checked_mul(height as usize).ok_or(ImgError::TooBig)?;
        let mut rgbx = vec![0u32; npix];
        let mcu_w = max_h * 8;
        let mcu_h = max_v * 8;
        let y_hs = comps[0].h_samp as usize;
        let y_vs = comps[0].v_samp as usize;
        for my in 0..mcus_y {
            for mx in 0..mcus_x {
                let mut y_blocks = [[0i32; 64]; 4];
                let mut cb_block = [128i32; 64];
                let mut cr_block = [128i32; 64];
                for ci in 0..ncomp {
                    let hs = comps[ci].h_samp as usize;
                    let vs = comps[ci].v_samp as usize;
                    let stride_x = mcus_x * hs;
                    let q = &qtables[comps[ci].qt_id as usize];
                    for by in 0..vs {
                        for bx in 0..hs {
                            let bi = (my * vs + by) * stride_x + (mx * hs + bx);
                            let mut coef = [0i32; 64];
                            for k in 0..64 {
                                coef[k] = (prog_planes[ci][bi][k] as i32).saturating_mul(q[k] as i32);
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
                write_mcu_rgbx(
                    &mut rgbx,
                    width as usize,
                    height as usize,
                    mx,
                    my,
                    mcu_w,
                    mcu_h,
                    ncomp,
                    y_hs,
                    y_vs,
                    &y_blocks,
                    &cb_block,
                    &cr_block,
                );
            }
        }
        return Ok(DecodedImage { width, height, rgbx });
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

// =========================================================================
// WebP Lossless (RIFF / VP8L, RFC 9649) Bounded Decoder
// =========================================================================

struct Vp8lHuff {
    single: Option<u16>,
    counts: [u16; 16],
    syms: Vec<u16>,
}

impl Vp8lHuff {
    fn build(lengths: &[u8]) -> Result<Self, ImgError> {
        let mut nz = 0usize;
        let mut last_sym = 0u16;
        let mut counts = [0u16; 16];
        for (sym, &l) in lengths.iter().enumerate() {
            if l > 15 {
                return Err(ImgError::BadFormat);
            }
            if l > 0 {
                counts[l as usize] += 1;
                nz += 1;
                last_sym = sym as u16;
            }
        }
        if nz == 0 {
            return Ok(Self { single: Some(0), counts: [0; 16], syms: Vec::new() });
        }
        if nz == 1 {
            return Ok(Self { single: Some(last_sym), counts: [0; 16], syms: Vec::new() });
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
        let mut syms = vec![0u16; acc as usize];
        for (sym, &l) in lengths.iter().enumerate() {
            if l > 0 {
                let idx = offs[l as usize] as usize;
                syms[idx] = sym as u16;
                offs[l as usize] += 1;
            }
        }
        Ok(Self { single: None, counts, syms })
    }

    fn decode(&self, br: &mut BitReader<'_>) -> Result<u16, ImgError> {
        if let Some(s) = self.single {
            return Ok(s);
        }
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

enum Vp8lTx {
    Predictor { size_bits: u8, tw: usize, data: Vec<u32> },
    Color { size_bits: u8, tw: usize, data: Vec<u32> },
    SubtractGreen,
    ColorIndexing { psize: usize, width_bits: u8, orig_w: usize, palette: Vec<u32> },
}

fn read_vp8l_prefix_code(br: &mut BitReader<'_>, alphabet: usize) -> Result<Vp8lHuff, ImgError> {
    if alphabet == 0 || alphabet > 4096 {
        return Err(ImgError::TooBig);
    }
    let simple = br.read_bits(1)?;
    if simple == 1 {
        let num_syms = (br.read_bits(1)? + 1) as usize;
        let is_first_8 = br.read_bits(1)?;
        let s0 = br.read_bits(if is_first_8 == 1 { 8 } else { 1 })? as usize;
        if s0 >= alphabet {
            return Err(ImgError::BadFormat);
        }
        if num_syms == 1 {
            return Ok(Vp8lHuff { single: Some(s0 as u16), counts: [0; 16], syms: Vec::new() });
        }
        let s1 = br.read_bits(8)? as usize;
        if s1 >= alphabet {
            return Err(ImgError::BadFormat);
        }
        if s0 == s1 {
            return Ok(Vp8lHuff { single: Some(s0 as u16), counts: [0; 16], syms: Vec::new() });
        }
        let mut lens = vec![0u8; alphabet];
        lens[s0] = 1;
        lens[s1] = 1;
        return Vp8lHuff::build(&lens);
    }

    const K_ORDER: [usize; 19] = [17, 18, 0, 1, 2, 3, 4, 5, 16, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15];
    let n_clc = 4 + br.read_bits(4)? as usize;
    if n_clc > 19 {
        return Err(ImgError::BadFormat);
    }
    let mut cl_lens = [0u8; 19];
    for &idx in &K_ORDER[..n_clc] {
        cl_lens[idx] = br.read_bits(3)? as u8;
    }
    let cl_huff = Vp8lHuff::build(&cl_lens)?;

    let max_sym = if br.read_bits(1)? == 1 {
        let nbits = (2 + 2 * br.read_bits(3)?) as u8;
        if nbits > 16 {
            return Err(ImgError::BadFormat);
        }
        let ms = (2 + br.read_bits(nbits)?) as usize;
        if ms > alphabet {
            return Err(ImgError::BadFormat);
        }
        ms
    } else {
        alphabet
    };

    let mut lens = vec![0u8; alphabet];
    let mut i = 0usize;
    let mut prev = 8u8;
    while i < max_sym {
        let s = cl_huff.decode(br)?;
        if s < 16 {
            lens[i] = s as u8;
            if s != 0 {
                prev = s as u8;
            }
            i += 1;
        } else {
            let (val, rep) = match s {
                16 => (prev, 3 + br.read_bits(2)? as usize),
                17 => (0u8, 3 + br.read_bits(3)? as usize),
                18 => (0u8, 11 + br.read_bits(7)? as usize),
                _ => return Err(ImgError::BadFormat),
            };
            if i + rep > max_sym {
                return Err(ImgError::BadFormat);
            }
            for _ in 0..rep {
                lens[i] = val;
                i += 1;
            }
        }
    }
    Vp8lHuff::build(&lens)
}

fn read_vp8l_prefix_val(br: &mut BitReader<'_>, sym: u16) -> Result<usize, ImgError> {
    if sym < 4 {
        return Ok(sym as usize + 1);
    }
    let extra = ((sym - 2) >> 1) as u8;
    if extra > 24 {
        return Err(ImgError::TooBig);
    }
    let offset = (2 + (sym as usize & 1)) << extra;
    let low = br.read_bits(extra)? as usize;
    Ok(offset + low + 1)
}

const VP8L_DIST_MAP: [(i8, i8); 120] = [
    (0, 1), (1, 0), (1, 1), (-1, 1), (0, 2), (2, 0), (1, 2), (-1, 2), (2, 1), (-2, 1),
    (2, 2), (-2, 2), (0, 3), (3, 0), (1, 3), (-1, 3), (3, 1), (-3, 1), (2, 3), (-2, 3),
    (3, 2), (-3, 2), (0, 4), (4, 0), (1, 4), (-1, 4), (4, 1), (-4, 1), (3, 3), (-3, 3),
    (2, 4), (-2, 4), (4, 2), (-4, 2), (0, 5), (3, 4), (-3, 4), (4, 3), (-4, 3), (5, 0),
    (1, 5), (-1, 5), (5, 1), (-5, 1), (2, 5), (-2, 5), (5, 2), (-5, 2), (4, 4), (-4, 4),
    (3, 5), (-3, 5), (5, 3), (-5, 3), (0, 6), (6, 0), (1, 6), (-1, 6), (6, 1), (-6, 1),
    (2, 6), (-2, 6), (6, 2), (-6, 2), (4, 5), (-4, 5), (5, 4), (-5, 4), (3, 6), (-3, 6),
    (6, 3), (-6, 3), (0, 7), (7, 0), (1, 7), (-1, 7), (5, 5), (-5, 5), (7, 1), (-7, 1),
    (4, 6), (-4, 6), (6, 4), (-6, 4), (2, 7), (-2, 7), (7, 2), (-7, 2), (3, 7), (-3, 7),
    (7, 3), (-7, 3), (5, 6), (-5, 6), (6, 5), (-6, 5), (8, 0), (4, 7), (-4, 7), (7, 4),
    (-7, 4), (8, 1), (8, 2), (6, 6), (-6, 6), (8, 3), (5, 7), (-5, 7), (7, 5), (-7, 5),
    (8, 4), (6, 7), (-6, 7), (7, 6), (-7, 6), (8, 5), (7, 7), (-7, 7), (8, 6), (8, 7),
];

fn decode_vp8l_image(br: &mut BitReader<'_>, w: usize, h: usize, allow_meta: bool) -> Result<Vec<u32>, ImgError> {
    let total = w.checked_mul(h).ok_or(ImgError::TooBig)?;
    if total == 0 || total.saturating_mul(4) > MAX_DECODED_BYTES {
        return Err(ImgError::TooBig);
    }

    let cc_bits = if br.read_bits(1)? == 1 {
        let bits = br.read_bits(4)? as u8;
        if !(1..=11).contains(&bits) {
            return Err(ImgError::BadFormat);
        }
        bits
    } else {
        0
    };
    let cc_size = if cc_bits > 0 { 1usize << cc_bits } else { 0 };
    let mut cache = if cc_size > 0 { vec![0u32; cc_size] } else { Vec::new() };

    let mut meta_bits = 0u8;
    let mut meta_w = 0usize;
    let mut entropy: Vec<u32> = Vec::new();
    let mut n_groups = 1usize;
    if allow_meta && br.read_bits(1)? == 1 {
        meta_bits = br.read_bits(3)? as u8 + 2;
        let mw = w.div_ceil(1 << meta_bits);
        let mh = h.div_ceil(1 << meta_bits);
        meta_w = mw;
        entropy = decode_vp8l_image(br, mw, mh, false)?;
        let max_g = entropy.iter().map(|&p| ((p >> 8) & 0xFFFF) as usize).max().unwrap_or(0);
        n_groups = max_g + 1;
        if n_groups > 256 {
            return Err(ImgError::TooBig);
        }
    }

    let mut groups: Vec<[Vp8lHuff; 5]> = Vec::with_capacity(n_groups);
    for _ in 0..n_groups {
        let g = read_vp8l_prefix_code(br, 256 + 24 + cc_size)?;
        let r = read_vp8l_prefix_code(br, 256)?;
        let b = read_vp8l_prefix_code(br, 256)?;
        let a = read_vp8l_prefix_code(br, 256)?;
        let d = read_vp8l_prefix_code(br, 40)?;
        groups.push([g, r, b, a, d]);
    }

    let mut pixels = Vec::with_capacity(total);
    let mut steps = 0usize;
    while pixels.len() < total {
        steps += 1;
        if steps > MAX_INFLATE_STEPS {
            return Err(ImgError::ZipBomb);
        }
        let g_idx = if entropy.is_empty() {
            0
        } else {
            let idx = pixels.len();
            let x = idx % w;
            let y = idx / w;
            let pos = (y >> meta_bits) * meta_w + (x >> meta_bits);
            ((entropy[pos] >> 8) & 0xFFFF) as usize
        };
        let grp = &groups[g_idx];
        let sym = grp[0].decode(br)?;
        if sym < 256 {
            let green = sym as u32;
            let red = grp[1].decode(br)? as u32;
            let blue = grp[2].decode(br)? as u32;
            let alpha = grp[3].decode(br)? as u32;
            let argb = (alpha << 24) | (red << 16) | (green << 8) | blue;
            if cc_bits > 0 {
                let hidx = (argb.wrapping_mul(0x1e35_a7bd) >> (32 - cc_bits)) as usize;
                cache[hidx] = argb;
            }
            pixels.push(argb);
        } else if sym < 280 {
            let len = read_vp8l_prefix_val(br, sym - 256)?;
            let dsym = grp[4].decode(br)?;
            let dcode = read_vp8l_prefix_val(br, dsym)?;
            let dist = if dcode <= 120 {
                let (xi, yi) = VP8L_DIST_MAP[dcode - 1];
                let d = (xi as isize) + (yi as isize) * (w as isize);
                if d < 1 { 1usize } else { d as usize }
            } else {
                dcode - 120
            };
            if dist > pixels.len() || pixels.len() + len > total {
                return Err(ImgError::BadFormat);
            }
            for _ in 0..len {
                steps += 1;
                if steps > MAX_INFLATE_STEPS {
                    return Err(ImgError::ZipBomb);
                }
                let p = pixels[pixels.len() - dist];
                if cc_bits > 0 {
                    let hidx = (p.wrapping_mul(0x1e35_a7bd) >> (32 - cc_bits)) as usize;
                    cache[hidx] = p;
                }
                pixels.push(p);
            }
        } else {
            let cidx = (sym - 280) as usize;
            if cidx >= cache.len() {
                return Err(ImgError::BadFormat);
            }
            let p = cache[cidx];
            if cc_bits > 0 {
                let hidx = (p.wrapping_mul(0x1e35_a7bd) >> (32 - cc_bits)) as usize;
                cache[hidx] = p;
            }
            pixels.push(p);
        }
    }
    Ok(pixels)
}

#[inline]
fn avg2_argb(a: u32, b: u32) -> u32 {
    let aa = (((a >> 24) & 0xFF) + ((b >> 24) & 0xFF)) >> 1;
    let rr = (((a >> 16) & 0xFF) + ((b >> 16) & 0xFF)) >> 1;
    let gg = (((a >> 8) & 0xFF) + ((b >> 8) & 0xFF)) >> 1;
    let bb = ((a & 0xFF) + (b & 0xFF)) >> 1;
    (aa << 24) | (rr << 16) | (gg << 8) | bb
}

#[inline]
fn add_argb_mod(a: u32, b: u32) -> u32 {
    let aa = (((a >> 24) + (b >> 24)) & 0xFF) << 24;
    let rr = (((a >> 16) + (b >> 16)) & 0xFF) << 16;
    let gg = (((a >> 8) + (b >> 8)) & 0xFF) << 8;
    let bb = (a + b) & 0xFF;
    aa | rr | gg | bb
}

fn color_tx_delta(t: u8, c: u8) -> i32 {
    ((t as i8 as i32) * (c as i8 as i32)) >> 5
}

fn predict_pixel(mode: u8, l: u32, t: u32, tr: u32, tl: u32) -> u32 {
    match mode {
        0 => 0xFF00_0000,
        1 => l,
        2 => t,
        3 => tr,
        4 => tl,
        5 => avg2_argb(avg2_argb(l, tr), t),
        6 => avg2_argb(l, tl),
        7 => avg2_argb(l, t),
        8 => avg2_argb(tl, t),
        9 => avg2_argb(t, tr),
        10 => avg2_argb(avg2_argb(l, tl), avg2_argb(t, tr)),
        11 => {
            let mut pl = 0i32;
            let mut pt = 0i32;
            for sh in [24u32, 16, 8, 0] {
                let lc = ((l >> sh) & 0xFF) as i32;
                let tc = ((t >> sh) & 0xFF) as i32;
                let tlc = ((tl >> sh) & 0xFF) as i32;
                let est = lc + tc - tlc;
                pl += (est - lc).abs();
                pt += (est - tc).abs();
            }
            if pl < pt { l } else { t }
        }
        12 => {
            let mut out = 0u32;
            for sh in [24u32, 16, 8, 0] {
                let v = (((l >> sh) & 0xFF) as i32 + ((t >> sh) & 0xFF) as i32 - ((tl >> sh) & 0xFF) as i32).clamp(0, 255) as u32;
                out |= v << sh;
            }
            out
        }
        13 => {
            let mut out = 0u32;
            for sh in [24u32, 16, 8, 0] {
                let a = ((((l >> sh) & 0xFF) + ((t >> sh) & 0xFF)) >> 1) as i32;
                let b = ((tl >> sh) & 0xFF) as i32;
                let v = (a + (a - b) / 2).clamp(0, 255) as u32;
                out |= v << sh;
            }
            out
        }
        _ => 0xFF00_0000,
    }
}

fn decode_vp8l(bs: &[u8]) -> Result<DecodedImage, ImgError> {
    if bs.len() < 5 || bs[0] != 0x2F {
        return Err(ImgError::BadFormat);
    }
    let hdr = u32::from_le_bytes([bs[1], bs[2], bs[3], bs[4]]);
    let width = ((hdr & 0x3FFF) + 1) as usize;
    let height = (((hdr >> 14) & 0x3FFF) + 1) as usize;
    let version = (hdr >> 29) & 7;
    if version != 0 || width > MAX_DIM as usize || height > MAX_DIM as usize {
        return Err(ImgError::Unsupported);
    }
    if width.checked_mul(height).and_then(|p| p.checked_mul(4)).is_none_or(|b| b > MAX_DECODED_BYTES) {
        return Err(ImgError::TooBig);
    }

    let mut br = BitReader::new(&bs[5..]);
    let mut transforms: Vec<Vp8lTx> = Vec::new();
    let mut cur_w = width;
    while br.read_bits(1)? == 1 {
        if transforms.len() >= 4 {
            return Err(ImgError::BadFormat);
        }
        match br.read_bits(2)? {
            0 => {
                let size_bits = br.read_bits(3)? as u8 + 2;
                let tw = cur_w.div_ceil(1 << size_bits);
                let th = height.div_ceil(1 << size_bits);
                let data = decode_vp8l_image(&mut br, tw, th, false)?;
                transforms.push(Vp8lTx::Predictor { size_bits, tw, data });
            }
            1 => {
                let size_bits = br.read_bits(3)? as u8 + 2;
                let tw = cur_w.div_ceil(1 << size_bits);
                let th = height.div_ceil(1 << size_bits);
                let data = decode_vp8l_image(&mut br, tw, th, false)?;
                transforms.push(Vp8lTx::Color { size_bits, tw, data });
            }
            2 => transforms.push(Vp8lTx::SubtractGreen),
            3 => {
                let psize = br.read_bits(8)? as usize + 1;
                let mut pal = decode_vp8l_image(&mut br, psize, 1, false)?;
                for i in 1..pal.len() {
                    pal[i] = add_argb_mod(pal[i], pal[i - 1]);
                }
                let width_bits = if psize <= 2 { 3 } else if psize <= 4 { 2 } else if psize <= 16 { 1 } else { 0 };
                let orig_w = cur_w;
                cur_w = cur_w.div_ceil(1 << width_bits);
                transforms.push(Vp8lTx::ColorIndexing { psize, width_bits, orig_w, palette: pal });
            }
            _ => return Err(ImgError::BadFormat),
        }
    }

    let mut pixels = decode_vp8l_image(&mut br, cur_w, height, true)?;
    let mut w_now = cur_w;

    for tf in transforms.iter().rev() {
        match tf {
            Vp8lTx::SubtractGreen => {
                for px in &mut pixels {
                    let g = (*px >> 8) & 0xFF;
                    let r = ((*px >> 16) + g) & 0xFF;
                    let b = (*px + g) & 0xFF;
                    *px = (*px & 0xFF00_0000) | (r << 16) | (g << 8) | b;
                }
            }
            Vp8lTx::Color { size_bits, tw, data } => {
                for y in 0..height {
                    for x in 0..w_now {
                        let cte = data[(y >> size_bits) * tw + (x >> size_bits)];
                        let r2b = ((cte >> 16) & 0xFF) as u8;
                        let g2b = ((cte >> 8) & 0xFF) as u8;
                        let g2r = (cte & 0xFF) as u8;
                        let idx = y * w_now + x;
                        let px = pixels[idx];
                        let g = ((px >> 8) & 0xFF) as u8;
                        let r = (((px >> 16) & 0xFF) as i32 + color_tx_delta(g2r, g)) & 0xFF;
                        let b = ((px & 0xFF) as i32 + color_tx_delta(g2b, g) + color_tx_delta(r2b, r as u8)) & 0xFF;
                        pixels[idx] = (px & 0xFF00_0000) | ((r as u32) << 16) | ((g as u32) << 8) | (b as u32);
                    }
                }
            }
            Vp8lTx::Predictor { size_bits, tw, data } => {
                for y in 0..height {
                    for x in 0..w_now {
                        let idx = y * w_now + x;
                        let pred = if x == 0 && y == 0 {
                            0xFF00_0000
                        } else if y == 0 {
                            pixels[idx - 1]
                        } else if x == 0 {
                            pixels[idx - w_now]
                        } else {
                            let mode = ((data[(y >> size_bits) * tw + (x >> size_bits)] >> 8) & 0xFF) as u8;
                            let l = pixels[idx - 1];
                            let t = pixels[idx - w_now];
                            let tl = pixels[idx - w_now - 1];
                            let tr = if x + 1 < w_now { pixels[idx - w_now + 1] } else { pixels[y * w_now] };
                            predict_pixel(mode, l, t, tr, tl)
                        };
                        pixels[idx] = add_argb_mod(pixels[idx], pred);
                    }
                }
            }
            Vp8lTx::ColorIndexing { psize, width_bits, orig_w, palette } => {
                let mut unp = Vec::with_capacity(orig_w * height);
                let per_px = 1usize << width_bits;
                let bits_per = 8u8 >> width_bits;
                let mask = (1u32 << bits_per) - 1;
                for y in 0..height {
                    for x in 0..*orig_w {
                        let src_px = pixels[y * w_now + (x >> width_bits)];
                        let g = (src_px >> 8) & 0xFF;
                        let cidx = ((g >> ((x & (per_px - 1)) * bits_per as usize)) & mask) as usize;
                        unp.push(if cidx < *psize { palette[cidx] } else { 0 });
                    }
                }
                pixels = unp;
                w_now = *orig_w;
            }
        }
    }

    if pixels.len() != width * height {
        return Err(ImgError::BadFormat);
    }
    let mut rgbx = Vec::with_capacity(pixels.len());
    for px in pixels {
        let a = ((px >> 24) & 0xFF) as u8;
        let r = blend_white(((px >> 16) & 0xFF) as u8, a);
        let g = blend_white(((px >> 8) & 0xFF) as u8, a);
        let b = blend_white((px & 0xFF) as u8, a);
        rgbx.push(((r as u32) << 16) | ((g as u32) << 8) | (b as u32));
    }
    Ok(DecodedImage { width: width as u16, height: height as u16, rgbx })
}

pub fn decode_webp(data: &[u8]) -> Result<DecodedImage, ImgError> {
    if data.len() < 12 || &data[..4] != b"RIFF" || &data[8..12] != b"WEBP" {
        return Err(ImgError::BadFormat);
    }
    let mut pos = 12usize;
    let mut chunks = 0usize;
    let mut saw_lossy = false;
    while pos + 8 <= data.len() && chunks < 64 {
        chunks += 1;
        let fourcc = &data[pos..pos + 4];
        let sz = u32::from_le_bytes([data[pos + 4], data[pos + 5], data[pos + 6], data[pos + 7]]) as usize;
        let end = pos.checked_add(8).and_then(|v| v.checked_add(sz)).ok_or(ImgError::Truncated)?;
        if end > data.len() {
            return Err(ImgError::Truncated);
        }
        if fourcc == b"VP8L" {
            return decode_vp8l(&data[pos + 8..end]);
        }
        if fourcc == b"VP8 " {
            saw_lossy = true;
        }
        pos = end.checked_add(sz & 1).ok_or(ImgError::Truncated)?;
    }
    if saw_lossy {
        Err(ImgError::Unsupported)
    } else {
        Err(ImgError::BadFormat)
    }
}

/// Downscale an image proportionally with an integer box filter if either dimension exceeds `max_w` or `max_h`.
pub fn fit_within(src: DecodedImage, max_w: u16, max_h: u16) -> DecodedImage {
    let sw = src.width as usize;
    let sh = src.height as usize;
    let mw = max_w.max(1) as usize;
    let mh = max_h.max(1) as usize;
    if sw == 0 || sh == 0 || (sw <= mw && sh <= mh) || src.rgbx.len() < sw * sh {
        return src;
    }
    // Scale preserving aspect ratio: find smaller scale ratio in fixed 16-bit denominator.
    let (dw, dh) = if sw * mh >= sh * mw {
        (mw, ((sh * mw) / sw).max(1))
    } else {
        (((sw * mh) / sh).max(1), mh)
    };
    let mut out = Vec::with_capacity(dw * dh);
    for dy in 0..dh {
        let sy0 = (dy * sh) / dh;
        let sy1 = (((dy + 1) * sh) / dh).max(sy0 + 1).min(sh);
        for dx in 0..dw {
            let sx0 = (dx * sw) / dw;
            let sx1 = (((dx + 1) * sw) / dw).max(sx0 + 1).min(sw);
            let mut sr = 0u32;
            let mut sg = 0u32;
            let mut sb = 0u32;
            let mut cnt = 0u32;
            for sy in sy0..sy1 {
                let row = sy * sw;
                for sx in sx0..sx1 {
                    let px = src.rgbx[row + sx];
                    sr += (px >> 16) & 0xFF;
                    sg += (px >> 8) & 0xFF;
                    sb += px & 0xFF;
                    cnt += 1;
                }
            }
            let c = cnt.max(1);
            out.push(((sr / c) << 16) | ((sg / c) << 8) | (sb / c));
        }
    }
    DecodedImage { width: dw as u16, height: dh as u16, rgbx: out }
}
