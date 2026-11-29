//! DNS on a real network (Dira M1b; the architect's must-fix, ARCHITECT_REVIEWS 14 Nov "Dira M1b"): the question the
//! PC asks, and the check every received frame meets before its answer is believed. On QEMU's fixed plan the old
//! `dns_query` (id 0x1234, port 5000) is kept byte for byte; this path is used only with a route open (`route_open`).
//!
//! Someone who can send UDP to the PC could answer first with a forged address. So the id and the source port are
//! random (the DRBG, chosen by the caller), and an answer counts only if all of these hold:
//! - it comes from the name server's address and port 53, to our port;
//! - it carries our id, the answer bit, one question, and that question is ours (name, type A, class IN).
//! Anything else that looks like a DNS answer is dropped and counted.
//!
//! Pure code: no `unsafe`, no kernel calls but `crate::netparse` (which fuzz-host includes too).
#![forbid(unsafe_code)]

/// The lowest source port a query uses (the dynamic range, 49152 to 65535).
pub const PORT_LO: u16 = 49152;
/// The longest DNS message the PC builds: 12-byte header, a name of at most 255 bytes on the wire, type and class.
pub const QUERY_MAX: usize = 12 + 255 + 4;

/// The question part of a query for `name` (A, IN): labels of 1 to 63 letters, digits and hyphens, at most 253
/// letters in all. `None` for anything else.
pub fn question(name: &str, out: &mut [u8; 260]) -> Option<usize> {
    question_qtype(name, 1, out)
}

/// The question part of a query for `name` (MX = 15, IN).
pub fn question_mx(name: &str, out: &mut [u8; 260]) -> Option<usize> {
    question_qtype(name, 15, out)
}

fn question_qtype(name: &str, qtype: u16, out: &mut [u8; 260]) -> Option<usize> {
    let name = name.strip_suffix('.').unwrap_or(name);
    if name.is_empty() || name.len() > 253 {
        return None;
    }
    let mut n = 0;
    for label in name.split('.') {
        let b = label.as_bytes();
        if b.is_empty() || b.len() > 63 || !b.iter().all(|c| c.is_ascii_alphanumeric() || *c == b'-') {
            return None;
        }
        out[n] = b.len() as u8;
        out[n + 1..n + 1 + b.len()].copy_from_slice(b);
        n += 1 + b.len();
    }
    out[n] = 0;
    out[n + 1..n + 3].copy_from_slice(&qtype.to_be_bytes());
    out[n + 3..n + 5].copy_from_slice(&[0, 1]); // QCLASS IN
    Some(n + 5)
}

/// The whole query message: header (our id, recursion desired, one question), then the question.
pub fn query(id: u16, q: &[u8], out: &mut [u8; QUERY_MAX]) -> usize {
    let q = &q[..q.len().min(QUERY_MAX - 12)];
    out[..12].copy_from_slice(&[(id >> 8) as u8, id as u8, 0x01, 0, 0, 1, 0, 0, 0, 0, 0, 0]);
    out[12..12 + q.len()].copy_from_slice(q);
    12 + q.len()
}

/// What one received frame is to a query that waits for its answer.
#[derive(Debug, PartialEq, Eq)]
pub enum Verdict {
    /// Not DNS traffic for us at all (ARP, TCP, other UDP): ignored, not counted.
    Other,
    /// A DNS-looking answer that fails a check: dropped and counted.
    Dropped,
    /// Our answer: the first A record, if it has one.
    Answer(Option<[u8; 4]>),
}

/// Check one received Ethernet frame against the query: `server` and port 53 to `port`, our `id`, our question `q`.
pub fn check(fr: &[u8], server: [u8; 4], port: u16, id: u16, q: &[u8]) -> Verdict {
    let u = match crate::netparse::udp(fr) {
        Some(u) => u,
        None => return Verdict::Other,
    };
    if u.dport != port && u.sport != 53 {
        return Verdict::Other;
    }
    // the IPv4 source sits at the same place whatever the header's options (netparse::udp checked IPv4)
    let src = match fr.get(26..30) {
        Some(s) => [s[0], s[1], s[2], s[3]],
        None => return Verdict::Dropped,
    };
    if src != server || u.sport != 53 || u.dport != port {
        return Verdict::Dropped;
    }
    let m = u.payload;
    if m.len() < 12 + q.len() {
        return Verdict::Dropped;
    }
    let (rid, _) = match crate::netparse::dns_header(m) {
        Some(h) => h,
        None => return Verdict::Dropped,
    };
    let answer_bit = m[2] & 0x80 != 0;
    let qdcount = u16::from_be_bytes([m[4], m[5]]);
    let same_q = m[12..12 + q.len()].iter().zip(q).all(|(a, b)| a.to_ascii_lowercase() == b.to_ascii_lowercase());
    if rid != id || !answer_bit || qdcount != 1 || !same_q {
        return Verdict::Dropped;
    }
    Verdict::Answer(crate::netparse::dns_first_a(m))
}

#[derive(Debug, PartialEq, Eq)]
pub enum MxVerdict {
    Other,
    Dropped,
    Answer(Option<([u8; 253], usize)>),
}

fn dns_skip_name_bounded(msg: &[u8], mut off: usize) -> Option<usize> {
    let mut steps = 0usize;
    while steps < 128 {
        let b = *msg.get(off)?;
        if b == 0 {
            return Some(off + 1);
        }
        if b & 0xC0 == 0xC0 {
            return if off + 2 <= msg.len() { Some(off + 2) } else { None };
        }
        if b & 0xC0 != 0 || b > 63 {
            return None;
        }
        off = off.checked_add(1 + b as usize)?;
        steps += 1;
    }
    None
}

fn dns_decode_name_bounded(msg: &[u8], mut off: usize, out: &mut [u8; 253]) -> Option<usize> {
    let mut len = 0usize;
    let mut jumps = 0usize;
    let mut seen = [usize::MAX; 8];
    let mut steps = 0usize;
    while steps < 128 {
        let b = *msg.get(off)?;
        if b == 0 {
            if len == 0 || out[..len].windows(2).any(|w| w == b"..") {
                return None;
            }
            return Some(len);
        }
        if b & 0xC0 == 0xC0 {
            let lo = *msg.get(off + 1)?;
            let target = (((b & 0x3F) as usize) << 8) | (lo as usize);
            if target < 12 || target >= msg.len() || target == off || jumps >= seen.len() {
                return None;
            }
            if seen[..jumps].contains(&target) {
                return None;
            }
            seen[jumps] = target;
            jumps += 1;
            off = target;
            steps += 1;
            continue;
        }
        if b & 0xC0 != 0 || b > 63 {
            return None;
        }
        let llen = b as usize;
        let label = msg.get(off + 1..off + 1 + llen)?;
        if !label.iter().all(|&c| c.is_ascii_alphanumeric() || c == b'-') {
            return None;
        }
        if label.first() == Some(&b'-') || label.last() == Some(&b'-') {
            return None;
        }
        if len > 0 {
            if len >= 253 {
                return None;
            }
            out[len] = b'.';
            len += 1;
        }
        if len + llen > 253 {
            return None;
        }
        out[len..len + llen].copy_from_slice(label);
        len += llen;
        off += 1 + llen;
        steps += 1;
    }
    None
}

/// Extract the lowest-preference valid ASCII MX exchange hostname (`<= 253` B) from DNS reply `m`.
pub fn dns_lowest_mx(m: &[u8]) -> Option<([u8; 253], usize)> {
    if m.len() < 12 {
        return None;
    }
    let qd = u16::from_be_bytes([m[4], m[5]]) as usize;
    let an = u16::from_be_bytes([m[6], m[7]]) as usize;
    if qd > 8 || an > 32 {
        return None;
    }
    let mut off = 12usize;
    for _ in 0..qd {
        off = dns_skip_name_bounded(m, off)?.checked_add(4)?;
    }
    let mut best_pref = u16::MAX;
    let mut best_host = [0u8; 253];
    let mut best_len = 0usize;
    let mut found = false;
    for _ in 0..an {
        off = dns_skip_name_bounded(m, off)?;
        let hdr = m.get(off..off.checked_add(10)?)?;
        let rtype = u16::from_be_bytes([hdr[0], hdr[1]]);
        let rclass = u16::from_be_bytes([hdr[2], hdr[3]]);
        let rdlen = u16::from_be_bytes([hdr[8], hdr[9]]) as usize;
        let rdata = off + 10;
        let rdata_end = rdata.checked_add(rdlen)?;
        if rdata_end > m.len() {
            return None;
        }
        if rtype == 15 && rclass == 1 && rdlen >= 3 {
            let pref = u16::from_be_bytes([m[rdata], m[rdata + 1]]);
            let mut cand = [0u8; 253];
            if let Some(clen) = dns_decode_name_bounded(m, rdata + 2, &mut cand) {
                if !found || pref < best_pref {
                    best_pref = pref;
                    best_host = cand;
                    best_len = clen;
                    found = true;
                }
            }
        }
        off = rdata_end;
    }
    if found {
        Some((best_host, best_len))
    } else {
        None
    }
}

/// Check one received Ethernet frame against a pending `QTYPE = MX` query.
pub fn check_mx(fr: &[u8], server: [u8; 4], port: u16, id: u16, q: &[u8]) -> MxVerdict {
    let u = match crate::netparse::udp(fr) {
        Some(u) => u,
        None => return MxVerdict::Other,
    };
    if u.dport != port && u.sport != 53 {
        return MxVerdict::Other;
    }
    let src = match fr.get(26..30) {
        Some(s) => [s[0], s[1], s[2], s[3]],
        None => return MxVerdict::Dropped,
    };
    if src != server || u.sport != 53 || u.dport != port {
        return MxVerdict::Dropped;
    }
    let m = u.payload;
    if m.len() < 12 + q.len() {
        return MxVerdict::Dropped;
    }
    let (rid, _) = match crate::netparse::dns_header(m) {
        Some(h) => h,
        None => return MxVerdict::Dropped,
    };
    let answer_bit = m[2] & 0x80 != 0;
    let qdcount = u16::from_be_bytes([m[4], m[5]]);
    let same_q = m[12..12 + q.len()].iter().zip(q).all(|(a, b)| a.to_ascii_lowercase() == b.to_ascii_lowercase());
    if rid != id || !answer_bit || qdcount != 1 || !same_q {
        return MxVerdict::Dropped;
    }
    MxVerdict::Answer(dns_lowest_mx(m))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn question_names() {
        let mut q = [0u8; 260];
        let n = question("Dira.Test", &mut q).unwrap();
        assert_eq!(&q[..n], b"\x04Dira\x04Test\x00\x00\x01\x00\x01");
        assert!(question("a..b", &mut q).is_none());
        assert!(question("a_b.c", &mut q).is_none());
        assert!(question(&"a".repeat(64), &mut q).is_none());
        assert!(question("", &mut q).is_none());
        assert_eq!(question("x.", &mut q), Some(7)); // length 1, "x", the root, type, class
    }
}
