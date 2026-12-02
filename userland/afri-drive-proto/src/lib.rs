//! Strict, allocation-free, `#![forbid(unsafe_code)]` WebDAV/REST `/drive/` parser,
//! single-pass path normalizer, constant-time HMAC-SHA256 expiring capability share-token
//! signer/verifier, and WebDAV `PROPFIND` XML emitter for AfriHost `SC-8b` `afri-drive`.

#![no_std]
#![forbid(unsafe_code)]

/// Hard HTTP header cap (`8 KiB`).
pub const MAX_HEADER_BYTES: usize = 8192;
/// Hard request-target cap (`414 URI Too Long` above this).
pub const MAX_URI_BYTES: usize = 1024;
/// Hard canonical relative VFS path cap inside `/srv/drive` (`afrifs` `NAME_LEN`).
pub const MAX_DRIVE_PATH: usize = 128;
/// Maximum bucket segment length.
pub const MAX_BUCKET_LEN: usize = 32;
/// Maximum HTTP header lines per request.
pub const MAX_HEADERS: usize = 64;
/// Maximum `Content-Length` accepted for `PUT /drive/...` (`16 MiB`).
pub const MAX_CONTENT_LEN: u64 = 16 * 1024 * 1024;
/// Raw binary share token length: version(1) + rights(1) + expires(8) + hmac(32) = 42 bytes.
pub const SHARE_TOKEN_RAW_LEN: usize = 42;
/// Unpadded base64url share token string length (`ceil(42 * 8 / 6) = 56`).
pub const SHARE_TOKEN_B64_LEN: usize = 56;
/// Maximum token query parameter capture length.
pub const MAX_TOKEN_QUERY: usize = 96;

pub const RIGHT_READ: u8 = 1 << 0;
pub const RIGHT_WRITE: u8 = 1 << 1;
pub const RIGHT_DELETE: u8 = 1 << 2;
pub const RIGHT_LIST: u8 = 1 << 3;
pub const ALL_RIGHTS: u8 = RIGHT_READ | RIGHT_WRITE | RIGHT_DELETE | RIGHT_LIST;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DriveMethod {
    Get,
    Head,
    Put,
    Delete,
    Propfind,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HttpVersion {
    Http10,
    Http11,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DriveTarget {
    pub bucket: [u8; MAX_BUCKET_LEN],
    pub bucket_len: usize,
    pub rel: [u8; MAX_DRIVE_PATH],
    pub rel_len: usize,
    pub is_bucket_root: bool,
}

impl DriveTarget {
    pub fn bucket_bytes(&self) -> &[u8] {
        &self.bucket[..self.bucket_len]
    }

    pub fn rel_bytes(&self) -> &[u8] {
        &self.rel[..self.rel_len]
    }

    /// Relative path inside `ScopeKind::Drive` (`/srv/drive`): `<bucket>` or `<bucket>/<rel>`.
    pub fn scope_rel(&self, out: &mut [u8; MAX_DRIVE_PATH]) -> Option<usize> {
        if self.is_bucket_root {
            if self.bucket_len == 0 || self.bucket_len > MAX_DRIVE_PATH {
                return None;
            }
            out[..self.bucket_len].copy_from_slice(self.bucket_bytes());
            return Some(self.bucket_len);
        }
        let need = self.bucket_len.checked_add(1)?.checked_add(self.rel_len)?;
        if need > MAX_DRIVE_PATH || self.bucket_len == 0 || self.rel_len == 0 {
            return None;
        }
        out[..self.bucket_len].copy_from_slice(self.bucket_bytes());
        out[self.bucket_len] = b'/';
        out[self.bucket_len + 1..need].copy_from_slice(self.rel_bytes());
        Some(need)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DriveRequestMeta {
    pub method: DriveMethod,
    pub version: HttpVersion,
    pub target: DriveTarget,
    pub keep_alive: bool,
    pub header_end: usize,
    pub content_length: u64,
    pub depth: u8,
    pub token: [u8; MAX_TOKEN_QUERY],
    pub token_len: usize,
}

impl DriveRequestMeta {
    pub fn token_bytes(&self) -> Option<&[u8]> {
        if self.token_len == 0 {
            None
        } else {
            Some(&self.token[..self.token_len])
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DriveParseStatus {
    Incomplete,
    Complete(DriveRequestMeta),
    Reject(u16),
}

fn find_header_end(buf: &[u8]) -> Option<usize> {
    let limit = buf.len().min(MAX_HEADER_BYTES);
    let mut i = 0usize;
    while i + 3 < limit {
        if buf[i] == b'\r' && buf[i + 1] == b'\n' && buf[i + 2] == b'\r' && buf[i + 3] == b'\n' {
            return Some(i + 4);
        }
        i += 1;
    }
    None
}

fn find_crlf(line: &[u8]) -> Option<usize> {
    let mut i = 0usize;
    while i + 1 < line.len() {
        if line[i] == b'\r' && line[i + 1] == b'\n' {
            return Some(i);
        }
        if line[i] == b'\r' || line[i] == b'\n' {
            return None;
        }
        i += 1;
    }
    None
}

fn has_bare_cr_or_lf(s: &[u8]) -> bool {
    let mut i = 0usize;
    while i < s.len() {
        if s[i] == b'\n' {
            return true;
        }
        if s[i] == b'\r' {
            if i + 1 >= s.len() || s[i + 1] != b'\n' {
                return true;
            }
            i += 2;
            continue;
        }
        i += 1;
    }
    false
}

fn is_tchar(b: u8) -> bool {
    b.is_ascii_alphanumeric()
        || matches!(
            b,
            b'!' | b'#' | b'$' | b'%' | b'&' | b'\'' | b'*' | b'+' | b'-' | b'.' | b'^' | b'_' | b'`' | b'|' | b'~'
        )
}

fn is_token(s: &[u8]) -> bool {
    !s.is_empty() && s.iter().copied().all(is_tchar)
}

fn is_field_vchar(b: u8) -> bool {
    (0x21..=0x7E).contains(&b) || b == b' ' || b == b'\t'
}

fn eq_ignore_ascii_case(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && a.iter().zip(b.iter()).all(|(x, y)| x.to_ascii_lowercase() == *y)
}

fn trim_ows(mut s: &[u8]) -> &[u8] {
    while let Some(&first) = s.first() {
        if first == b' ' || first == b'\t' {
            s = &s[1..];
        } else {
            break;
        }
    }
    while let Some(&last) = s.last() {
        if last == b' ' || last == b'\t' {
            s = &s[..s.len() - 1];
        } else {
            break;
        }
    }
    s
}

fn contains_token_ci(val: &[u8], needle: &[u8]) -> bool {
    for part in val.split(|&b| b == b',') {
        if eq_ignore_ascii_case(trim_ows(part), needle) {
            return true;
        }
    }
    false
}

fn valid_host_value(v: &[u8]) -> bool {
    !v.is_empty()
        && v.len() <= 255
        && !v.iter().any(|&b| !(0x21..=0x7E).contains(&b) || matches!(b, b'/' | b'\\' | b'@' | b'?' | b'#'))
}

fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

fn is_safe_seg_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-')
}

fn is_safe_bucket_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_' || b == b'-'
}

fn parse_u64_decimal(s: &[u8]) -> Option<u64> {
    if s.is_empty() || s.len() > 20 {
        return None;
    }
    let mut val = 0u64;
    for &b in s {
        if !b.is_ascii_digit() {
            return None;
        }
        val = val.checked_mul(10)?.checked_add((b - b'0') as u64)?;
    }
    Some(val)
}

/// Extract `?token=<val>` from raw query string if present (rejects oversized or control chars).
fn parse_query_token(query: &[u8], out: &mut [u8; MAX_TOKEN_QUERY]) -> Result<usize, u16> {
    if query.is_empty() {
        return Ok(0);
    }
    let mut found_len = 0usize;
    let mut saw_token = false;
    for pair in query.split(|&b| b == b'&') {
        if pair.is_empty() {
            continue;
        }
        if let Some(eq) = pair.iter().position(|&b| b == b'=') {
            let k = &pair[..eq];
            let v = &pair[eq + 1..];
            if k == b"token" {
                if saw_token || v.is_empty() || v.len() > MAX_TOKEN_QUERY {
                    return Err(403);
                }
                if !v.iter().all(|&b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_') {
                    return Err(403);
                }
                out[..v.len()].copy_from_slice(v);
                found_len = v.len();
                saw_token = true;
            }
        }
    }
    Ok(found_len)
}

/// Canonicalize a `/drive/<bucket>[/<rel_path>]` URI target in a single pass.
/// Returns `(DriveTarget, token_buf, token_len)` or an HTTP error code (`400`, `403`, `404`, `414`).
pub fn canonicalize_drive_target(
    target: &[u8],
    allow_trailing_slash: bool,
) -> Result<(DriveTarget, [u8; MAX_TOKEN_QUERY], usize), u16> {
    if target.is_empty() {
        return Err(400);
    }
    if target.len() > MAX_URI_BYTES {
        return Err(414);
    }
    if target[0] != b'/' {
        return Err(400);
    }
    let mut q_idx = target.len();
    for (i, &b) in target.iter().enumerate() {
        if !(0x21..=0x7E).contains(&b) || b == b'#' {
            return Err(400);
        }
        if b == b'?' && q_idx == target.len() {
            q_idx = i;
        }
    }
    let raw_path = &target[..q_idx];
    let query = if q_idx < target.len() { &target[q_idx + 1..] } else { &[][..] };

    let mut token_buf = [0u8; MAX_TOKEN_QUERY];
    let token_len = parse_query_token(query, &mut token_buf)?;

    // Single-pass `%XX` decode BEFORE segment parsing. Never run a second pass.
    let mut dec = [0u8; MAX_URI_BYTES];
    let mut dlen = 0usize;
    let mut p = 0usize;
    while p < raw_path.len() {
        let ch = raw_path[p];
        if ch == b'\\' {
            return Err(400);
        }
        let out = if ch == b'%' {
            if p + 2 >= raw_path.len() {
                return Err(400);
            }
            let hi = hex_val(raw_path[p + 1]).ok_or(400u16)?;
            let lo = hex_val(raw_path[p + 2]).ok_or(400u16)?;
            let byte = (hi << 4) | lo;
            p += 3;
            if byte == 0 || byte == b'/' || byte == b'\\' || byte < 0x20 || byte == 0x7F {
                return Err(400);
            }
            byte
        } else {
            p += 1;
            ch
        };
        if out < 0x20 || out >= 0x7F {
            return Err(400);
        }
        if dlen >= dec.len() {
            return Err(414);
        }
        dec[dlen] = out;
        dlen += 1;
    }

    let mut path = &dec[..dlen];
    if core::str::from_utf8(path).is_err() {
        return Err(400);
    }
    if !path.starts_with(b"/drive/") {
        return Err(404);
    }
    path = &path[b"/drive/".len()..];
    if path.is_empty() {
        return Err(400);
    }
    if path.ends_with(b"/") {
        if allow_trailing_slash && path.len() > 1 {
            path = &path[..path.len() - 1];
        } else {
            return Err(400);
        }
    }

    let mut segs: [&[u8]; 8] = [&[]; 8];
    let mut nseg = 0usize;
    for seg in path.split(|&b| b == b'/') {
        if seg.is_empty() {
            return Err(400);
        }
        if seg == b"." || seg == b".." || seg == b".sync_tmp" || seg == b".tokens.db" || seg.starts_with(b".") {
            return Err(403);
        }
        if nseg >= segs.len() {
            return Err(403);
        }
        if !seg.iter().copied().all(is_safe_seg_byte) {
            return Err(400);
        }
        segs[nseg] = seg;
        nseg += 1;
    }
    if nseg == 0 {
        return Err(400);
    }

    let bucket_seg = segs[0];
    if bucket_seg.len() > MAX_BUCKET_LEN || !bucket_seg.iter().copied().all(is_safe_bucket_byte) {
        return Err(400);
    }
    if path.len() > MAX_DRIVE_PATH {
        return Err(414);
    }

    let mut dt = DriveTarget {
        bucket: [0u8; MAX_BUCKET_LEN],
        bucket_len: bucket_seg.len(),
        rel: [0u8; MAX_DRIVE_PATH],
        rel_len: 0,
        is_bucket_root: nseg == 1,
    };
    dt.bucket[..bucket_seg.len()].copy_from_slice(bucket_seg);
    if nseg > 1 {
        let rel_slice = &path[bucket_seg.len() + 1..];
        if rel_slice.is_empty() || rel_slice.len() > MAX_DRIVE_PATH {
            return Err(414);
        }
        dt.rel[..rel_slice.len()].copy_from_slice(rel_slice);
        dt.rel_len = rel_slice.len();
    }
    Ok((dt, token_buf, token_len))
}

/// Parse an HTTP/1.1 or HTTP/1.0 `/drive/` WebDAV + REST request header block.
pub fn parse_drive_request(buf: &[u8]) -> DriveParseStatus {
    let Some(header_end) = find_header_end(buf) else {
        if buf.len() >= MAX_HEADER_BYTES {
            return DriveParseStatus::Reject(431);
        }
        if find_crlf(buf).is_none() && buf.len() > MAX_URI_BYTES + 32 {
            return DriveParseStatus::Reject(414);
        }
        return DriveParseStatus::Incomplete;
    };

    let head = &buf[..header_end - 4];
    if has_bare_cr_or_lf(head) {
        return DriveParseStatus::Reject(400);
    }
    let Some(first_end) = find_crlf(buf).filter(|&n| n < header_end) else {
        return DriveParseStatus::Reject(400);
    };
    let req_line = &buf[..first_end];
    let mut sp1 = None;
    let mut sp2 = None;
    for (idx, &b) in req_line.iter().enumerate() {
        if b == b' ' {
            if sp1.is_none() {
                sp1 = Some(idx);
            } else if sp2.is_none() {
                sp2 = Some(idx);
            } else {
                return DriveParseStatus::Reject(400);
            }
        } else if b < 0x20 || b >= 0x7F {
            return DriveParseStatus::Reject(400);
        }
    }
    let (Some(s1), Some(s2)) = (sp1, sp2) else {
        return DriveParseStatus::Reject(400);
    };
    let method_b = &req_line[..s1];
    let target_b = &req_line[s1 + 1..s2];
    let ver_b = &req_line[s2 + 1..];
    if !is_token(method_b) {
        return DriveParseStatus::Reject(400);
    }
    let method = match method_b {
        b"GET" => DriveMethod::Get,
        b"HEAD" => DriveMethod::Head,
        b"PUT" => DriveMethod::Put,
        b"DELETE" => DriveMethod::Delete,
        b"PROPFIND" => DriveMethod::Propfind,
        _ => return DriveParseStatus::Reject(405),
    };
    let version = match ver_b {
        b"HTTP/1.1" => HttpVersion::Http11,
        b"HTTP/1.0" => HttpVersion::Http10,
        _ => {
            if ver_b.starts_with(b"HTTP/") {
                return DriveParseStatus::Reject(505);
            }
            return DriveParseStatus::Reject(400);
        }
    };

    let allow_slash = matches!(method, DriveMethod::Propfind);
    let (target, token, token_len) = match canonicalize_drive_target(target_b, allow_slash) {
        Ok(v) => v,
        Err(c) => return DriveParseStatus::Reject(c),
    };
    if target.is_bucket_root && !matches!(method, DriveMethod::Propfind) {
        return DriveParseStatus::Reject(400);
    }

    let mut pos = first_end + 2;
    let mut hdr_count = 0usize;
    let mut saw_host = false;
    let mut saw_te = false;
    let mut saw_cl = false;
    let mut content_length = 0u64;
    let mut too_large = false;
    let mut bad_cl = false;
    let mut depth = 1u8;
    let mut bad_depth = false;
    let mut conn_close = matches!(version, HttpVersion::Http10);
    let mut conn_keep = false;

    while pos <= header_end - 4 {
        let rest = &buf[pos..header_end - 2];
        let Some(line_end) = find_crlf(rest) else {
            return DriveParseStatus::Reject(400);
        };
        if line_end == 0 {
            break;
        }
        hdr_count += 1;
        if hdr_count > MAX_HEADERS {
            return DriveParseStatus::Reject(431);
        }
        let line = &rest[..line_end];
        if line[0] == b' ' || line[0] == b'\t' {
            return DriveParseStatus::Reject(400);
        }
        let Some(colon) = line.iter().position(|&b| b == b':') else {
            return DriveParseStatus::Reject(400);
        };
        let name = &line[..colon];
        let val = trim_ows(&line[colon + 1..]);
        if !is_token(name) || !val.iter().copied().all(is_field_vchar) {
            return DriveParseStatus::Reject(400);
        }
        if eq_ignore_ascii_case(name, b"host") {
            if saw_host || !valid_host_value(val) {
                return DriveParseStatus::Reject(400);
            }
            saw_host = true;
        } else if eq_ignore_ascii_case(name, b"transfer-encoding") {
            saw_te = true;
        } else if eq_ignore_ascii_case(name, b"content-length") {
            if saw_cl {
                bad_cl = true;
            }
            match parse_u64_decimal(val) {
                Some(n) if n <= MAX_CONTENT_LEN => content_length = n,
                Some(_) => too_large = true,
                None => bad_cl = true,
            }
            saw_cl = true;
        } else if eq_ignore_ascii_case(name, b"depth") {
            if val == b"0" {
                depth = 0;
            } else if val == b"1" {
                depth = 1;
            } else {
                bad_depth = true;
            }
        } else if eq_ignore_ascii_case(name, b"connection") {
            if contains_token_ci(val, b"close") {
                conn_close = true;
                conn_keep = false;
            } else if contains_token_ci(val, b"keep-alive") && matches!(version, HttpVersion::Http10) {
                conn_keep = true;
                conn_close = false;
            }
        }
        pos += line_end + 2;
    }

    if saw_te && saw_cl {
        return DriveParseStatus::Reject(400);
    }
    if saw_te {
        return DriveParseStatus::Reject(501);
    }
    if bad_cl {
        return DriveParseStatus::Reject(400);
    }
    if too_large {
        return DriveParseStatus::Reject(413);
    }
    if !matches!(method, DriveMethod::Put | DriveMethod::Propfind) && content_length != 0 {
        return DriveParseStatus::Reject(400);
    }
    if matches!(method, DriveMethod::Propfind) && bad_depth {
        return DriveParseStatus::Reject(403);
    }
    if matches!(version, HttpVersion::Http11) && !saw_host {
        return DriveParseStatus::Reject(400);
    }

    DriveParseStatus::Complete(DriveRequestMeta {
        method,
        version,
        target,
        keep_alive: !conn_close || conn_keep,
        header_end,
        content_length,
        depth,
        token,
        token_len,
    })
}

// ---------------------------------------------------------------------------
// Pure safe SHA-256 + HMAC-SHA256 + constant-time expiring capability tokens
// ---------------------------------------------------------------------------

const H0: [u32; 8] = [
    0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab, 0x5be0cd19,
];

#[rustfmt::skip]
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

fn sha256_compress(h: &mut [u32; 8], block: &[u8; 64]) {
    let mut w = [0u32; 64];
    for t in 0..16 {
        w[t] = u32::from_be_bytes([block[t * 4], block[t * 4 + 1], block[t * 4 + 2], block[t * 4 + 3]]);
    }
    for t in 16..64 {
        let s0 = w[t - 15].rotate_right(7) ^ w[t - 15].rotate_right(18) ^ (w[t - 15] >> 3);
        let s1 = w[t - 2].rotate_right(17) ^ w[t - 2].rotate_right(19) ^ (w[t - 2] >> 10);
        w[t] = w[t - 16].wrapping_add(s0).wrapping_add(w[t - 7]).wrapping_add(s1);
    }
    let (mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut hh) =
        (h[0], h[1], h[2], h[3], h[4], h[5], h[6], h[7]);
    for t in 0..64 {
        let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
        let ch = (e & f) ^ ((!e) & g);
        let t1 = hh.wrapping_add(s1).wrapping_add(ch).wrapping_add(K[t]).wrapping_add(w[t]);
        let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
        let maj = (a & b) ^ (a & c) ^ (b & c);
        let t2 = s0.wrapping_add(maj);
        hh = g;
        g = f;
        f = e;
        e = d.wrapping_add(t1);
        d = c;
        c = b;
        b = a;
        a = t1.wrapping_add(t2);
    }
    h[0] = h[0].wrapping_add(a);
    h[1] = h[1].wrapping_add(b);
    h[2] = h[2].wrapping_add(c);
    h[3] = h[3].wrapping_add(d);
    h[4] = h[4].wrapping_add(e);
    h[5] = h[5].wrapping_add(f);
    h[6] = h[6].wrapping_add(g);
    h[7] = h[7].wrapping_add(hh);
}

struct Sha256State {
    h: [u32; 8],
    buf: [u8; 64],
    fill: usize,
    total: u64,
}

impl Sha256State {
    const fn new() -> Self {
        Self { h: H0, buf: [0u8; 64], fill: 0, total: 0 }
    }

    fn update(&mut self, mut data: &[u8]) {
        self.total = self.total.wrapping_add(data.len() as u64);
        if self.fill > 0 {
            let take = (64 - self.fill).min(data.len());
            self.buf[self.fill..self.fill + take].copy_from_slice(&data[..take]);
            self.fill += take;
            data = &data[take..];
            if self.fill < 64 {
                return;
            }
            let blk = self.buf;
            sha256_compress(&mut self.h, &blk);
            self.fill = 0;
        }
        while data.len() >= 64 {
            let mut blk = [0u8; 64];
            blk.copy_from_slice(&data[..64]);
            sha256_compress(&mut self.h, &blk);
            data = &data[64..];
        }
        self.buf[..data.len()].copy_from_slice(data);
        self.fill = data.len();
    }

    fn finish(mut self) -> [u8; 32] {
        let bitlen = self.total.wrapping_mul(8);
        let rem = self.fill;
        let mut block = [0u8; 64];
        block[..rem].copy_from_slice(&self.buf[..rem]);
        block[rem] = 0x80;
        if rem >= 56 {
            sha256_compress(&mut self.h, &block);
            block = [0u8; 64];
        }
        block[56..64].copy_from_slice(&bitlen.to_be_bytes());
        sha256_compress(&mut self.h, &block);
        let mut out = [0u8; 32];
        for (i, &w) in self.h.iter().enumerate() {
            out[i * 4..i * 4 + 4].copy_from_slice(&w.to_be_bytes());
        }
        self.h.fill(0);
        self.buf.fill(0);
        out
    }
}

/// Pure safe SHA-256 digest.
pub fn sha256(data: &[u8]) -> [u8; 32] {
    let mut s = Sha256State::new();
    s.update(data);
    s.finish()
}

/// Pure safe HMAC-SHA256 over `parts` using 32-byte key.
pub fn hmac_sha256_parts(key: &[u8; 32], parts: &[&[u8]]) -> [u8; 32] {
    let mut ipad = [0x36u8; 64];
    let mut opad = [0x5cu8; 64];
    for i in 0..32 {
        ipad[i] ^= key[i];
        opad[i] ^= key[i];
    }
    let mut inner = Sha256State::new();
    inner.update(&ipad);
    for p in parts {
        inner.update(p);
    }
    let ih = inner.finish();
    let mut outer = Sha256State::new();
    outer.update(&opad);
    outer.update(&ih);
    let mac = outer.finish();
    ipad.fill(0);
    opad.fill(0);
    mac
}

/// Constant-time 32-byte equality check.
pub fn ct_eq_32(a: &[u8; 32], b: &[u8; 32]) -> bool {
    let mut diff = 0u8;
    for i in 0..32 {
        diff |= a[i] ^ b[i];
    }
    diff == 0
}

const B64URL: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";

fn b64url_val(b: u8) -> Option<u8> {
    match b {
        b'A'..=b'Z' => Some(b - b'A'),
        b'a'..=b'z' => Some(b - b'a' + 26),
        b'0'..=b'9' => Some(b - b'0' + 52),
        b'-' => Some(62),
        b'_' => Some(63),
        _ => None,
    }
}

pub fn base64url_encode(src: &[u8], out: &mut [u8]) -> Option<usize> {
    let mut pos = 0usize;
    let mut i = 0usize;
    while i + 3 <= src.len() {
        if pos + 4 > out.len() {
            return None;
        }
        let n = ((src[i] as u32) << 16) | ((src[i + 1] as u32) << 8) | (src[i + 2] as u32);
        out[pos] = B64URL[((n >> 18) & 63) as usize];
        out[pos + 1] = B64URL[((n >> 12) & 63) as usize];
        out[pos + 2] = B64URL[((n >> 6) & 63) as usize];
        out[pos + 3] = B64URL[(n & 63) as usize];
        pos += 4;
        i += 3;
    }
    let rem = src.len() - i;
    if rem == 1 {
        if pos + 2 > out.len() {
            return None;
        }
        let n = (src[i] as u32) << 4;
        out[pos] = B64URL[((n >> 6) & 63) as usize];
        out[pos + 1] = B64URL[(n & 63) as usize];
        pos += 2;
    } else if rem == 2 {
        if pos + 3 > out.len() {
            return None;
        }
        let n = ((src[i] as u32) << 10) | ((src[i + 1] as u32) << 2);
        out[pos] = B64URL[((n >> 12) & 63) as usize];
        out[pos + 1] = B64URL[((n >> 6) & 63) as usize];
        out[pos + 2] = B64URL[(n & 63) as usize];
        pos += 3;
    }
    Some(pos)
}

pub fn base64url_decode(src: &[u8], out: &mut [u8]) -> Option<usize> {
    if src.len() % 4 == 1 {
        return None;
    }
    let mut pos = 0usize;
    let mut i = 0usize;
    while i + 4 <= src.len() {
        if pos + 3 > out.len() {
            return None;
        }
        let v0 = b64url_val(src[i])? as u32;
        let v1 = b64url_val(src[i + 1])? as u32;
        let v2 = b64url_val(src[i + 2])? as u32;
        let v3 = b64url_val(src[i + 3])? as u32;
        let n = (v0 << 18) | (v1 << 12) | (v2 << 6) | v3;
        out[pos] = ((n >> 16) & 0xFF) as u8;
        out[pos + 1] = ((n >> 8) & 0xFF) as u8;
        out[pos + 2] = (n & 0xFF) as u8;
        pos += 3;
        i += 4;
    }
    let rem = src.len() - i;
    if rem == 2 {
        if pos + 1 > out.len() {
            return None;
        }
        let v0 = b64url_val(src[i])? as u32;
        let v1 = b64url_val(src[i + 1])? as u32;
        if (v1 & 0x0F) != 0 {
            return None;
        }
        out[pos] = ((v0 << 2) | (v1 >> 4)) as u8;
        pos += 1;
    } else if rem == 3 {
        if pos + 2 > out.len() {
            return None;
        }
        let v0 = b64url_val(src[i])? as u32;
        let v1 = b64url_val(src[i + 1])? as u32;
        let v2 = b64url_val(src[i + 2])? as u32;
        if (v2 & 0x03) != 0 {
            return None;
        }
        let n = (v0 << 10) | (v1 << 4) | (v2 >> 2);
        out[pos] = ((n >> 8) & 0xFF) as u8;
        out[pos + 1] = (n & 0xFF) as u8;
        pos += 2;
    }
    Some(pos)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ShareErr {
    ClockUnset,
    BadKey,
    Malformed,
    Expired,
    InsufficientRights,
    BadSignature,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ShareClaims {
    pub rights_mask: u8,
    pub expires_unix: u64,
}

fn compute_token_mac(
    secret: &[u8; 32],
    bucket: &[u8],
    rel_path: &[u8],
    rights_mask: u8,
    expires_unix: u64,
) -> [u8; 32] {
    let exp_le = expires_unix.to_le_bytes();
    let rm = [rights_mask];
    let bl = [bucket.len() as u8];
    let rl = [rel_path.len() as u8];
    hmac_sha256_parts(
        secret,
        &[b"AFRIDRIVE-TOK-V1\0", &exp_le, &rm, &bl, bucket, &rl, rel_path],
    )
}

/// Sign an expiring capability share token bound to `(bucket, rel_path, rights_mask, expires_unix)`.
pub fn sign_share_token(
    secret: &[u8; 32],
    bucket: &[u8],
    rel_path: &[u8],
    rights_mask: u8,
    expires_unix: u64,
    out: &mut [u8],
) -> Option<usize> {
    if secret.iter().all(|&b| b == 0)
        || bucket.is_empty()
        || bucket.len() > MAX_BUCKET_LEN
        || rel_path.len() > MAX_DRIVE_PATH
        || rights_mask == 0
        || (rights_mask & !ALL_RIGHTS) != 0
        || expires_unix == 0
    {
        return None;
    }
    let mac = compute_token_mac(secret, bucket, rel_path, rights_mask, expires_unix);
    let mut raw = [0u8; SHARE_TOKEN_RAW_LEN];
    raw[0] = 1;
    raw[1] = rights_mask;
    raw[2..10].copy_from_slice(&expires_unix.to_le_bytes());
    raw[10..42].copy_from_slice(&mac);
    base64url_encode(&raw, out)
}

/// Verify an expiring capability share token in constant time, failing closed when `now_unix == 0`.
pub fn verify_share_token(
    secret: &[u8; 32],
    token_b64: &[u8],
    bucket: &[u8],
    rel_path: &[u8],
    required_right: u8,
    now_unix: u64,
) -> Result<ShareClaims, ShareErr> {
    if now_unix == 0 {
        return Err(ShareErr::ClockUnset);
    }
    if secret.iter().all(|&b| b == 0) {
        return Err(ShareErr::BadKey);
    }
    if token_b64.len() != SHARE_TOKEN_B64_LEN
        || bucket.is_empty()
        || bucket.len() > MAX_BUCKET_LEN
        || rel_path.len() > MAX_DRIVE_PATH
        || required_right == 0
        || (required_right & !ALL_RIGHTS) != 0
    {
        return Err(ShareErr::Malformed);
    }
    let mut raw = [0u8; SHARE_TOKEN_RAW_LEN];
    let n = base64url_decode(token_b64, &mut raw).ok_or(ShareErr::Malformed)?;
    if n != SHARE_TOKEN_RAW_LEN || raw[0] != 1 {
        return Err(ShareErr::Malformed);
    }
    let rights_mask = raw[1];
    if rights_mask == 0 || (rights_mask & !ALL_RIGHTS) != 0 {
        return Err(ShareErr::Malformed);
    }
    let expires_unix = u64::from_le_bytes([
        raw[2], raw[3], raw[4], raw[5], raw[6], raw[7], raw[8], raw[9],
    ]);
    let mut got_mac = [0u8; 32];
    got_mac.copy_from_slice(&raw[10..42]);
    let want_mac = compute_token_mac(secret, bucket, rel_path, rights_mask, expires_unix);
    if !ct_eq_32(&got_mac, &want_mac) {
        return Err(ShareErr::BadSignature);
    }
    if expires_unix <= now_unix {
        return Err(ShareErr::Expired);
    }
    if (rights_mask & required_right) != required_right {
        return Err(ShareErr::InsufficientRights);
    }
    Ok(ShareClaims { rights_mask, expires_unix })
}

// ---------------------------------------------------------------------------
// Response header & WebDAV PROPFIND XML formatting
// ---------------------------------------------------------------------------

pub fn reason_phrase(status: u16) -> &'static str {
    match status {
        200 => "OK",
        201 => "Created",
        204 => "No Content",
        207 => "Multi-Status",
        400 => "Bad Request",
        403 => "Forbidden",
        404 => "Not Found",
        405 => "Method Not Allowed",
        408 => "Request Timeout",
        413 => "Payload Too Large",
        414 => "URI Too Long",
        431 => "Request Header Fields Too Large",
        500 => "Internal Server Error",
        501 => "Not Implemented",
        503 => "Service Unavailable",
        505 => "HTTP Version Not Supported",
        507 => "Insufficient Storage",
        _ => "Error",
    }
}

fn push_bytes(out: &mut [u8], pos: &mut usize, src: &[u8]) -> Option<()> {
    let end = pos.checked_add(src.len())?;
    if end > out.len() {
        return None;
    }
    out[*pos..end].copy_from_slice(src);
    *pos = end;
    Some(())
}

fn push_u64(out: &mut [u8], pos: &mut usize, mut n: u64) -> Option<()> {
    let mut tmp = [0u8; 20];
    let mut k = 0usize;
    if n == 0 {
        tmp[0] = b'0';
        k = 1;
    } else {
        while n > 0 {
            tmp[k] = b'0' + (n % 10) as u8;
            n /= 10;
            k += 1;
        }
    }
    while k > 0 {
        k -= 1;
        push_bytes(out, pos, &[tmp[k]])?;
    }
    Some(())
}

pub fn format_drive_headers(
    out: &mut [u8],
    status: u16,
    content_type: &str,
    content_len: u64,
    keep_alive: bool,
) -> Option<usize> {
    let mut pos = 0usize;
    push_bytes(out, &mut pos, b"HTTP/1.1 ")?;
    push_u64(out, &mut pos, status as u64)?;
    push_bytes(out, &mut pos, b" ")?;
    push_bytes(out, &mut pos, reason_phrase(status).as_bytes())?;
    push_bytes(out, &mut pos, b"\r\nContent-Type: ")?;
    push_bytes(out, &mut pos, content_type.as_bytes())?;
    push_bytes(out, &mut pos, b"\r\nContent-Length: ")?;
    push_u64(out, &mut pos, content_len)?;
    push_bytes(
        out,
        &mut pos,
        b"\r\nX-Content-Type-Options: nosniff\r\nX-Frame-Options: DENY\r\nCache-Control: no-store\r\nConnection: ",
    )?;
    if keep_alive {
        push_bytes(out, &mut pos, b"keep-alive\r\n\r\n")?;
    } else {
        push_bytes(out, &mut pos, b"close\r\n\r\n")?;
    }
    Some(pos)
}

pub fn format_drive_error(out: &mut [u8], status: u16, keep_alive: bool) -> Option<usize> {
    let body = reason_phrase(status).as_bytes();
    let mut pos = format_drive_headers(
        out,
        status,
        "text/plain; charset=utf-8",
        body.len() as u64,
        keep_alive,
    )?;
    push_bytes(out, &mut pos, body)?;
    Some(pos)
}

fn push_xml_escaped(out: &mut [u8], pos: &mut usize, src: &[u8]) -> Option<()> {
    for &b in src {
        match b {
            b'&' => push_bytes(out, pos, b"&amp;")?,
            b'<' => push_bytes(out, pos, b"&lt;")?,
            b'>' => push_bytes(out, pos, b"&gt;")?,
            b'"' => push_bytes(out, pos, b"&quot;")?,
            b'\'' => push_bytes(out, pos, b"&apos;")?,
            0x20..=0x7E => push_bytes(out, pos, &[b])?,
            _ => push_bytes(out, pos, b"?")?,
        }
    }
    Some(())
}

/// Format a WebDAV RFC 4918 `207 Multi-Status` XML body from kernel `vfs_list` lines
/// (`F\t<name>\t<size>\n` or `D\t<name>\t0\n`).
pub fn format_propfind_xml(
    target: &DriveTarget,
    listing: &[u8],
    out: &mut [u8],
) -> Option<usize> {
    let mut pos = 0usize;
    push_bytes(
        out,
        &mut pos,
        b"<?xml version=\"1.0\" encoding=\"utf-8\"?>\n<D:multistatus xmlns:D=\"DAV:\">\n",
    )?;
    // Self collection entry.
    push_bytes(out, &mut pos, b"<D:response><D:href>/drive/")?;
    push_xml_escaped(out, &mut pos, target.bucket_bytes())?;
    if !target.is_bucket_root {
        push_bytes(out, &mut pos, b"/")?;
        push_xml_escaped(out, &mut pos, target.rel_bytes())?;
    }
    push_bytes(
        out,
        &mut pos,
        b"/</D:href><D:propstat><D:prop><D:resourcetype><D:collection/></D:resourcetype></D:prop><D:status>HTTP/1.1 200 OK</D:status></D:propstat></D:response>\n",
    )?;

    for line in listing.split(|&b| b == b'\n') {
        if line.is_empty() {
            continue;
        }
        let mut fields = line.split(|&b| b == b'\t');
        let Some(kind) = fields.next() else { continue };
        let Some(name) = fields.next() else { continue };
        let Some(size_s) = fields.next() else { continue };
        if name.is_empty() || name == b".sync_tmp" || name == b".tokens.db" || name.starts_with(b".") {
            continue;
        }
        let is_dir = kind == b"D";
        let size = parse_u64_decimal(size_s).unwrap_or(0);
        push_bytes(out, &mut pos, b"<D:response><D:href>/drive/")?;
        push_xml_escaped(out, &mut pos, target.bucket_bytes())?;
        if !target.is_bucket_root {
            push_bytes(out, &mut pos, b"/")?;
            push_xml_escaped(out, &mut pos, target.rel_bytes())?;
        }
        push_bytes(out, &mut pos, b"/")?;
        push_xml_escaped(out, &mut pos, name)?;
        if is_dir {
            push_bytes(
                out,
                &mut pos,
                b"/</D:href><D:propstat><D:prop><D:resourcetype><D:collection/></D:resourcetype></D:prop><D:status>HTTP/1.1 200 OK</D:status></D:propstat></D:response>\n",
            )?;
        } else {
            push_bytes(
                out,
                &mut pos,
                b"</D:href><D:propstat><D:prop><D:resourcetype/><D:getcontentlength>",
            )?;
            push_u64(out, &mut pos, size)?;
            push_bytes(
                out,
                &mut pos,
                b"</D:getcontentlength></D:prop><D:status>HTTP/1.1 200 OK</D:status></D:propstat></D:response>\n",
            )?;
        }
    }
    push_bytes(out, &mut pos, b"</D:multistatus>\n")?;
    Some(pos)
}
