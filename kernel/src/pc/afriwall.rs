//! Pure `#![no_std]` `#![forbid(unsafe_code)]` AfriWall stateful firewall, SYN-cookie,
//! and AfriRoute SNAT/DNAT/Hairpin-NAT engine (`SC-10a`, `AFR-0001` Sections 7.6 & 7.9).
//!
//! Zero `unsafe`, zero `crate::` hardware imports, zero external crates, zero static `.bss`
//! conntrack tables (the `4096`-entry conntrack table is allocated lazily only when enabled).
//! Shared unchanged with `fuzz-host` for host libFuzzer verification (`afri_wall_proto`).

#![forbid(unsafe_code)]

extern crate alloc;

use alloc::vec::Vec;

/// Maximum entries in the bounded O(1) conntrack table (`4096 * 64 B = 256 KiB`).
pub const MAX_CONNTRACK: usize = 4096;
/// Set-associative bucket count (`512 * 8 = 4096`).
pub const CT_BUCKETS: usize = 512;
/// Strictly bounded O(1) probe steps per lookup/insert (`<= 8` probes).
pub const CONNTRACK_PROBE_MAX: usize = 8;
const CT_WAYS: usize = CONNTRACK_PROBE_MAX;
/// Fixed hashed per-source `/24` token-bucket array size.
pub const RATE_BUCKETS: usize = 256;
/// Maximum explicit DNAT port-forward rules.
pub const MAX_DNAT_RULES: usize = 16;
/// Maximum explicit CIDR allowlist rules in `EgressPolicy::AllowlistCidrs`.
pub const MAX_CIDR_RULES: usize = 16;
/// Maximum capability-registered local service listener ports tracked for WAN ingress.
pub const MAX_LOCAL_PORTS: usize = 16;

/// Ephemeral NAT source-port range (RFC 6056 / IANA dynamic ports).
pub const EPHEMERAL_MIN: u16 = 32768;
pub const EPHEMERAL_MAX: u16 = 60999;

/// Rate-limiter defaults: 10 tokens/s refill, 25 burst tokens per `/24` prefix.
pub const RATE_REFILL_PER_S: u32 = 10;
pub const RATE_BURST_MAX: u32 = 25;

/// Conntrack idle timeouts (seconds).
pub const TIMEOUT_SYN_S: u32 = 15;
pub const TIMEOUT_TCP_EST_S: u32 = 300;
pub const TIMEOUT_TCP_FIN_S: u32 = 30;
pub const TIMEOUT_UDP_UNASSURED_S: u32 = 30;
pub const TIMEOUT_UDP_ASSURED_S: u32 = 180;

const NONE_IDX: u16 = u16::MAX;

pub const FLAG_SNAT: u8 = 1 << 0;
pub const FLAG_DNAT: u8 = 1 << 1;
pub const FLAG_HAIRPIN: u8 = 1 << 2;

pub const PROTO_TCP: u8 = 6;
pub const PROTO_UDP: u8 = 17;
pub const PROTO_ICMP: u8 = 1;

pub const PROTO_MASK_TCP: u8 = 1 << 0;
pub const PROTO_MASK_UDP: u8 = 1 << 1;
pub const PROTO_MASK_ICMP: u8 = 1 << 2;

pub const TCP_FIN: u8 = 0x01;
pub const TCP_SYN: u8 = 0x02;
pub const TCP_RST: u8 = 0x04;
pub const TCP_ACK: u8 = 0x10;

/// Network interface security zone.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[repr(u8)]
pub enum Zone {
    Wan = 0,
    Lan = 1,
    Dmz = 2,
    Guest = 3,
    IoT = 4,
    Loopback = 5,
}

/// IPv4 CIDR rule `(net, prefix_len, port_min..=port_max, proto_mask)`.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct CidrRule {
    pub net: [u8; 4],
    pub prefix: u8,
    pub port_min: u16,
    pub port_max: u16,
    pub proto_mask: u8,
}

impl CidrRule {
    pub const fn empty() -> Self {
        Self { net: [0; 4], prefix: 0, port_min: 0, port_max: 0, proto_mask: 0 }
    }

    pub const fn new(net: [u8; 4], prefix: u8, port_min: u16, port_max: u16, proto_mask: u8) -> Self {
        Self { net, prefix, port_min, port_max, proto_mask }
    }

    pub fn matches(&self, ip: [u8; 4], port: u16, proto: u8) -> bool {
        if self.prefix > 32 {
            return false;
        }
        let pm = match proto {
            PROTO_TCP => PROTO_MASK_TCP,
            PROTO_UDP => PROTO_MASK_UDP,
            PROTO_ICMP => PROTO_MASK_ICMP,
            _ => 0,
        };
        if self.proto_mask != 0xFF && (self.proto_mask & pm) == 0 {
            return false;
        }
        if proto == PROTO_TCP || proto == PROTO_UDP {
            if port < self.port_min || port > self.port_max {
                return false;
            }
        }
        if self.prefix == 0 {
            return true;
        }
        let mask = u32::MAX << (32 - self.prefix);
        let a = u32::from_be_bytes(ip) & mask;
        let b = u32::from_be_bytes(self.net) & mask;
        a == b
    }
}

/// Per-process / per-client egress firewall policy (`AFR-0001` Sections 7.6 and 7.9).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum EgressPolicy {
    Offline,
    LanOnly,
    AllowlistCidrs {
        count: u8,
        rules: [CidrRule; MAX_CIDR_RULES],
    },
    FullWan,
}

impl EgressPolicy {
    pub const fn allowlist(rules_slice: &[CidrRule]) -> Self {
        let mut rules = [CidrRule::empty(); MAX_CIDR_RULES];
        let mut n = 0usize;
        while n < rules_slice.len() && n < MAX_CIDR_RULES {
            rules[n] = rules_slice[n];
            n += 1;
        }
        Self::AllowlistCidrs { count: n as u8, rules }
    }

    /// Classify IPv4 destination using the PC 5-class table (RFC 6598 CGNAT = `Some(4)`).
    pub fn ip_class(ip: [u8; 4]) -> Option<u8> {
        match ip {
            [0, ..] | [224..=255, ..] => None,
            [127, ..] => Some(3),
            [10, ..] | [172, 16..=31, ..] | [192, 168, ..] => Some(1),
            [169, 254, ..] => Some(2),
            [100, 64..=127, ..] => Some(4),
            _ => Some(0),
        }
    }

    /// Class bitmask permitted on `Grant::Net.classes`.
    pub fn grant_classes(&self) -> u8 {
        match self {
            Self::Offline => 0,
            Self::LanOnly => 0b00110, // bits 1 (RFC 1918) and 2 (link-local); excludes public (0) and CGNAT (4)
            Self::AllowlistCidrs { .. } => 0b1_0111,
            Self::FullWan => 0b1_0111, // bits 0, 1, 2, 4 (includes CGNAT 100.64.0.0/10)
        }
    }

    /// Evaluate whether outbound connection/datagram `(dst_ip, dst_port, proto)` is allowed.
    pub fn allows(&self, dst_ip: [u8; 4], dst_port: u16, proto: u8) -> bool {
        let Some(cls) = Self::ip_class(dst_ip) else {
            return false;
        };
        match self {
            Self::Offline => false,
            Self::LanOnly => cls == 1 || cls == 2,
            Self::AllowlistCidrs { count, rules } => {
                let n = (*count as usize).min(MAX_CIDR_RULES);
                rules[..n].iter().any(|r| r.matches(dst_ip, dst_port, proto))
            }
            Self::FullWan => cls == 0 || cls == 1 || cls == 2 || cls == 4,
        }
    }
}

/// Reason a frame was dropped by AfriWall.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum DropReason {
    Bcp38Spoof,
    DefaultDenyWan,
    RateLimited,
    EgressPolicyDenied,
    MalformedPacket,
    TtlExpired,
    SynCookieNoSource,
    Disabled,
}

/// NAT address/port rewrite instruction returned for forwarded/NATted packets.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct NatRewrite {
    pub out_if: u8,
    pub vlan: u16,
    pub new_src: ([u8; 4], u16),
    pub new_dst: ([u8; 4], u16),
    pub is_snat: bool,
    pub is_dnat: bool,
    pub is_hairpin: bool,
}

/// Firewall evaluation verdict for a received frame.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum AfriWallVerdict {
    PassLocal,
    Forward {
        out_if: u8,
        vlan: u16,
        next_hop: [u8; 4],
    },
    NatRewrite(NatRewrite),
    SendSynCookie {
        seq: u32,
        ack: u32,
        src_ip: [u8; 4],
        dst_ip: [u8; 4],
        sport: u16,
        dport: u16,
    },
    SynCookieAckValid,
    Drop(DropReason),
}

/// Inbound DNAT port-forwarding rule.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct DnatRule {
    pub active: bool,
    pub proto: u8,
    pub wan_port: u16,
    pub lan_ip: [u8; 4],
    pub lan_port: u16,
}

impl DnatRule {
    pub const fn empty() -> Self {
        Self { active: false, proto: 0, wan_port: 0, lan_ip: [0; 4], lan_port: 0 }
    }
}

/// Local service port bound by a ring-3 server or kernel service.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct LocalService {
    pub active: bool,
    pub proto: u8,
    pub port: u16,
}

impl LocalService {
    pub const fn empty() -> Self {
        Self { active: false, proto: 0, port: 0 }
    }
}

/// Parsed Ethernet (+ optional single 802.1Q tag) + IPv4 + L4 header tuple.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct ParsedFrame {
    pub vlan: Option<u16>,
    pub eth_hlen: usize,
    pub ethertype: u16,
    pub ip_off: usize,
    pub ihl: usize,
    pub total_len: usize,
    pub ttl: u8,
    pub proto: u8,
    pub frag_off: u16,
    pub mf: bool,
    pub df: bool,
    pub src_ip: [u8; 4],
    pub dst_ip: [u8; 4],
    pub l4_off: usize,
    pub l4_len: usize,
    pub sport: u16,
    pub dport: u16,
    pub tcp_flags: u8,
    pub tcp_seq: u32,
    pub tcp_ack: u32,
    pub icmp_type: u8,
    pub icmp_id: u16,
}

#[inline]
fn be16(b: &[u8], o: usize) -> Option<u16> {
    Some(u16::from_be_bytes([*b.get(o)?, *b.get(o.checked_add(1)?)?]))
}

#[inline]
fn be32(b: &[u8], o: usize) -> Option<u32> {
    let s = b.get(o..o.checked_add(4)?)?;
    Some(u32::from_be_bytes([s[0], s[1], s[2], s[3]]))
}

#[inline]
fn four(b: &[u8], o: usize) -> Option<[u8; 4]> {
    let s = b.get(o..o.checked_add(4)?)?;
    Some([s[0], s[1], s[2], s[3]])
}

/// Standard RFC 1071 internet checksum accumulator.
pub fn inet_sum_add(mut sum: u32, data: &[u8]) -> u32 {
    let mut i = 0;
    while i + 1 < data.len() {
        sum += ((data[i] as u32) << 8) | (data[i + 1] as u32);
        i += 2;
    }
    if i < data.len() {
        sum += (data[i] as u32) << 8;
    }
    sum
}

/// Fold 32-bit ones-complement sum to inverted 16-bit wire checksum.
pub fn inet_sum_fold(mut sum: u32) -> u16 {
    while (sum >> 16) != 0 {
        sum = (sum & 0xFFFF) + (sum >> 16);
    }
    !(sum as u16)
}

/// Compute RFC 1071 checksum over a byte slice.
pub fn inet_checksum(data: &[u8]) -> u16 {
    inet_sum_fold(inet_sum_add(0, data))
}

/// RFC 1624 incremental checksum update over equal-length word slices.
pub fn csum_update_words(old_ck: u16, old_words: &[u16], new_words: &[u16]) -> u16 {
    let mut sum = (!old_ck) as u32;
    for (&o, &n) in old_words.iter().zip(new_words.iter()) {
        sum += (!o) as u32 + n as u32;
    }
    while (sum >> 16) != 0 {
        sum = (sum & 0xFFFF) + (sum >> 16);
    }
    !(sum as u16)
}

#[inline]
fn ip_to_words(ip: [u8; 4]) -> (u16, u16) {
    (u16::from_be_bytes([ip[0], ip[1]]), u16::from_be_bytes([ip[2], ip[3]]))
}

/// Parse an Ethernet frame with optional single `802.1Q` (`0x8100`) tag and strict IPv4/fragment/L4 validation.
///
/// Drops nested QinQ (`0x8100` / `0x88A8`), truncated `ihl`/`total_len`, invalid IPv4 header checksums,
/// RFC 1858 tiny fragments (`frag_off == 1`), `MF` fragments with insufficient L4 header (`< 8` B or `< 20` B TCP),
/// and non-zero fragment offsets that cannot carry L4 ports safely.
pub fn parse_frame(fr: &[u8]) -> Result<ParsedFrame, DropReason> {
    if fr.len() < 14 {
        return Err(DropReason::MalformedPacket);
    }
    let outer_et = be16(fr, 12).ok_or(DropReason::MalformedPacket)?;
    let (vlan, eth_hlen, ethertype) = if outer_et == 0x8100 {
        if fr.len() < 18 {
            return Err(DropReason::MalformedPacket);
        }
        let tci = be16(fr, 14).ok_or(DropReason::MalformedPacket)?;
        let inner = be16(fr, 16).ok_or(DropReason::MalformedPacket)?;
        if inner == 0x8100 || inner == 0x88A8 {
            return Err(DropReason::MalformedPacket);
        }
        (Some(tci & 0x0FFF), 18usize, inner)
    } else if outer_et == 0x88A8 {
        return Err(DropReason::MalformedPacket);
    } else {
        (None, 14usize, outer_et)
    };

    if ethertype != 0x0800 {
        return Ok(ParsedFrame {
            vlan,
            eth_hlen,
            ethertype,
            ip_off: eth_hlen,
            ihl: 0,
            total_len: 0,
            ttl: 0,
            proto: 0,
            frag_off: 0,
            mf: false,
            df: false,
            src_ip: [0; 4],
            dst_ip: [0; 4],
            l4_off: eth_hlen,
            l4_len: 0,
            sport: 0,
            dport: 0,
            tcp_flags: 0,
            tcp_seq: 0,
            tcp_ack: 0,
            icmp_type: 0,
            icmp_id: 0,
        });
    }

    let ip_off = eth_hlen;
    if fr.len() < ip_off + 20 {
        return Err(DropReason::MalformedPacket);
    }
    let ver = fr[ip_off] >> 4;
    if ver != 4 {
        return Err(DropReason::MalformedPacket);
    }
    let ihl = ((fr[ip_off] & 0x0F) as usize) * 4;
    let total_len = be16(fr, ip_off + 2).ok_or(DropReason::MalformedPacket)? as usize;
    if ihl < 20 || total_len < ihl || total_len > fr.len() - ip_off {
        return Err(DropReason::MalformedPacket);
    }
    if inet_checksum(&fr[ip_off..ip_off + ihl]) != 0 {
        return Err(DropReason::MalformedPacket);
    }

    let flags_frag = be16(fr, ip_off + 6).ok_or(DropReason::MalformedPacket)?;
    let df = (flags_frag & 0x4000) != 0;
    let mf = (flags_frag & 0x2000) != 0;
    let frag_off = flags_frag & 0x1FFF;
    let l4_len = total_len - ihl;

    // Fragment hardening: drop RFC 1858 tiny fragments (frag_off == 1), MF with < 8 B L4 header,
    // and any non-zero offset fragments so L4 ports cannot be split or overwritten across fragments.
    if frag_off == 1 || (mf && l4_len < 8) || frag_off > 0 {
        return Err(DropReason::MalformedPacket);
    }

    let ttl = fr[ip_off + 8];
    let proto = fr[ip_off + 9];
    let src_ip = four(fr, ip_off + 12).ok_or(DropReason::MalformedPacket)?;
    let dst_ip = four(fr, ip_off + 16).ok_or(DropReason::MalformedPacket)?;
    let l4_off = ip_off + ihl;

    if proto == PROTO_TCP && mf && l4_len < 20 {
        return Err(DropReason::MalformedPacket);
    }

    let mut sport = 0u16;
    let mut dport = 0u16;
    let mut tcp_flags = 0u8;
    let mut tcp_seq = 0u32;
    let mut tcp_ack = 0u32;
    let mut icmp_type = 0u8;
    let mut icmp_id = 0u16;

    match proto {
        PROTO_TCP => {
            if l4_len < 20 {
                return Err(DropReason::MalformedPacket);
            }
            let doff = ((fr[l4_off + 12] >> 4) as usize) * 4;
            if doff < 20 || doff > l4_len {
                return Err(DropReason::MalformedPacket);
            }
            sport = be16(fr, l4_off).ok_or(DropReason::MalformedPacket)?;
            dport = be16(fr, l4_off + 2).ok_or(DropReason::MalformedPacket)?;
            tcp_seq = be32(fr, l4_off + 4).ok_or(DropReason::MalformedPacket)?;
            tcp_ack = be32(fr, l4_off + 8).ok_or(DropReason::MalformedPacket)?;
            tcp_flags = fr[l4_off + 13];
        }
        PROTO_UDP => {
            if l4_len < 8 {
                return Err(DropReason::MalformedPacket);
            }
            let ulen = be16(fr, l4_off + 4).ok_or(DropReason::MalformedPacket)? as usize;
            if ulen < 8 || ulen > l4_len {
                return Err(DropReason::MalformedPacket);
            }
            sport = be16(fr, l4_off).ok_or(DropReason::MalformedPacket)?;
            dport = be16(fr, l4_off + 2).ok_or(DropReason::MalformedPacket)?;
        }
        PROTO_ICMP => {
            if l4_len < 4 {
                return Err(DropReason::MalformedPacket);
            }
            icmp_type = fr[l4_off];
            if (icmp_type == 8 || icmp_type == 0) && l4_len < 8 {
                return Err(DropReason::MalformedPacket);
            }
            if l4_len >= 8 {
                icmp_id = be16(fr, l4_off + 4).ok_or(DropReason::MalformedPacket)?;
            }
        }
        _ => {}
    }

    Ok(ParsedFrame {
        vlan,
        eth_hlen,
        ethertype,
        ip_off,
        ihl,
        total_len,
        ttl,
        proto,
        frag_off,
        mf,
        df,
        src_ip,
        dst_ip,
        l4_off,
        l4_len,
        sport,
        dport,
        tcp_flags,
        tcp_seq,
        tcp_ack,
        icmp_type,
        icmp_id,
    })
}

/// Apply NAT address/port rewriting and TTL decrement in place on a parsed frame buffer.
///
/// Drops (`returns Err(DropReason::TtlExpired)`) any frame with `ttl <= 1` BEFORE decrementing `ttl`.
/// Recomputes IPv4 and TCP/UDP checksums incrementally via RFC 1624, folding updated non-zero UDP
/// checksums from `0x0000` to `0xFFFF` per RFC 768.
pub fn apply_nat_rewrite(fr: &mut [u8], pkt: &ParsedFrame, nat: &NatRewrite) -> Result<(), DropReason> {
    if pkt.ethertype != 0x0800 || pkt.ihl < 20 || pkt.ip_off + pkt.total_len > fr.len() {
        return Err(DropReason::MalformedPacket);
    }
    if pkt.ttl <= 1 {
        return Err(DropReason::TtlExpired);
    }

    let ip_off = pkt.ip_off;
    let l4_off = pkt.l4_off;

    let old_ttl_proto = u16::from_be_bytes([fr[ip_off + 8], fr[ip_off + 9]]);
    let new_ttl = pkt.ttl - 1;
    let new_ttl_proto = u16::from_be_bytes([new_ttl, pkt.proto]);
    fr[ip_off + 8] = new_ttl;

    let old_src_ip = pkt.src_ip;
    let old_dst_ip = pkt.dst_ip;
    let new_src_ip = nat.new_src.0;
    let new_dst_ip = nat.new_dst.0;

    fr[ip_off + 12..ip_off + 16].copy_from_slice(&new_src_ip);
    fr[ip_off + 16..ip_off + 20].copy_from_slice(&new_dst_ip);

    let (os0, os1) = ip_to_words(old_src_ip);
    let (od0, od1) = ip_to_words(old_dst_ip);
    let (ns0, ns1) = ip_to_words(new_src_ip);
    let (nd0, nd1) = ip_to_words(new_dst_ip);

    let old_ip_ck = u16::from_be_bytes([fr[ip_off + 10], fr[ip_off + 11]]);
    let new_ip_ck = csum_update_words(
        old_ip_ck,
        &[old_ttl_proto, os0, os1, od0, od1],
        &[new_ttl_proto, ns0, ns1, nd0, nd1],
    );
    fr[ip_off + 10..ip_off + 12].copy_from_slice(&new_ip_ck.to_be_bytes());

    match pkt.proto {
        PROTO_TCP => {
            if pkt.l4_len < 20 || l4_off + 20 > fr.len() {
                return Err(DropReason::MalformedPacket);
            }
            let old_sport = pkt.sport;
            let old_dport = pkt.dport;
            let new_sport = nat.new_src.1;
            let new_dport = nat.new_dst.1;
            fr[l4_off..l4_off + 2].copy_from_slice(&new_sport.to_be_bytes());
            fr[l4_off + 2..l4_off + 4].copy_from_slice(&new_dport.to_be_bytes());
            let old_tck = u16::from_be_bytes([fr[l4_off + 16], fr[l4_off + 17]]);
            let new_tck = csum_update_words(
                old_tck,
                &[os0, os1, od0, od1, old_sport, old_dport],
                &[ns0, ns1, nd0, nd1, new_sport, new_dport],
            );
            fr[l4_off + 16..l4_off + 18].copy_from_slice(&new_tck.to_be_bytes());
        }
        PROTO_UDP => {
            if pkt.l4_len < 8 || l4_off + 8 > fr.len() {
                return Err(DropReason::MalformedPacket);
            }
            let old_sport = pkt.sport;
            let old_dport = pkt.dport;
            let new_sport = nat.new_src.1;
            let new_dport = nat.new_dst.1;
            fr[l4_off..l4_off + 2].copy_from_slice(&new_sport.to_be_bytes());
            fr[l4_off + 2..l4_off + 4].copy_from_slice(&new_dport.to_be_bytes());
            let old_uck = u16::from_be_bytes([fr[l4_off + 6], fr[l4_off + 7]]);
            if old_uck != 0 {
                let mut new_uck = csum_update_words(
                    old_uck,
                    &[os0, os1, od0, od1, old_sport, old_dport],
                    &[ns0, ns1, nd0, nd1, new_sport, new_dport],
                );
                if new_uck == 0 {
                    new_uck = 0xFFFF;
                }
                fr[l4_off + 6..l4_off + 8].copy_from_slice(&new_uck.to_be_bytes());
            }
        }
        _ => {}
    }
    Ok(())
}

/// Clean-room scalar integer `SipHash-2-4` (Aumasson & Bernstein 2012, 0 SIMD, 0 crates).
pub fn siphash24(k0: u64, k1: u64, data: &[u8]) -> u64 {
    #[inline(always)]
    fn sipround(v0: &mut u64, v1: &mut u64, v2: &mut u64, v3: &mut u64) {
        *v0 = v0.wrapping_add(*v1);
        *v1 = v1.rotate_left(13);
        *v1 ^= *v0;
        *v0 = v0.rotate_left(32);
        *v2 = v2.wrapping_add(*v3);
        *v3 = v3.rotate_left(16);
        *v3 ^= *v2;
        *v0 = v0.wrapping_add(*v3);
        *v3 = v3.rotate_left(21);
        *v3 ^= *v0;
        *v2 = v2.wrapping_add(*v1);
        *v1 = v1.rotate_left(17);
        *v1 ^= *v2;
        *v2 = v2.rotate_left(32);
    }

    let mut v0 = 0x736f_6d65_7073_6575u64 ^ k0;
    let mut v1 = 0x646f_7261_6e64_6f6du64 ^ k1;
    let mut v2 = 0x6c79_6765_6e65_7261u64 ^ k0;
    let mut v3 = 0x7465_6462_7974_6573u64 ^ k1;

    let mut i = 0usize;
    while i + 8 <= data.len() {
        let m = u64::from_le_bytes([
            data[i],
            data[i + 1],
            data[i + 2],
            data[i + 3],
            data[i + 4],
            data[i + 5],
            data[i + 6],
            data[i + 7],
        ]);
        v3 ^= m;
        sipround(&mut v0, &mut v1, &mut v2, &mut v3);
        sipround(&mut v0, &mut v1, &mut v2, &mut v3);
        v0 ^= m;
        i += 8;
    }

    let mut b = ((data.len() as u64) & 0xFF) << 56;
    let rem = data.len() - i;
    for j in 0..rem {
        b |= (data[i + j] as u64) << (j * 8);
    }
    v3 ^= b;
    sipround(&mut v0, &mut v1, &mut v2, &mut v3);
    sipround(&mut v0, &mut v1, &mut v2, &mut v3);
    v0 ^= b;

    v2 ^= 0xFF;
    for _ in 0..4 {
        sipround(&mut v0, &mut v1, &mut v2, &mut v3);
    }
    v0 ^ v1 ^ v2 ^ v3
}

/// Fail-closed SYN-cookie key holder (keyed exclusively from `rng::fill_secret`).
#[derive(Clone, Copy)]
pub struct SynCookieKeys {
    pub ready: bool,
    k0: u64,
    k1: u64,
    prev_k0: u64,
    prev_k1: u64,
    pub last_rotate_s: u32,
}

impl SynCookieKeys {
    pub const fn new() -> Self {
        Self { ready: false, k0: 0, k1: 0, prev_k0: 0, prev_k1: 0, last_rotate_s: 0 }
    }

    /// Rotate to a fresh 128-bit secret and wipe the superseded key material.
    pub fn rotate(&mut self, secret: &[u8; 16], now_s: u32) {
        let old0 = self.prev_k0;
        let old1 = self.prev_k1;
        core::hint::black_box(old0 ^ old1);
        self.prev_k0 = self.k0;
        self.prev_k1 = self.k1;
        self.k0 = u64::from_le_bytes([
            secret[0], secret[1], secret[2], secret[3], secret[4], secret[5], secret[6], secret[7],
        ]);
        self.k1 = u64::from_le_bytes([
            secret[8], secret[9], secret[10], secret[11], secret[12], secret[13], secret[14], secret[15],
        ]);
        self.ready = true;
        self.last_rotate_s = now_s;
    }

    pub fn wipe_all(&mut self) {
        self.ready = false;
        self.k0 = 0;
        self.k1 = 0;
        self.prev_k0 = 0;
        self.prev_k1 = 0;
        core::hint::black_box((self.k0, self.k1, self.prev_k0, self.prev_k1));
    }

    fn cookie_with_key(
        k0: u64,
        k1: u64,
        src_ip: [u8; 4],
        dst_ip: [u8; 4],
        sport: u16,
        dport: u16,
        client_isn: u32,
        minute_bucket: u32,
    ) -> u32 {
        let mut msg = [0u8; 20];
        msg[0..4].copy_from_slice(&src_ip);
        msg[4..8].copy_from_slice(&dst_ip);
        msg[8..10].copy_from_slice(&sport.to_be_bytes());
        msg[10..12].copy_from_slice(&dport.to_be_bytes());
        msg[12..16].copy_from_slice(&client_isn.to_be_bytes());
        let epoch5 = minute_bucket & 0x1F;
        msg[16..20].copy_from_slice(&epoch5.to_be_bytes());
        let h = siphash24(k0, k1, &msg) as u32;
        (epoch5 << 27) | (h & 0x07FF_FFFF)
    }

    pub fn emit(
        &self,
        src_ip: [u8; 4],
        dst_ip: [u8; 4],
        sport: u16,
        dport: u16,
        client_isn: u32,
        now_s: u32,
    ) -> Option<u32> {
        if !self.ready {
            return None;
        }
        Some(Self::cookie_with_key(
            self.k0,
            self.k1,
            src_ip,
            dst_ip,
            sport,
            dport,
            client_isn,
            now_s / 60,
        ))
    }

    pub fn verify(
        &self,
        src_ip: [u8; 4],
        dst_ip: [u8; 4],
        sport: u16,
        dport: u16,
        client_isn: u32,
        cookie: u32,
        now_s: u32,
    ) -> bool {
        if !self.ready {
            return false;
        }
        let cur_min = now_s / 60;
        for bucket in [cur_min, cur_min.wrapping_sub(1)] {
            if Self::cookie_with_key(self.k0, self.k1, src_ip, dst_ip, sport, dport, client_isn, bucket) == cookie {
                return true;
            }
            if (self.prev_k0 != 0 || self.prev_k1 != 0)
                && Self::cookie_with_key(self.prev_k0, self.prev_k1, src_ip, dst_ip, sport, dport, client_isn, bucket)
                    == cookie
            {
                return true;
            }
        }
        false
    }
}

/// Per-`/24` token-bucket rate limiter entry.
#[derive(Clone, Copy)]
pub struct RateBucket {
    pub prefix24: [u8; 3],
    pub used: bool,
    pub tokens: u32,
    pub last_ms: u64,
}

impl RateBucket {
    pub const fn empty() -> Self {
        Self { prefix24: [0; 3], used: false, tokens: RATE_BURST_MAX, last_ms: 0 }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[repr(u8)]
pub enum ConnState {
    Free = 0,
    SynSent = 1,
    SynRecv = 2,
    Established = 3,
    FinWait = 4,
    UdpUnassured = 5,
    UdpAssured = 6,
}

impl ConnState {
    fn timeout_s(self) -> u32 {
        match self {
            Self::Free => 0,
            Self::SynSent | Self::SynRecv => TIMEOUT_SYN_S,
            Self::Established => TIMEOUT_TCP_EST_S,
            Self::FinWait => TIMEOUT_TCP_FIN_S,
            Self::UdpUnassured => TIMEOUT_UDP_UNASSURED_S,
            Self::UdpAssured => TIMEOUT_UDP_ASSURED_S,
        }
    }

    fn is_half_open(self) -> bool {
        matches!(self, Self::SynSent | Self::SynRecv | Self::UdpUnassured)
    }
}

/// Canonical 5-tuple lookup key for conntrack forward/reverse directions.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct FlowKey {
    pub proto: u8,
    pub zone: u8,
    pub src_ip: [u8; 4],
    pub dst_ip: [u8; 4],
    pub sport: u16,
    pub dport: u16,
}

impl FlowKey {
    fn bucket(&self) -> usize {
        let mut h = 0x9E37_79B9_7F4A_7C15u64;
        h ^= u32::from_be_bytes(self.src_ip) as u64;
        h = h.rotate_left(13).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        h ^= u32::from_be_bytes(self.dst_ip) as u64;
        h = h.rotate_left(17).wrapping_mul(0x94D0_49BB_1331_11EB);
        h ^= ((self.sport as u64) << 16) | (self.dport as u64);
        h ^= ((self.proto as u64) << 8) | (self.zone as u64);
        h ^= h >> 31;
        h = h.wrapping_mul(0xFF51_AFD7_ED55_8CCD);
        h ^= h >> 33;
        (h as usize) & (CT_BUCKETS - 1)
    }
}

/// Fixed 64-byte conntrack entry (`4096 * 64 B = 256 KiB` lazily allocated).
#[derive(Clone, Copy)]
#[repr(C)]
pub struct ConntrackEntry {
    pub orig_src_ip: [u8; 4],
    pub orig_dst_ip: [u8; 4],
    pub orig_sport: u16,
    pub orig_dport: u16,
    pub reply_src_ip: [u8; 4],
    pub reply_dst_ip: [u8; 4],
    pub reply_sport: u16,
    pub reply_dport: u16,
    pub nat_src_ip: [u8; 4],
    pub nat_dst_ip: [u8; 4],
    pub nat_sport: u16,
    pub nat_dport: u16,
    pub last_seen_s: u32,
    pub packets: u32,
    pub bytes: u32,
    pub proto: u8,
    pub in_zone: u8,
    pub out_zone: u8,
    pub state: ConnState,
    pub flags: u8,
    pub out_if: u8,
    pub vlan: u16,
    pub next_free: u16,
    pub _pad: [u8; 6],
}

const _: () = assert!(core::mem::size_of::<ConntrackEntry>() == 64);

impl ConntrackEntry {
    pub const fn empty() -> Self {
        Self {
            orig_src_ip: [0; 4],
            orig_dst_ip: [0; 4],
            orig_sport: 0,
            orig_dport: 0,
            reply_src_ip: [0; 4],
            reply_dst_ip: [0; 4],
            reply_sport: 0,
            reply_dport: 0,
            nat_src_ip: [0; 4],
            nat_dst_ip: [0; 4],
            nat_sport: 0,
            nat_dport: 0,
            last_seen_s: 0,
            packets: 0,
            bytes: 0,
            proto: 0,
            in_zone: 0,
            out_zone: 0,
            state: ConnState::Free,
            flags: 0,
            out_if: 0,
            vlan: 0,
            next_free: NONE_IDX,
            _pad: [0; 6],
        }
    }

    fn orig_key(&self) -> FlowKey {
        FlowKey {
            proto: self.proto,
            zone: self.in_zone,
            src_ip: self.orig_src_ip,
            dst_ip: self.orig_dst_ip,
            sport: self.orig_sport,
            dport: self.orig_dport,
        }
    }

    fn reply_key(&self) -> FlowKey {
        FlowKey {
            proto: self.proto,
            zone: self.out_zone,
            src_ip: self.reply_src_ip,
            dst_ip: self.reply_dst_ip,
            sport: self.reply_sport,
            dport: self.reply_dport,
        }
    }
}

/// Bounded O(1) set-associative conntrack table (`512` buckets x `8` ways = `4096` slots).
pub struct ConntrackTable {
    entries: Vec<ConntrackEntry>,
    fwd_buckets: Vec<[u16; CT_WAYS]>,
    rev_buckets: Vec<[u16; CT_WAYS]>,
    free_head: u16,
    clock_hand: u16,
    pub active_count: usize,
    pub evicted_halfopen: u64,
    pub evicted_total: u64,
    pub last_probe_steps: u8,
}

impl ConntrackTable {
    /// Lazily allocate the 4096-entry table (`~272 KiB` total, `0` B when firewall disabled).
    pub fn try_new() -> Option<Self> {
        let mut entries = Vec::new();
        entries.try_reserve_exact(MAX_CONNTRACK).ok()?;
        for i in 0..MAX_CONNTRACK {
            let mut e = ConntrackEntry::empty();
            e.next_free = if i + 1 < MAX_CONNTRACK { (i + 1) as u16 } else { NONE_IDX };
            entries.push(e);
        }
        let mut fwd_buckets = Vec::new();
        fwd_buckets.try_reserve_exact(CT_BUCKETS).ok()?;
        fwd_buckets.resize(CT_BUCKETS, [NONE_IDX; CT_WAYS]);

        let mut rev_buckets = Vec::new();
        rev_buckets.try_reserve_exact(CT_BUCKETS).ok()?;
        rev_buckets.resize(CT_BUCKETS, [NONE_IDX; CT_WAYS]);

        Some(Self {
            entries,
            fwd_buckets,
            rev_buckets,
            free_head: 0,
            clock_hand: 0,
            active_count: 0,
            evicted_halfopen: 0,
            evicted_total: 0,
            last_probe_steps: 0,
        })
    }

    fn lookup_fwd(&mut self, key: &FlowKey) -> Option<u16> {
        let b = key.bucket();
        let mut steps = 0u8;
        for &idx in &self.fwd_buckets[b] {
            steps += 1;
            if idx == NONE_IDX {
                continue;
            }
            let e = &self.entries[idx as usize];
            if e.state != ConnState::Free && e.orig_key() == *key {
                self.last_probe_steps = steps;
                return Some(idx);
            }
        }
        self.last_probe_steps = steps;
        None
    }

    fn lookup_rev(&mut self, key: &FlowKey) -> Option<u16> {
        let b = key.bucket();
        let mut steps = 0u8;
        for &idx in &self.rev_buckets[b] {
            steps += 1;
            if idx == NONE_IDX {
                continue;
            }
            let e = &self.entries[idx as usize];
            if e.state != ConnState::Free && e.reply_key() == *key {
                self.last_probe_steps = steps;
                return Some(idx);
            }
        }
        self.last_probe_steps = steps;
        None
    }

    fn unlink_idx(&mut self, idx: u16) {
        let e = self.entries[idx as usize];
        if e.state == ConnState::Free {
            return;
        }
        let fb = e.orig_key().bucket();
        for slot in &mut self.fwd_buckets[fb] {
            if *slot == idx {
                *slot = NONE_IDX;
                break;
            }
        }
        let rb = e.reply_key().bucket();
        for slot in &mut self.rev_buckets[rb] {
            if *slot == idx {
                *slot = NONE_IDX;
                break;
            }
        }
        let was_half = e.state.is_half_open();
        self.entries[idx as usize].state = ConnState::Free;
        self.entries[idx as usize].next_free = self.free_head;
        self.free_head = idx;
        self.active_count = self.active_count.saturating_sub(1);
        self.evicted_total += 1;
        if was_half {
            self.evicted_halfopen += 1;
        }
    }

    fn victim_score(e: &ConntrackEntry, now_s: u32) -> (u8, u32) {
        let age = now_s.saturating_sub(e.last_seen_s);
        let expired = age > e.state.timeout_s();
        if expired {
            (0, u32::MAX - age)
        } else if e.state.is_half_open() {
            (1, e.last_seen_s)
        } else {
            (2, e.last_seen_s)
        }
    }

    fn ensure_bucket_room(&mut self, fwd: bool, b: usize, now_s: u32) -> usize {
        let ways = if fwd { &self.fwd_buckets[b] } else { &self.rev_buckets[b] };
        if let Some(pos) = ways.iter().position(|&idx| idx == NONE_IDX) {
            return pos;
        }
        let mut best_pos = 0usize;
        let mut best_score = (3u8, u32::MAX);
        for (pos, &idx) in ways.iter().enumerate() {
            let sc = Self::victim_score(&self.entries[idx as usize], now_s);
            if sc < best_score {
                best_score = sc;
                best_pos = pos;
            }
        }
        let victim = ways[best_pos];
        self.unlink_idx(victim);
        best_pos
    }

    fn alloc_slot(&mut self, now_s: u32) -> u16 {
        if self.free_head != NONE_IDX {
            let idx = self.free_head;
            self.free_head = self.entries[idx as usize].next_free;
            return idx;
        }
        // Table is full: strictly bounded O(1) scan of 8 entries from clock_hand.
        let start = (self.clock_hand as usize) % MAX_CONNTRACK;
        let mut best_idx = start as u16;
        let mut best_score = (3u8, u32::MAX);
        for step in 0..CONNTRACK_PROBE_MAX {
            let i = (start + step) % MAX_CONNTRACK;
            let sc = Self::victim_score(&self.entries[i], now_s);
            if sc < best_score {
                best_score = sc;
                best_idx = i as u16;
                if sc.0 == 0 {
                    break;
                }
            }
        }
        self.clock_hand = ((start + CONNTRACK_PROBE_MAX) % MAX_CONNTRACK) as u16;
        self.unlink_idx(best_idx);
        let idx = self.free_head;
        self.free_head = self.entries[idx as usize].next_free;
        idx
    }

    pub fn insert(&mut self, mut entry: ConntrackEntry, now_s: u32) -> u16 {
        entry.last_seen_s = now_s;
        let fb = entry.orig_key().bucket();
        let rb = entry.reply_key().bucket();
        let fpos = self.ensure_bucket_room(true, fb, now_s);
        let rpos = self.ensure_bucket_room(false, rb, now_s);
        let idx = self.alloc_slot(now_s);
        entry.next_free = NONE_IDX;
        self.entries[idx as usize] = entry;
        self.fwd_buckets[fb][fpos] = idx;
        self.rev_buckets[rb][rpos] = idx;
        self.active_count += 1;
        idx
    }
}

/// Runtime telemetry and drop counters for `afriwall status`.
#[derive(Clone, Copy, Default, Debug)]
pub struct AfriWallStats {
    pub packets_in: u64,
    pub packets_pass_local: u64,
    pub packets_forward: u64,
    pub drop_bcp38: u64,
    pub drop_default_deny: u64,
    pub drop_rate_limited: u64,
    pub drop_egress_denied: u64,
    pub drop_malformed: u64,
    pub drop_ttl_expired: u64,
    pub drop_syn_nosource: u64,
    pub syn_cookies_sent: u64,
    pub syn_cookies_ok: u64,
    pub nat_snat: u64,
    pub nat_dnat: u64,
    pub nat_hairpin: u64,
}

/// Complete AfriWall firewall + AfriRoute NAT decision engine (`0` B static `.bss` when disabled).
pub struct AfriWall {
    pub enabled: bool,
    pub wan_ip: [u8; 4],
    pub lan_gw_ip: [u8; 4],
    pub lan_net: [u8; 4],
    pub lan_mask: [u8; 4],
    pub wan_if: u8,
    pub lan_if: u8,
    pub wan_dhcp_active: bool,
    pub wan_drop_rfc1918: bool,
    pub lan_egress: EgressPolicy,
    pub guest_egress: EgressPolicy,
    pub iot_egress: EgressPolicy,
    pub local_services: [LocalService; MAX_LOCAL_PORTS],
    pub dnat_rules: [DnatRule; MAX_DNAT_RULES],
    pub rate_buckets: [RateBucket; RATE_BUCKETS],
    pub syn_keys: SynCookieKeys,
    pub conntrack: ConntrackTable,
    pub next_ephemeral: u16,
    pub dish_route: Option<(u8, [u8; 4])>,
    pub stats: AfriWallStats,
}

impl AfriWall {
    /// Lazily construct an enabled `AfriWall` with its `4096`-entry conntrack table.
    pub fn try_new(wan_ip: [u8; 4], lan_gw_ip: [u8; 4], lan_net: [u8; 4], lan_mask: [u8; 4]) -> Option<Self> {
        let conntrack = ConntrackTable::try_new()?;
        Some(Self {
            enabled: true,
            wan_ip,
            lan_gw_ip,
            lan_net,
            lan_mask,
            wan_if: 0,
            lan_if: 1,
            wan_dhcp_active: true,
            wan_drop_rfc1918: false,
            lan_egress: EgressPolicy::FullWan,
            guest_egress: EgressPolicy::FullWan,
            iot_egress: EgressPolicy::Offline,
            local_services: [LocalService::empty(); MAX_LOCAL_PORTS],
            dnat_rules: [DnatRule::empty(); MAX_DNAT_RULES],
            rate_buckets: [RateBucket::empty(); RATE_BUCKETS],
            syn_keys: SynCookieKeys::new(),
            conntrack,
            next_ephemeral: EPHEMERAL_MIN,
            dish_route: None,
            stats: AfriWallStats::default(),
        })
    }

    /// Clear dynamic SNAT conntrack entries after multi-WAN failover/failback (preserving hairpin
    /// flows and any active Starlink `192.168.100.1/32` dish telemetry route).
    pub fn clear_snat_on_failover(&mut self, keep_dst_ip: Option<[u8; 4]>) {
        for idx in 0..MAX_CONNTRACK {
            let e = self.conntrack.entries[idx];
            if e.state != ConnState::Free
                && (e.flags & FLAG_SNAT) != 0
                && (e.flags & FLAG_HAIRPIN) == 0
                && keep_dst_ip.map_or(true, |ip| e.orig_dst_ip != ip)
            {
                self.conntrack.unlink_idx(idx as u16);
            }
        }
    }

    pub fn set_local_service(&mut self, proto: u8, port: u16, active: bool) {
        if port == 0 {
            return;
        }
        if let Some(s) = self.local_services.iter_mut().find(|s| s.active && s.proto == proto && s.port == port) {
            s.active = active;
            return;
        }
        if active {
            if let Some(s) = self.local_services.iter_mut().find(|s| !s.active) {
                *s = LocalService { active: true, proto, port };
            }
        }
    }

    pub fn clear_local_services(&mut self) {
        for s in &mut self.local_services {
            *s = LocalService::empty();
        }
    }

    pub fn is_local_listener(&self, proto: u8, port: u16) -> bool {
        port != 0 && self.local_services.iter().any(|s| s.active && s.proto == proto && s.port == port)
    }

    pub fn add_dnat(&mut self, proto: u8, wan_port: u16, lan_ip: [u8; 4], lan_port: u16) -> bool {
        if wan_port == 0 || lan_port == 0 {
            return false;
        }
        if let Some(r) = self.dnat_rules.iter_mut().find(|r| r.active && r.proto == proto && r.wan_port == wan_port) {
            r.lan_ip = lan_ip;
            r.lan_port = lan_port;
            return true;
        }
        if let Some(r) = self.dnat_rules.iter_mut().find(|r| !r.active) {
            *r = DnatRule { active: true, proto, wan_port, lan_ip, lan_port };
            return true;
        }
        false
    }

    fn find_dnat(&self, proto: u8, wan_port: u16) -> Option<DnatRule> {
        self.dnat_rules
            .iter()
            .copied()
            .find(|r| r.active && r.proto == proto && r.wan_port == wan_port)
    }

    fn alloc_ephemeral(&mut self) -> u16 {
        let p = self.next_ephemeral;
        self.next_ephemeral = if p >= EPHEMERAL_MAX { EPHEMERAL_MIN } else { p + 1 };
        p
    }

    fn in_lan_subnet(&self, ip: [u8; 4]) -> bool {
        if self.lan_mask == [0; 4] {
            return false;
        }
        (0..4).all(|i| (ip[i] & self.lan_mask[i]) == (self.lan_net[i] & self.lan_mask[i]))
    }

    fn is_lan_directed_broadcast(&self, ip: [u8; 4]) -> bool {
        if self.lan_mask == [0; 4] || self.lan_mask == [255, 255, 255, 255] || !self.in_lan_subnet(ip) {
            return false;
        }
        (0..4).all(|i| (ip[i] & !self.lan_mask[i]) == (!self.lan_mask[i]))
    }

    fn is_wan_martian(&self, pkt: &ParsedFrame) -> bool {
        let s = pkt.src_ip;
        // Allow DHCP client/server bootstrap 0.0.0.0 -> 255.255.255.255 UDP 67/68 while WAN DHCP is active.
        if self.wan_dhcp_active
            && pkt.proto == PROTO_UDP
            && s == [0, 0, 0, 0]
            && pkt.dst_ip == [255, 255, 255, 255]
            && ((pkt.sport == 67 && pkt.dport == 68) || (pkt.sport == 68 && pkt.dport == 67))
        {
            return false;
        }
        if s == pkt.dst_ip && s != [0; 4] {
            return true; // Land attack
        }
        if s[0] == 0 || s[0] == 127 || pkt.dst_ip[0] == 127 || (s[0] == 169 && s[1] == 254) || s[0] >= 224 {
            return true;
        }
        if self.in_lan_subnet(s) {
            return true;
        }
        if self.wan_drop_rfc1918
            && (s[0] == 10 || (s[0] == 172 && (16..=31).contains(&s[1])) || (s[0] == 192 && s[1] == 168))
        {
            return true;
        }
        false
    }

    /// Consume 1 token from the `/24` source bucket. Returns `true` if permitted, `false` if rate-limited.
    fn take_rate_token(&mut self, src_ip: [u8; 4], now_ms: u64) -> bool {
        let prefix = [src_ip[0], src_ip[1], src_ip[2]];
        let idx = ((prefix[0] as usize)
            ^ ((prefix[1] as usize).wrapping_mul(31))
            ^ ((prefix[2] as usize).wrapping_mul(131)))
            & (RATE_BUCKETS - 1);
        let b = &mut self.rate_buckets[idx];
        if !b.used || b.prefix24 != prefix {
            b.prefix24 = prefix;
            b.used = true;
            b.tokens = RATE_BURST_MAX - 1;
            b.last_ms = now_ms;
            return true;
        }
        let elapsed_ms = now_ms.saturating_sub(b.last_ms);
        let refill = ((elapsed_ms.saturating_mul(RATE_REFILL_PER_S as u64)) / 1000) as u32;
        if refill > 0 {
            b.tokens = (b.tokens.saturating_add(refill)).min(RATE_BURST_MAX);
            b.last_ms = now_ms;
        }
        if b.tokens == 0 {
            return false;
        }
        b.tokens -= 1;
        true
    }

    fn policy_for_zone(&self, z: Zone) -> EgressPolicy {
        match z {
            Zone::Lan | Zone::Dmz | Zone::Loopback => self.lan_egress,
            Zone::Guest => self.guest_egress,
            Zone::IoT => self.iot_egress,
            Zone::Wan => EgressPolicy::FullWan,
        }
    }

    fn record_drop(&mut self, r: DropReason) -> AfriWallVerdict {
        match r {
            DropReason::Bcp38Spoof => self.stats.drop_bcp38 += 1,
            DropReason::DefaultDenyWan => self.stats.drop_default_deny += 1,
            DropReason::RateLimited => self.stats.drop_rate_limited += 1,
            DropReason::EgressPolicyDenied => self.stats.drop_egress_denied += 1,
            DropReason::MalformedPacket => self.stats.drop_malformed += 1,
            DropReason::TtlExpired => self.stats.drop_ttl_expired += 1,
            DropReason::SynCookieNoSource => self.stats.drop_syn_nosource += 1,
            DropReason::Disabled => {}
        }
        AfriWallVerdict::Drop(r)
    }

    /// Evaluate any Ethernet/IPv4 frame arriving on `in_zone` at `(now_ms, now_s)`.
    pub fn eval_packet(&mut self, in_zone: Zone, frame: &[u8], now_ms: u64, now_s: u32) -> AfriWallVerdict {
        if !self.enabled {
            return AfriWallVerdict::PassLocal;
        }
        self.stats.packets_in += 1;

        let pkt = match parse_frame(frame) {
            Ok(p) => p,
            Err(r) => return self.record_drop(r),
        };
        if pkt.ethertype == 0x0806 {
            self.stats.packets_pass_local += 1;
            return AfriWallVerdict::PassLocal;
        }
        if pkt.ethertype != 0x0800 {
            return self.record_drop(DropReason::DefaultDenyWan);
        }
        if pkt.ttl == 0 {
            return self.record_drop(DropReason::TtlExpired);
        }
        if in_zone != Zone::Loopback && (pkt.src_ip[0] == 127 || pkt.dst_ip[0] == 127) {
            return self.record_drop(DropReason::Bcp38Spoof);
        }

        match in_zone {
            Zone::Wan => self.eval_wan_ingress(&pkt, now_ms, now_s),
            Zone::Lan | Zone::Dmz | Zone::Guest | Zone::IoT => self.eval_lan_ingress(in_zone, &pkt, now_s),
            Zone::Loopback => {
                self.stats.packets_pass_local += 1;
                AfriWallVerdict::PassLocal
            }
        }
    }

    fn update_ct_tcp(e: &mut ConntrackEntry, flags: u8, is_reply: bool) {
        if (flags & TCP_RST) != 0 {
            e.state = ConnState::FinWait;
        } else if (flags & TCP_FIN) != 0 {
            e.state = ConnState::FinWait;
        } else if e.state == ConnState::SynSent && is_reply && (flags & (TCP_SYN | TCP_ACK)) == (TCP_SYN | TCP_ACK) {
            e.state = ConnState::SynRecv;
        } else if e.state == ConnState::SynRecv && !is_reply && (flags & TCP_ACK) != 0 {
            e.state = ConnState::Established;
        }
    }

    #[inline(never)]
    fn insert_flow(
        &mut self,
        pkt: &ParsedFrame,
        in_zone: Zone,
        out_zone: Zone,
        nat_src: ([u8; 4], u16),
        nat_dst: ([u8; 4], u16),
        reply_src: ([u8; 4], u16),
        reply_dst: ([u8; 4], u16),
        state: ConnState,
        flags: u8,
        out_if: u8,
        now_s: u32,
    ) {
        let mut e = ConntrackEntry::empty();
        e.proto = pkt.proto;
        e.in_zone = in_zone as u8;
        e.out_zone = out_zone as u8;
        e.orig_src_ip = pkt.src_ip;
        e.orig_dst_ip = pkt.dst_ip;
        e.orig_sport = pkt.sport;
        e.orig_dport = pkt.dport;
        e.nat_src_ip = nat_src.0;
        e.nat_dst_ip = nat_dst.0;
        e.nat_sport = nat_src.1;
        e.nat_dport = nat_dst.1;
        e.reply_src_ip = reply_src.0;
        e.reply_dst_ip = reply_dst.0;
        e.reply_sport = reply_src.1;
        e.reply_dport = reply_dst.1;
        e.state = state;
        e.flags = flags;
        e.out_if = out_if;
        e.vlan = pkt.vlan.unwrap_or(0);
        self.conntrack.insert(e, now_s);
    }

    #[inline(never)]
    fn eval_wan_ingress(&mut self, pkt: &ParsedFrame, now_ms: u64, now_s: u32) -> AfriWallVerdict {
        if self.is_wan_martian(pkt) {
            return self.record_drop(DropReason::Bcp38Spoof);
        }

        // Reject UDP :51821 cluster discovery broadcasts or 0.0.0.0 arriving on WAN.
        if pkt.proto == PROTO_UDP
            && pkt.dport == 51821
            && (pkt.dst_ip == [255, 255, 255, 255]
                || pkt.dst_ip == [0; 4]
                || pkt.dst_ip[0] >= 224
                || self.is_lan_directed_broadcast(pkt.dst_ip)
                || (matches!(EgressPolicy::ip_class(pkt.dst_ip), Some(1)) && pkt.dst_ip[3] == 255))
        {
            return self.record_drop(DropReason::DefaultDenyWan);
        }

        // 1. Check reverse conntrack entry (reply to an outbound SNAT or LAN->WAN flow).
        let rev_key = FlowKey {
            proto: pkt.proto,
            zone: Zone::Wan as u8,
            src_ip: pkt.src_ip,
            dst_ip: pkt.dst_ip,
            sport: pkt.sport,
            dport: pkt.dport,
        };
        if let Some(idx) = self.conntrack.lookup_rev(&rev_key) {
            let e = &mut self.conntrack.entries[idx as usize];
            e.last_seen_s = now_s;
            e.packets = e.packets.saturating_add(1);
            e.bytes = e.bytes.saturating_add(pkt.total_len as u32);
            if pkt.proto == PROTO_TCP {
                Self::update_ct_tcp(e, pkt.tcp_flags, true);
            } else if pkt.proto == PROTO_UDP && e.state == ConnState::UdpUnassured {
                e.state = ConnState::UdpAssured;
            }
            if (e.flags & FLAG_SNAT) != 0 {
                if pkt.ttl <= 1 {
                    return self.record_drop(DropReason::TtlExpired);
                }
                let rw = NatRewrite {
                    out_if: self.lan_if,
                    vlan: e.vlan,
                    new_src: (pkt.src_ip, pkt.sport),
                    new_dst: (e.orig_src_ip, e.orig_sport),
                    is_snat: false,
                    is_dnat: true,
                    is_hairpin: (e.flags & FLAG_HAIRPIN) != 0,
                };
                self.stats.packets_forward += 1;
                return AfriWallVerdict::NatRewrite(rw);
            }
            self.stats.packets_pass_local += 1;
            return AfriWallVerdict::PassLocal;
        }

        // 2. Check forward conntrack entry (established inbound DNAT or local flow).
        let fwd_key = FlowKey {
            proto: pkt.proto,
            zone: Zone::Wan as u8,
            src_ip: pkt.src_ip,
            dst_ip: pkt.dst_ip,
            sport: pkt.sport,
            dport: pkt.dport,
        };
        if let Some(idx) = self.conntrack.lookup_fwd(&fwd_key) {
            let e = &mut self.conntrack.entries[idx as usize];
            e.last_seen_s = now_s;
            e.packets = e.packets.saturating_add(1);
            e.bytes = e.bytes.saturating_add(pkt.total_len as u32);
            if pkt.proto == PROTO_TCP {
                Self::update_ct_tcp(e, pkt.tcp_flags, false);
            }
            if (e.flags & FLAG_DNAT) != 0 {
                if pkt.ttl <= 1 {
                    return self.record_drop(DropReason::TtlExpired);
                }
                let rw = NatRewrite {
                    out_if: e.out_if,
                    vlan: e.vlan,
                    new_src: (pkt.src_ip, pkt.sport),
                    new_dst: (e.nat_dst_ip, e.nat_dport),
                    is_snat: false,
                    is_dnat: true,
                    is_hairpin: false,
                };
                self.stats.packets_forward += 1;
                return AfriWallVerdict::NatRewrite(rw);
            }
            self.stats.packets_pass_local += 1;
            return AfriWallVerdict::PassLocal;
        }

        // 3. WAN DHCP server reply (UDP 67 -> 68) while DHCP client is active.
        if self.wan_dhcp_active && pkt.proto == PROTO_UDP && pkt.sport == 67 && pkt.dport == 68 {
            self.stats.packets_pass_local += 1;
            return AfriWallVerdict::PassLocal;
        }

        // 4. Stateless SipHash SYN-cookie ACK validation (for rate-limited TCP handshakes).
        let is_tcp = pkt.proto == PROTO_TCP;
        let is_syn = is_tcp && (pkt.tcp_flags & (TCP_SYN | TCP_ACK)) == TCP_SYN;
        let is_bare_ack = is_tcp && (pkt.tcp_flags & (TCP_SYN | TCP_ACK | TCP_RST | TCP_FIN)) == TCP_ACK;
        let dnat = self.find_dnat(pkt.proto, pkt.dport);
        let local_hit = self.is_local_listener(pkt.proto, pkt.dport);

        if is_bare_ack && (local_hit || dnat.is_some()) {
            let client_isn = pkt.tcp_seq.wrapping_sub(1);
            let cookie = pkt.tcp_ack.wrapping_sub(1);
            if self.syn_keys.verify(pkt.src_ip, pkt.dst_ip, pkt.sport, pkt.dport, client_isn, cookie, now_s) {
                self.stats.syn_cookies_ok += 1;
                if let Some(rule) = dnat {
                    if rule.lan_ip != self.wan_ip && rule.lan_ip != self.lan_gw_ip {
                        if pkt.ttl <= 1 {
                            return self.record_drop(DropReason::TtlExpired);
                        }
                        self.insert_flow(
                            pkt,
                            Zone::Wan,
                            Zone::Lan,
                            (pkt.src_ip, pkt.sport),
                            (rule.lan_ip, rule.lan_port),
                            (rule.lan_ip, rule.lan_port),
                            (pkt.src_ip, pkt.sport),
                            ConnState::Established,
                            FLAG_DNAT,
                            self.lan_if,
                            now_s,
                        );
                        self.stats.nat_dnat += 1;
                        self.stats.packets_forward += 1;
                        return AfriWallVerdict::NatRewrite(NatRewrite {
                            out_if: self.lan_if,
                            vlan: pkt.vlan.unwrap_or(0),
                            new_src: (pkt.src_ip, pkt.sport),
                            new_dst: (rule.lan_ip, rule.lan_port),
                            is_snat: false,
                            is_dnat: true,
                            is_hairpin: false,
                        });
                    }
                }
                self.stats.packets_pass_local += 1;
                return AfriWallVerdict::SynCookieAckValid;
            }
            return self.record_drop(DropReason::DefaultDenyWan);
        }

        // 5. Default-deny any unsolicited WAN packet not targeting a registered listener or DNAT rule.
        if !local_hit && dnat.is_none() {
            return self.record_drop(DropReason::DefaultDenyWan);
        }

        // 6. Per-source /24 rate limiter on unsolicited SYN / UDP.
        if is_syn || pkt.proto == PROTO_UDP {
            if !self.take_rate_token(pkt.src_ip, now_ms) {
                if is_syn {
                    if let Some(cookie) =
                        self.syn_keys.emit(pkt.src_ip, pkt.dst_ip, pkt.sport, pkt.dport, pkt.tcp_seq, now_s)
                    {
                        self.stats.syn_cookies_sent += 1;
                        return AfriWallVerdict::SendSynCookie {
                            seq: cookie,
                            ack: pkt.tcp_seq.wrapping_add(1),
                            src_ip: pkt.dst_ip,
                            dst_ip: pkt.src_ip,
                            sport: pkt.dport,
                            dport: pkt.sport,
                        };
                    }
                    return self.record_drop(DropReason::SynCookieNoSource);
                }
                return self.record_drop(DropReason::RateLimited);
            }
        } else if is_tcp {
            // Unsolicited TCP segment without SYN (e.g. stray FIN/RST/ACK scan).
            return self.record_drop(DropReason::DefaultDenyWan);
        } else {
            return self.record_drop(DropReason::DefaultDenyWan);
        }

        // 7. Admit into DNAT or local service.
        if let Some(rule) = dnat {
            if rule.lan_ip != self.wan_ip && rule.lan_ip != self.lan_gw_ip {
                if pkt.ttl <= 1 {
                    return self.record_drop(DropReason::TtlExpired);
                }
                self.insert_flow(
                    pkt,
                    Zone::Wan,
                    Zone::Lan,
                    (pkt.src_ip, pkt.sport),
                    (rule.lan_ip, rule.lan_port),
                    (rule.lan_ip, rule.lan_port),
                    (pkt.src_ip, pkt.sport),
                    if is_syn { ConnState::SynSent } else { ConnState::UdpUnassured },
                    FLAG_DNAT,
                    self.lan_if,
                    now_s,
                );
                self.stats.nat_dnat += 1;
                self.stats.packets_forward += 1;
                return AfriWallVerdict::NatRewrite(NatRewrite {
                    out_if: self.lan_if,
                    vlan: pkt.vlan.unwrap_or(0),
                    new_src: (pkt.src_ip, pkt.sport),
                    new_dst: (rule.lan_ip, rule.lan_port),
                    is_snat: false,
                    is_dnat: true,
                    is_hairpin: false,
                });
            }
        }

        // Local listener hit: create conntrack entry (bounded O(1) eviction protects from floods) & PassLocal.
        self.insert_flow(
            pkt,
            Zone::Wan,
            Zone::Loopback,
            ([0; 4], 0),
            ([0; 4], 0),
            (pkt.dst_ip, pkt.dport),
            (pkt.src_ip, pkt.sport),
            if is_syn { ConnState::SynSent } else { ConnState::UdpUnassured },
            0,
            self.wan_if,
            now_s,
        );
        self.stats.packets_pass_local += 1;
        AfriWallVerdict::PassLocal
    }

    fn zone_gateway_ip(&self, z: Zone) -> [u8; 4] {
        match z {
            Zone::Guest => [192, 168, 60, 1],
            Zone::IoT => [192, 168, 70, 1],
            _ => self.lan_gw_ip,
        }
    }

    fn is_isolated_vlan_forbidden_dst(&self, dst_ip: [u8; 4]) -> bool {
        if self.in_lan_subnet(dst_ip)
            || (self.lan_gw_ip != [0; 4] && dst_ip == self.lan_gw_ip)
            || (self.wan_ip != [0; 4] && dst_ip == self.wan_ip)
            || (dst_ip[0] == 192 && dst_ip[1] == 168 && (dst_ip[2] == 60 || dst_ip[2] == 70))
        {
            return true;
        }
        matches!(EgressPolicy::ip_class(dst_ip), Some(1) | Some(2) | Some(3))
    }

    fn is_valid_vlan_host_src(in_zone: Zone, ip: [u8; 4]) -> bool {
        match in_zone {
            Zone::Guest => ip[0] == 192 && ip[1] == 168 && ip[2] == 60 && (2..=254).contains(&ip[3]),
            Zone::IoT => ip[0] == 192 && ip[1] == 168 && ip[2] == 70 && (2..=254).contains(&ip[3]),
            _ => true,
        }
    }

    #[inline(never)]
    fn eval_lan_ingress(&mut self, in_zone: Zone, pkt: &ParsedFrame, now_s: u32) -> AfriWallVerdict {
        if pkt.src_ip[0] == 127 || pkt.dst_ip[0] == 127 {
            return self.record_drop(DropReason::Bcp38Spoof);
        }
        let zone_gw = self.zone_gateway_ip(in_zone);
        // 0. Local DHCPv4 client bootstrap/renewal on LAN/Guest/IoT.
        if pkt.proto == PROTO_UDP
            && pkt.sport == 68
            && pkt.dport == 67
            && (pkt.src_ip == [0; 4] || Self::is_valid_vlan_host_src(in_zone, pkt.src_ip))
            && (pkt.dst_ip == [255, 255, 255, 255] || (zone_gw != [0; 4] && pkt.dst_ip == zone_gw))
        {
            self.stats.packets_pass_local += 1;
            return AfriWallVerdict::PassLocal;
        }
        // 0a. UDP :51821 AfriCloud cluster discovery/beacon: strictly Zone::Lan only (drop Guest/IoT/0.0.0.0).
        if pkt.proto == PROTO_UDP && pkt.dport == 51821 {
            if !matches!(in_zone, Zone::Lan) || pkt.dst_ip == [0; 4] {
                return self.record_drop(DropReason::EgressPolicyDenied);
            }
            if self.is_local_listener(PROTO_UDP, 51821)
                && (pkt.dst_ip == [255, 255, 255, 255]
                    || self.is_lan_directed_broadcast(pkt.dst_ip)
                    || (zone_gw != [0; 4] && pkt.dst_ip == zone_gw)
                    || (self.lan_mask == [0; 4]
                        && matches!(EgressPolicy::ip_class(pkt.dst_ip), Some(1))
                        && pkt.dst_ip[3] == 255))
            {
                self.stats.packets_pass_local += 1;
                return AfriWallVerdict::PassLocal;
            }
        }
        // 0b. BCP 38 source-subnet anti-spoofing on Guest (VLAN 20) and IoT (VLAN 30).
        if !Self::is_valid_vlan_host_src(in_zone, pkt.src_ip) {
            return self.record_drop(DropReason::Bcp38Spoof);
        }

        // 1. Check reverse conntrack (reply from a separate LAN host back to Hairpin client OR DNAT reply).
        let rev_key = FlowKey {
            proto: pkt.proto,
            zone: in_zone as u8,
            src_ip: pkt.src_ip,
            dst_ip: pkt.dst_ip,
            sport: pkt.sport,
            dport: pkt.dport,
        };
        if let Some(idx) = self.conntrack.lookup_rev(&rev_key) {
            let e = &mut self.conntrack.entries[idx as usize];
            e.last_seen_s = now_s;
            e.packets = e.packets.saturating_add(1);
            e.bytes = e.bytes.saturating_add(pkt.total_len as u32);
            if pkt.proto == PROTO_TCP {
                Self::update_ct_tcp(e, pkt.tcp_flags, true);
            } else if pkt.proto == PROTO_UDP && e.state == ConnState::UdpUnassured {
                e.state = ConnState::UdpAssured;
            }
            if pkt.ttl <= 1 {
                return self.record_drop(DropReason::TtlExpired);
            }
            let hairpin = (e.flags & FLAG_HAIRPIN) != 0;
            let rw = NatRewrite {
                out_if: if hairpin { self.lan_if } else { self.wan_if },
                vlan: e.vlan,
                new_src: (e.orig_dst_ip, e.orig_dport),
                new_dst: (e.orig_src_ip, e.orig_sport),
                is_snat: true,
                is_dnat: hairpin,
                is_hairpin: hairpin,
            };
            self.stats.packets_forward += 1;
            return AfriWallVerdict::NatRewrite(rw);
        }

        // 2. Check forward conntrack (subsequent packets on an active Hairpin or SNAT flow).
        let fwd_key = FlowKey {
            proto: pkt.proto,
            zone: in_zone as u8,
            src_ip: pkt.src_ip,
            dst_ip: pkt.dst_ip,
            sport: pkt.sport,
            dport: pkt.dport,
        };
        if let Some(idx) = self.conntrack.lookup_fwd(&fwd_key) {
            let e = &mut self.conntrack.entries[idx as usize];
            e.last_seen_s = now_s;
            e.packets = e.packets.saturating_add(1);
            e.bytes = e.bytes.saturating_add(pkt.total_len as u32);
            if pkt.proto == PROTO_TCP {
                Self::update_ct_tcp(e, pkt.tcp_flags, false);
            }
            if (e.flags & (FLAG_SNAT | FLAG_DNAT | FLAG_HAIRPIN)) != 0 {
                if pkt.ttl <= 1 {
                    return self.record_drop(DropReason::TtlExpired);
                }
                let rw = NatRewrite {
                    out_if: e.out_if,
                    vlan: e.vlan,
                    new_src: (e.nat_src_ip, e.nat_sport),
                    new_dst: (e.nat_dst_ip, e.nat_dport),
                    is_snat: (e.flags & FLAG_SNAT) != 0,
                    is_dnat: (e.flags & FLAG_DNAT) != 0,
                    is_hairpin: (e.flags & FLAG_HAIRPIN) != 0,
                };
                self.stats.packets_forward += 1;
                return AfriWallVerdict::NatRewrite(rw);
            }
            self.stats.packets_pass_local += 1;
            return AfriWallVerdict::PassLocal;
        }

        // 3. Enforce strict VLAN Guest / IoT isolation before local-gateway or WAN SNAT checks.
        if matches!(in_zone, Zone::Guest | Zone::IoT) {
            if zone_gw != [0; 4] && pkt.dst_ip == zone_gw {
                let allowed_gw = (pkt.proto == PROTO_UDP && (pkt.dport == 53 || pkt.dport == 67))
                    || (pkt.proto == PROTO_ICMP && pkt.icmp_type == 8);
                if allowed_gw {
                    self.stats.packets_pass_local += 1;
                    return AfriWallVerdict::PassLocal;
                }
                return self.record_drop(DropReason::EgressPolicyDenied);
            }
            if self.is_isolated_vlan_forbidden_dst(pkt.dst_ip) {
                return self.record_drop(DropReason::EgressPolicyDenied);
            }
        }

        // 4. LAN -> WAN IP local listener vs Hairpin NAT (Condition 5).
        if self.wan_ip != [0; 4] && pkt.dst_ip == self.wan_ip {
            // Local listener hits deliver via PassLocal without Hairpin SNAT.
            if self.is_local_listener(pkt.proto, pkt.dport) {
                self.stats.packets_pass_local += 1;
                return AfriWallVerdict::PassLocal;
            }
            // DNAT rule targeting a separate LAN host -> Hairpin NAT rewriting src to lan_gw_ip.
            if let Some(rule) = self.find_dnat(pkt.proto, pkt.dport) {
                if rule.lan_ip == self.wan_ip || rule.lan_ip == self.lan_gw_ip {
                    self.stats.packets_pass_local += 1;
                    return AfriWallVerdict::PassLocal;
                }
                if pkt.ttl <= 1 {
                    return self.record_drop(DropReason::TtlExpired);
                }
                let hairpin_port = self.alloc_ephemeral();
                let mut e = ConntrackEntry::empty();
                e.proto = pkt.proto;
                e.in_zone = in_zone as u8;
                e.out_zone = Zone::Lan as u8;
                e.orig_src_ip = pkt.src_ip;
                e.orig_dst_ip = pkt.dst_ip;
                e.orig_sport = pkt.sport;
                e.orig_dport = pkt.dport;
                e.nat_src_ip = self.lan_gw_ip;
                e.nat_dst_ip = rule.lan_ip;
                e.nat_sport = hairpin_port;
                e.nat_dport = rule.lan_port;
                e.reply_src_ip = rule.lan_ip;
                e.reply_dst_ip = self.lan_gw_ip;
                e.reply_sport = rule.lan_port;
                e.reply_dport = hairpin_port;
                e.state = if pkt.proto == PROTO_TCP { ConnState::SynSent } else { ConnState::UdpUnassured };
                e.flags = FLAG_SNAT | FLAG_DNAT | FLAG_HAIRPIN;
                e.out_if = self.lan_if;
                e.vlan = pkt.vlan.unwrap_or(0);
                self.conntrack.insert(e, now_s);
                self.stats.nat_hairpin += 1;
                self.stats.packets_forward += 1;
                return AfriWallVerdict::NatRewrite(NatRewrite {
                    out_if: self.lan_if,
                    vlan: pkt.vlan.unwrap_or(0),
                    new_src: (self.lan_gw_ip, hairpin_port),
                    new_dst: (rule.lan_ip, rule.lan_port),
                    is_snat: true,
                    is_dnat: true,
                    is_hairpin: true,
                });
            }
        }

        // 4. Packet addressed directly to router LAN gateway IP -> local service.
        if self.lan_gw_ip != [0; 4] && pkt.dst_ip == self.lan_gw_ip {
            self.stats.packets_pass_local += 1;
            return AfriWallVerdict::PassLocal;
        }

        // 5. Egress policy check for outbound traffic leaving LAN/Guest/IoT.
        let policy = self.policy_for_zone(in_zone);
        if !policy.allows(pkt.dst_ip, pkt.dport, pkt.proto) {
            return self.record_drop(DropReason::EgressPolicyDenied);
        }

        // If destination is on the same LAN subnet, forward without SNAT (unless Guest/IoT isolation blocks it).
        if self.in_lan_subnet(pkt.dst_ip) {
            if pkt.ttl <= 1 {
                return self.record_drop(DropReason::TtlExpired);
            }
            self.stats.packets_forward += 1;
            return AfriWallVerdict::Forward {
                out_if: self.lan_if,
                vlan: pkt.vlan.unwrap_or(0),
                next_hop: pkt.dst_ip,
            };
        }

        // 6. Outbound SNAT (Masquerade) to WAN (or Starlink `192.168.100.1/32` dish telemetry route).
        if pkt.ttl <= 1 {
            return self.record_drop(DropReason::TtlExpired);
        }
        let (out_if, nat_wan_ip) = match self.dish_route {
            Some((dif, dip)) if pkt.dst_ip == [192, 168, 100, 1] && dip != [0; 4] => (dif, dip),
            _ => (self.wan_if, self.wan_ip),
        };
        let snat_port = self.alloc_ephemeral();
        let mut e = ConntrackEntry::empty();
        e.proto = pkt.proto;
        e.in_zone = in_zone as u8;
        e.out_zone = Zone::Wan as u8;
        e.orig_src_ip = pkt.src_ip;
        e.orig_dst_ip = pkt.dst_ip;
        e.orig_sport = pkt.sport;
        e.orig_dport = pkt.dport;
        e.nat_src_ip = nat_wan_ip;
        e.nat_dst_ip = pkt.dst_ip;
        e.nat_sport = snat_port;
        e.nat_dport = pkt.dport;
        e.reply_src_ip = pkt.dst_ip;
        e.reply_dst_ip = nat_wan_ip;
        e.reply_sport = pkt.dport;
        e.reply_dport = snat_port;
        e.state = if pkt.proto == PROTO_TCP { ConnState::SynSent } else { ConnState::UdpUnassured };
        e.flags = FLAG_SNAT;
        e.out_if = out_if;
        e.vlan = pkt.vlan.unwrap_or(0);
        self.conntrack.insert(e, now_s);
        self.stats.nat_snat += 1;
        self.stats.packets_forward += 1;
        AfriWallVerdict::NatRewrite(NatRewrite {
            out_if,
            vlan: pkt.vlan.unwrap_or(0),
            new_src: (nat_wan_ip, snat_port),
            new_dst: (pkt.dst_ip, pkt.dport),
            is_snat: true,
            is_dnat: false,
            is_hairpin: false,
        })
    }
}
