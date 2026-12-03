//! Dira partitioned RFC 6265 cookie jar (Wave 18 W18-B).
//!
//! Pure code: `#![forbid(unsafe_code)]`, zero allocation, zero unsafe, fixed bounded slots.
//! Partitioned by top-level host AND tied to the active AfriMask persona `(mask_id, mask_seed)`
//! so switching personas or running `AfriMask` reset wipes all session cookies immediately.
#![forbid(unsafe_code)]
#![allow(dead_code)]

use super::url::{Buf, Url};

pub const MAX_COOKIES: usize = 24;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum SameSite {
    Strict,
    Lax,
    None,
}

#[derive(Clone, Copy)]
struct CookieSlot {
    used: bool,
    secure: bool,
    http_only: bool,
    host_only: bool,
    same_site: SameSite,
    seq: u32,
    top_host: Buf<96>,
    domain: Buf<96>,
    path: Buf<64>,
    name: Buf<48>,
    val: Buf<128>,
}

impl CookieSlot {
    const fn empty() -> Self {
        Self {
            used: false,
            secure: false,
            http_only: false,
            host_only: true,
            same_site: SameSite::Lax,
            seq: 0,
            top_host: Buf::new(),
            domain: Buf::new(),
            path: Buf::new(),
            name: Buf::new(),
            val: Buf::new(),
        }
    }

    fn scrub(&mut self) {
        self.used = false;
        self.secure = false;
        self.http_only = false;
        self.host_only = true;
        self.same_site = SameSite::Lax;
        self.seq = 0;
        self.top_host.clear();
        self.domain.clear();
        self.path.clear();
        self.name.clear();
        self.val.clear();
    }
}

/// Partitioned fixed-capacity session cookie store (`~10.8 KiB` in `State`).
pub struct CookieJar {
    slots: [CookieSlot; MAX_COOKIES],
    n: usize,
    seq: u32,
    pub mask_id: u8,
    pub mask_seed: u32,
    pub generation: u32,
}

impl CookieJar {
    pub const fn new() -> Self {
        Self {
            slots: [CookieSlot::empty(); MAX_COOKIES],
            n: 0,
            seq: 0,
            mask_id: 0,
            mask_seed: 0,
            generation: 0,
        }
    }

    /// Number of active cookies currently stored.
    pub fn count(&self) -> usize {
        self.n
    }

    /// Wipe every stored cookie and advance the generation counter.
    pub fn clear(&mut self) {
        for slot in &mut self.slots {
            slot.scrub();
        }
        self.n = 0;
        self.seq = 0;
        self.generation = self.generation.wrapping_add(1);
    }

    /// Synchronize with active `AfriMask` persona `(mask_id, mask_seed)`.
    /// Any persona change wipes all cookies immediately (`true` if cleared).
    pub fn sync_persona(&mut self, mask_id: u8, mask_seed: u32) -> bool {
        if self.mask_id != mask_id || self.mask_seed != mask_seed {
            self.clear();
            self.mask_id = mask_id;
            self.mask_seed = mask_seed;
            return true;
        }
        false
    }

    /// Parse one `Set-Cookie` header value under RFC 6265 security rules and partition key `top_host`.
    /// Returns `true` if stored or deleted cleanly, `false` if rejected.
    pub fn store_set_cookie(&mut self, top_host: &[u8], req_u: &Url, header_val: &[u8]) -> bool {
        if top_host.is_empty() || top_host.len() > 96 || req_u.host.len() == 0 || req_u.host.len() > 96 {
            return false;
        }
        if has_ctrl(top_host) || has_ctrl(header_val) {
            return false;
        }
        let mut parts = header_val.split(|&b| b == b';');
        let Some(first) = parts.next() else {
            return false;
        };
        let Some(eq) = first.iter().position(|&b| b == b'=') else {
            return false;
        };
        let raw_name = trim_ws(&first[..eq]);
        let mut raw_val = trim_ws(&first[eq + 1..]);
        if raw_val.len() >= 2 && raw_val[0] == b'"' && raw_val[raw_val.len() - 1] == b'"' {
            raw_val = &raw_val[1..raw_val.len() - 1];
        }
        if raw_name.is_empty() || raw_name.len() > 48 || raw_val.len() > 128 {
            return false;
        }
        if !raw_name.iter().all(|&b| is_token_byte(b)) {
            return false;
        }
        if raw_val.iter().any(|&b| b == b';' || b < 0x20 || b == 0x7f) {
            return false;
        }

        let mut secure = false;
        let mut http_only = false;
        let mut host_only = true;
        let mut has_domain = false;
        let mut same_site = SameSite::Lax;
        let mut delete = false;
        let mut domain_buf: Buf<96> = Buf::new();
        let req_host = req_u.host.get();
        push_lower(&mut domain_buf, req_host);

        let mut path_buf: Buf<64> = Buf::new();
        default_path(req_u.path.get(), &mut path_buf);

        for attr in parts {
            let attr = trim_ws(attr);
            if attr.is_empty() {
                continue;
            }
            if let Some(a_eq) = attr.iter().position(|&b| b == b'=') {
                let k = trim_ws(&attr[..a_eq]);
                let v = trim_ws(&attr[a_eq + 1..]);
                if eq_ci(k, b"domain") {
                    let dom = v.strip_prefix(b".").unwrap_or(v);
                    if dom.is_empty() || dom.len() > 96 || !domain_matches_request(req_host, dom) {
                        return false;
                    }
                    domain_buf.clear();
                    if !push_lower(&mut domain_buf, dom) {
                        return false;
                    }
                    host_only = false;
                    has_domain = true;
                } else if eq_ci(k, b"path") {
                    if v.starts_with(b"/") && v.len() <= 64 && !v.contains(&b';') {
                        path_buf.clear();
                        if !path_buf.push(v) {
                            return false;
                        }
                    }
                } else if eq_ci(k, b"max-age") {
                    if let Some(secs) = parse_signed_i64(v) {
                        if secs <= 0 {
                            delete = true;
                        }
                    }
                } else if eq_ci(k, b"samesite") {
                    if eq_ci(v, b"strict") {
                        same_site = SameSite::Strict;
                    } else if eq_ci(v, b"lax") {
                        same_site = SameSite::Lax;
                    } else if eq_ci(v, b"none") {
                        same_site = SameSite::None;
                    }
                }
            } else if eq_ci(attr, b"secure") {
                secure = true;
            } else if eq_ci(attr, b"httponly") {
                http_only = true;
            }
        }

        if same_site == SameSite::None && !secure {
            return false;
        }
        if secure && !req_u.https {
            return false;
        }
        if starts_with_ci(raw_name, b"__Secure-") && (!req_u.https || !secure) {
            return false;
        }
        if starts_with_ci(raw_name, b"__Host-") && (!req_u.https || !secure || has_domain || path_buf.get() != b"/") {
            return false;
        }

        let mut top_buf: Buf<96> = Buf::new();
        if !push_lower(&mut top_buf, top_host) {
            return false;
        }

        if delete {
            self.remove_match(top_buf.get(), domain_buf.get(), path_buf.get(), raw_name);
            return true;
        }

        let idx = self.find_or_evict(top_buf.get(), domain_buf.get(), path_buf.get(), raw_name);
        self.seq = self.seq.wrapping_add(1);
        let slot = &mut self.slots[idx];
        let was_used = slot.used;
        slot.scrub();
        slot.used = true;
        slot.secure = secure;
        slot.http_only = http_only;
        slot.host_only = host_only;
        slot.same_site = same_site;
        slot.seq = self.seq;
        let ok = slot.top_host.push(top_buf.get())
            && slot.domain.push(domain_buf.get())
            && slot.path.push(path_buf.get())
            && slot.name.push(raw_name)
            && slot.val.push(raw_val);
        if !ok {
            slot.scrub();
            if was_used && self.n > 0 {
                self.n -= 1;
            }
            return false;
        }
        if !was_used {
            self.n += 1;
        }
        true
    }

    /// Format matching `Cookie` header value (without `Cookie: ` prefix) into `out`.
    pub fn write_cookie_header(
        &self,
        top_host: &[u8],
        req_u: &Url,
        is_top_nav: bool,
        out: &mut [u8],
    ) -> usize {
        if top_host.is_empty() || req_u.host.len() == 0 || has_ctrl(top_host) {
            return 0;
        }
        let req_host = req_u.host.get();
        let req_path = strip_query(req_u.path.get());
        let same_site_top = same_site_hosts(top_host, req_host);
        let mut pos = 0usize;

        for slot in &self.slots {
            if !slot.used {
                continue;
            }
            if !eq_ci(slot.top_host.get(), top_host) {
                continue;
            }
            if slot.secure && !req_u.https {
                continue;
            }
            if slot.host_only {
                if !eq_ci(slot.domain.get(), req_host) {
                    continue;
                }
            } else if !domain_matches_host(req_host, slot.domain.get()) {
                continue;
            }
            if !path_matches(req_path, slot.path.get()) {
                continue;
            }
            match slot.same_site {
                SameSite::Strict => {
                    if !same_site_top {
                        continue;
                    }
                }
                SameSite::Lax => {
                    if !same_site_top && !is_top_nav {
                        continue;
                    }
                }
                SameSite::None => {}
            }

            let need = slot.name.len() + 1 + slot.val.len() + if pos > 0 { 2 } else { 0 };
            if pos + need > out.len() {
                break;
            }
            if pos > 0 {
                out[pos] = b';';
                out[pos + 1] = b' ';
                pos += 2;
            }
            let nb = slot.name.get();
            out[pos..pos + nb.len()].copy_from_slice(nb);
            pos += nb.len();
            out[pos] = b'=';
            pos += 1;
            let vb = slot.val.get();
            out[pos..pos + vb.len()].copy_from_slice(vb);
            pos += vb.len();
        }
        pos
    }

    fn remove_match(&mut self, top: &[u8], dom: &[u8], path: &[u8], name: &[u8]) {
        for slot in &mut self.slots {
            if slot.used
                && eq_ci(slot.top_host.get(), top)
                && eq_ci(slot.domain.get(), dom)
                && slot.path.get() == path
                && slot.name.get() == name
            {
                slot.scrub();
                if self.n > 0 {
                    self.n -= 1;
                }
            }
        }
    }

    fn find_or_evict(&self, top: &[u8], dom: &[u8], path: &[u8], name: &[u8]) -> usize {
        for (i, slot) in self.slots.iter().enumerate() {
            if slot.used
                && eq_ci(slot.top_host.get(), top)
                && eq_ci(slot.domain.get(), dom)
                && slot.path.get() == path
                && slot.name.get() == name
            {
                return i;
            }
        }
        if let Some(i) = self.slots.iter().position(|s| !s.used) {
            return i;
        }
        let mut oldest = 0usize;
        let mut min_seq = self.slots[0].seq;
        for (i, slot) in self.slots.iter().enumerate().skip(1) {
            if slot.seq < min_seq {
                min_seq = slot.seq;
                oldest = i;
            }
        }
        oldest
    }
}

fn default_path(req_path: &[u8], out: &mut Buf<64>) {
    let p = strip_query(req_path);
    if !p.starts_with(b"/") || p == b"/" {
        let _ = out.push(b"/");
        return;
    }
    let last_slash = p.iter().rposition(|&b| b == b'/').unwrap_or(0);
    let prefix = if last_slash == 0 { b"/" } else { &p[..last_slash] };
    if !out.push(&prefix[..prefix.len().min(64)]) {
        out.clear();
        let _ = out.push(b"/");
    }
}

fn strip_query(path: &[u8]) -> &[u8] {
    let q = path.iter().position(|&b| b == b'?').unwrap_or(path.len());
    let f = path[..q].iter().position(|&b| b == b'#').unwrap_or(q);
    if f == 0 { b"/" } else { &path[..f] }
}

fn path_matches(req_path: &[u8], cookie_path: &[u8]) -> bool {
    if cookie_path.is_empty() || cookie_path == b"/" {
        return true;
    }
    if req_path.len() < cookie_path.len() {
        return false;
    }
    if !req_path.starts_with(cookie_path) {
        return false;
    }
    req_path.len() == cookie_path.len()
        || cookie_path.ends_with(b"/")
        || req_path[cookie_path.len()] == b'/'
}

fn looks_like_ipv4(h: &[u8]) -> bool {
    let mut dots = 0usize;
    let mut digits = false;
    for &b in h {
        if b == b'.' {
            dots += 1;
        } else if b.is_ascii_digit() {
            digits = true;
        } else {
            return false;
        }
    }
    digits && dots == 3
}

/// Strict domain matching for `Set-Cookie` (`Domain=` attribute):
/// blocks top-level public labels without a dot (e.g. `com`, `local`, `org`) and IP literals,
/// and requires exact host or dotted subdomain ownership.
fn domain_matches_request(req_host: &[u8], attr_dom: &[u8]) -> bool {
    if attr_dom.is_empty() || looks_like_ipv4(req_host) || looks_like_ipv4(attr_dom) {
        return false;
    }
    if !attr_dom.contains(&b'.') || attr_dom.starts_with(b".") || attr_dom.ends_with(b".") {
        return false;
    }
    domain_matches_host(req_host, attr_dom)
}

fn domain_matches_host(req_host: &[u8], dom: &[u8]) -> bool {
    if eq_ci(req_host, dom) {
        return true;
    }
    if req_host.len() <= dom.len() + 1 {
        return false;
    }
    let off = req_host.len() - dom.len();
    req_host[off - 1] == b'.' && eq_ci(&req_host[off..], dom)
}

fn same_site_hosts(a: &[u8], b: &[u8]) -> bool {
    eq_ci(a, b) || domain_matches_host(a, b) || domain_matches_host(b, a)
}

fn parse_signed_i64(s: &[u8]) -> Option<i64> {
    if s.is_empty() {
        return None;
    }
    let (neg, rest) = if s[0] == b'-' { (true, &s[1..]) } else { (false, s) };
    if rest.is_empty() || !rest.iter().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let mut v = 0i64;
    for &b in rest {
        v = v.saturating_mul(10).saturating_add((b - b'0') as i64);
    }
    Some(if neg { -v } else { v })
}

fn has_ctrl(s: &[u8]) -> bool {
    s.iter().any(|&b| b < 0x20 || b == 0x7f)
}

fn is_token_byte(b: u8) -> bool {
    b > 0x20
        && b < 0x7f
        && !matches!(
            b,
            b'(' | b')' | b'<' | b'>' | b'@' | b',' | b';' | b':' | b'\\' | b'"' | b'/' | b'[' | b']' | b'?' | b'=' | b'{' | b'}'
        )
}

fn trim_ws(s: &[u8]) -> &[u8] {
    let a = s.iter().position(|&b| !b.is_ascii_whitespace()).unwrap_or(s.len());
    let e = s.iter().rposition(|&b| !b.is_ascii_whitespace()).map(|i| i + 1).unwrap_or(a);
    &s[a..e.max(a)]
}

fn push_lower<const N: usize>(out: &mut Buf<N>, s: &[u8]) -> bool {
    for &b in s {
        if !out.push_byte(b.to_ascii_lowercase()) {
            return false;
        }
    }
    true
}

fn eq_ci(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && a.iter().zip(b).all(|(x, y)| x.to_ascii_lowercase() == y.to_ascii_lowercase())
}

fn starts_with_ci(s: &[u8], prefix: &[u8]) -> bool {
    s.len() >= prefix.len() && eq_ci(&s[..prefix.len()], prefix)
}
