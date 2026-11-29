//! Pure `#![no_std]` `#![forbid(unsafe_code)]` wire parsers and encoders for `AFR-0012` `AfriRelay` / `AfriIngress`.
//! Zero external crate dependencies, zero heap allocations, zero panics on untrusted network bytes.
#![no_std]
#![forbid(unsafe_code)]

pub const RELAY_PROLOGUE_PREFIX: &[u8; 21] = b"AFRISOVERA-RELAY-V1\0\x04";
pub const RELAY_PROLOGUE_LEN: usize = 29;
pub const MAX_TLS_CLIENT_HELLO: usize = 4096;
pub const MAX_HTTP_HEADER: usize = 4096;
pub const MAX_HOST_LEN: usize = 253;
pub const MAX_RELAY_FRAME: usize = 16_384;
pub const MAX_RELAY_DATA_PAYLOAD: usize = MAX_RELAY_FRAME - 5;
pub const DEFAULT_INIT_WINDOW: u32 = 65_536;
pub const MAX_WINDOW_CREDIT: u32 = 262_144;
pub const MAX_ACL_DOMAINS: usize = 16;
pub const MAX_ACL_PEERS: usize = 16;

pub const CAP_BIT_HTTPS_443: u16 = 1 << 0;
pub const CAP_BIT_ACME_80: u16 = 1 << 1;

pub const PROTO_TLS_443: u8 = 0x01;
pub const PROTO_HTTP_80_ACME: u8 = 0x02;

pub const FRAME_CLOSE: u8 = 0x06;
pub const FRAME_RELAY_REGISTER: u8 = 0x10;
pub const FRAME_RELAY_OPEN: u8 = 0x11;
pub const FRAME_RELAY_DATA: u8 = 0x12;
pub const FRAME_RELAY_WINDOW: u8 = 0x13;
pub const FRAME_RELAY_CLOSE: u8 = 0x14;
pub const FRAME_RELAY_PING: u8 = 0x15;
pub const FRAME_RELAY_PONG: u8 = 0x16;

pub const CLOSE_NORMAL: u8 = 0x00;
pub const CLOSE_NOISE_FAILURE: u8 = 0x01;
pub const CLOSE_MALFORMED: u8 = 0x02;
pub const CLOSE_BUDGET_EXCEEDED: u8 = 0x05;
pub const CLOSE_UNAUTHORIZED_DOMAIN: u8 = 0x07;
pub const CLOSE_STALE_EPOCH: u8 = 0x08;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ProtoErr {
    BadHostname,
    BadAclPattern,
    TooManyDomains,
    TooManyPeers,
    BadFrame,
    TooLarge,
}

/// Build the exact 29-byte AFR-0012 Noise KK prologue:
/// `"AFRISOVERA-RELAY-V1\0" (20 B) || 0x04 (1 B) || u64le(session_epoch) (8 B)`.
pub fn build_prologue(session_epoch: u64) -> [u8; RELAY_PROLOGUE_LEN] {
    let mut out = [0u8; RELAY_PROLOGUE_LEN];
    out[..21].copy_from_slice(RELAY_PROLOGUE_PREFIX);
    out[21..29].copy_from_slice(&session_epoch.to_le_bytes());
    out
}

/// Strict lowercase ASCII DNS hostname normalizer (`<= 253` bytes).
/// Rejects empty names, `..`, leading/trailing dots or hyphens, whitespace, NUL, control bytes,
/// wildcards, slashes, and labels > 63 bytes.
pub fn normalize_hostname(raw: &[u8], out: &mut [u8; MAX_HOST_LEN]) -> Option<usize> {
    if raw.is_empty() || raw.len() > MAX_HOST_LEN {
        return None;
    }
    let mut label_len = 0usize;
    let mut prev_dot = true;
    let mut last_byte = 0u8;
    for (i, &b) in raw.iter().enumerate() {
        if b == b'.' {
            if prev_dot || label_len == 0 || last_byte == b'-' {
                return None;
            }
            out[i] = b'.';
            label_len = 0;
            prev_dot = true;
            last_byte = b;
            continue;
        }
        let lower = if b.is_ascii_uppercase() { b + 32 } else { b };
        let ok = lower.is_ascii_lowercase() || lower.is_ascii_digit() || lower == b'-';
        if !ok {
            return None;
        }
        if prev_dot && lower == b'-' {
            return None;
        }
        label_len += 1;
        if label_len > 63 {
            return None;
        }
        out[i] = lower;
        prev_dot = false;
        last_byte = lower;
    }
    if prev_dot || last_byte == b'-' {
        return None;
    }
    Some(raw.len())
}

/// Normalize an HTTP `Host:` header value, stripping an optional valid `:port` suffix.
pub fn normalize_host_header(raw: &[u8], out: &mut [u8; MAX_HOST_LEN]) -> Option<usize> {
    let trimmed = trim_ascii_ows(raw);
    if trimmed.is_empty() {
        return None;
    }
    if let Some(colon) = trimmed.iter().position(|&b| b == b':') {
        let host_part = &trimmed[..colon];
        let port_part = &trimmed[colon + 1..];
        if port_part.is_empty() || port_part.len() > 5 {
            return None;
        }
        let mut pval: u32 = 0;
        for &d in port_part {
            if !d.is_ascii_digit() {
                return None;
            }
            pval = pval * 10 + (d - b'0') as u32;
        }
        if pval == 0 || pval > 65535 {
            return None;
        }
        normalize_hostname(host_part, out)
    } else {
        normalize_hostname(trimmed, out)
    }
}

/// Normalize a relay ACL pattern: exact hostname or `*.<domain>` with at least one dot in `<domain>`.
/// Rejects bare `*` or `*.*`.
pub fn normalize_acl_pattern(raw: &[u8], out: &mut [u8; MAX_HOST_LEN + 2]) -> Option<usize> {
    if let Some(rest) = raw.strip_prefix(b"*.") {
        if !rest.contains(&b'.') {
            return None;
        }
        let mut host = [0u8; MAX_HOST_LEN];
        let n = normalize_hostname(rest, &mut host)?;
        out[0] = b'*';
        out[1] = b'.';
        out[2..2 + n].copy_from_slice(&host[..n]);
        Some(2 + n)
    } else {
        let mut host = [0u8; MAX_HOST_LEN];
        let n = normalize_hostname(raw, &mut host)?;
        out[..n].copy_from_slice(&host[..n]);
        Some(n)
    }
}

/// Check whether normalized `host` matches normalized ACL `pattern`.
pub fn domain_matches_pattern(pattern: &[u8], host: &[u8]) -> bool {
    if pattern.is_empty() || host.is_empty() {
        return false;
    }
    if let Some(suffix) = pattern.strip_prefix(b"*") {
        // suffix starts with '.' (from "*.domain")
        if !suffix.starts_with(b".") || host.len() <= suffix.len() {
            return false;
        }
        let prefix_len = host.len() - suffix.len();
        let prefix = &host[..prefix_len];
        !prefix.is_empty()
            && !prefix.starts_with(b".")
            && !prefix.ends_with(b".")
            && &host[prefix_len..] == suffix
    } else {
        pattern == host
    }
}

#[derive(Clone, Copy)]
struct AclDomain {
    bytes: [u8; MAX_HOST_LEN + 2],
    len: u16,
}

impl AclDomain {
    const fn empty() -> Self {
        Self { bytes: [0; MAX_HOST_LEN + 2], len: 0 }
    }
}

#[derive(Clone, Copy)]
struct AclPeer {
    used: bool,
    pk: [u8; 32],
    domains: [AclDomain; MAX_ACL_DOMAINS],
    n_domains: usize,
}

impl AclPeer {
    const fn empty() -> Self {
        Self {
            used: false,
            pk: [0; 32],
            domains: [AclDomain::empty(); MAX_ACL_DOMAINS],
            n_domains: 0,
        }
    }
}

/// Relay-side `(peer_static_x25519_pk -> allowed_domains)` authorization ACL.
pub struct RelayAcl {
    peers: [AclPeer; MAX_ACL_PEERS],
}

impl RelayAcl {
    pub const fn new() -> Self {
        Self { peers: [AclPeer::empty(); MAX_ACL_PEERS] }
    }

    pub fn clear(&mut self) {
        for p in &mut self.peers {
            p.used = false;
            p.pk = [0; 32];
            p.n_domains = 0;
        }
    }

    pub fn add_peer(&mut self, pk: [u8; 32], domains: &[&[u8]]) -> Result<(), ProtoErr> {
        if pk == [0u8; 32] || domains.is_empty() || domains.len() > MAX_ACL_DOMAINS {
            return Err(ProtoErr::TooManyDomains);
        }
        let mut parsed = [AclDomain::empty(); MAX_ACL_DOMAINS];
        for (i, d) in domains.iter().enumerate() {
            let n = normalize_acl_pattern(d, &mut parsed[i].bytes).ok_or(ProtoErr::BadAclPattern)?;
            parsed[i].len = n as u16;
        }
        let slot = if let Some(existing) = self.peers.iter_mut().find(|p| p.used && p.pk == pk) {
            existing
        } else {
            self.peers.iter_mut().find(|p| !p.used).ok_or(ProtoErr::TooManyPeers)?
        };
        slot.used = true;
        slot.pk = pk;
        slot.domains = parsed;
        slot.n_domains = domains.len();
        Ok(())
    }

    pub fn permits(&self, pk: &[u8; 32], host: &[u8]) -> bool {
        let mut norm = [0u8; MAX_HOST_LEN];
        let Some(hn) = normalize_hostname(host, &mut norm) else {
            return false;
        };
        let Some(peer) = self.peers.iter().find(|p| p.used && &p.pk == pk) else {
            return false;
        };
        peer.domains[..peer.n_domains]
            .iter()
            .any(|d| domain_matches_pattern(&d.bytes[..d.len as usize], &norm[..hn]))
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum SniVerdict {
    Forward { host: [u8; MAX_HOST_LEN], host_len: u8, raw_prefix_len: usize },
    NeedMore,
    Drop,
}

impl SniVerdict {
    pub fn host_bytes(&self) -> Option<&[u8]> {
        match self {
            SniVerdict::Forward { host, host_len, .. } => Some(&host[..*host_len as usize]),
            _ => None,
        }
    }
}

/// Inspect initial bytes on `:443` for a TLS Record `0x16` (`0x0301..=0x0304`, `<= 4096` B)
/// carrying a `ClientHello` (`0x01`) with an ASCII `server_name` (`0x0000`) extension.
pub fn parse_tls_sni(buf: &[u8]) -> SniVerdict {
    if buf.len() < 5 {
        return SniVerdict::NeedMore;
    }
    if buf[0] != 0x16 {
        return SniVerdict::Drop;
    }
    let rec_ver = u16::from_be_bytes([buf[1], buf[2]]);
    if !(0x0301..=0x0304).contains(&rec_ver) {
        return SniVerdict::Drop;
    }
    let rec_len = u16::from_be_bytes([buf[3], buf[4]]) as usize;
    if rec_len < 4 || 5 + rec_len > MAX_TLS_CLIENT_HELLO {
        return SniVerdict::Drop;
    }
    if buf.len() < 5 + rec_len {
        return SniVerdict::NeedMore;
    }
    let hs = &buf[5..5 + rec_len];
    if hs[0] != 0x01 {
        return SniVerdict::Drop;
    }
    let hs_len = ((hs[1] as usize) << 16) | ((hs[2] as usize) << 8) | (hs[3] as usize);
    if hs_len < 38 || 4 + hs_len > hs.len() {
        return SniVerdict::Drop;
    }
    let body = &hs[4..4 + hs_len];
    let client_ver = u16::from_be_bytes([body[0], body[1]]);
    if !(0x0300..=0x0304).contains(&client_ver) {
        return SniVerdict::Drop;
    }
    let mut pos = 2 + 32; // version + random
    if pos >= body.len() {
        return SniVerdict::Drop;
    }
    let sid_len = body[pos] as usize;
    pos += 1;
    if sid_len > 32 || pos + sid_len + 2 > body.len() {
        return SniVerdict::Drop;
    }
    pos += sid_len;
    let cs_len = u16::from_be_bytes([body[pos], body[pos + 1]]) as usize;
    pos += 2;
    if cs_len < 2 || cs_len % 2 != 0 || pos + cs_len + 1 > body.len() {
        return SniVerdict::Drop;
    }
    pos += cs_len;
    let comp_len = body[pos] as usize;
    pos += 1;
    if comp_len < 1 || pos + comp_len + 2 > body.len() {
        return SniVerdict::Drop;
    }
    pos += comp_len;
    let ext_total = u16::from_be_bytes([body[pos], body[pos + 1]]) as usize;
    pos += 2;
    if pos + ext_total > body.len() {
        return SniVerdict::Drop;
    }
    let exts = &body[pos..pos + ext_total];
    let mut ep = 0usize;
    let mut found_host = [0u8; MAX_HOST_LEN];
    let mut found_len: Option<usize> = None;
    while ep < exts.len() {
        if ep + 4 > exts.len() {
            return SniVerdict::Drop;
        }
        let etype = u16::from_be_bytes([exts[ep], exts[ep + 1]]);
        let elen = u16::from_be_bytes([exts[ep + 2], exts[ep + 3]]) as usize;
        ep += 4;
        if ep + elen > exts.len() {
            return SniVerdict::Drop;
        }
        let eval = &exts[ep..ep + elen];
        ep += elen;
        if etype == 0x0000 {
            if eval.len() < 2 {
                return SniVerdict::Drop;
            }
            let list_len = u16::from_be_bytes([eval[0], eval[1]]) as usize;
            if 2 + list_len != eval.len() {
                return SniVerdict::Drop;
            }
            let mut sp = 2usize;
            while sp < eval.len() {
                if sp + 3 > eval.len() {
                    return SniVerdict::Drop;
                }
                let ntype = eval[sp];
                let nlen = u16::from_be_bytes([eval[sp + 1], eval[sp + 2]]) as usize;
                sp += 3;
                if sp + nlen > eval.len() {
                    return SniVerdict::Drop;
                }
                if ntype == 0x00 {
                    if found_len.is_some() {
                        return SniVerdict::Drop;
                    }
                    let Some(hn) = normalize_hostname(&eval[sp..sp + nlen], &mut found_host) else {
                        return SniVerdict::Drop;
                    };
                    found_len = Some(hn);
                }
                sp += nlen;
            }
        }
    }
    match found_len {
        Some(hn) => SniVerdict::Forward { host: found_host, host_len: hn as u8, raw_prefix_len: 5 + rec_len },
        None => SniVerdict::Drop,
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Http80Verdict {
    AcmeChallenge {
        host: [u8; MAX_HOST_LEN],
        host_len: u8,
        token_len: u8,
        header_end: usize,
    },
    RedirectHttps {
        host: [u8; MAX_HOST_LEN],
        host_len: u8,
        path: [u8; 256],
        path_len: u16,
    },
    NeedMore,
    Drop,
}

fn trim_ascii_ows(mut s: &[u8]) -> &[u8] {
    while let Some((&first, rest)) = s.split_first() {
        if first == b' ' || first == b'\t' {
            s = rest;
        } else {
            break;
        }
    }
    while let Some((&last, rest)) = s.split_last() {
        if last == b' ' || last == b'\t' {
            s = rest;
        } else {
            break;
        }
    }
    s
}

fn is_valid_acme_token(tok: &[u8]) -> bool {
    (16..=128).contains(&tok.len())
        && tok.iter().all(|&b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

/// Classify initial port-80 HTTP bytes as an ACME `HTTP-01` challenge forward vs `RedirectHttps`.
pub fn classify_http_80(buf: &[u8]) -> Http80Verdict {
    let scan = &buf[..buf.len().min(MAX_HTTP_HEADER)];
    let Some(hdr_idx) = scan.windows(4).position(|w| w == b"\r\n\r\n") else {
        return if buf.len() >= MAX_HTTP_HEADER {
            Http80Verdict::Drop
        } else {
            Http80Verdict::NeedMore
        };
    };
    let header_end = hdr_idx + 4;
    let hdr = &scan[..hdr_idx];
    let mut lines = hdr.split(|&b| b == b'\n');
    let Some(req_line_raw) = lines.next() else {
        return Http80Verdict::Drop;
    };
    let req_line = req_line_raw.strip_suffix(b"\r").unwrap_or(req_line_raw);
    let mut parts = req_line.split(|&b| b == b' ');
    let (Some(method), Some(target), Some(ver)) = (parts.next(), parts.next(), parts.next()) else {
        return Http80Verdict::Drop;
    };
    if parts.next().is_some() {
        return Http80Verdict::Drop;
    }
    if method != b"GET" && method != b"HEAD" {
        return Http80Verdict::Drop;
    }
    if ver != b"HTTP/1.1" && ver != b"HTTP/1.0" {
        return Http80Verdict::Drop;
    }
    if !target.starts_with(b"/")
        || target.len() > 256
        || target.iter().any(|&b| b <= 0x20 || b >= 0x7F)
    {
        return Http80Verdict::Drop;
    }

    let mut host = [0u8; MAX_HOST_LEN];
    let mut host_len: Option<usize> = None;
    for line_raw in lines {
        let line = line_raw.strip_suffix(b"\r").unwrap_or(line_raw);
        if line.is_empty() {
            continue;
        }
        let Some(colon) = line.iter().position(|&b| b == b':') else {
            return Http80Verdict::Drop;
        };
        let name = &line[..colon];
        let val = &line[colon + 1..];
        if name.eq_ignore_ascii_case(b"host") {
            if host_len.is_some() {
                return Http80Verdict::Drop;
            }
            let Some(hn) = normalize_host_header(val, &mut host) else {
                return Http80Verdict::Drop;
            };
            host_len = Some(hn);
        }
    }
    let Some(hn) = host_len else {
        return Http80Verdict::Drop;
    };

    const ACME_PFX: &[u8] = b"/.well-known/acme-challenge/";
    if let Some(tok) = target.strip_prefix(ACME_PFX) {
        if is_valid_acme_token(tok) {
            return Http80Verdict::AcmeChallenge {
                host,
                host_len: hn as u8,
                token_len: tok.len() as u8,
                header_end,
            };
        }
        return Http80Verdict::Drop;
    }

    let mut path = [0u8; 256];
    path[..target.len()].copy_from_slice(target);
    Http80Verdict::RedirectHttps {
        host,
        host_len: hn as u8,
        path,
        path_len: target.len() as u16,
    }
}

/// Format an HTTP/1.1 301 HTTPS redirect response for port 80 non-ACME traffic.
pub fn format_https_redirect(host: &[u8], path: &[u8], out: &mut [u8]) -> Option<usize> {
    let mut norm = [0u8; MAX_HOST_LEN];
    let hn = normalize_hostname(host, &mut norm)?;
    if !path.starts_with(b"/") || path.len() > 256 || path.iter().any(|&b| b <= 0x20 || b >= 0x7F) {
        return None;
    }
    let p1 = b"HTTP/1.1 301 Moved Permanently\r\nLocation: https://";
    let p2 = b"\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";
    let total = p1.len() + hn + path.len() + p2.len();
    if out.len() < total {
        return None;
    }
    let mut pos = 0;
    out[pos..pos + p1.len()].copy_from_slice(p1);
    pos += p1.len();
    out[pos..pos + hn].copy_from_slice(&norm[..hn]);
    pos += hn;
    out[pos..pos + path.len()].copy_from_slice(path);
    pos += path.len();
    out[pos..pos + p2.len()].copy_from_slice(p2);
    Some(total)
}

/// Decoded `AFR-0012` multiplex frame (`0x06`, `0x10..=0x16`).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum RelayFrame<'a> {
    Close { reason: u8 },
    Register { session_epoch: u64, caps_bitmap: u16, n_domains: u8, domains_tlv: &'a [u8] },
    Open { stream_id: u32, proto: u8, dst_port: u16, init_window: u32, sni: &'a [u8] },
    Data { stream_id: u32, data: &'a [u8] },
    Window { stream_id: u32, credit_bytes: u32 },
    StreamClose { stream_id: u32, reason: u8 },
    Ping { seq: u64, uptime_ms: u64 },
    Pong { seq: u64, uptime_ms: u64 },
}

/// Iterate validated domains inside `RelayFrame::Register::domains_tlv`.
pub struct DomainIter<'a> {
    rest: &'a [u8],
    rem: u8,
}

impl<'a> Iterator for DomainIter<'a> {
    type Item = &'a [u8];

    fn next(&mut self) -> Option<Self::Item> {
        if self.rem == 0 || self.rest.is_empty() {
            return None;
        }
        let len = self.rest[0] as usize;
        if 1 + len > self.rest.len() {
            self.rem = 0;
            return None;
        }
        let dom = &self.rest[1..1 + len];
        self.rest = &self.rest[1 + len..];
        self.rem -= 1;
        Some(dom)
    }
}

pub fn iter_register_domains<'a>(n_domains: u8, domains_tlv: &'a [u8]) -> DomainIter<'a> {
    DomainIter { rest: domains_tlv, rem: n_domains }
}

/// Decode and strictly validate an `AFR-0012` decrypted multiplex frame (`1..=16,384` bytes).
pub fn decode_relay_frame(buf: &[u8]) -> Result<RelayFrame<'_>, ProtoErr> {
    if buf.is_empty() || buf.len() > MAX_RELAY_FRAME {
        return Err(ProtoErr::BadFrame);
    }
    match buf[0] {
        FRAME_CLOSE => {
            if buf.len() != 2 {
                return Err(ProtoErr::BadFrame);
            }
            Ok(RelayFrame::Close { reason: buf[1] })
        }
        FRAME_RELAY_REGISTER => {
            if buf.len() < 12 {
                return Err(ProtoErr::BadFrame);
            }
            let session_epoch = u64::from_le_bytes(buf[1..9].try_into().map_err(|_| ProtoErr::BadFrame)?);
            let caps_bitmap = u16::from_le_bytes([buf[9], buf[10]]);
            let n_domains = buf[11];
            if n_domains == 0 || (n_domains as usize) > MAX_ACL_DOMAINS {
                return Err(ProtoErr::BadFrame);
            }
            let tlv = &buf[12..];
            let mut pos = 0usize;
            let mut norm = [0u8; MAX_HOST_LEN];
            for _ in 0..n_domains {
                if pos >= tlv.len() {
                    return Err(ProtoErr::BadFrame);
                }
                let dlen = tlv[pos] as usize;
                pos += 1;
                if dlen == 0 || dlen > MAX_HOST_LEN || pos + dlen > tlv.len() {
                    return Err(ProtoErr::BadFrame);
                }
                if normalize_hostname(&tlv[pos..pos + dlen], &mut norm).is_none() {
                    return Err(ProtoErr::BadHostname);
                }
                pos += dlen;
            }
            if pos != tlv.len() {
                return Err(ProtoErr::BadFrame);
            }
            Ok(RelayFrame::Register { session_epoch, caps_bitmap, n_domains, domains_tlv: tlv })
        }
        FRAME_RELAY_OPEN => {
            if buf.len() < 14 {
                return Err(ProtoErr::BadFrame);
            }
            let stream_id = u32::from_le_bytes([buf[1], buf[2], buf[3], buf[4]]);
            if stream_id == 0 {
                return Err(ProtoErr::BadFrame);
            }
            let proto = buf[5];
            if proto != PROTO_TLS_443 && proto != PROTO_HTTP_80_ACME {
                return Err(ProtoErr::BadFrame);
            }
            let dst_port = u16::from_le_bytes([buf[6], buf[7]]);
            if (proto == PROTO_TLS_443 && dst_port != 443) || (proto == PROTO_HTTP_80_ACME && dst_port != 80) {
                return Err(ProtoErr::BadFrame);
            }
            let init_window = u32::from_le_bytes([buf[8], buf[9], buf[10], buf[11]]);
            if init_window == 0 || init_window > MAX_WINDOW_CREDIT {
                return Err(ProtoErr::BadFrame);
            }
            let sni_len = u16::from_le_bytes([buf[12], buf[13]]) as usize;
            if sni_len == 0 || sni_len > MAX_HOST_LEN || 14 + sni_len != buf.len() {
                return Err(ProtoErr::BadFrame);
            }
            let sni = &buf[14..];
            let mut norm = [0u8; MAX_HOST_LEN];
            if normalize_hostname(sni, &mut norm).is_none() {
                return Err(ProtoErr::BadHostname);
            }
            Ok(RelayFrame::Open { stream_id, proto, dst_port, init_window, sni })
        }
        FRAME_RELAY_DATA => {
            if buf.len() < 6 {
                return Err(ProtoErr::BadFrame);
            }
            let stream_id = u32::from_le_bytes([buf[1], buf[2], buf[3], buf[4]]);
            if stream_id == 0 {
                return Err(ProtoErr::BadFrame);
            }
            Ok(RelayFrame::Data { stream_id, data: &buf[5..] })
        }
        FRAME_RELAY_WINDOW => {
            if buf.len() != 9 {
                return Err(ProtoErr::BadFrame);
            }
            let stream_id = u32::from_le_bytes([buf[1], buf[2], buf[3], buf[4]]);
            let credit_bytes = u32::from_le_bytes([buf[5], buf[6], buf[7], buf[8]]);
            if stream_id == 0 || credit_bytes == 0 || credit_bytes > MAX_WINDOW_CREDIT {
                return Err(ProtoErr::BadFrame);
            }
            Ok(RelayFrame::Window { stream_id, credit_bytes })
        }
        FRAME_RELAY_CLOSE => {
            if buf.len() != 6 {
                return Err(ProtoErr::BadFrame);
            }
            let stream_id = u32::from_le_bytes([buf[1], buf[2], buf[3], buf[4]]);
            if stream_id == 0 {
                return Err(ProtoErr::BadFrame);
            }
            Ok(RelayFrame::StreamClose { stream_id, reason: buf[5] })
        }
        FRAME_RELAY_PING | FRAME_RELAY_PONG => {
            if buf.len() != 17 {
                return Err(ProtoErr::BadFrame);
            }
            let seq = u64::from_le_bytes(buf[1..9].try_into().map_err(|_| ProtoErr::BadFrame)?);
            let uptime_ms = u64::from_le_bytes(buf[9..17].try_into().map_err(|_| ProtoErr::BadFrame)?);
            if buf[0] == FRAME_RELAY_PING {
                Ok(RelayFrame::Ping { seq, uptime_ms })
            } else {
                Ok(RelayFrame::Pong { seq, uptime_ms })
            }
        }
        _ => Err(ProtoErr::BadFrame),
    }
}

pub fn encode_close(reason: u8, out: &mut [u8]) -> Option<usize> {
    if out.len() < 2 {
        return None;
    }
    out[0] = FRAME_CLOSE;
    out[1] = reason;
    Some(2)
}

pub fn encode_register(session_epoch: u64, caps_bitmap: u16, domains: &[&[u8]], out: &mut [u8]) -> Option<usize> {
    if domains.is_empty() || domains.len() > MAX_ACL_DOMAINS || out.len() < 12 {
        return None;
    }
    out[0] = FRAME_RELAY_REGISTER;
    out[1..9].copy_from_slice(&session_epoch.to_le_bytes());
    out[9..11].copy_from_slice(&caps_bitmap.to_le_bytes());
    out[11] = domains.len() as u8;
    let mut pos = 12usize;
    let mut norm = [0u8; MAX_HOST_LEN];
    for d in domains {
        let n = normalize_hostname(d, &mut norm)?;
        if pos + 1 + n > out.len() || pos + 1 + n > MAX_RELAY_FRAME {
            return None;
        }
        out[pos] = n as u8;
        out[pos + 1..pos + 1 + n].copy_from_slice(&norm[..n]);
        pos += 1 + n;
    }
    Some(pos)
}

pub fn encode_open(stream_id: u32, proto: u8, dst_port: u16, init_window: u32, sni: &[u8], out: &mut [u8]) -> Option<usize> {
    if stream_id == 0 || init_window == 0 || init_window > MAX_WINDOW_CREDIT {
        return None;
    }
    if (proto != PROTO_TLS_443 && proto != PROTO_HTTP_80_ACME)
        || (proto == PROTO_TLS_443 && dst_port != 443)
        || (proto == PROTO_HTTP_80_ACME && dst_port != 80)
    {
        return None;
    }
    let mut norm = [0u8; MAX_HOST_LEN];
    let hn = normalize_hostname(sni, &mut norm)?;
    let total = 14 + hn;
    if total > out.len() || total > MAX_RELAY_FRAME {
        return None;
    }
    out[0] = FRAME_RELAY_OPEN;
    out[1..5].copy_from_slice(&stream_id.to_le_bytes());
    out[5] = proto;
    out[6..8].copy_from_slice(&dst_port.to_le_bytes());
    out[8..12].copy_from_slice(&init_window.to_le_bytes());
    out[12..14].copy_from_slice(&(hn as u16).to_le_bytes());
    out[14..14 + hn].copy_from_slice(&norm[..hn]);
    Some(total)
}

pub fn encode_data(stream_id: u32, data: &[u8], out: &mut [u8]) -> Option<usize> {
    if stream_id == 0 || data.is_empty() || data.len() > MAX_RELAY_DATA_PAYLOAD || out.len() < 5 + data.len() {
        return None;
    }
    out[0] = FRAME_RELAY_DATA;
    out[1..5].copy_from_slice(&stream_id.to_le_bytes());
    out[5..5 + data.len()].copy_from_slice(data);
    Some(5 + data.len())
}

pub fn encode_window(stream_id: u32, credit_bytes: u32, out: &mut [u8]) -> Option<usize> {
    if stream_id == 0 || credit_bytes == 0 || credit_bytes > MAX_WINDOW_CREDIT || out.len() < 9 {
        return None;
    }
    out[0] = FRAME_RELAY_WINDOW;
    out[1..5].copy_from_slice(&stream_id.to_le_bytes());
    out[5..9].copy_from_slice(&credit_bytes.to_le_bytes());
    Some(9)
}

pub fn encode_stream_close(stream_id: u32, reason: u8, out: &mut [u8]) -> Option<usize> {
    if stream_id == 0 || out.len() < 6 {
        return None;
    }
    out[0] = FRAME_RELAY_CLOSE;
    out[1..5].copy_from_slice(&stream_id.to_le_bytes());
    out[5] = reason;
    Some(6)
}

pub fn encode_ping(pong: bool, seq: u64, uptime_ms: u64, out: &mut [u8]) -> Option<usize> {
    if out.len() < 17 {
        return None;
    }
    out[0] = if pong { FRAME_RELAY_PONG } else { FRAME_RELAY_PING };
    out[1..9].copy_from_slice(&seq.to_le_bytes());
    out[9..17].copy_from_slice(&uptime_ms.to_le_bytes());
    Some(17)
}
