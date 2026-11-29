//! Pure `#![no_std]` `#![forbid(unsafe_code)]` utilities: SHA-256 (FIPS 180-4), standard Base64,
//! strict `\r\n` line framing, and RFC 5321/1035 hostname and email address validation.

/// FIPS 180-4 SHA-256 initial state.
const H0: [u32; 8] = [
    0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab, 0x5be0cd19,
];

/// FIPS 180-4 SHA-256 round constants.
const K: [u32; 64] = [
    0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4, 0xab1c5ed5,
    0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe, 0x9bdc06a7, 0xc19bf174,
    0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f, 0x4a7484aa, 0x5cb0a9dc, 0x76f988da,
    0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7, 0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967,
    0x27b70a85, 0x2e1b2138, 0x4d2c6dfc, 0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85,
    0xa2bfe8a1, 0xa81a664b, 0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070,
    0x19a4c116, 0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
    0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7, 0xc67178f2,
];

/// Streaming SHA-256 hasher (zero allocations, zero external crates).
#[derive(Clone)]
pub struct Sha256 {
    state: [u32; 8],
    buf: [u8; 64],
    buf_len: usize,
    total_bits: u64,
}

impl Sha256 {
    pub const fn new() -> Self {
        Self { state: H0, buf: [0u8; 64], buf_len: 0, total_bits: 0 }
    }

    fn compress(state: &mut [u32; 8], block: &[u8; 64]) {
        let mut w = [0u32; 64];
        for i in 0..16 {
            let j = i * 4;
            w[i] = u32::from_be_bytes([block[j], block[j + 1], block[j + 2], block[j + 3]]);
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16].wrapping_add(s0).wrapping_add(w[i - 7]).wrapping_add(s1);
        }
        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut h] = *state;
        for i in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ ((!e) & g);
            let temp1 = h.wrapping_add(s1).wrapping_add(ch).wrapping_add(K[i]).wrapping_add(w[i]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let temp2 = s0.wrapping_add(maj);
            h = g;
            g = f;
            f = e;
            e = d.wrapping_add(temp1);
            d = c;
            c = b;
            b = a;
            a = temp1.wrapping_add(temp2);
        }
        state[0] = state[0].wrapping_add(a);
        state[1] = state[1].wrapping_add(b);
        state[2] = state[2].wrapping_add(c);
        state[3] = state[3].wrapping_add(d);
        state[4] = state[4].wrapping_add(e);
        state[5] = state[5].wrapping_add(f);
        state[6] = state[6].wrapping_add(g);
        state[7] = state[7].wrapping_add(h);
    }

    pub fn update(&mut self, mut data: &[u8]) {
        self.total_bits = self.total_bits.wrapping_add((data.len() as u64).wrapping_mul(8));
        if self.buf_len > 0 {
            let take = (64 - self.buf_len).min(data.len());
            self.buf[self.buf_len..self.buf_len + take].copy_from_slice(&data[..take]);
            self.buf_len += take;
            data = &data[take..];
            if self.buf_len == 64 {
                let blk = self.buf;
                Self::compress(&mut self.state, &blk);
                self.buf_len = 0;
            }
        }
        while data.len() >= 64 {
            let mut blk = [0u8; 64];
            blk.copy_from_slice(&data[..64]);
            Self::compress(&mut self.state, &blk);
            data = &data[64..];
        }
        if !data.is_empty() {
            self.buf[..data.len()].copy_from_slice(data);
            self.buf_len = data.len();
        }
    }

    pub fn finalize(mut self) -> [u8; 32] {
        self.buf[self.buf_len] = 0x80;
        self.buf_len += 1;
        if self.buf_len > 56 {
            self.buf[self.buf_len..64].fill(0);
            let blk = self.buf;
            Self::compress(&mut self.state, &blk);
            self.buf_len = 0;
        }
        self.buf[self.buf_len..56].fill(0);
        self.buf[56..64].copy_from_slice(&self.total_bits.to_be_bytes());
        let blk = self.buf;
        Self::compress(&mut self.state, &blk);
        let mut out = [0u8; 32];
        for (i, w) in self.state.iter().enumerate() {
            out[i * 4..i * 4 + 4].copy_from_slice(&w.to_be_bytes());
        }
        out
    }
}

/// One-shot SHA-256 digest.
pub fn sha256(data: &[u8]) -> [u8; 32] {
    let mut h = Sha256::new();
    h.update(data);
    h.finalize()
}

const B64_ALPH: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

/// Encode `src` into standard Base64 with `=` padding in `dst`.
pub fn b64_encode(src: &[u8], dst: &mut [u8]) -> Option<usize> {
    let need = src.len().div_ceil(3).checked_mul(4)?;
    if dst.len() < need {
        return None;
    }
    let mut out = 0usize;
    let mut i = 0usize;
    while i < src.len() {
        let b0 = src[i] as u32;
        let b1 = if i + 1 < src.len() { src[i + 1] as u32 } else { 0 };
        let b2 = if i + 2 < src.len() { src[i + 2] as u32 } else { 0 };
        let n = (b0 << 16) | (b1 << 8) | b2;
        dst[out] = B64_ALPH[((n >> 18) & 0x3F) as usize];
        dst[out + 1] = B64_ALPH[((n >> 12) & 0x3F) as usize];
        dst[out + 2] = if i + 1 < src.len() { B64_ALPH[((n >> 6) & 0x3F) as usize] } else { b'=' };
        dst[out + 3] = if i + 2 < src.len() { B64_ALPH[(n & 0x3F) as usize] } else { b'=' };
        out += 4;
        i += 3;
    }
    Some(out)
}

fn b64_val(b: u8) -> Option<u8> {
    match b {
        b'A'..=b'Z' => Some(b - b'A'),
        b'a'..=b'z' => Some(26 + (b - b'a')),
        b'0'..=b'9' => Some(52 + (b - b'0')),
        b'+' => Some(62),
        b'/' => Some(63),
        _ => None,
    }
}

/// Decode standard Base64 into `dst`. When `allow_fws` is `true`, ignores ASCII SP/HT/CR/LF.
pub fn b64_decode(src: &[u8], dst: &mut [u8], allow_fws: bool) -> Option<usize> {
    let mut quad = [0u8; 4];
    let mut qlen = 0usize;
    let mut out = 0usize;
    let mut saw_pad = false;
    for &b in src {
        if allow_fws && matches!(b, b' ' | b'\t' | b'\r' | b'\n') {
            continue;
        }
        if saw_pad {
            return None;
        }
        quad[qlen] = b;
        qlen += 1;
        if qlen == 4 {
            let v0 = b64_val(quad[0])?;
            let v1 = b64_val(quad[1])?;
            if quad[2] == b'=' {
                if quad[3] != b'=' || (v1 & 0x0F) != 0 {
                    return None;
                }
                if out >= dst.len() {
                    return None;
                }
                dst[out] = (v0 << 2) | (v1 >> 4);
                out += 1;
                saw_pad = true;
            } else if quad[3] == b'=' {
                let v2 = b64_val(quad[2])?;
                if (v2 & 0x03) != 0 {
                    return None;
                }
                if out + 2 > dst.len() {
                    return None;
                }
                dst[out] = (v0 << 2) | (v1 >> 4);
                dst[out + 1] = (v1 << 4) | (v2 >> 2);
                out += 2;
                saw_pad = true;
            } else {
                let v2 = b64_val(quad[2])?;
                let v3 = b64_val(quad[3])?;
                if out + 3 > dst.len() {
                    return None;
                }
                dst[out] = (v0 << 2) | (v1 >> 4);
                dst[out + 1] = (v1 << 4) | (v2 >> 2);
                dst[out + 2] = (v2 << 6) | v3;
                out += 3;
            }
            qlen = 0;
        }
    }
    if qlen != 0 {
        return None;
    }
    Some(out)
}

/// Outcome of reading one strict `\r\n`-terminated line up to `max_len`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LineRead<'a> {
    Complete { line: &'a [u8], next_off: usize },
    Incomplete,
    TooLong,
    BadLineEnding,
}

/// Read one `\r\n`-terminated line from `buf`, rejecting bare `\n`, bare `\r`, and `0x00` bytes.
pub fn next_crlf_line(buf: &[u8], max_len: usize) -> LineRead<'_> {
    let cap = buf.len().min(max_len);
    let mut i = 0usize;
    while i < cap {
        match buf[i] {
            0x00 | b'\n' => return LineRead::BadLineEnding,
            b'\r' => {
                if i + 1 < buf.len() {
                    if buf[i + 1] == b'\n' {
                        if i + 2 <= max_len {
                            return LineRead::Complete { line: &buf[..i], next_off: i + 2 };
                        }
                        return LineRead::TooLong;
                    }
                    return LineRead::BadLineEnding;
                }
                if i + 1 >= max_len {
                    return LineRead::TooLong;
                }
                return LineRead::Incomplete;
            }
            _ => i += 1,
        }
    }
    if buf.len() >= max_len {
        LineRead::TooLong
    } else {
        LineRead::Incomplete
    }
}

/// Validate a DNS/mail hostname (`1..=253` ASCII bytes, labels `1..=63` of `[A-Za-z0-9-]`, no `..`).
pub fn is_valid_hostname(h: &[u8]) -> bool {
    if h.is_empty() || h.len() > 253 {
        return false;
    }
    if h.first() == Some(&b'.') || h.last() == Some(&b'.') {
        return false;
    }
    for label in h.split(|&b| b == b'.') {
        if label.is_empty() || label.len() > 63 {
            return false;
        }
        if label.first() == Some(&b'-') || label.last() == Some(&b'-') {
            return false;
        }
        if !label.iter().all(|&b| b.is_ascii_alphanumeric() || b == b'-') {
            return false;
        }
    }
    true
}

/// Validate an email address (`local@domain`, `<= 253` B, rejects `< > \r \n \0 ..` header injection).
pub fn validate_email_addr(addr: &[u8]) -> bool {
    if addr.len() < 3 || addr.len() > 253 {
        return false;
    }
    let Some(at) = addr.iter().position(|&b| b == b'@') else {
        return false;
    };
    let local = &addr[..at];
    let domain = &addr[at + 1..];
    if local.is_empty() || local.len() > 64 || domain.contains(&b'@') {
        return false;
    }
    if local.first() == Some(&b'.') || local.last() == Some(&b'.') {
        return false;
    }
    let mut prev_dot = false;
    for &b in local {
        let ok = b.is_ascii_alphanumeric()
            || matches!(
                b,
                b'.' | b'!' | b'#' | b'$' | b'%' | b'&' | b'\'' | b'*' | b'+' | b'-' | b'/' | b'=' | b'?'
                    | b'^' | b'_' | b'`' | b'{' | b'|' | b'}' | b'~'
            );
        if !ok {
            return false;
        }
        if b == b'.' {
            if prev_dot {
                return false;
            }
            prev_dot = true;
        } else {
            prev_dot = false;
        }
    }
    is_valid_hostname(domain)
}

pub(crate) fn starts_with_ignore_ascii_case(hay: &[u8], prefix: &[u8]) -> bool {
    hay.len() >= prefix.len() && hay[..prefix.len()].eq_ignore_ascii_case(prefix)
}

pub(crate) fn push_bytes(out: &mut [u8], pos: &mut usize, src: &[u8]) -> Option<()> {
    let end = pos.checked_add(src.len())?;
    if end > out.len() {
        return None;
    }
    out[*pos..end].copy_from_slice(src);
    *pos = end;
    Some(())
}

pub(crate) fn push_u64_dec(out: &mut [u8], pos: &mut usize, mut v: u64) -> Option<()> {
    let mut tmp = [0u8; 20];
    let mut n = 0usize;
    loop {
        tmp[19 - n] = b'0' + (v % 10) as u8;
        n += 1;
        v /= 10;
        if v == 0 {
            break;
        }
    }
    push_bytes(out, pos, &tmp[20 - n..])
}
