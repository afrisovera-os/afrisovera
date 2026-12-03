//! Dira's HTTP/1.1 (BROWSER_PLAN.md section 4): the request, and a streaming reader of the answer that hands the
//! body on as it arrives (after chunked decoding), so a page of any size costs no more memory than its headers.
//!
//! Pure code: no kernel calls, no `unsafe`, no allocation (host tests and fuzzing in tools/dira-host).
#![forbid(unsafe_code)]
#![allow(dead_code)]

use super::url::{Buf, Url, PATH_MAX};

/// Longest single header line kept verbatim; longer policy/telemetry lines drain cleanly until LF.
pub const LINE_MAX: usize = 4096;
/// Total HTTP response header bytes allowed across all lines in one answer.
pub const HDR_MAX: usize = 64 * 1024;
/// The longest answer Dira reads, headers and body together: past it the page stops with a line saying so.
pub const RAW_MAX: u64 = 4 * 1024 * 1024;
/// The longest chunk-size line (the hex size and any extension) Dira reads.
const CHUNK_LINE_MAX: u8 = 64;

/// Content compression indicated by `Content-Encoding`.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ContentEncoding {
    Identity, // first so zero-filled `.bss` equals Identity
    Gzip,
    Deflate,
}

/// HTTP request method.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Method {
    Get,
    Post,
}

/// Request customization options for `request_with`.
pub struct ReqOpts<'a> {
    pub method: Method,
    pub accept: &'a [u8],
    pub allow_gzip: bool,
    pub cookie: &'a [u8],
    pub form_body: &'a [u8],
    pub mask: u8,
    pub seed: u32,
}

/// What kind of body came.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Kind {
    Other, // first, so a fresh `Resp` is all zero bytes and its static sits in .bss
    Html,
    Text,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum State {
    Headers,
    Body,      // Content-Length, or read to close
    ChunkSize, // the hex size line
    ChunkExt,  // the rest of the size line, to its LF
    ChunkData,
    ChunkEnd, // the CRLF after a chunk's data
    Done,
}

/// The answer as it is read.
pub struct Resp {
    state: State,
    hdr: [u8; LINE_MAX],
    hdr_len: usize,
    hdr_total: usize,
    line_cut: bool,
    have_status: bool,
    te_seen: bool,
    allow_compressed: bool,
    pub status: u16,
    pub reason: Buf<40>,
    pub kind: Kind,
    pub ctype: Buf<48>,
    pub latin1: bool,
    pub content_encoding: ContentEncoding,
    pub location: Buf<PATH_MAX>,
    pub set_cookies: [Buf<256>; 8],
    pub n_set_cookies: usize,
    length: Option<u64>,
    chunked: bool,
    chunk_left: u64,
    chunk_digits: u8,
    chunk_line: u8,
    pub body_bytes: u64,
    pub raw_bytes: u64,
    pub error: Option<&'static str>,
    pub cut: bool,
}

impl Resp {
    pub const fn new() -> Self {
        Resp {
            state: State::Headers,
            hdr: [0; LINE_MAX],
            hdr_len: 0,
            hdr_total: 0,
            line_cut: false,
            have_status: false,
            te_seen: false,
            allow_compressed: false,
            status: 0,
            reason: Buf::new(),
            kind: Kind::Other,
            ctype: Buf::new(),
            latin1: false,
            content_encoding: ContentEncoding::Identity,
            location: Buf::new(),
            set_cookies: [Buf::new(); 8],
            n_set_cookies: 0,
            length: None,
            chunked: false,
            chunk_left: 0,
            chunk_digits: 0,
            chunk_line: 0,
            body_bytes: 0,
            raw_bytes: 0,
            error: None,
            cut: false,
        }
    }

    /// Opt in to accepting `Content-Encoding: gzip` / `deflate` for this response.
    pub fn set_allow_compressed(&mut self, allow: bool) {
        self.allow_compressed = allow;
    }

    pub fn reset(&mut self) {
        self.state = State::Headers;
        self.hdr_len = 0;
        self.hdr_total = 0;
        self.line_cut = false;
        self.have_status = false;
        self.te_seen = false;
        self.allow_compressed = false;
        self.status = 0;
        self.reason.clear();
        self.kind = Kind::Other;
        self.ctype.clear();
        self.latin1 = false;
        self.content_encoding = ContentEncoding::Identity;
        self.location.clear();
        self.n_set_cookies = 0;
        self.length = None;
        self.chunked = false;
        self.chunk_left = 0;
        self.chunk_digits = 0;
        self.chunk_line = 0;
        self.body_bytes = 0;
        self.raw_bytes = 0;
        self.error = None;
        self.cut = false;
    }

    /// The headers have been read.
    pub fn have_headers(&self) -> bool {
        self.state != State::Headers
    }

    /// The whole body has arrived (by length or the last chunk), or the answer has no body.
    pub fn complete(&self) -> bool {
        self.state == State::Done
    }

    /// A redirect Dira should follow: a 3xx with a Location.
    pub fn redirect(&self) -> bool {
        matches!(self.status, 301 | 302 | 303 | 307 | 308) && self.location.len() > 0
    }

    /// The connection closed: a body read to close is then complete.
    pub fn closed(&mut self) {
        if self.state == State::Body && self.length.is_none() {
            self.state = State::Done;
        }
    }

    /// Read more of the answer. Body bytes of a page worth showing go to `body`, with the answer's headers read
    /// (its kind and charset) so the reader can start on the first bytes. Returns false when Dira wants no
    /// more (done, an error, a redirect, a body that is not a page, or the size cap).
    /// Read more of a web page or plain text response (refusing `Kind::Other`).
    pub fn feed(&mut self, input: &[u8], body: &mut dyn FnMut(&Resp, &[u8])) -> bool {
        self.feed_inner(input, false, body)
    }

    /// Read more of a subresource response (`text/css`, `image/png`, `image/jpeg`, etc.).
    pub fn feed_raw(&mut self, input: &[u8], body: &mut dyn FnMut(&Resp, &[u8])) -> bool {
        self.feed_inner(input, true, body)
    }

    fn feed_inner(&mut self, input: &[u8], allow_other: bool, body: &mut dyn FnMut(&Resp, &[u8])) -> bool {
        let mut i = 0;
        while i < input.len() && self.error.is_none() && self.state != State::Done {
            if self.raw_bytes >= RAW_MAX {
                self.cut = true;
                return false;
            }
            match self.state {
                State::Headers => {
                    if self.hdr_total >= HDR_MAX {
                        self.error = Some("the server's headers are longer than 64 KiB");
                        break;
                    }
                    let c = input[i];
                    i += 1;
                    self.hdr_total += 1;
                    self.raw_bytes += 1;
                    if c != b'\n' {
                        if self.hdr_len < LINE_MAX {
                            self.hdr[self.hdr_len] = c;
                            self.hdr_len += 1;
                        } else {
                            self.line_cut = true;
                        }
                        continue;
                    }
                    let mut len = self.hdr_len;
                    if !self.line_cut && len > 0 && self.hdr[len - 1] == b'\r' {
                        len -= 1;
                    }
                    let empty = !self.line_cut && len == 0;
                    if empty {
                        self.hdr_len = 0;
                        self.line_cut = false;
                        if !self.have_status {
                            self.error = Some("the server's answer is not HTTP/1.x");
                            self.state = State::Body;
                            break;
                        }
                        if (100..200).contains(&self.status) {
                            // a 1xx answer: reset per-response fields so the real answer follows cleanly
                            self.hdr_total = 0;
                            self.have_status = false;
                            self.te_seen = false;
                            self.status = 0;
                            self.reason.clear();
                            self.kind = Kind::Other;
                            self.ctype.clear();
                            self.latin1 = false;
                            self.location.clear();
                            self.length = None;
                            self.chunked = false;
                            self.content_encoding = ContentEncoding::Identity;
                            self.n_set_cookies = 0;
                            continue;
                        }
                        self.finish_headers();
                        let ok = if allow_other {
                            self.error.is_none() && !self.redirect() && self.state != State::Done
                        } else {
                            self.wanted()
                        };
                        if !ok {
                            return false;
                        }
                        continue;
                    }
                    self.header_line(len);
                    self.hdr_len = 0;
                    self.line_cut = false;
                }
                State::Body => {
                    let room = (RAW_MAX - self.raw_bytes) as usize;
                    let mut take = (input.len() - i).min(room);
                    if let Some(len) = self.length {
                        take = take.min((len - self.body_bytes) as usize);
                    }
                    body(self, &input[i..i + take]);
                    i += take;
                    self.body_bytes += take as u64;
                    self.raw_bytes += take as u64;
                    if self.length == Some(self.body_bytes) {
                        self.state = State::Done;
                    }
                }
                State::ChunkSize | State::ChunkExt => {
                    let c = input[i];
                    i += 1;
                    self.raw_bytes += 1;
                    self.chunk_line = self.chunk_line.saturating_add(1);
                    if self.chunk_line > CHUNK_LINE_MAX {
                        self.error = Some("a chunk-size line is longer than 64 bytes");
                        break;
                    }
                    if c == b'\n' {
                        self.chunk_line = 0;
                        if self.chunk_digits == 0 {
                            self.error = Some("a chunk of the page has no size");
                        } else if self.chunk_left == 0 {
                            self.state = State::Done; // the last chunk; trailers are not read
                        } else {
                            self.state = State::ChunkData;
                        }
                        continue;
                    }
                    if self.state == State::ChunkExt || c == b'\r' {
                        continue;
                    }
                    match (c as char).to_digit(16) {
                        Some(d) => {
                            // checked: a size past 4 MiB is refused before it can overflow anything
                            match self.chunk_left.checked_mul(16).and_then(|v| v.checked_add(d as u64)) {
                                Some(v) if v <= RAW_MAX => {
                                    self.chunk_left = v;
                                    self.chunk_digits = self.chunk_digits.saturating_add(1);
                                }
                                _ => self.error = Some("a chunk of the page claims more than 4 MiB"),
                            }
                        }
                        None if c == b';' || c == b' ' || c == b'\t' => self.state = State::ChunkExt,
                        None => self.error = Some("a chunk size is not a number"),
                    }
                }
                State::ChunkData => {
                    let room = (RAW_MAX - self.raw_bytes) as usize;
                    let take = (input.len() - i).min(self.chunk_left as usize).min(room);
                    body(self, &input[i..i + take]);
                    i += take;
                    self.chunk_left -= take as u64;
                    self.body_bytes += take as u64;
                    self.raw_bytes += take as u64;
                    if self.chunk_left == 0 {
                        self.state = State::ChunkEnd;
                    }
                }
                State::ChunkEnd => {
                    let c = input[i];
                    i += 1;
                    self.raw_bytes += 1;
                    if c == b'\n' {
                        self.state = State::ChunkSize;
                        self.chunk_digits = 0;
                        self.chunk_left = 0;
                    } else if c != b'\r' {
                        self.error = Some("a chunk of the page is longer than its size");
                    }
                }
                State::Done => {}
            }
        }
        if self.raw_bytes >= RAW_MAX && self.state != State::Done {
            self.cut = true;
            return false;
        }
        self.error.is_none() && self.state != State::Done
    }

    /// After the headers: is the body worth reading?
    fn wanted(&self) -> bool {
        self.error.is_none() && !self.redirect() && self.kind != Kind::Other && self.state != State::Done
    }

    fn header_line(&mut self, len: usize) {
        if !self.have_status {
            // fields are borrowed apart (hdr read, status/reason written), so no 4 KiB copy lands on the kernel stack
            let first = &self.hdr[..len];
            if self.line_cut
                || !first.starts_with(b"HTTP/1.")
                || first.len() < 12
                || first[8] != b' '
                || !first[9..12].iter().all(|c| c.is_ascii_digit())
            {
                self.error = Some("the server's answer is not HTTP/1.x");
                self.state = State::Body;
                return;
            }
            self.status = first[9..12].iter().fold(0u16, |a, &c| a * 10 + (c - b'0') as u16);
            self.reason.clear();
            let r = trim(first.get(13..).unwrap_or(b""));
            self.reason.push(&r[..r.len().min(40)]);
            self.have_status = true;
            return;
        }
        if (100..200).contains(&self.status) {
            return;
        }
        let l = &self.hdr[..len];
        let Some(colon) = l.iter().position(|&c| c == b':') else { return };
        let (key, val) = (&l[..colon], trim(&l[colon + 1..]));
        if eq_ci(key, b"content-length") {
            if self.line_cut || val.is_empty() || !val.iter().all(|c| c.is_ascii_digit()) {
                self.error = Some("the server's Content-Length is not a number");
                return;
            }
            // checked: a length past 4 MiB is refused, so no sum below can overflow
            let v = val.iter().try_fold(0u64, |a, &c| a.checked_mul(10)?.checked_add((c - b'0') as u64));
            let Some(v) = v.filter(|&v| v <= RAW_MAX) else {
                self.error = Some("the server says the page is bigger than 4 MiB");
                return;
            };
            if self.length.map_or(false, |old| old != v) {
                self.error = Some("the server sent two different Content-Lengths");
                return;
            }
            self.length = Some(v);
        } else if eq_ci(key, b"transfer-encoding") {
            if self.line_cut {
                self.error = Some("the server compressed the page in a way Dira cannot read yet");
                return;
            }
            self.te_seen = true;
            // only "chunked" (possibly after "identity"); anything else Dira cannot read
            let last = val.rsplit(|&c| c == b',').next().map(trim).unwrap_or(b"");
            if !eq_ci(last, b"chunked") {
                self.error = Some("the server compressed the page in a way Dira cannot read yet");
                return;
            }
            self.chunked = true;
        } else if eq_ci(key, b"content-encoding") {
            if self.line_cut {
                self.error = Some("the server compressed the page in a way Dira cannot read yet");
                return;
            }
            if val.is_empty() || eq_ci(val, b"identity") {
                self.content_encoding = ContentEncoding::Identity;
            } else if self.allow_compressed && eq_ci(val, b"gzip") {
                self.content_encoding = ContentEncoding::Gzip;
            } else if self.allow_compressed && eq_ci(val, b"deflate") {
                self.content_encoding = ContentEncoding::Deflate;
            } else {
                self.error = Some("the server compressed the page, and Dira cannot read compressed pages yet");
                return;
            }
        } else if eq_ci(key, b"set-cookie") {
            if !self.line_cut && self.n_set_cookies < self.set_cookies.len() {
                let mut slot = Buf::new();
                if slot.push(val) {
                    let idx = self.n_set_cookies;
                    self.set_cookies[idx] = slot;
                    self.n_set_cookies += 1;
                }
            }
        } else if eq_ci(key, b"location") {
            self.location.clear();
            if !self.line_cut && !self.location.push(val) {
                self.location.clear();
            }
        } else if eq_ci(key, b"content-type") {
            self.ctype.clear();
            let main = trim(&val[..val.iter().position(|&c| c == b';').unwrap_or(val.len())]);
            self.ctype.push(&main[..main.len().min(48)]);
            self.kind = if eq_ci(main, b"text/html") || eq_ci(main, b"application/xhtml+xml") {
                Kind::Html
            } else if eq_ci(main, b"text/plain") {
                Kind::Text
            } else {
                Kind::Other
            };
            // charset=iso-8859-1 or windows-1252: one byte, one letter
            let mut rest = val;
            while let Some(p) = rest.iter().position(|&c| c == b';') {
                rest = &rest[p + 1..];
                let part = trim(&rest[..rest.iter().position(|&c| c == b';').unwrap_or(rest.len())]);
                if part.len() > 8 && eq_ci(&part[..8], b"charset=") {
                    let cs = trim_quotes(&part[8..]);
                    self.latin1 = eq_ci(cs, b"iso-8859-1") || eq_ci(cs, b"windows-1252") || eq_ci(cs, b"latin1");
                }
            }
        }
    }

    fn finish_headers(&mut self) {
        if self.ctype.len() == 0 {
            self.kind = Kind::Html; // no Content-Type: read it as a page, as other browsers do
        }
        if self.te_seen {
            self.length = None; // RFC 9112 6.3: chunked wins over Content-Length
        }
        self.state = if self.status == 204 || self.status == 304 || self.length == Some(0) {
            State::Done
        } else if self.chunked {
            State::ChunkSize
        } else {
            State::Body
        };
    }
}

fn eq_ci(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && a.iter().zip(b).all(|(x, y)| x.to_ascii_lowercase() == y.to_ascii_lowercase())
}

fn trim(s: &[u8]) -> &[u8] {
    let a = s.iter().position(|c| !c.is_ascii_whitespace()).unwrap_or(s.len());
    let e = s.iter().rposition(|c| !c.is_ascii_whitespace()).map(|i| i + 1).unwrap_or(a);
    &s[a..e.max(a)]
}

fn trim_quotes(s: &[u8]) -> &[u8] {
    let s = s.strip_prefix(b"\"").unwrap_or(s);
    s.strip_suffix(b"\"").unwrap_or(s)
}

/// `GET <path> HTTP/1.1` with the few headers Dira sends. None when it does not fit in `out`.
pub fn request(u: &Url, out: &mut [u8]) -> Option<usize> {
    request_accept(u, b"text/html, text/plain;q=0.9", out)
}

/// `GET <path> HTTP/1.1` with a custom `Accept` header for stylesheets or images.
pub fn request_accept(u: &Url, accept: &[u8], out: &mut [u8]) -> Option<usize> {
    let mut b: Buf<1024> = Buf::new();
    let mut port = [0u8; 6];
    let mut pn = 0;
    if u.port != if u.https { 443 } else { 80 } {
        let mut v = u.port;
        let mut d = [0u8; 5];
        let mut k = 0;
        loop {
            d[4 - k] = b'0' + (v % 10) as u8;
            k += 1;
            v /= 10;
            if v == 0 {
                break;
            }
        }
        port[0] = b':';
        port[1..1 + k].copy_from_slice(&d[5 - k..]);
        pn = 1 + k;
    }
    let ok = b.push(b"GET ")
        && b.push(u.path.get())
        && b.push(b" HTTP/1.1\r\nHost: ")
        && b.push(u.host.get())
        && b.push(&port[..pn])
        && b.push(b"\r\nUser-Agent: Dira/2.0 (AfriSovera)\r\nAccept: ")
        && b.push(accept)
        && b.push(b"\r\nAccept-Encoding: identity\r\nConnection: close\r\n\r\n");
    if !ok || b.len() > out.len() {
        return None;
    }
    out[..b.len()].copy_from_slice(b.get());
    Some(b.len())
}

/// W17-E (`AfriMask`): self-contained HTTP request synthesis (copied directly into `/tmp/dira-canon` by `build-dira.sh`).
pub fn request_masked(u: &Url, mask: u8, seed: u32, out: &mut [u8]) -> Option<usize> {
    if mask == 0 {
        return request(u, out);
    }
    request_accept_masked(u, b"text/html, text/plain;q=0.9", mask, seed, out)
}

/// W17-E (`AfriMask`): synthesized coherent browser headers matching OS persona `1..=5` (`0` = default Dira).
pub fn request_accept_masked(u: &Url, accept: &[u8], mask: u8, seed: u32, out: &mut [u8]) -> Option<usize> {
    if mask == 0 {
        return request_accept(u, accept, out);
    }
    let eff = match mask {
        5 => ((seed & 3) as u8) + 1,
        m @ 1..=4 => m,
        _ => return request_accept(u, accept, out),
    };
    let v = ((seed >> 2) % 3) as usize;
    let al: &[u8] = match (seed >> 4) % 3 {
        0 => b"en-US,en;q=0.9",
        1 => b"en-GB,en;q=0.9",
        _ => b"en-US,en;q=0.8",
    };
    let (ua, ch_ua, ch_plat): (&[u8], Option<&[u8]>, Option<&[u8]>) = match eff {
        1 => {
            const U: [&[u8]; 3] = [
                b"Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36",
                b"Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/132.0.0.0 Safari/537.36",
                b"Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36 Edg/131.0.0.0",
            ];
            (U[v], Some(b"\"Chromium\";v=\"131\", \"Not_A Brand\";v=\"24\""), Some(b"\"Windows\""))
        }
        2 => {
            const U: [&[u8]; 3] = [
                b"Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/18.2 Safari/605.1.15",
                b"Mozilla/5.0 (Macintosh; Intel Mac OS X 14_7_1) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/18.1 Safari/605.1.15",
                b"Mozilla/5.0 (Macintosh; Intel Mac OS X 15_2_0) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/18.2 Safari/605.1.15",
            ];
            (U[v], None, None)
        }
        3 => {
            const U: [&[u8]; 3] = [
                b"Mozilla/5.0 (iPad; CPU OS 18_2 like Mac OS X) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/18.2 Mobile/15E148 Safari/604.1",
                b"Mozilla/5.0 (iPad; CPU OS 18_1 like Mac OS X) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/18.1 Mobile/15E148 Safari/604.1",
                b"Mozilla/5.0 (iPad; CPU OS 17_7 like Mac OS X) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/17.7 Mobile/15E148 Safari/604.1",
            ];
            (U[v], None, None)
        }
        _ => {
            const U: [&[u8]; 3] = [
                b"Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36",
                b"Mozilla/5.0 (X11; Linux x86_64; rv:133.0) Gecko/20100101 Firefox/133.0",
                b"Mozilla/5.0 (X11; Ubuntu; Linux x86_64; rv:132.0) Gecko/20100101 Firefox/132.0",
            ];
            (U[v], None, Some(b"\"Linux\""))
        }
    };
    let mut b: Buf<1024> = Buf::new();
    let mut port = [0u8; 6];
    let mut pn = 0;
    if u.port != if u.https { 443 } else { 80 } {
        let mut pv = u.port;
        let mut d = [0u8; 5];
        let mut k = 0;
        loop {
            d[4 - k] = b'0' + (pv % 10) as u8;
            k += 1;
            pv /= 10;
            if pv == 0 {
                break;
            }
        }
        port[0] = b':';
        port[1..1 + k].copy_from_slice(&d[5 - k..]);
        pn = 1 + k;
    }
    let mut ok = b.push(b"GET ")
        && b.push(u.path.get())
        && b.push(b" HTTP/1.1\r\nHost: ")
        && b.push(u.host.get())
        && b.push(&port[..pn])
        && b.push(b"\r\nUser-Agent: ")
        && b.push(ua);
    if ok {
        if let Some(cu) = ch_ua {
            ok = b.push(b"\r\nSec-CH-UA: ") && b.push(cu);
        }
    }
    if ok {
        if let Some(cp) = ch_plat {
            ok = b.push(b"\r\nSec-CH-UA-Platform: ") && b.push(cp);
        }
    }
    ok = ok
        && b.push(b"\r\nAccept: ")
        && b.push(accept)
        && b.push(b"\r\nAccept-Language: ")
        && b.push(al)
        && b.push(b"\r\nAccept-Encoding: identity\r\nConnection: close\r\n\r\n");
    if !ok || b.len() > out.len() {
        return None;
    }
    out[..b.len()].copy_from_slice(b.get());
    Some(b.len())
}

/// Format an `application/x-www-form-urlencoded` body from key/value slices into `out`.
pub fn form_urlencode(fields: &[(&[u8], &[u8])], out: &mut [u8]) -> Option<usize> {
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    let mut pos = 0usize;
    let push_enc = |dst: &mut [u8], pos: &mut usize, src: &[u8]| -> bool {
        for &ch in src {
            if ch == b' ' {
                if *pos >= dst.len() {
                    return false;
                }
                dst[*pos] = b'+';
                *pos += 1;
            } else if ch.is_ascii_alphanumeric() || matches!(ch, b'-' | b'_' | b'.' | b'*') {
                if *pos >= dst.len() {
                    return false;
                }
                dst[*pos] = ch;
                *pos += 1;
            } else {
                if *pos + 3 > dst.len() {
                    return false;
                }
                dst[*pos] = b'%';
                dst[*pos + 1] = HEX[(ch >> 4) as usize];
                dst[*pos + 2] = HEX[(ch & 15) as usize];
                *pos += 3;
            }
        }
        true
    };
    for (idx, &(k, v)) in fields.iter().enumerate() {
        if k.is_empty() {
            continue;
        }
        if idx > 0 && pos > 0 {
            if pos >= out.len() {
                return None;
            }
            out[pos] = b'&';
            pos += 1;
        }
        if !push_enc(out, &mut pos, k) {
            return None;
        }
        if pos >= out.len() {
            return None;
        }
        out[pos] = b'=';
        pos += 1;
        if !push_enc(out, &mut pos, v) {
            return None;
        }
    }
    Some(pos)
}

/// Dira 2.5 full HTTP/1.1 request synthesis (`GET`/`POST`, `Accept-Encoding: gzip, deflate`, `Cookie`, `AfriMask`).
pub fn request_with(u: &Url, opts: &ReqOpts<'_>, out: &mut [u8]) -> Option<usize> {
    let mut b: Buf<2048> = Buf::new();
    let mut port = [0u8; 6];
    let mut pn = 0;
    if u.port != if u.https { 443 } else { 80 } {
        let mut pv = u.port;
        let mut d = [0u8; 5];
        let mut k = 0;
        loop {
            d[4 - k] = b'0' + (pv % 10) as u8;
            k += 1;
            pv /= 10;
            if pv == 0 {
                break;
            }
        }
        port[0] = b':';
        port[1..1 + k].copy_from_slice(&d[5 - k..]);
        pn = 1 + k;
    }
    let method_b: &[u8] = match opts.method {
        Method::Get => b"GET ",
        Method::Post => b"POST ",
    };
    let eff = match opts.mask {
        0 => 0,
        5 => ((opts.seed & 3) as u8) + 1,
        m @ 1..=4 => m,
        _ => 0,
    };
    let (ua, al): (&[u8], &[u8]) = if eff == 0 {
        (b"Dira/2.5 (AfriSovera)", b"en-US,en;q=0.9")
    } else {
        let v = ((opts.seed >> 2) % 3) as usize;
        let ua_s: &[u8] = match eff {
            1 => [
                b"Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36".as_slice(),
                b"Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/132.0.0.0 Safari/537.36".as_slice(),
                b"Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36 Edg/131.0.0.0".as_slice(),
            ][v],
            2 => [
                b"Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/18.2 Safari/605.1.15".as_slice(),
                b"Mozilla/5.0 (Macintosh; Intel Mac OS X 14_7_1) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/18.1 Safari/605.1.15".as_slice(),
                b"Mozilla/5.0 (Macintosh; Intel Mac OS X 15_2_0) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/18.2 Safari/605.1.15".as_slice(),
            ][v],
            3 => [
                b"Mozilla/5.0 (iPad; CPU OS 18_2 like Mac OS X) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/18.2 Mobile/15E148 Safari/604.1".as_slice(),
                b"Mozilla/5.0 (iPad; CPU OS 18_1 like Mac OS X) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/18.1 Mobile/15E148 Safari/604.1".as_slice(),
                b"Mozilla/5.0 (iPad; CPU OS 17_7 like Mac OS X) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/17.7 Mobile/15E148 Safari/604.1".as_slice(),
            ][v],
            _ => [
                b"Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36".as_slice(),
                b"Mozilla/5.0 (X11; Linux x86_64; rv:133.0) Gecko/20100101 Firefox/133.0".as_slice(),
                b"Mozilla/5.0 (X11; Ubuntu; Linux x86_64; rv:132.0) Gecko/20100101 Firefox/132.0".as_slice(),
            ][v],
        };
        let al_s: &[u8] = match (opts.seed >> 4) % 3 {
            0 => b"en-US,en;q=0.9",
            1 => b"en-GB,en;q=0.9",
            _ => b"en-US,en;q=0.8",
        };
        (ua_s, al_s)
    };

    let enc: &[u8] = if opts.allow_gzip { b"gzip, deflate" } else { b"identity" };
    let mut ok = b.push(method_b)
        && b.push(u.path.get())
        && b.push(b" HTTP/1.1\r\nHost: ")
        && b.push(u.host.get())
        && b.push(&port[..pn])
        && b.push(b"\r\nUser-Agent: ")
        && b.push(ua)
        && b.push(b"\r\nAccept: ")
        && b.push(opts.accept)
        && b.push(b"\r\nAccept-Language: ")
        && b.push(al)
        && b.push(b"\r\nAccept-Encoding: ")
        && b.push(enc);

    if ok && !opts.cookie.is_empty() && !opts.cookie.iter().any(|&c| c == b'\r' || c == b'\n') {
        ok = b.push(b"\r\nCookie: ") && b.push(opts.cookie);
    }
    if ok && opts.method == Method::Post {
        let mut len_d = [0u8; 10];
        let mut ln = 0usize;
        let mut lv = opts.form_body.len();
        loop {
            len_d[9 - ln] = b'0' + (lv % 10) as u8;
            ln += 1;
            lv /= 10;
            if lv == 0 {
                break;
            }
        }
        ok = b.push(b"\r\nContent-Type: application/x-www-form-urlencoded\r\nContent-Length: ")
            && b.push(&len_d[10 - ln..]);
    }
    ok = ok && b.push(b"\r\nConnection: close\r\n\r\n");
    if ok && opts.method == Method::Post && !opts.form_body.is_empty() {
        ok = b.push(opts.form_body);
    }
    if !ok || b.len() > out.len() {
        return None;
    }
    out[..b.len()].copy_from_slice(b.get());
    Some(b.len())
}
