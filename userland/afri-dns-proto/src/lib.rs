//! Strict, allocation-free, `#![forbid(unsafe_code)]` RFC 1035 authoritative-only DNS
//! wire parser, zone file parser, and UDP responder (`<= 512` B). Zero open resolver behavior.

#![no_std]
#![forbid(unsafe_code)]

pub const MAX_DNS_UDP: usize = 512;
pub const MAX_QNAME_LEN: usize = 253;
pub const MAX_NAME_LEN: usize = 128;
pub const MAX_TXT_LEN: usize = 255;
pub const MAX_RECORDS: usize = 32;

pub const QTYPE_A: u16 = 1;
pub const QTYPE_CNAME: u16 = 5;
pub const QTYPE_MX: u16 = 15;
pub const QTYPE_TXT: u16 = 16;
pub const QTYPE_AAAA: u16 = 28;
pub const QTYPE_IXFR: u16 = 251;
pub const QTYPE_AXFR: u16 = 252;
pub const QTYPE_ANY: u16 = 255;
pub const QCLASS_IN: u16 = 1;
pub const QCLASS_ANY: u16 = 255;

pub const RCODE_NOERROR: u8 = 0;
pub const RCODE_FORMERR: u8 = 1;
pub const RCODE_NXDOMAIN: u8 = 3;
pub const RCODE_NOTIMP: u8 = 4;
pub const RCODE_REFUSED: u8 = 5;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ParsedQuery {
    pub id: u16,
    pub flags: u16,
    pub qtype: u16,
    pub qclass: u16,
    pub qname_len: usize,
    pub qname: [u8; MAX_QNAME_LEN],
    /// Byte offset right after QNAME + QTYPE + QCLASS in input packet.
    pub question_end: usize,
}

impl ParsedQuery {
    pub fn qname_bytes(&self) -> &[u8] {
        &self.qname[..self.qname_len]
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum QueryReject {
    /// Packet shorter than 12-byte DNS header or longer than 512 B.
    BadSize,
    /// `QR != 0`, `OPCODE != 0`, `QDCOUNT != 1`, truncated QNAME/question, or pointer loop.
    FormErr { id: u16, flags: u16 },
}

fn is_valid_qname_label_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'-' || b == b'_'
}

/// Decode RFC 1035 QNAME starting at `start` with strict bounds and pointer loop protection.
/// Returns `(decoded_len, qname_buf, wire_end_after_qname)`.
pub fn decode_qname(pkt: &[u8], start: usize) -> Option<(usize, [u8; MAX_QNAME_LEN], usize)> {
    if start >= pkt.len() || pkt.len() > MAX_DNS_UDP {
        return None;
    }
    let mut out = [0u8; MAX_QNAME_LEN];
    let mut out_len = 0usize;
    let mut pos = start;
    let mut wire_end: Option<usize> = None;
    let mut jumps = 0usize;
    let mut seen_ptrs = [usize::MAX; 8];

    loop {
        if pos >= pkt.len() {
            return None;
        }
        let len_b = pkt[pos];
        let tag = len_b & 0xC0;
        if tag == 0xC0 {
            if pos + 1 >= pkt.len() {
                return None;
            }
            let target = (((len_b & 0x3F) as usize) << 8) | (pkt[pos + 1] as usize);
            if target < 12 || target >= pkt.len() || target == pos {
                return None;
            }
            for &prev in &seen_ptrs[..jumps] {
                if prev == target {
                    return None;
                }
            }
            if jumps >= seen_ptrs.len() {
                return None;
            }
            seen_ptrs[jumps] = target;
            jumps += 1;
            if wire_end.is_none() {
                wire_end = Some(pos + 2);
            }
            pos = target;
            continue;
        } else if tag != 0 {
            return None;
        }

        if len_b == 0 {
            let end = wire_end.unwrap_or(pos + 1);
            return Some((out_len, out, end));
        }

        let llen = len_b as usize;
        if llen > 63 || pos + 1 + llen >= pkt.len() {
            return None;
        }
        if out_len > 0 {
            if out_len >= MAX_QNAME_LEN {
                return None;
            }
            out[out_len] = b'.';
            out_len += 1;
        }
        if out_len + llen > MAX_QNAME_LEN {
            return None;
        }
        let label = &pkt[pos + 1..pos + 1 + llen];
        for &b in label {
            if !is_valid_qname_label_byte(b) {
                return None;
            }
            out[out_len] = b.to_ascii_lowercase();
            out_len += 1;
        }
        pos += 1 + llen;
    }
}

/// Parse an RFC 1035 DNS query UDP packet (`<= 512` B).
pub fn parse_query(pkt: &[u8]) -> Result<ParsedQuery, QueryReject> {
    if pkt.len() < 12 || pkt.len() > MAX_DNS_UDP {
        return Err(QueryReject::BadSize);
    }
    let id = u16::from_be_bytes([pkt[0], pkt[1]]);
    let flags = u16::from_be_bytes([pkt[2], pkt[3]]);
    let qdcount = u16::from_be_bytes([pkt[4], pkt[5]]);

    let qr = (flags >> 15) & 1;
    let opcode = (flags >> 11) & 0x0F;
    if qr != 0 || opcode != 0 || qdcount != 1 {
        return Err(QueryReject::FormErr { id, flags });
    }

    let Some((qname_len, qname, qend)) = decode_qname(pkt, 12) else {
        return Err(QueryReject::FormErr { id, flags });
    };
    if qend + 4 > pkt.len() {
        return Err(QueryReject::FormErr { id, flags });
    }
    let qtype = u16::from_be_bytes([pkt[qend], pkt[qend + 1]]);
    let qclass = u16::from_be_bytes([pkt[qend + 2], pkt[qend + 3]]);

    Ok(ParsedQuery {
        id,
        flags,
        qtype,
        qclass,
        qname_len,
        qname,
        question_end: qend + 4,
    })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RecordData {
    Empty,
    A([u8; 4]),
    Aaaa([u8; 16]),
    Txt { len: u8, bytes: [u8; MAX_TXT_LEN] },
    Cname { len: u8, bytes: [u8; MAX_NAME_LEN] },
    Mx { pref: u16, len: u8, bytes: [u8; MAX_NAME_LEN] },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ZoneRecord {
    pub used: bool,
    pub name_len: u8,
    pub name: [u8; MAX_NAME_LEN],
    pub ttl: u32,
    pub data: RecordData,
}

impl ZoneRecord {
    pub const fn empty() -> Self {
        Self {
            used: false,
            name_len: 0,
            name: [0u8; MAX_NAME_LEN],
            ttl: 300,
            data: RecordData::Empty,
        }
    }

    pub fn name_bytes(&self) -> &[u8] {
        &self.name[..self.name_len as usize]
    }
}

/// Fixed-capacity authoritative DNS zone store (`zero alloc`).
#[derive(Clone)]
pub struct ZoneStore {
    pub origin_len: u8,
    pub origin: [u8; MAX_NAME_LEN],
    pub default_ttl: u32,
    pub records: [ZoneRecord; MAX_RECORDS],
    pub count: usize,
}

impl ZoneStore {
    pub const fn new() -> Self {
        Self {
            origin_len: 0,
            origin: [0u8; MAX_NAME_LEN],
            default_ttl: 300,
            records: [ZoneRecord::empty(); MAX_RECORDS],
            count: 0,
        }
    }

    pub fn set_origin(&mut self, origin: &[u8]) -> bool {
        let trimmed = strip_trailing_dot(origin);
        if trimmed.is_empty() || trimmed.len() > MAX_NAME_LEN || !valid_dns_name(trimmed) {
            return false;
        }
        let mut i = 0usize;
        while i < trimmed.len() {
            self.origin[i] = trimmed[i].to_ascii_lowercase();
            i += 1;
        }
        self.origin_len = trimmed.len() as u8;
        true
    }

    pub fn origin_bytes(&self) -> &[u8] {
        &self.origin[..self.origin_len as usize]
    }

    pub fn in_zone(&self, qname: &[u8]) -> bool {
        let orig = self.origin_bytes();
        if orig.is_empty() || qname.is_empty() {
            return false;
        }
        if qname == orig {
            return true;
        }
        qname.len() > orig.len() + 1 && qname.ends_with(orig) && qname[qname.len() - orig.len() - 1] == b'.'
    }

    pub fn add_record(&mut self, fqdn: &[u8], ttl: u32, data: RecordData) -> bool {
        if self.count >= MAX_RECORDS {
            return false;
        }
        let name = strip_trailing_dot(fqdn);
        if name.is_empty() || name.len() > MAX_NAME_LEN || !valid_dns_name(name) {
            return false;
        }
        let rec = &mut self.records[self.count];
        rec.used = true;
        rec.name_len = name.len() as u8;
        let mut i = 0usize;
        while i < name.len() {
            rec.name[i] = name[i].to_ascii_lowercase();
            i += 1;
        }
        rec.ttl = ttl;
        rec.data = data;
        self.count += 1;
        true
    }

    /// Parse text zone configuration (`/etc/afrihost/zones/<zone>` format).
    pub fn parse_text(&mut self, src: &[u8]) {
        for raw_line in src.split(|&b| b == b'\n') {
            let line = trim_ws(strip_comment(raw_line));
            if line.is_empty() {
                continue;
            }
            let mut toks: [&[u8]; 8] = [&[]; 8];
            let ntok = split_ws(line, &mut toks);
            if ntok < 2 {
                continue;
            }
            if eq_ci(toks[0], b"ORIGIN") {
                let _ = self.set_origin(toks[1]);
                continue;
            }
            if eq_ci(toks[0], b"TTL") {
                if let Some(v) = parse_u32(toks[1]) {
                    self.default_ttl = v;
                }
                continue;
            }
            // Resource record: `<owner> [ttl] [IN] <TYPE> <rdata...>`
            let mut idx = 1usize;
            let mut ttl = self.default_ttl;
            if idx < ntok {
                if let Some(v) = parse_u32(toks[idx]) {
                    ttl = v;
                    idx += 1;
                }
            }
            if idx < ntok && eq_ci(toks[idx], b"IN") {
                idx += 1;
            }
            if idx + 1 >= ntok {
                continue;
            }
            let rtype = toks[idx];
            idx += 1;

            let mut fqdn = [0u8; MAX_NAME_LEN];
            let Some(flen) = resolve_owner(toks[0], self.origin_bytes(), &mut fqdn) else {
                continue;
            };
            let owner = &fqdn[..flen];

            if eq_ci(rtype, b"A") {
                if let Some(ip) = parse_ipv4(toks[idx]) {
                    let _ = self.add_record(owner, ttl, RecordData::A(ip));
                }
            } else if eq_ci(rtype, b"AAAA") {
                if let Some(ip6) = parse_ipv6(toks[idx]) {
                    let _ = self.add_record(owner, ttl, RecordData::Aaaa(ip6));
                }
            } else if eq_ci(rtype, b"TXT") {
                let val = unquote_txt(toks[idx]);
                if !val.is_empty() && val.len() <= MAX_TXT_LEN {
                    let mut buf = [0u8; MAX_TXT_LEN];
                    buf[..val.len()].copy_from_slice(val);
                    let _ = self.add_record(owner, ttl, RecordData::Txt { len: val.len() as u8, bytes: buf });
                }
            } else if eq_ci(rtype, b"CNAME") {
                let mut target = [0u8; MAX_NAME_LEN];
                if let Some(tlen) = resolve_owner(toks[idx], self.origin_bytes(), &mut target) {
                    let _ = self.add_record(owner, ttl, RecordData::Cname { len: tlen as u8, bytes: target });
                }
            } else if eq_ci(rtype, b"MX") && idx + 1 < ntok {
                if let Some(pref) = parse_u16(toks[idx]) {
                    let mut exch = [0u8; MAX_NAME_LEN];
                    if let Some(elen) = resolve_owner(toks[idx + 1], self.origin_bytes(), &mut exch) {
                        let _ = self.add_record(owner, ttl, RecordData::Mx { pref, len: elen as u8, bytes: exch });
                    }
                }
            }
        }
    }
}

impl Default for ZoneStore {
    fn default() -> Self {
        Self::new()
    }
}

fn strip_trailing_dot(mut s: &[u8]) -> &[u8] {
    while s.ends_with(b".") {
        s = &s[..s.len() - 1];
    }
    s
}

fn valid_dns_name(name: &[u8]) -> bool {
    if name.is_empty() || name.len() > MAX_QNAME_LEN {
        return false;
    }
    for lab in name.split(|&b| b == b'.') {
        if lab.is_empty() || lab.len() > 63 || !lab.iter().copied().all(is_valid_qname_label_byte) {
            return false;
        }
    }
    true
}

fn strip_comment(line: &[u8]) -> &[u8] {
    let mut i = 0usize;
    let mut in_q = false;
    while i < line.len() {
        let b = line[i];
        if b == b'"' {
            in_q = !in_q;
        } else if !in_q && (b == b';' || b == b'#') {
            return &line[..i];
        }
        i += 1;
    }
    line
}

fn trim_ws(mut s: &[u8]) -> &[u8] {
    while let Some(&b) = s.first() {
        if b == b' ' || b == b'\t' || b == b'\r' {
            s = &s[1..];
        } else {
            break;
        }
    }
    while let Some(&b) = s.last() {
        if b == b' ' || b == b'\t' || b == b'\r' {
            s = &s[..s.len() - 1];
        } else {
            break;
        }
    }
    s
}

fn split_ws<'a>(s: &'a [u8], out: &mut [&'a [u8]]) -> usize {
    let mut n = 0usize;
    let mut i = 0usize;
    while i < s.len() && n < out.len() {
        while i < s.len() && (s[i] == b' ' || s[i] == b'\t') {
            i += 1;
        }
        if i >= s.len() {
            break;
        }
        let start = i;
        if s[i] == b'"' {
            i += 1;
            while i < s.len() && s[i] != b'"' {
                i += 1;
            }
            if i < s.len() {
                i += 1;
            }
        } else {
            while i < s.len() && s[i] != b' ' && s[i] != b'\t' {
                i += 1;
            }
        }
        out[n] = &s[start..i];
        n += 1;
    }
    n
}

fn eq_ci(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && a.iter().zip(b.iter()).all(|(x, y)| x.to_ascii_lowercase() == y.to_ascii_lowercase())
}

fn unquote_txt(s: &[u8]) -> &[u8] {
    if s.len() >= 2 && s[0] == b'"' && s[s.len() - 1] == b'"' {
        &s[1..s.len() - 1]
    } else {
        s
    }
}

fn resolve_owner(raw: &[u8], origin: &[u8], out: &mut [u8; MAX_NAME_LEN]) -> Option<usize> {
    if raw == b"@" {
        if origin.is_empty() || origin.len() > MAX_NAME_LEN {
            return None;
        }
        out[..origin.len()].copy_from_slice(origin);
        return Some(origin.len());
    }
    if raw.ends_with(b".") {
        let t = strip_trailing_dot(raw);
        if t.is_empty() || t.len() > MAX_NAME_LEN || !valid_dns_name(t) {
            return None;
        }
        out[..t.len()].copy_from_slice(t);
        return Some(t.len());
    }
    if origin.is_empty() {
        if raw.is_empty() || raw.len() > MAX_NAME_LEN || !valid_dns_name(raw) {
            return None;
        }
        out[..raw.len()].copy_from_slice(raw);
        return Some(raw.len());
    }
    let total = raw.len().checked_add(1)?.checked_add(origin.len())?;
    if total > MAX_NAME_LEN {
        return None;
    }
    out[..raw.len()].copy_from_slice(raw);
    out[raw.len()] = b'.';
    out[raw.len() + 1..total].copy_from_slice(origin);
    if !valid_dns_name(&out[..total]) {
        return None;
    }
    Some(total)
}

fn parse_u32(s: &[u8]) -> Option<u32> {
    if s.is_empty() || !s.iter().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let mut v: u32 = 0;
    for &b in s {
        v = v.checked_mul(10)?.checked_add((b - b'0') as u32)?;
    }
    Some(v)
}

fn parse_u16(s: &[u8]) -> Option<u16> {
    let v = parse_u32(s)?;
    u16::try_from(v).ok()
}

pub fn parse_ipv4(s: &[u8]) -> Option<[u8; 4]> {
    let mut octs = [0u8; 4];
    let mut n = 0usize;
    for part in s.split(|&b| b == b'.') {
        if n >= 4 || part.is_empty() || part.len() > 3 || !part.iter().all(|b| b.is_ascii_digit()) {
            return None;
        }
        let v = parse_u32(part)?;
        if v > 255 {
            return None;
        }
        octs[n] = v as u8;
        n += 1;
    }
    if n == 4 { Some(octs) } else { None }
}

pub fn parse_ipv6(s: &[u8]) -> Option<[u8; 16]> {
    if s.len() < 2 || s.len() > 45 {
        return None;
    }
    let mut groups = [0u16; 8];
    if s == b"::" {
        return Some([0u8; 16]);
    }
    // Split at optional "::".
    let mut dbl_at = None;
    let mut i = 0usize;
    while i + 1 < s.len() {
        if s[i] == b':' && s[i + 1] == b':' {
            if dbl_at.is_some() {
                return None;
            }
            dbl_at = Some(i);
            i += 2;
            continue;
        }
        i += 1;
    }

    let (head, tail) = if let Some(at) = dbl_at {
        (&s[..at], &s[at + 2..])
    } else {
        (s, &[][..])
    };

    let mut head_n = 0usize;
    if !head.is_empty() {
        for part in head.split(|&b| b == b':') {
            if head_n >= 8 {
                return None;
            }
            groups[head_n] = parse_hex16(part)?;
            head_n += 1;
        }
    }

    let mut tail_vals = [0u16; 8];
    let mut tail_n = 0usize;
    if !tail.is_empty() {
        for part in tail.split(|&b| b == b':') {
            if tail_n >= 8 {
                return None;
            }
            tail_vals[tail_n] = parse_hex16(part)?;
            tail_n += 1;
        }
    }

    if dbl_at.is_some() {
        if head_n + tail_n >= 8 {
            return None;
        }
        let start_tail = 8 - tail_n;
        let mut k = 0usize;
        while k < tail_n {
            groups[start_tail + k] = tail_vals[k];
            k += 1;
        }
    } else if head_n != 8 {
        return None;
    }

    let mut out = [0u8; 16];
    for (idx, &g) in groups.iter().enumerate() {
        let be = g.to_be_bytes();
        out[idx * 2] = be[0];
        out[idx * 2 + 1] = be[1];
    }
    Some(out)
}

fn parse_hex16(part: &[u8]) -> Option<u16> {
    if part.is_empty() || part.len() > 4 {
        return None;
    }
    let mut v: u16 = 0;
    for &b in part {
        let d = match b {
            b'0'..=b'9' => b - b'0',
            b'a'..=b'f' => b - b'a' + 10,
            b'A'..=b'F' => b - b'A' + 10,
            _ => return None,
        };
        v = (v << 4) | (d as u16);
    }
    Some(v)
}

fn encode_wire_name(name: &[u8], out: &mut [u8], pos: &mut usize) -> Option<()> {
    if name.is_empty() {
        if *pos >= out.len() {
            return None;
        }
        out[*pos] = 0;
        *pos += 1;
        return Some(());
    }
    for lab in name.split(|&b| b == b'.') {
        if lab.is_empty() || lab.len() > 63 || *pos + 1 + lab.len() > out.len() {
            return None;
        }
        out[*pos] = lab.len() as u8;
        out[*pos + 1..*pos + 1 + lab.len()].copy_from_slice(lab);
        *pos += 1 + lab.len();
    }
    if *pos >= out.len() {
        return None;
    }
    out[*pos] = 0;
    *pos += 1;
    Some(())
}

fn encode_rr(
    out: &mut [u8; MAX_DNS_UDP],
    pos: &mut usize,
    use_qptr: bool,
    owner: &[u8],
    rec: &ZoneRecord,
) -> Option<()> {
    let saved = *pos;
    let try_write = |buf: &mut [u8; MAX_DNS_UDP], p: &mut usize| -> Option<()> {
        if use_qptr {
            if *p + 2 > buf.len() {
                return None;
            }
            buf[*p] = 0xC0;
            buf[*p + 1] = 0x0C;
            *p += 2;
        } else {
            encode_wire_name(owner, buf, p)?;
        }

        let (rtype, rdata_len_reserve) = match rec.data {
            RecordData::Empty => return None,
            RecordData::A(_) => (QTYPE_A, 4usize),
            RecordData::Aaaa(_) => (QTYPE_AAAA, 16usize),
            RecordData::Txt { len, .. } => (QTYPE_TXT, 1 + len as usize),
            RecordData::Cname { len, bytes } => (QTYPE_CNAME, wire_name_len(&bytes[..len as usize])?),
            RecordData::Mx { len, bytes, .. } => (QTYPE_MX, 2 + wire_name_len(&bytes[..len as usize])?),
        };

        if *p + 10 + rdata_len_reserve > buf.len() {
            return None;
        }
        buf[*p..*p + 2].copy_from_slice(&rtype.to_be_bytes());
        buf[*p + 2..*p + 4].copy_from_slice(&QCLASS_IN.to_be_bytes());
        buf[*p + 4..*p + 8].copy_from_slice(&rec.ttl.to_be_bytes());
        buf[*p + 8..*p + 10].copy_from_slice(&(rdata_len_reserve as u16).to_be_bytes());
        *p += 10;

        match rec.data {
            RecordData::Empty => return None,
            RecordData::A(ip) => {
                buf[*p..*p + 4].copy_from_slice(&ip);
                *p += 4;
            }
            RecordData::Aaaa(ip6) => {
                buf[*p..*p + 16].copy_from_slice(&ip6);
                *p += 16;
            }
            RecordData::Txt { len, bytes } => {
                let n = len as usize;
                buf[*p] = len;
                buf[*p + 1..*p + 1 + n].copy_from_slice(&bytes[..n]);
                *p += 1 + n;
            }
            RecordData::Cname { len, bytes } => {
                encode_wire_name(&bytes[..len as usize], buf, p)?;
            }
            RecordData::Mx { pref, len, bytes } => {
                buf[*p..*p + 2].copy_from_slice(&pref.to_be_bytes());
                *p += 2;
                encode_wire_name(&bytes[..len as usize], buf, p)?;
            }
        }
        Some(())
    };

    if try_write(out, pos).is_none() {
        *pos = saved;
        return None;
    }
    Some(())
}

fn wire_name_len(name: &[u8]) -> Option<usize> {
    if name.is_empty() {
        return Some(1);
    }
    let mut sum = 1usize; // trailing 0 label
    for lab in name.split(|&b| b == b'.') {
        if lab.is_empty() || lab.len() > 63 {
            return None;
        }
        sum = sum.checked_add(1 + lab.len())?;
    }
    Some(sum)
}

fn build_error_reply(id: u16, req_flags: u16, rcode: u8, out: &mut [u8; MAX_DNS_UDP]) -> usize {
    out[..12].fill(0);
    out[0..2].copy_from_slice(&id.to_be_bytes());
    let rd = req_flags & 0x0100;
    // QR=1, AA=0, RA=0, RCODE=rcode
    let rflags = 0x8000 | rd | (rcode as u16 & 0x0F);
    out[2..4].copy_from_slice(&rflags.to_be_bytes());
    12
}

fn record_matches_qtype(data: &RecordData, qtype: u16) -> bool {
    match data {
        RecordData::Empty => false,
        RecordData::A(_) => qtype == QTYPE_A || qtype == QTYPE_ANY,
        RecordData::Aaaa(_) => qtype == QTYPE_AAAA || qtype == QTYPE_ANY,
        RecordData::Txt { .. } => qtype == QTYPE_TXT || qtype == QTYPE_ANY,
        RecordData::Cname { .. } => qtype == QTYPE_CNAME || qtype == QTYPE_ANY,
        RecordData::Mx { .. } => qtype == QTYPE_MX || qtype == QTYPE_ANY,
    }
}

/// Build an authoritative-only (`AA=1, RA=0`) DNS response for `pkt`, returning `Some(reply_len)`.
/// Returns `None` if input is not even a 12-byte DNS header or exceeds `512` B.
pub fn handle_query(pkt: &[u8], zone: &ZoneStore, out: &mut [u8; MAX_DNS_UDP]) -> Option<usize> {
    let q = match parse_query(pkt) {
        Ok(q) => q,
        Err(QueryReject::BadSize) => return None,
        Err(QueryReject::FormErr { id, flags }) => {
            return Some(build_error_reply(id, flags, RCODE_FORMERR, out));
        }
    };

    // Write question cleanly without copying unvalidated pointers (re-encode canonical question).
    out[..12].fill(0);
    out[0..2].copy_from_slice(&q.id.to_be_bytes());
    let rd = q.flags & 0x0100;
    let mut pos = 12usize;
    if encode_wire_name(q.qname_bytes(), out, &mut pos).is_none() || pos + 4 > out.len() {
        return Some(build_error_reply(q.id, q.flags, RCODE_FORMERR, out));
    }
    out[pos..pos + 2].copy_from_slice(&q.qtype.to_be_bytes());
    out[pos + 2..pos + 4].copy_from_slice(&q.qclass.to_be_bytes());
    pos += 4;
    out[4..6].copy_from_slice(&1u16.to_be_bytes()); // QDCOUNT = 1

    // Reject zone transfers and non-IN queries cleanly.
    if q.qtype == QTYPE_AXFR || q.qtype == QTYPE_IXFR {
        let rflags = 0x8000 | rd | (RCODE_REFUSED as u16);
        out[2..4].copy_from_slice(&rflags.to_be_bytes());
        return Some(pos);
    }

    // Authoritative-only boundary: ALL out-of-zone queries return REFUSED (RCODE = 5, AA = 0, RA = 0).
    let qname = q.qname_bytes();
    if !zone.in_zone(qname) {
        let rflags = 0x8000 | rd | (RCODE_REFUSED as u16);
        out[2..4].copy_from_slice(&rflags.to_be_bytes());
        return Some(pos);
    }

    if q.qclass != QCLASS_IN && q.qclass != QCLASS_ANY {
        let rflags = 0x8400 | rd | (RCODE_REFUSED as u16);
        out[2..4].copy_from_slice(&rflags.to_be_bytes());
        return Some(pos);
    }

    // Inside configured zone: AA = 1, RA = 0 always.
    let mut name_exists = false;
    let mut ancount = 0u16;
    let mut truncated = false;
    let mut cname_target: Option<&ZoneRecord> = None;

    for rec in &zone.records[..zone.count] {
        if !rec.used || rec.name_bytes() != qname {
            continue;
        }
        name_exists = true;
        if record_matches_qtype(&rec.data, q.qtype) {
            if encode_rr(out, &mut pos, true, qname, rec).is_some() {
                ancount += 1;
            } else {
                truncated = true;
                break;
            }
        } else if matches!(rec.data, RecordData::Cname { .. }) && q.qtype != QTYPE_CNAME && cname_target.is_none() {
            cname_target = Some(rec);
        }
    }

    if ancount == 0 && !truncated {
        if let Some(crec) = cname_target {
            if encode_rr(out, &mut pos, true, qname, crec).is_some() {
                ancount += 1;
                if let RecordData::Cname { len, bytes } = crec.data {
                    let target = &bytes[..len as usize];
                    if zone.in_zone(target) {
                        for rec2 in &zone.records[..zone.count] {
                            if rec2.used && rec2.name_bytes() == target && record_matches_qtype(&rec2.data, q.qtype) {
                                if encode_rr(out, &mut pos, false, target, rec2).is_some() {
                                    ancount += 1;
                                } else {
                                    truncated = true;
                                    break;
                                }
                            }
                        }
                    }
                }
            } else {
                truncated = true;
            }
        }
    }

    let rcode = if name_exists { RCODE_NOERROR } else { RCODE_NXDOMAIN };
    let tc_bit = if truncated { 0x0200 } else { 0 };
    // QR=1 (0x8000), AA=1 (0x0400), RA=0, RD preserved
    let rflags = 0x8400 | tc_bit | rd | (rcode as u16);
    out[2..4].copy_from_slice(&rflags.to_be_bytes());
    out[6..8].copy_from_slice(&ancount.to_be_bytes());
    Some(pos)
}
