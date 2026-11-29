//! Strict, allocation-free, `#![forbid(unsafe_code)]` HTTP/1.1 parser, single-pass path
//! canonicalizer, ACME `HTTP-01` token validator, and security header emitter for AfriHost.

#![no_std]
#![forbid(unsafe_code)]

/// Hard header cap: `8 KiB`. Exceeding this yields `431 Request Header Fields Too Large`.
pub const MAX_HEADER_BYTES: usize = 8192;
/// Hard request-target cap inside the request line (`414 URI Too Long` above this).
pub const MAX_URI_BYTES: usize = 1024;
/// Hard canonical relative VFS path cap matching `afrifs` `NAME_LEN` (`128`).
pub const MAX_CANON_PATH: usize = 128;
/// Maximum HTTP header lines accepted per request (`431` above this).
pub const MAX_HEADERS: usize = 64;
/// Minimum and maximum length of an ACME HTTP-01 challenge token (`^[A-Za-z0-9_-]{16,128}$`).
pub const ACME_TOKEN_MIN: usize = 16;
pub const ACME_TOKEN_MAX: usize = 128;
/// AfriGate `/app/<cell>` limits (Wave 14C L2c).
pub const MAX_APP_CELL: usize = 32;
pub const MAX_APP_PATH_INFO: usize = 128;
pub const MAX_APP_QUERY: usize = 256;
pub const MAX_APP_BODY: usize = 4096;
pub const MAX_CGI_REQ: usize = 8192;
pub const MAX_CGI_RESP: usize = 16384;
pub const MAX_CGI_ENV: usize = 2048;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Method {
    Get,
    Head,
    Post,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Version {
    Http10,
    Http11,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RouteKind {
    Static,
    AcmeChallenge,
    AppCell {
        cell: [u8; MAX_APP_CELL],
        cell_len: u8,
        path_info: [u8; MAX_APP_PATH_INFO],
        path_info_len: u8,
        query: [u8; MAX_APP_QUERY],
        query_len: u16,
    },
}

/// Canonicalized, confined request path (up to 128 bytes, valid UTF-8, zero traversal).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CanonPath {
    pub kind: RouteKind,
    pub bytes: [u8; MAX_CANON_PATH],
    pub len: usize,
}

impl CanonPath {
    pub fn as_str(&self) -> &str {
        core::str::from_utf8(&self.bytes[..self.len]).unwrap_or("")
    }

    pub fn as_bytes(&self) -> &[u8] {
        &self.bytes[..self.len]
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RequestMeta {
    pub method: Method,
    pub version: Version,
    pub path: CanonPath,
    pub keep_alive: bool,
    pub header_end: usize,
    pub content_length: usize,
    pub content_type: [u8; 128],
    pub content_type_len: u8,
}

pub fn is_valid_cell_name(cell: &[u8]) -> bool {
    (1..=MAX_APP_CELL).contains(&cell.len())
        && cell
            .iter()
            .all(|&b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_' || b == b'-')
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ParseStatus {
    /// Need more header bytes before `\r\n\r\n` arrives.
    Incomplete,
    /// Valid `GET` or `HEAD` request parsed cleanly; `header_end` marks start of any pipelined data.
    Complete(RequestMeta),
    /// Malformed, disallowed, smuggled, or oversized request mapped to an HTTP status code.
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

fn contains_token_ci(val: &[u8], needle: &[u8]) -> bool {
    for part in val.split(|&b| b == b',') {
        let trimmed = trim_ows(part);
        if eq_ignore_ascii_case(trimmed, needle) {
            return true;
        }
    }
    false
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

fn valid_host_value(v: &[u8]) -> bool {
    if v.is_empty() || v.len() > 255 {
        return false;
    }
    if v.iter().any(|&b| !(0x21..=0x7E).contains(&b) || matches!(b, b'/' | b'\\' | b'@' | b'?' | b'#')) {
        return false;
    }
    true
}

fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

fn is_safe_segment_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-')
}

pub fn is_valid_acme_token(tok: &[u8]) -> bool {
    (ACME_TOKEN_MIN..=ACME_TOKEN_MAX).contains(&tok.len())
        && tok.iter().all(|&b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

/// Decode `%XX` in a single pass and validate path segments, dotfile confinement,
/// and exact ACME HTTP-01 challenge routing (`/.well-known/acme-challenge/<token>`).
pub fn canonicalize_target(target: &[u8]) -> Result<CanonPath, u16> {
    if target.is_empty() {
        return Err(400);
    }
    if target.len() > MAX_URI_BYTES {
        return Err(414);
    }
    if target[0] != b'/' {
        return Err(400);
    }

    // Split optional `?query` and reject `#` fragments or whitespace/control bytes in raw target.
    let mut raw_end = target.len();
    let mut i = 0usize;
    while i < target.len() {
        let b = target[i];
        if !(0x21..=0x7E).contains(&b) || b == b'#' {
            return Err(400);
        }
        if b == b'?' && raw_end == target.len() {
            raw_end = i;
        }
        i += 1;
    }
    let raw_path = &target[..raw_end];
    let raw_query = if raw_end < target.len() {
        &target[raw_end + 1..]
    } else {
        &[]
    };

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
            // Forbid encoded NUL, '/', '\', and control characters immediately.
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

    let dec_slice = &dec[..dlen];
    if core::str::from_utf8(dec_slice).is_err() {
        return Err(400);
    }

    // Root maps to `index.html`.
    if dec_slice == b"/" {
        let mut out = CanonPath {
            kind: RouteKind::Static,
            bytes: [0u8; MAX_CANON_PATH],
            len: 10,
        };
        out.bytes[..10].copy_from_slice(b"index.html");
        return Ok(out);
    }

    // Strip leading `/`. Empty trailing segment after `/` is rejected (`400`) except root above.
    let rel = &dec_slice[1..];
    let mut segs: [&[u8]; 8] = [&[]; 8];
    let mut nseg = 0usize;
    for seg in rel.split(|&b| b == b'/') {
        if seg.is_empty() {
            return Err(400);
        }
        if seg == b"." || seg == b".." {
            return Err(403);
        }
        if nseg >= segs.len() {
            return Err(403);
        }
        if !seg.iter().copied().all(is_safe_segment_byte) {
            return Err(400);
        }
        segs[nseg] = seg;
        nseg += 1;
    }

    // Check exact ACME HTTP-01 route: `/.well-known/acme-challenge/<token>`.
    if segs[0] == b".well-known" {
        if nseg == 3 && segs[1] == b"acme-challenge" && is_valid_acme_token(segs[2]) {
            let tok = segs[2];
            let mut out = CanonPath {
                kind: RouteKind::AcmeChallenge,
                bytes: [0u8; MAX_CANON_PATH],
                len: tok.len(),
            };
            out.bytes[..tok.len()].copy_from_slice(tok);
            return Ok(out);
        }
        return Err(403);
    }

    // Reject all other dotfiles (including `.env`, `.git`, `.tmp.*`, hidden segments).
    for seg in &segs[..nseg] {
        if seg.starts_with(b".") {
            return Err(403);
        }
    }

    // Check AfriGate dynamic cell route: `/app/<cell>[/<path_info>][?<query>]`.
    if segs[0] == b"app" {
        if nseg < 2 {
            return Err(404);
        }
        let cell_s = segs[1];
        if !is_valid_cell_name(cell_s) {
            return Err(400);
        }
        if raw_query.len() > MAX_APP_QUERY {
            return Err(414);
        }
        if raw_query
            .iter()
            .any(|&b| !(0x21..=0x7E).contains(&b) || b == b'\\')
        {
            return Err(400);
        }
        let mut cell = [0u8; MAX_APP_CELL];
        cell[..cell_s.len()].copy_from_slice(cell_s);
        let mut path_info = [0u8; MAX_APP_PATH_INFO];
        let mut pi_len = 0usize;
        for seg in &segs[2..nseg] {
            if pi_len + 1 + seg.len() > MAX_APP_PATH_INFO {
                return Err(414);
            }
            path_info[pi_len] = b'/';
            pi_len += 1;
            path_info[pi_len..pi_len + seg.len()].copy_from_slice(seg);
            pi_len += seg.len();
        }
        let mut query = [0u8; MAX_APP_QUERY];
        query[..raw_query.len()].copy_from_slice(raw_query);

        let mut out = CanonPath {
            kind: RouteKind::AppCell {
                cell,
                cell_len: cell_s.len() as u8,
                path_info,
                path_info_len: pi_len as u8,
                query,
                query_len: raw_query.len() as u16,
            },
            bytes: [0u8; MAX_CANON_PATH],
            len: cell_s.len(),
        };
        out.bytes[..cell_s.len()].copy_from_slice(cell_s);
        return Ok(out);
    }

    if rel.len() > MAX_CANON_PATH {
        return Err(414);
    }
    let mut out = CanonPath {
        kind: RouteKind::Static,
        bytes: [0u8; MAX_CANON_PATH],
        len: rel.len(),
    };
    out.bytes[..rel.len()].copy_from_slice(rel);
    Ok(out)
}

/// Parse an HTTP/1.1 or HTTP/1.0 request header block from `buf`.
pub fn parse_request(buf: &[u8]) -> ParseStatus {
    let Some(header_end) = find_header_end(buf) else {
        if buf.len() >= MAX_HEADER_BYTES {
            return ParseStatus::Reject(431);
        }
        // Reject runaway first line early (`> MAX_URI_BYTES + 32` without CRLF).
        if let Some(first_crlf) = find_crlf(buf) {
            let _ = first_crlf;
        } else if buf.len() > MAX_URI_BYTES + 32 {
            return ParseStatus::Reject(414);
        }
        return ParseStatus::Incomplete;
    };

    let head = &buf[..header_end - 4];
    if has_bare_cr_or_lf(head) {
        return ParseStatus::Reject(400);
    }

    let first_end = match find_crlf(buf) {
        Some(n) if n < header_end => n,
        _ => return ParseStatus::Reject(400),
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
                return ParseStatus::Reject(400);
            }
        } else if b < 0x20 || b >= 0x7F {
            return ParseStatus::Reject(400);
        }
    }
    let (Some(s1), Some(s2)) = (sp1, sp2) else {
        return ParseStatus::Reject(400);
    };
    let method_b = &req_line[..s1];
    let target_b = &req_line[s1 + 1..s2];
    let ver_b = &req_line[s2 + 1..];

    if !is_token(method_b) {
        return ParseStatus::Reject(400);
    }
    let method = match method_b {
        b"GET" => Method::Get,
        b"HEAD" => Method::Head,
        b"POST" => Method::Post,
        _ => return ParseStatus::Reject(405),
    };

    let version = match ver_b {
        b"HTTP/1.1" => Version::Http11,
        b"HTTP/1.0" => Version::Http10,
        _ => {
            if ver_b.starts_with(b"HTTP/") {
                return ParseStatus::Reject(505);
            }
            return ParseStatus::Reject(400);
        }
    };

    let path = match canonicalize_target(target_b) {
        Ok(p) => p,
        Err(code) => return ParseStatus::Reject(code),
    };
    if matches!(method, Method::Post) && !matches!(path.kind, RouteKind::AppCell { .. }) {
        return ParseStatus::Reject(405);
    }

    let mut pos = first_end + 2;
    let mut hdr_count = 0usize;
    let mut saw_host = false;
    let mut saw_te = false;
    let mut saw_cl = false;
    let mut bad_cl = false;
    let mut cl_val = 0u64;
    let mut content_type = [0u8; 128];
    let mut content_type_len = 0u8;
    let mut conn_close = matches!(version, Version::Http10);
    let mut conn_keep = false;

    while pos <= header_end - 4 {
        let rest = &buf[pos..header_end - 2];
        let line_end = match find_crlf(rest) {
            Some(n) => n,
            None => return ParseStatus::Reject(400),
        };
        if line_end == 0 {
            break;
        }
        hdr_count += 1;
        if hdr_count > MAX_HEADERS {
            return ParseStatus::Reject(431);
        }
        let line = &rest[..line_end];
        if line[0] == b' ' || line[0] == b'\t' {
            return ParseStatus::Reject(400);
        }
        let Some(colon) = line.iter().position(|&b| b == b':') else {
            return ParseStatus::Reject(400);
        };
        let name = &line[..colon];
        let val = trim_ows(&line[colon + 1..]);
        if !is_token(name) || !val.iter().copied().all(is_field_vchar) {
            return ParseStatus::Reject(400);
        }

        if eq_ignore_ascii_case(name, b"host") {
            if saw_host || !valid_host_value(val) {
                return ParseStatus::Reject(400);
            }
            saw_host = true;
        } else if eq_ignore_ascii_case(name, b"transfer-encoding") {
            saw_te = true;
        } else if eq_ignore_ascii_case(name, b"content-length") {
            if saw_cl || val.is_empty() || !val.iter().all(|b| b.is_ascii_digit()) {
                bad_cl = true;
            } else {
                let mut v = 0u64;
                for &b in val {
                    match v.checked_mul(10).and_then(|x| x.checked_add((b - b'0') as u64)) {
                        Some(nv) => v = nv,
                        None => {
                            bad_cl = true;
                            break;
                        }
                    }
                }
                cl_val = v;
            }
            saw_cl = true;
        } else if eq_ignore_ascii_case(name, b"content-type") {
            if content_type_len == 0 && !val.is_empty() && val.len() <= content_type.len() {
                content_type[..val.len()].copy_from_slice(val);
                content_type_len = val.len() as u8;
            }
        } else if eq_ignore_ascii_case(name, b"connection") {
            if contains_token_ci(val, b"close") {
                conn_close = true;
                conn_keep = false;
            } else if contains_token_ci(val, b"keep-alive") && matches!(version, Version::Http10) {
                conn_keep = true;
                conn_close = false;
            }
        }

        pos += line_end + 2;
    }

    if saw_te && saw_cl {
        return ParseStatus::Reject(400);
    }
    if saw_te {
        return ParseStatus::Reject(501);
    }
    if bad_cl {
        return ParseStatus::Reject(400);
    }
    if matches!(method, Method::Post) {
        if cl_val > MAX_APP_BODY as u64 {
            return ParseStatus::Reject(413);
        }
    } else if cl_val != 0 {
        return ParseStatus::Reject(400);
    }
    if matches!(version, Version::Http11) && !saw_host {
        return ParseStatus::Reject(400);
    }

    ParseStatus::Complete(RequestMeta {
        method,
        version,
        path,
        keep_alive: !conn_close || conn_keep,
        header_end,
        content_length: cl_val as usize,
        content_type,
        content_type_len,
    })
}

/// Content-Type mapping from canonical static file path.
pub fn content_type_for(path: &CanonPath) -> &'static str {
    if matches!(path.kind, RouteKind::AcmeChallenge) {
        return "text/plain; charset=utf-8";
    }
    if matches!(path.kind, RouteKind::AppCell { .. }) {
        return "application/octet-stream";
    }
    let s = path.as_bytes();
    if s.ends_with(b".html") || s.ends_with(b".htm") {
        "text/html; charset=utf-8"
    } else if s.ends_with(b".txt") {
        "text/plain; charset=utf-8"
    } else if s.ends_with(b".css") {
        "text/css; charset=utf-8"
    } else if s.ends_with(b".json") {
        "application/json"
    } else {
        "application/octet-stream"
    }
}

pub fn reason_phrase(status: u16) -> &'static str {
    match status {
        200 => "OK",
        301 => "Moved Permanently",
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
        502 => "Bad Gateway",
        503 => "Service Unavailable",
        504 => "Gateway Timeout",
        505 => "HTTP Version Not Supported",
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

/// Format an HTTP/1.1 response header block with strict security headers into `out`.
pub fn format_response_headers(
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
        b"\r\nX-Content-Type-Options: nosniff\r\nX-Frame-Options: DENY\r\nContent-Security-Policy: default-src 'self'\r\nConnection: ",
    )?;
    if keep_alive {
        push_bytes(out, &mut pos, b"keep-alive\r\n\r\n")?;
    } else {
        push_bytes(out, &mut pos, b"close\r\n\r\n")?;
    }
    Some(pos)
}

/// Build a full small error response (`400`, `403`, `404`, `405`, `408`, `431`, `501`, `503`, `505`).
pub fn format_error_response(out: &mut [u8], status: u16, keep_alive: bool) -> Option<usize> {
    let body = reason_phrase(status).as_bytes();
    let mut pos = format_response_headers(out, status, "text/plain; charset=utf-8", body.len() as u64, keep_alive)?;
    push_bytes(out, &mut pos, body)?;
    Some(pos)
}

/// Format an HTTP/1.1 `301 Moved Permanently` redirect to `https://<host><path>`.
pub fn format_https_redirect(out: &mut [u8], host: &[u8], raw_path: &[u8]) -> Option<usize> {
    if !valid_host_value(host)
        || raw_path.is_empty()
        || raw_path[0] != b'/'
        || raw_path.len() > MAX_URI_BYTES
        || !raw_path.iter().all(|&b| (0x21..=0x7E).contains(&b))
    {
        return None;
    }
    let mut pos = 0usize;
    push_bytes(
        out,
        &mut pos,
        b"HTTP/1.1 301 Moved Permanently\r\nLocation: https://",
    )?;
    push_bytes(out, &mut pos, host)?;
    push_bytes(out, &mut pos, raw_path)?;
    push_bytes(
        out,
        &mut pos,
        b"\r\nContent-Length: 0\r\nX-Content-Type-Options: nosniff\r\nConnection: close\r\n\r\n",
    )?;
    Some(pos)
}

// ---------------------------------------------------------------------------
// Clean-room RFC 8555 ACME HTTP-01 & RFC 7638 JWK/JWS helpers (SC-8b)
// ---------------------------------------------------------------------------

pub const ACME_URL_MAX: usize = 256;
pub const ACME_THUMBPRINT_B64_LEN: usize = 43;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AcmeErr {
    Malformed,
    InsecureUrl,
    InvalidToken,
    InvalidStatus,
    MissingField,
    TooLong,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AcmeOrderStatus {
    Pending,
    Ready,
    Processing,
    Valid,
    Invalid,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AcmeDirectory<'a> {
    pub new_nonce: &'a [u8],
    pub new_account: &'a [u8],
    pub new_order: &'a [u8],
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AcmeOrder<'a> {
    pub status: AcmeOrderStatus,
    pub authz_url: &'a [u8],
    pub finalize_url: &'a [u8],
    pub cert_url: Option<&'a [u8]>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AcmeHttp01Challenge<'a> {
    pub url: &'a [u8],
    pub token: &'a [u8],
    pub status: AcmeOrderStatus,
}

/// Strictly validate unpadded base64url (`[A-Za-z0-9_-]`, length % 4 != 1).
pub fn is_valid_base64url(s: &[u8]) -> bool {
    !s.is_empty()
        && s.len() % 4 != 1
        && s.iter().all(|&b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

/// Strictly validate an `https://` ACME endpoint URL (bounded, printable ASCII, no whitespace/quotes).
pub fn is_valid_acme_https_url(u: &[u8]) -> bool {
    if !u.starts_with(b"https://") || u.len() <= 8 || u.len() > ACME_URL_MAX {
        return false;
    }
    let rest = &u[8..];
    if rest.is_empty() || rest[0] == b'/' || rest[0] == b'.' {
        return false;
    }
    u.iter()
        .all(|&b| (0x21..=0x7E).contains(&b) && !matches!(b, b'"' | b'\\' | b'<' | b'>'))
}

/// Extract a JSON string value for `"key": "value"` (bounded, no escapes allowed in ACME URLs/tokens).
fn extract_json_str_field<'a>(json: &'a [u8], key: &[u8]) -> Result<Option<&'a [u8]>, AcmeErr> {
    if json.len() > 16384 {
        return Err(AcmeErr::TooLong);
    }
    let mut i = 0usize;
    let mut in_str = false;
    let mut escaped = false;
    while i < json.len() {
        let b = json[i];
        if in_str {
            if escaped {
                escaped = false;
            } else if b == b'\\' {
                escaped = true;
            } else if b == b'"' {
                in_str = false;
            }
            i += 1;
            continue;
        }
        if b == b'"' {
            let start = i + 1;
            let mut j = start;
            let mut esc = false;
            while j < json.len() {
                if esc {
                    esc = false;
                } else if json[j] == b'\\' {
                    esc = true;
                } else if json[j] == b'"' {
                    break;
                }
                j += 1;
            }
            if j >= json.len() {
                return Err(AcmeErr::Malformed);
            }
            let cand = &json[start..j];
            let mut k = j + 1;
            while k < json.len() && matches!(json[k], b' ' | b'\t' | b'\r' | b'\n') {
                k += 1;
            }
            if k < json.len() && json[k] == b':' {
                if cand == key {
                    k += 1;
                    while k < json.len() && matches!(json[k], b' ' | b'\t' | b'\r' | b'\n') {
                        k += 1;
                    }
                    if k >= json.len() || json[k] != b'"' {
                        return Err(AcmeErr::Malformed);
                    }
                    let vs = k + 1;
                    let mut ve = vs;
                    while ve < json.len() && json[ve] != b'"' {
                        if json[ve] == b'\\' || json[ve] < 0x20 {
                            return Err(AcmeErr::Malformed);
                        }
                        ve += 1;
                    }
                    if ve >= json.len() {
                        return Err(AcmeErr::Malformed);
                    }
                    return Ok(Some(&json[vs..ve]));
                }
            }
            i = j + 1;
            continue;
        }
        i += 1;
    }
    Ok(None)
}

/// Extract the first `https://...` URL from `"authorizations": ["https://..."]`.
fn extract_first_authz_url(json: &[u8]) -> Result<&[u8], AcmeErr> {
    let needle = b"\"authorizations\"";
    let Some(pos) = json.windows(needle.len()).position(|w| w == needle) else {
        return Err(AcmeErr::MissingField);
    };
    let rest = &json[pos + needle.len()..];
    let Some(lb) = rest.iter().position(|&b| b == b'[') else {
        return Err(AcmeErr::Malformed);
    };
    let after_lb = &rest[lb + 1..];
    let Some(q1) = after_lb.iter().position(|&b| b == b'"') else {
        return Err(AcmeErr::MissingField);
    };
    let after_q1 = &after_lb[q1 + 1..];
    let Some(q2) = after_q1.iter().position(|&b| b == b'"') else {
        return Err(AcmeErr::Malformed);
    };
    let url = &after_q1[..q2];
    if !is_valid_acme_https_url(url) {
        return Err(AcmeErr::InsecureUrl);
    }
    Ok(url)
}

fn parse_acme_status(s: &[u8]) -> Result<AcmeOrderStatus, AcmeErr> {
    match s {
        b"pending" => Ok(AcmeOrderStatus::Pending),
        b"ready" => Ok(AcmeOrderStatus::Ready),
        b"processing" => Ok(AcmeOrderStatus::Processing),
        b"valid" => Ok(AcmeOrderStatus::Valid),
        b"invalid" => Ok(AcmeOrderStatus::Invalid),
        _ => Err(AcmeErr::InvalidStatus),
    }
}

pub fn parse_acme_directory(json: &[u8]) -> Result<AcmeDirectory<'_>, AcmeErr> {
    let new_nonce = extract_json_str_field(json, b"newNonce")?.ok_or(AcmeErr::MissingField)?;
    let new_account = extract_json_str_field(json, b"newAccount")?.ok_or(AcmeErr::MissingField)?;
    let new_order = extract_json_str_field(json, b"newOrder")?.ok_or(AcmeErr::MissingField)?;
    if !is_valid_acme_https_url(new_nonce)
        || !is_valid_acme_https_url(new_account)
        || !is_valid_acme_https_url(new_order)
    {
        return Err(AcmeErr::InsecureUrl);
    }
    Ok(AcmeDirectory { new_nonce, new_account, new_order })
}

pub fn parse_acme_order(json: &[u8]) -> Result<AcmeOrder<'_>, AcmeErr> {
    let status_b = extract_json_str_field(json, b"status")?.ok_or(AcmeErr::MissingField)?;
    let status = parse_acme_status(status_b)?;
    let authz_url = extract_first_authz_url(json)?;
    let finalize_url = extract_json_str_field(json, b"finalize")?.ok_or(AcmeErr::MissingField)?;
    if !is_valid_acme_https_url(finalize_url) {
        return Err(AcmeErr::InsecureUrl);
    }
    let cert_url = match extract_json_str_field(json, b"certificate")? {
        Some(c) => {
            if !is_valid_acme_https_url(c) {
                return Err(AcmeErr::InsecureUrl);
            }
            Some(c)
        }
        None => None,
    };
    Ok(AcmeOrder { status, authz_url, finalize_url, cert_url })
}

/// Extract an RFC 8555 `http-01` challenge object from either a standalone challenge JSON
/// or an authorization's `"challenges": [...]` array.
pub fn parse_acme_http01_challenge(json: &[u8]) -> Result<AcmeHttp01Challenge<'_>, AcmeErr> {
    let mut search_from = 0usize;
    let needle = b"\"http-01\"";
    let slice = if let Some(pos) = json.windows(needle.len()).position(|w| w == needle) {
        let start = json[..pos].iter().rposition(|&b| b == b'{').unwrap_or(0);
        let end = json[pos..]
            .iter()
            .position(|&b| b == b'}')
            .map(|e| pos + e + 1)
            .unwrap_or(json.len());
        search_from = start;
        &json[search_from..end]
    } else {
        return Err(AcmeErr::MissingField);
    };
    let ty = extract_json_str_field(slice, b"type")?.ok_or(AcmeErr::MissingField)?;
    if ty != b"http-01" {
        return Err(AcmeErr::Malformed);
    }
    let url = extract_json_str_field(slice, b"url")?.ok_or(AcmeErr::MissingField)?;
    if !is_valid_acme_https_url(url) {
        return Err(AcmeErr::InsecureUrl);
    }
    let token = extract_json_str_field(slice, b"token")?.ok_or(AcmeErr::MissingField)?;
    if !is_valid_acme_token(token) {
        return Err(AcmeErr::InvalidToken);
    }
    let status_b = extract_json_str_field(slice, b"status")?.ok_or(AcmeErr::MissingField)?;
    let status = parse_acme_status(status_b)?;
    Ok(AcmeHttp01Challenge { url, token, status })
}

/// Format an RFC 8555 §8.1 `HTTP-01` key authorization string: `<token>.<thumbprint_b64>`.
pub fn format_key_authorization(
    token: &[u8],
    thumbprint_b64: &[u8],
    out: &mut [u8],
) -> Option<usize> {
    if !is_valid_acme_token(token)
        || thumbprint_b64.len() != ACME_THUMBPRINT_B64_LEN
        || !is_valid_base64url(thumbprint_b64)
    {
        return None;
    }
    let mut pos = 0usize;
    push_bytes(out, &mut pos, token)?;
    push_bytes(out, &mut pos, b".")?;
    push_bytes(out, &mut pos, thumbprint_b64)?;
    Some(pos)
}

/// Constant-time check that `body` matches `<token>.<thumbprint_b64>`.
pub fn verify_key_authorization(body: &[u8], token: &[u8], thumbprint_b64: &[u8]) -> bool {
    let mut expected = [0u8; ACME_TOKEN_MAX + 1 + ACME_THUMBPRINT_B64_LEN];
    let Some(n) = format_key_authorization(token, thumbprint_b64, &mut expected) else {
        return false;
    };
    if body.len() != n {
        return false;
    }
    let mut diff = 0u8;
    for i in 0..n {
        diff |= body[i] ^ expected[i];
    }
    diff == 0
}

/// Format an RFC 7638 canonical Ed25519 OKP JWK (lexicographically sorted keys, no spaces).
pub fn format_canonical_jwk_ed25519(x_b64: &[u8], out: &mut [u8]) -> Option<usize> {
    if x_b64.len() != 43 || !is_valid_base64url(x_b64) {
        return None;
    }
    let mut pos = 0usize;
    push_bytes(out, &mut pos, b"{\"crv\":\"Ed25519\",\"kty\":\"OKP\",\"x\":\"")?;
    push_bytes(out, &mut pos, x_b64)?;
    push_bytes(out, &mut pos, b"\"}")?;
    Some(pos)
}

/// Format an RFC 7638 canonical EC P-256 JWK (lexicographically sorted keys, no spaces).
pub fn format_canonical_jwk_p256(x_b64: &[u8], y_b64: &[u8], out: &mut [u8]) -> Option<usize> {
    if x_b64.len() != 43
        || y_b64.len() != 43
        || !is_valid_base64url(x_b64)
        || !is_valid_base64url(y_b64)
    {
        return None;
    }
    let mut pos = 0usize;
    push_bytes(out, &mut pos, b"{\"crv\":\"P-256\",\"kty\":\"EC\",\"x\":\"")?;
    push_bytes(out, &mut pos, x_b64)?;
    push_bytes(out, &mut pos, b"\",\"y\":\"")?;
    push_bytes(out, &mut pos, y_b64)?;
    push_bytes(out, &mut pos, b"\"}")?;
    Some(pos)
}

/// Format an RFC 8555 flattened JSON JWS object (`{"protected":...,"payload":...,"signature":...}`).
pub fn format_jws_flattened(
    protected_b64: &[u8],
    payload_b64: &[u8],
    sig_b64: &[u8],
    out: &mut [u8],
) -> Option<usize> {
    if !is_valid_base64url(protected_b64)
        || (!payload_b64.is_empty() && !is_valid_base64url(payload_b64))
        || !is_valid_base64url(sig_b64)
    {
        return None;
    }
    let mut pos = 0usize;
    push_bytes(out, &mut pos, b"{\"protected\":\"")?;
    push_bytes(out, &mut pos, protected_b64)?;
    push_bytes(out, &mut pos, b"\",\"payload\":\"")?;
    push_bytes(out, &mut pos, payload_b64)?;
    push_bytes(out, &mut pos, b"\",\"signature\":\"")?;
    push_bytes(out, &mut pos, sig_b64)?;
    push_bytes(out, &mut pos, b"\"}")?;
    Some(pos)
}

/// Split and validate a compact JWS (`<protected>.<payload>.<sig>`). Empty payload allowed (RFC 8555 POST-as-GET).
pub fn parse_jws_compact(jws: &[u8]) -> Result<(&[u8], &[u8], &[u8]), AcmeErr> {
    if jws.len() > 8192 {
        return Err(AcmeErr::TooLong);
    }
    let mut parts = jws.split(|&b| b == b'.');
    let p = parts.next().ok_or(AcmeErr::Malformed)?;
    let pay = parts.next().ok_or(AcmeErr::Malformed)?;
    let sig = parts.next().ok_or(AcmeErr::Malformed)?;
    if parts.next().is_some() {
        return Err(AcmeErr::Malformed);
    }
    if !is_valid_base64url(p) || (!pay.is_empty() && !is_valid_base64url(pay)) || !is_valid_base64url(sig) {
        return Err(AcmeErr::Malformed);
    }
    Ok((p, pay, sig))
}

// ---------------------------------------------------------------------------
// AfriGate CGI/1.1 Request Framing & Response Parser (Wave 14C L2c)
// ---------------------------------------------------------------------------

pub const AFRIGATE_MAGIC: &[u8; 4] = b"AG01";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AfriGateReq<'a> {
    pub cell: &'a [u8],
    pub env: &'a [u8],
    pub body: &'a [u8],
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CgiResponse<'a> {
    pub status: u16,
    pub content_type: &'a [u8],
    pub body: &'a [u8],
}

fn push_env_kv(out: &mut [u8], pos: &mut usize, key: &[u8], val: &[u8]) -> Option<()> {
    if val.iter().any(|&b| b == 0 || b == b'\r' || b == b'\n' || b < 0x20 || b >= 0x7F) {
        return None;
    }
    push_bytes(out, pos, key)?;
    push_bytes(out, pos, b"=")?;
    push_bytes(out, pos, val)?;
    push_bytes(out, pos, &[0])?;
    Some(())
}

/// Serialize a validated `/app/<cell>` HTTP request into the `AG01` binary frame for `SYS_AFRIGATE_CALL`.
pub fn format_afrigate_request(meta: &RequestMeta, body: &[u8], out: &mut [u8]) -> Option<usize> {
    let RouteKind::AppCell {
        cell,
        cell_len,
        path_info,
        path_info_len,
        query,
        query_len,
    } = meta.path.kind
    else {
        return None;
    };
    let cl = cell_len as usize;
    let cell_s = cell.get(..cl)?;
    if !is_valid_cell_name(cell_s) {
        return None;
    }
    if body.len() > MAX_APP_BODY || body.len() != meta.content_length {
        return None;
    }
    if matches!(meta.method, Method::Get | Method::Head) && !body.is_empty() {
        return None;
    }
    let header_and_cell = 12usize.checked_add(cl)?;
    if out.len() < header_and_cell {
        return None;
    }
    let mut env_pos = 0usize;
    let mut env_tmp = [0u8; MAX_CGI_ENV];
    let method_s: &[u8] = match meta.method {
        Method::Get => b"GET",
        Method::Head => b"HEAD",
        Method::Post => b"POST",
    };
    push_env_kv(&mut env_tmp, &mut env_pos, b"REQUEST_METHOD", method_s)?;
    let pi_s = path_info.get(..path_info_len as usize)?;
    push_env_kv(&mut env_tmp, &mut env_pos, b"PATH_INFO", pi_s)?;
    let q_s = query.get(..query_len as usize)?;
    push_env_kv(&mut env_tmp, &mut env_pos, b"QUERY_STRING", q_s)?;

    let mut cl_buf = [0u8; 20];
    let mut cl_pos = 0usize;
    push_u64(&mut cl_buf, &mut cl_pos, body.len() as u64)?;
    push_env_kv(&mut env_tmp, &mut env_pos, b"CONTENT_LENGTH", &cl_buf[..cl_pos])?;
    if meta.content_type_len > 0 {
        let ct_s = meta.content_type.get(..meta.content_type_len as usize)?;
        push_env_kv(&mut env_tmp, &mut env_pos, b"CONTENT_TYPE", ct_s)?;
    }
    push_env_kv(&mut env_tmp, &mut env_pos, b"HTTPS", b"on")?;
    push_env_kv(&mut env_tmp, &mut env_pos, b"GATEWAY_INTERFACE", b"CGI/1.1")?;
    push_env_kv(&mut env_tmp, &mut env_pos, b"SERVER_PROTOCOL", b"HTTP/1.1")?;

    let total = header_and_cell.checked_add(env_pos)?.checked_add(body.len())?;
    if total > MAX_CGI_REQ || total > out.len() {
        return None;
    }
    out[0..4].copy_from_slice(AFRIGATE_MAGIC);
    out[4] = cl as u8;
    out[5] = 0;
    out[6..8].copy_from_slice(&(env_pos as u16).to_le_bytes());
    out[8..12].copy_from_slice(&(body.len() as u32).to_le_bytes());
    out[12..12 + cl].copy_from_slice(cell_s);
    out[12 + cl..12 + cl + env_pos].copy_from_slice(&env_tmp[..env_pos]);
    out[12 + cl + env_pos..total].copy_from_slice(body);
    Some(total)
}

/// Parse and validate an `AG01` AfriGate serialized request frame.
pub fn parse_afrigate_request(req: &[u8]) -> Result<AfriGateReq<'_>, ()> {
    if req.len() < 12 || req.len() > MAX_CGI_REQ {
        return Err(());
    }
    if &req[0..4] != AFRIGATE_MAGIC || req[5] != 0 {
        return Err(());
    }
    let cell_len = req[4] as usize;
    let env_len = u16::from_le_bytes([req[6], req[7]]) as usize;
    let body_len = u32::from_le_bytes([req[8], req[9], req[10], req[11]]) as usize;
    if !(1..=MAX_APP_CELL).contains(&cell_len) || env_len > MAX_CGI_ENV || body_len > MAX_APP_BODY {
        return Err(());
    }
    let cell_end = 12 + cell_len;
    let env_end = cell_end.checked_add(env_len).ok_or(())?;
    let total = env_end.checked_add(body_len).ok_or(())?;
    if total != req.len() {
        return Err(());
    }
    let cell = &req[12..cell_end];
    if !is_valid_cell_name(cell) {
        return Err(());
    }
    let env = &req[cell_end..env_end];
    if env_len > 0 {
        if env[env_len - 1] != 0 {
            return Err(());
        }
        for entry in env[..env_len - 1].split(|&b| b == 0) {
            if entry.is_empty()
                || !entry.contains(&b'=')
                || entry.iter().any(|&b| b < 0x20 || b >= 0x7F)
            {
                return Err(());
            }
        }
    }
    let body = &req[env_end..total];
    Ok(AfriGateReq { cell, env, body })
}

/// Parse bounded CGI/1.1 output (`Status:` + `Content-Type:` headers + `\r\n\r\n` or `\n\n` + body).
pub fn parse_cgi_response(raw: &[u8]) -> Result<CgiResponse<'_>, u16> {
    if raw.is_empty() || raw.len() > MAX_CGI_RESP {
        return Err(502);
    }
    // Locate the first header/body boundary (`\r\n\r\n` or `\n\n`).
    let mut split_at: Option<(usize, usize)> = None;
    let mut i = 0usize;
    while i < raw.len() {
        if i + 3 < raw.len()
            && raw[i] == b'\r'
            && raw[i + 1] == b'\n'
            && raw[i + 2] == b'\r'
            && raw[i + 3] == b'\n'
        {
            split_at = Some((i, i + 4));
            break;
        }
        if i + 1 < raw.len() && raw[i] == b'\n' && raw[i + 1] == b'\n' {
            split_at = Some((i, i + 2));
            break;
        }
        i += 1;
    }
    let (hdr_end, body_start) = split_at.ok_or(502u16)?;
    let hdr_block = &raw[..hdr_end];
    if hdr_block.is_empty() {
        return Err(502);
    }
    // Reject bare CR or NUL anywhere in header block.
    for (idx, &b) in hdr_block.iter().enumerate() {
        if b == 0 {
            return Err(502);
        }
        if b == b'\r' && hdr_block.get(idx + 1).copied() != Some(b'\n') {
            return Err(502);
        }
    }

    let mut status: u16 = 200;
    let mut saw_status = false;
    let mut content_type: &[u8] = b"text/plain; charset=utf-8";
    let mut saw_ct = false;
    let mut line_count = 0usize;

    for raw_line in hdr_block.split(|&b| b == b'\n') {
        let line = raw_line.strip_suffix(b"\r").unwrap_or(raw_line);
        if line.is_empty() {
            return Err(502);
        }
        line_count += 1;
        if line_count > 32 {
            return Err(502);
        }
        let colon = line.iter().position(|&b| b == b':').ok_or(502u16)?;
        let name = &line[..colon];
        let val = trim_ows(&line[colon + 1..]);
        if !is_token(name) || !val.iter().copied().all(is_field_vchar) {
            return Err(502);
        }
        if eq_ignore_ascii_case(name, b"status") {
            if saw_status || val.len() < 3 || !val[..3].iter().all(|b| b.is_ascii_digit()) {
                return Err(502);
            }
            if val.len() > 3 && val[3] != b' ' && val[3] != b'\t' {
                return Err(502);
            }
            let code = ((val[0] - b'0') as u16) * 100
                + ((val[1] - b'0') as u16) * 10
                + ((val[2] - b'0') as u16);
            if !(200..=599).contains(&code) {
                return Err(502);
            }
            status = code;
            saw_status = true;
        } else if eq_ignore_ascii_case(name, b"content-type") {
            if saw_ct || val.is_empty() || val.len() > 128 {
                return Err(502);
            }
            content_type = val;
            saw_ct = true;
        } else if eq_ignore_ascii_case(name, b"content-length")
            || eq_ignore_ascii_case(name, b"transfer-encoding")
            || eq_ignore_ascii_case(name, b"connection")
            || eq_ignore_ascii_case(name, b"host")
        {
            return Err(502);
        }
    }

    if !saw_ct && !saw_status {
        return Err(502);
    }
    Ok(CgiResponse {
        status,
        content_type,
        body: &raw[body_start..],
    })
}
