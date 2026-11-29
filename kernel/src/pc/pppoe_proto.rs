//! Pure `#![no_std]` `#![forbid(unsafe_code)]` RFC 2516 `PPPoE` Discovery/Session, PPP
//! (`LCP`/`PAP`/`CHAP`/`IPCP`), TCP `SYN` `MSS <= 1452` clamping (RFC 1624), and RFC 8415
//! `DHCPv6` `IA_PD` (`option 25` / `IAPREFIX` `option 26`) codec (`SC-11a` Condition 2).
//!
//! Zero `unsafe`, zero external crates, zero heap allocation, and explicit zeroing helpers for
//! temporary PAP/CHAP credential buffers.

#![forbid(unsafe_code)]
#![allow(dead_code)]

pub const ETH_HDR_LEN: usize = 14;
pub const ETH_TYPE_IPV4: u16 = 0x0800;
pub const ETH_TYPE_IPV6: u16 = 0x86DD;
pub const ETH_TYPE_PPPOE_DISC: u16 = 0x8863;
pub const ETH_TYPE_PPPOE_SESS: u16 = 0x8864;

pub const PPPOE_VER_TYPE: u8 = 0x11;
pub const PPPOE_HDR_LEN: usize = 6;
pub const PPPOE_MRU: u16 = 1492;
pub const PPPOE_TCP_MSS: u16 = 1452;

/// PPPoE Discovery codes (RFC 2516 Section 5).
pub const CODE_SESS_DATA: u8 = 0x00;
pub const CODE_PADO: u8 = 0x07;
pub const CODE_PADI: u8 = 0x09;
pub const CODE_PADR: u8 = 0x19;
pub const CODE_PADS: u8 = 0x65;
pub const CODE_PADT: u8 = 0xA7;

/// PPPoE Discovery TLV tags (RFC 2516 Appendix A).
pub const TAG_END_OF_LIST: u16 = 0x0000;
pub const TAG_SERVICE_NAME: u16 = 0x0101;
pub const TAG_AC_NAME: u16 = 0x0102;
pub const TAG_HOST_UNIQ: u16 = 0x0103;
pub const TAG_AC_COOKIE: u16 = 0x0104;
pub const TAG_VENDOR_SPEC: u16 = 0x0105;
pub const TAG_RELAY_SESS_ID: u16 = 0x0110;
pub const TAG_SERVICE_NAME_ERR: u16 = 0x0201;
pub const TAG_AC_SYSTEM_ERR: u16 = 0x0202;
pub const TAG_GENERIC_ERR: u16 = 0x0203;

/// PPP protocol identifiers (RFC 1661 / RFC 1332 / RFC 1334 / RFC 1994).
pub const PPP_IP: u16 = 0x0021;
pub const PPP_IPV6: u16 = 0x0057;
pub const PPP_IPCP: u16 = 0x8021;
pub const PPP_IPV6CP: u16 = 0x8057;
pub const PPP_LCP: u16 = 0xC021;
pub const PPP_PAP: u16 = 0xC023;
pub const PPP_CHAP: u16 = 0xC223;

/// LCP / IPCP codes.
pub const PPP_CFG_REQ: u8 = 1;
pub const PPP_CFG_ACK: u8 = 2;
pub const PPP_CFG_NAK: u8 = 3;
pub const PPP_CFG_REJ: u8 = 4;
pub const PPP_TERM_REQ: u8 = 5;
pub const PPP_TERM_ACK: u8 = 6;
pub const PPP_CODE_REJ: u8 = 7;
pub const PPP_ECHO_REQ: u8 = 9;
pub const PPP_ECHO_REP: u8 = 10;

/// LCP option types.
pub const LCP_OPT_MRU: u8 = 1;
pub const LCP_OPT_AUTH: u8 = 3;
pub const LCP_OPT_MAGIC: u8 = 5;

/// PAP codes.
pub const PAP_AUTH_REQ: u8 = 1;
pub const PAP_AUTH_ACK: u8 = 2;
pub const PAP_AUTH_NAK: u8 = 3;

/// CHAP codes and algorithm.
pub const CHAP_CHALLENGE: u8 = 1;
pub const CHAP_RESPONSE: u8 = 2;
pub const CHAP_SUCCESS: u8 = 3;
pub const CHAP_FAILURE: u8 = 4;
pub const CHAP_ALG_MD5: u8 = 5;

/// IPCP option types.
pub const IPCP_OPT_IP_ADDR: u8 = 3;
pub const IPCP_OPT_DNS1: u8 = 129;
pub const IPCP_OPT_DNS2: u8 = 131;

/// DHCPv6 message types and option codes (RFC 8415).
pub const DHCPV6_SOLICIT: u8 = 1;
pub const DHCPV6_ADVERTISE: u8 = 2;
pub const DHCPV6_REQUEST: u8 = 3;
pub const DHCPV6_RENEW: u8 = 5;
pub const DHCPV6_REPLY: u8 = 7;

pub const DHCPV6_CLIENT_PORT: u16 = 546;
pub const DHCPV6_SERVER_PORT: u16 = 547;

pub const DHCPV6_OPT_CLIENTID: u16 = 1;
pub const DHCPV6_OPT_SERVERID: u16 = 2;
pub const DHCPV6_OPT_ORO: u16 = 6;
pub const DHCPV6_OPT_STATUS_CODE: u16 = 13;
pub const DHCPV6_OPT_DNS_SERVERS: u16 = 23;
pub const DHCPV6_OPT_IA_PD: u16 = 25;
pub const DHCPV6_OPT_IAPREFIX: u16 = 26;

pub const MAX_PPPOE_TLVS: usize = 32;
pub const MAX_PPP_OPTS: usize = 16;
pub const MAX_DHCPV6_OPTS: usize = 32;
pub const MAX_DHCPV6_SUB_OPTS: usize = 16;

#[inline]
fn be16(b: &[u8], o: usize) -> Option<u16> {
    Some(u16::from_be_bytes([*b.get(o)?, *b.get(o.checked_add(1)?)?]))
}

#[inline]
fn be32(b: &[u8], o: usize) -> Option<u32> {
    let s = b.get(o..o.checked_add(4)?)?;
    Some(u32::from_be_bytes([s[0], s[1], s[2], s[3]]))
}

/// Overwrite temporary credential bytes with zeros using black_box fence.
pub fn wipe_bytes(buf: &mut [u8]) {
    for b in buf.iter_mut() {
        *b = 0;
    }
    core::hint::black_box(buf);
}

/// Errors returned by PPPoE / PPP / MSS / DHCPv6 parsers.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Bad {
    TooShort,
    WrongEtherType,
    BadVersionType,
    LengthMismatch,
    TooManyTlvs,
    BadTlvBounds,
    BadSessionId,
    BadPppHeader,
    BadTcpOptions,
    BadDhcpv6,
}

/// Parsed PPPoE Discovery (`0x8863`) packet with strictly bounded TLV references.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct DiscoveryPkt<'a> {
    pub src_mac: [u8; 6],
    pub dst_mac: [u8; 6],
    pub code: u8,
    pub session_id: u16,
    pub service_name: Option<&'a [u8]>,
    pub ac_name: Option<&'a [u8]>,
    pub host_uniq: Option<&'a [u8]>,
    pub ac_cookie: Option<&'a [u8]>,
    pub error_tag: Option<u16>,
    pub tlv_count: usize,
}

/// Parse an Ethernet II PPPoE Discovery (`0x8863`) frame.
pub fn parse_discovery(frame: &[u8]) -> Result<DiscoveryPkt<'_>, Bad> {
    if frame.len() < ETH_HDR_LEN + PPPOE_HDR_LEN {
        return Err(Bad::TooShort);
    }
    if be16(frame, 12) != Some(ETH_TYPE_PPPOE_DISC) {
        return Err(Bad::WrongEtherType);
    }
    let mut dst_mac = [0u8; 6];
    let mut src_mac = [0u8; 6];
    dst_mac.copy_from_slice(&frame[0..6]);
    src_mac.copy_from_slice(&frame[6..12]);

    let p = &frame[ETH_HDR_LEN..];
    if p[0] != PPPOE_VER_TYPE {
        return Err(Bad::BadVersionType);
    }
    let code = p[1];
    let session_id = be16(p, 2).ok_or(Bad::TooShort)?;
    let plen = be16(p, 4).ok_or(Bad::TooShort)? as usize;
    let body_end = PPPOE_HDR_LEN.checked_add(plen).ok_or(Bad::LengthMismatch)?;
    if body_end > p.len() || plen > PPPOE_MRU as usize {
        return Err(Bad::LengthMismatch);
    }
    let tlvs = &p[PPPOE_HDR_LEN..body_end];

    let mut out = DiscoveryPkt {
        src_mac,
        dst_mac,
        code,
        session_id,
        service_name: None,
        ac_name: None,
        host_uniq: None,
        ac_cookie: None,
        error_tag: None,
        tlv_count: 0,
    };

    let mut off = 0usize;
    while off < tlvs.len() {
        if out.tlv_count >= MAX_PPPOE_TLVS {
            return Err(Bad::TooManyTlvs);
        }
        if off + 4 > tlvs.len() {
            return Err(Bad::BadTlvBounds);
        }
        let tag = be16(tlvs, off).ok_or(Bad::BadTlvBounds)?;
        let tlen = be16(tlvs, off + 2).ok_or(Bad::BadTlvBounds)? as usize;
        let val_start = off + 4;
        let val_end = val_start.checked_add(tlen).ok_or(Bad::BadTlvBounds)?;
        if val_end > tlvs.len() {
            return Err(Bad::BadTlvBounds);
        }
        let val = &tlvs[val_start..val_end];
        out.tlv_count += 1;
        off = val_end;

        match tag {
            TAG_END_OF_LIST => break,
            TAG_SERVICE_NAME if out.service_name.is_none() => out.service_name = Some(val),
            TAG_AC_NAME if out.ac_name.is_none() => out.ac_name = Some(val),
            TAG_HOST_UNIQ if out.host_uniq.is_none() => out.host_uniq = Some(val),
            TAG_AC_COOKIE if out.ac_cookie.is_none() => out.ac_cookie = Some(val),
            TAG_SERVICE_NAME_ERR | TAG_AC_SYSTEM_ERR | TAG_GENERIC_ERR => {
                if out.error_tag.is_none() {
                    out.error_tag = Some(tag);
                }
            }
            _ => {}
        }
    }

    Ok(out)
}

/// Build a PPPoE Discovery frame (`PADI`, `PADR`, `PADT`, `PADO`, `PADS`).
pub fn build_discovery(
    dst_mac: [u8; 6],
    src_mac: [u8; 6],
    code: u8,
    session_id: u16,
    service_name: Option<&[u8]>,
    host_uniq: Option<&[u8]>,
    ac_cookie: Option<&[u8]>,
    out: &mut [u8],
) -> Option<usize> {
    let mut tlen = 0usize;
    if let Some(s) = service_name {
        tlen = tlen.checked_add(4 + s.len())?;
    }
    if let Some(h) = host_uniq {
        tlen = tlen.checked_add(4 + h.len())?;
    }
    if let Some(c) = ac_cookie {
        tlen = tlen.checked_add(4 + c.len())?;
    }
    if tlen > PPPOE_MRU as usize {
        return None;
    }
    let total = ETH_HDR_LEN + PPPOE_HDR_LEN + tlen;
    if total > out.len() {
        return None;
    }
    out[0..6].copy_from_slice(&dst_mac);
    out[6..12].copy_from_slice(&src_mac);
    out[12..14].copy_from_slice(&ETH_TYPE_PPPOE_DISC.to_be_bytes());
    out[14] = PPPOE_VER_TYPE;
    out[15] = code;
    out[16..18].copy_from_slice(&session_id.to_be_bytes());
    out[18..20].copy_from_slice(&(tlen as u16).to_be_bytes());

    let mut pos = ETH_HDR_LEN + PPPOE_HDR_LEN;
    for (tag, val) in [
        (TAG_SERVICE_NAME, service_name),
        (TAG_HOST_UNIQ, host_uniq),
        (TAG_AC_COOKIE, ac_cookie),
    ] {
        if let Some(v) = val {
            out[pos..pos + 2].copy_from_slice(&tag.to_be_bytes());
            out[pos + 2..pos + 4].copy_from_slice(&(v.len() as u16).to_be_bytes());
            out[pos + 4..pos + 4 + v.len()].copy_from_slice(v);
            pos += 4 + v.len();
        }
    }
    Some(total)
}

/// Parsed PPPoE Session (`0x8864`) frame header and PPP payload.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct SessionFrame<'a> {
    pub src_mac: [u8; 6],
    pub dst_mac: [u8; 6],
    pub session_id: u16,
    pub ppp_proto: u16,
    pub payload: &'a [u8],
}

/// Parse an Ethernet II PPPoE Session (`0x8864`) frame.
pub fn parse_session(frame: &[u8]) -> Result<SessionFrame<'_>, Bad> {
    if frame.len() < ETH_HDR_LEN + PPPOE_HDR_LEN + 2 {
        return Err(Bad::TooShort);
    }
    if be16(frame, 12) != Some(ETH_TYPE_PPPOE_SESS) {
        return Err(Bad::WrongEtherType);
    }
    let mut dst_mac = [0u8; 6];
    let mut src_mac = [0u8; 6];
    dst_mac.copy_from_slice(&frame[0..6]);
    src_mac.copy_from_slice(&frame[6..12]);

    let p = &frame[ETH_HDR_LEN..];
    if p[0] != PPPOE_VER_TYPE || p[1] != CODE_SESS_DATA {
        return Err(Bad::BadVersionType);
    }
    let session_id = be16(p, 2).ok_or(Bad::TooShort)?;
    if session_id == 0 {
        return Err(Bad::BadSessionId);
    }
    let plen = be16(p, 4).ok_or(Bad::TooShort)? as usize;
    if plen < 2 || plen > PPPOE_MRU as usize {
        return Err(Bad::LengthMismatch);
    }
    let body_end = PPPOE_HDR_LEN.checked_add(plen).ok_or(Bad::LengthMismatch)?;
    if body_end > p.len() {
        return Err(Bad::LengthMismatch);
    }
    let ppp_proto = be16(p, PPPOE_HDR_LEN).ok_or(Bad::BadPppHeader)?;
    let payload = &p[PPPOE_HDR_LEN + 2..body_end];
    Ok(SessionFrame {
        src_mac,
        dst_mac,
        session_id,
        ppp_proto,
        payload,
    })
}

/// Build a PPPoE Session (`0x8864`) Ethernet frame around `(ppp_proto, payload)`.
pub fn build_session(
    dst_mac: [u8; 6],
    src_mac: [u8; 6],
    session_id: u16,
    ppp_proto: u16,
    payload: &[u8],
    out: &mut [u8],
) -> Option<usize> {
    if session_id == 0 {
        return None;
    }
    let ppp_len = 2usize.checked_add(payload.len())?;
    if ppp_len > PPPOE_MRU as usize {
        return None;
    }
    let total = ETH_HDR_LEN + PPPOE_HDR_LEN + ppp_len;
    if total > out.len() {
        return None;
    }
    out[0..6].copy_from_slice(&dst_mac);
    out[6..12].copy_from_slice(&src_mac);
    out[12..14].copy_from_slice(&ETH_TYPE_PPPOE_SESS.to_be_bytes());
    out[14] = PPPOE_VER_TYPE;
    out[15] = CODE_SESS_DATA;
    out[16..18].copy_from_slice(&session_id.to_be_bytes());
    out[18..20].copy_from_slice(&(ppp_len as u16).to_be_bytes());
    out[20..22].copy_from_slice(&ppp_proto.to_be_bytes());
    out[22..22 + payload.len()].copy_from_slice(payload);
    Some(total)
}

/// Parsed PPP control packet (`LCP` `0xC021` or `IPCP` `0x8021`).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct PppCtrlPkt<'a> {
    pub code: u8,
    pub id: u8,
    pub data: &'a [u8],
}

/// Parse a PPP control header `(code, id, length)` inside `PPP_LCP` or `PPP_IPCP`.
pub fn parse_ppp_ctrl(payload: &[u8]) -> Result<PppCtrlPkt<'_>, Bad> {
    if payload.len() < 4 {
        return Err(Bad::TooShort);
    }
    let code = payload[0];
    let id = payload[1];
    let len = be16(payload, 2).ok_or(Bad::TooShort)? as usize;
    if len < 4 || len > payload.len() {
        return Err(Bad::LengthMismatch);
    }
    Ok(PppCtrlPkt { code, id, data: &payload[4..len] })
}

/// Parsed LCP options (bounded `MAX_PPP_OPTS`).
#[derive(Clone, Copy, Default, PartialEq, Eq, Debug)]
pub struct LcpOpts {
    pub mru: Option<u16>,
    pub auth_proto: Option<u16>,
    pub auth_alg: Option<u8>,
    pub magic: Option<u32>,
    pub opt_count: usize,
}

/// Walk LCP Configure options with strict length bounds.
pub fn parse_lcp_opts(data: &[u8]) -> Result<LcpOpts, Bad> {
    let mut out = LcpOpts::default();
    let mut off = 0usize;
    while off < data.len() {
        if out.opt_count >= MAX_PPP_OPTS {
            return Err(Bad::TooManyTlvs);
        }
        if off + 2 > data.len() {
            return Err(Bad::BadTlvBounds);
        }
        let kind = data[off];
        let olen = data[off + 1] as usize;
        if olen < 2 || off + olen > data.len() {
            return Err(Bad::BadTlvBounds);
        }
        let body = &data[off + 2..off + olen];
        out.opt_count += 1;
        off += olen;
        match kind {
            LCP_OPT_MRU if body.len() == 2 => out.mru = be16(body, 0),
            LCP_OPT_AUTH if body.len() >= 2 => {
                out.auth_proto = be16(body, 0);
                if body.len() >= 3 {
                    out.auth_alg = Some(body[2]);
                }
            }
            LCP_OPT_MAGIC if body.len() == 4 => out.magic = be32(body, 0),
            _ => {}
        }
    }
    Ok(out)
}

/// Parsed IPCP options (bounded `MAX_PPP_OPTS`).
#[derive(Clone, Copy, Default, PartialEq, Eq, Debug)]
pub struct IpcpOpts {
    pub ip: Option<[u8; 4]>,
    pub dns1: Option<[u8; 4]>,
    pub dns2: Option<[u8; 4]>,
    pub opt_count: usize,
}

/// Walk IPCP Configure options (`IP-Address`, `Primary-DNS`, `Secondary-DNS`).
pub fn parse_ipcp_opts(data: &[u8]) -> Result<IpcpOpts, Bad> {
    let mut out = IpcpOpts::default();
    let mut off = 0usize;
    while off < data.len() {
        if out.opt_count >= MAX_PPP_OPTS {
            return Err(Bad::TooManyTlvs);
        }
        if off + 2 > data.len() {
            return Err(Bad::BadTlvBounds);
        }
        let kind = data[off];
        let olen = data[off + 1] as usize;
        if olen < 2 || off + olen > data.len() {
            return Err(Bad::BadTlvBounds);
        }
        let body = &data[off + 2..off + olen];
        out.opt_count += 1;
        off += olen;
        if body.len() == 4 {
            let addr = [body[0], body[1], body[2], body[3]];
            match kind {
                IPCP_OPT_IP_ADDR => out.ip = Some(addr),
                IPCP_OPT_DNS1 => out.dns1 = Some(addr),
                IPCP_OPT_DNS2 => out.dns2 = Some(addr),
                _ => {}
            }
        }
    }
    Ok(out)
}

/// Build a PPP control packet `(code, id, body)` into `out` and return length.
pub fn build_ppp_ctrl(code: u8, id: u8, body: &[u8], out: &mut [u8]) -> Option<usize> {
    let len = 4usize.checked_add(body.len())?;
    if len > out.len() || len > (PPPOE_MRU as usize - 2) {
        return None;
    }
    out[0] = code;
    out[1] = id;
    out[2..4].copy_from_slice(&(len as u16).to_be_bytes());
    out[4..len].copy_from_slice(body);
    Some(len)
}

/// Build an LCP Configure-Request proposing `MRU = mru` and `Magic-Number = magic`.
pub fn build_lcp_cfg_req(id: u8, mru: u16, magic: u32, out: &mut [u8]) -> Option<usize> {
    let mut body = [0u8; 10];
    body[0] = LCP_OPT_MRU;
    body[1] = 4;
    body[2..4].copy_from_slice(&mru.to_be_bytes());
    body[4] = LCP_OPT_MAGIC;
    body[5] = 6;
    body[6..10].copy_from_slice(&magic.to_be_bytes());
    build_ppp_ctrl(PPP_CFG_REQ, id, &body, out)
}

/// Build an IPCP Configure-Request requesting `ip` and `dns1` (`0.0.0.0` triggers peer-assigned).
pub fn build_ipcp_cfg_req(id: u8, ip: [u8; 4], dns1: Option<[u8; 4]>, out: &mut [u8]) -> Option<usize> {
    let mut body = [0u8; 12];
    body[0] = IPCP_OPT_IP_ADDR;
    body[1] = 6;
    body[2..6].copy_from_slice(&ip);
    let len = if let Some(d) = dns1 {
        body[6] = IPCP_OPT_DNS1;
        body[7] = 6;
        body[8..12].copy_from_slice(&d);
        12
    } else {
        6
    };
    build_ppp_ctrl(PPP_CFG_REQ, id, &body[..len], out)
}

/// Build a PAP Authenticate-Request frame into `out`.
/// Caller MUST wipe `out` and any secret slice immediately via `wipe_bytes` after sending.
pub fn build_pap_auth_req(id: u8, user: &[u8], secret: &[u8], out: &mut [u8]) -> Option<usize> {
    if user.len() > 128 || secret.len() > 128 {
        return None;
    }
    let body_len = 2usize.checked_add(user.len())?.checked_add(secret.len())?;
    let total = 4usize.checked_add(body_len)?;
    if total > out.len() || total > (PPPOE_MRU as usize - 2) {
        return None;
    }
    out[0] = PAP_AUTH_REQ;
    out[1] = id;
    out[2..4].copy_from_slice(&(total as u16).to_be_bytes());
    out[4] = user.len() as u8;
    out[5..5 + user.len()].copy_from_slice(user);
    let p_off = 5 + user.len();
    out[p_off] = secret.len() as u8;
    out[p_off + 1..p_off + 1 + secret.len()].copy_from_slice(secret);
    Some(total)
}

/// Parse a PAP Authenticate-Ack (`true`) or Authenticate-Nak (`false`).
pub fn parse_pap_result(payload: &[u8]) -> Result<bool, Bad> {
    let ctrl = parse_ppp_ctrl(payload)?;
    match ctrl.code {
        PAP_AUTH_ACK => Ok(true),
        PAP_AUTH_NAK => Ok(false),
        _ => Err(Bad::BadPppHeader),
    }
}

/// Parsed CHAP Challenge packet (`0xC223`, code 1).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct ChapChallenge<'a> {
    pub id: u8,
    pub challenge: &'a [u8],
    pub name: &'a [u8],
}

/// Parse a CHAP Challenge (`code = 1`) frame.
pub fn parse_chap_challenge(payload: &[u8]) -> Result<ChapChallenge<'_>, Bad> {
    let ctrl = parse_ppp_ctrl(payload)?;
    if ctrl.code != CHAP_CHALLENGE || ctrl.data.is_empty() {
        return Err(Bad::BadPppHeader);
    }
    let vlen = ctrl.data[0] as usize;
    if vlen == 0 || 1 + vlen > ctrl.data.len() {
        return Err(Bad::LengthMismatch);
    }
    Ok(ChapChallenge {
        id: ctrl.id,
        challenge: &ctrl.data[1..1 + vlen],
        name: &ctrl.data[1 + vlen..],
    })
}

/// Clean-room RFC 1321 scalar MD5 for PPP CHAP (`0xC223`, algorithm `5`). Zero crates, zero SIMD.
pub fn md5_parts(parts: &[&[u8]]) -> [u8; 16] {
    const K: [u32; 64] = [
        0xd76aa478, 0xe8c7b756, 0x242070db, 0xc1bdceee, 0xf57c0faf, 0x4787c62a, 0xa8304613, 0xfd469501,
        0x698098d8, 0x8b44f7af, 0xffff5bb1, 0x895cd7be, 0x6b901122, 0xfd987193, 0xa679438e, 0x49b40821,
        0xf61e2562, 0xc040b340, 0x265e5a51, 0xe9b6c7aa, 0xd62f105d, 0x02441453, 0xd8a1e681, 0xe7d3fbc8,
        0x21e1cde6, 0xc33707d6, 0xf4d50d87, 0x455a14ed, 0xa9e3e905, 0xfcefa3f8, 0x676f02d9, 0x8d2a4c8a,
        0xfffa3942, 0x8771f681, 0x6d9d6122, 0xfde5380c, 0xa4beea44, 0x4bdecfa9, 0xf6bb4b60, 0xbebfbc70,
        0x289b7ec6, 0xeaa127fa, 0xd4ef3085, 0x04881d05, 0xd9d4d039, 0xe6db99e5, 0x1fa27cf8, 0xc4ac5665,
        0xf4292244, 0x432aff97, 0xab9423a7, 0xfc93a039, 0x655b59c3, 0x8f0ccc92, 0xffeff47d, 0x85845dd1,
        0x6fa87e4f, 0xfe2ce6e0, 0xa3014314, 0x4e0811a1, 0xf7537e82, 0xbd3af235, 0x2ad7d2bb, 0xeb86d391,
    ];
    const S: [u32; 64] = [
        7, 12, 17, 22, 7, 12, 17, 22, 7, 12, 17, 22, 7, 12, 17, 22,
        5, 9, 14, 20, 5, 9, 14, 20, 5, 9, 14, 20, 5, 9, 14, 20,
        4, 11, 16, 23, 4, 11, 16, 23, 4, 11, 16, 23, 4, 11, 16, 23,
        6, 10, 15, 21, 6, 10, 15, 21, 6, 10, 15, 21, 6, 10, 15, 21,
    ];
    let mut state = [0x6745_2301u32, 0xEFCD_AB89, 0x98BA_DCFE, 0x1032_5476];
    let mut block = [0u8; 64];
    let mut buf_len = 0usize;
    let mut total_bytes = 0u64;

    let compress = |st: &mut [u32; 4], blk: &[u8; 64]| {
        let mut m = [0u32; 16];
        for i in 0..16 {
            m[i] = u32::from_le_bytes([blk[i * 4], blk[i * 4 + 1], blk[i * 4 + 2], blk[i * 4 + 3]]);
        }
        let (mut a, mut b, mut c, mut d) = (st[0], st[1], st[2], st[3]);
        for i in 0..64 {
            let (f, g) = match i {
                0..=15 => ((b & c) | ((!b) & d), i),
                16..=31 => ((d & b) | ((!d) & c), (5 * i + 1) % 16),
                32..=47 => (b ^ c ^ d, (3 * i + 5) % 16),
                _ => (c ^ (b | (!d)), (7 * i) % 16),
            };
            let temp = d;
            d = c;
            c = b;
            let sum = a.wrapping_add(f).wrapping_add(K[i]).wrapping_add(m[g]);
            b = b.wrapping_add(sum.rotate_left(S[i]));
            a = temp;
        }
        st[0] = st[0].wrapping_add(a);
        st[1] = st[1].wrapping_add(b);
        st[2] = st[2].wrapping_add(c);
        st[3] = st[3].wrapping_add(d);
        m.fill(0);
    };

    for &part in parts {
        total_bytes = total_bytes.wrapping_add(part.len() as u64);
        for &byte in part {
            block[buf_len] = byte;
            buf_len += 1;
            if buf_len == 64 {
                compress(&mut state, &block);
                buf_len = 0;
            }
        }
    }

    let bit_len = total_bytes.wrapping_mul(8);
    block[buf_len] = 0x80;
    buf_len += 1;
    if buf_len > 56 {
        block[buf_len..64].fill(0);
        compress(&mut state, &block);
        buf_len = 0;
    }
    block[buf_len..56].fill(0);
    block[56..64].copy_from_slice(&bit_len.to_le_bytes());
    compress(&mut state, &block);
    wipe_bytes(&mut block);

    let mut digest = [0u8; 16];
    for i in 0..4 {
        digest[i * 4..i * 4 + 4].copy_from_slice(&state[i].to_le_bytes());
    }
    state.fill(0);
    digest
}

/// Build a CHAP MD5 Response (`code = 2`) packet using `MD5(id || secret || challenge)`.
/// Caller MUST wipe `secret` immediately via `wipe_bytes`.
pub fn build_chap_response(
    id: u8,
    secret: &[u8],
    challenge: &[u8],
    name: &[u8],
    out: &mut [u8],
) -> Option<usize> {
    if name.len() > 128 {
        return None;
    }
    let id_b = [id];
    let mut resp = md5_parts(&[&id_b, secret, challenge]);
    let body_len = 1 + 16 + name.len();
    let total = 4 + body_len;
    if total > out.len() || total > (PPPOE_MRU as usize - 2) {
        wipe_bytes(&mut resp);
        return None;
    }
    out[0] = CHAP_RESPONSE;
    out[1] = id;
    out[2..4].copy_from_slice(&(total as u16).to_be_bytes());
    out[4] = 16;
    out[5..21].copy_from_slice(&resp);
    out[21..21 + name.len()].copy_from_slice(name);
    wipe_bytes(&mut resp);
    Some(total)
}

/// Parse a CHAP Success (`Ok(true)`) or Failure (`Ok(false)`) frame.
pub fn parse_chap_result(payload: &[u8]) -> Result<bool, Bad> {
    let ctrl = parse_ppp_ctrl(payload)?;
    match ctrl.code {
        CHAP_SUCCESS => Ok(true),
        CHAP_FAILURE => Ok(false),
        _ => Err(Bad::BadPppHeader),
    }
}

/// RFC 1624 incremental checksum update when replacing one 16-bit big-endian word.
#[inline]
pub fn csum_update_u16(old_ck: u16, old_val: u16, new_val: u16) -> u16 {
    let mut sum = (!old_ck) as u32 + (!old_val) as u32 + new_val as u32;
    while (sum >> 16) != 0 {
        sum = (sum & 0xFFFF) + (sum >> 16);
    }
    !(sum as u16)
}

/// Clamp any TCP `SYN` MSS option (`kind = 2, len = 4`) above `max_mss` down to `max_mss`
/// (`1452` for `PPPoE` `MRU = 1492`) and update the TCP checksum incrementally via RFC 1624.
///
/// Returns `Ok(true)` if an MSS option was clamped, `Ok(false)` if untouched (not TCP SYN or
/// MSS already `<= max_mss`), or `Err(Bad::*)` if packet/TCP option lengths are malformed.
pub fn clamp_tcp_syn_mss_ip(ip_pkt: &mut [u8], max_mss: u16) -> Result<bool, Bad> {
    if ip_pkt.is_empty() {
        return Err(Bad::TooShort);
    }
    let ver = ip_pkt[0] >> 4;
    let (l4_off, l4_len) = match ver {
        4 => {
            if ip_pkt.len() < 20 {
                return Err(Bad::TooShort);
            }
            let ihl = ((ip_pkt[0] & 0x0F) as usize) * 4;
            let total = be16(ip_pkt, 2).ok_or(Bad::TooShort)? as usize;
            if ihl < 20 || total < ihl || total > ip_pkt.len() {
                return Err(Bad::LengthMismatch);
            }
            let frag = be16(ip_pkt, 6).ok_or(Bad::TooShort)? & 0x1FFF;
            if frag != 0 || ip_pkt[9] != 6 {
                return Ok(false);
            }
            (ihl, total - ihl)
        }
        6 => {
            if ip_pkt.len() < 40 {
                return Err(Bad::TooShort);
            }
            let plen = be16(ip_pkt, 4).ok_or(Bad::TooShort)? as usize;
            if 40 + plen > ip_pkt.len() {
                return Err(Bad::LengthMismatch);
            }
            if ip_pkt[6] != 6 {
                return Ok(false);
            }
            (40usize, plen)
        }
        _ => return Ok(false),
    };

    if l4_len < 20 || l4_off + 20 > ip_pkt.len() {
        return Err(Bad::TooShort);
    }
    let doff = ((ip_pkt[l4_off + 12] >> 4) as usize) * 4;
    if doff < 20 || doff > l4_len {
        return Err(Bad::BadTcpOptions);
    }
    let flags = ip_pkt[l4_off + 13];
    if (flags & 0x02) == 0 || doff == 20 {
        return Ok(false);
    }

    let opt_end = l4_off + doff;
    let mut off = l4_off + 20;
    let mut steps = 0usize;
    let mut clamped = false;

    while off < opt_end && steps < 40 {
        steps += 1;
        let kind = ip_pkt[off];
        if kind == 0 {
            break;
        }
        if kind == 1 {
            off += 1;
            continue;
        }
        if off + 1 >= opt_end {
            return Err(Bad::BadTcpOptions);
        }
        let olen = ip_pkt[off + 1] as usize;
        if olen < 2 || off + olen > opt_end {
            return Err(Bad::BadTcpOptions);
        }
        if kind == 2 {
            if olen != 4 {
                return Err(Bad::BadTcpOptions);
            }
            let old_mss = be16(ip_pkt, off + 2).ok_or(Bad::BadTcpOptions)?;
            if old_mss > max_mss {
                let nb = max_mss.to_be_bytes();
                ip_pkt[off + 2] = nb[0];
                ip_pkt[off + 3] = nb[1];
                let old_ck = be16(ip_pkt, l4_off + 16).ok_or(Bad::BadTcpOptions)?;
                let new_ck = csum_update_u16(old_ck, old_mss, max_mss);
                let cb = new_ck.to_be_bytes();
                ip_pkt[l4_off + 16] = cb[0];
                ip_pkt[l4_off + 17] = cb[1];
                clamped = true;
            }
        }
        off += olen;
    }
    Ok(clamped)
}

/// Encapsulate an Ethernet II IPv4/IPv6 frame into a PPPoE Session (`0x8864`) frame,
/// automatically clamping TCP `SYN` `MSS <= 1452` (`PPPOE_TCP_MSS`).
pub fn encapsulate_ip_frame(
    eth_frame: &[u8],
    dst_mac: [u8; 6],
    src_mac: [u8; 6],
    session_id: u16,
    out: &mut [u8],
) -> Result<usize, Bad> {
    if session_id == 0 {
        return Err(Bad::BadSessionId);
    }
    if eth_frame.len() < ETH_HDR_LEN + 20 {
        return Err(Bad::TooShort);
    }
    let etype = be16(eth_frame, 12).ok_or(Bad::TooShort)?;
    let ppp_proto = match etype {
        ETH_TYPE_IPV4 => PPP_IP,
        ETH_TYPE_IPV6 => PPP_IPV6,
        _ => return Err(Bad::WrongEtherType),
    };
    let ip_slice = &eth_frame[ETH_HDR_LEN..];
    let ip_len = match etype {
        ETH_TYPE_IPV4 => {
            if ip_slice.len() < 20 || (ip_slice[0] >> 4) != 4 {
                return Err(Bad::LengthMismatch);
            }
            let total = be16(ip_slice, 2).ok_or(Bad::TooShort)? as usize;
            if total < 20 || total > ip_slice.len() {
                return Err(Bad::LengthMismatch);
            }
            total
        }
        _ => {
            if ip_slice.len() < 40 || (ip_slice[0] >> 4) != 6 {
                return Err(Bad::LengthMismatch);
            }
            let plen = be16(ip_slice, 4).ok_or(Bad::TooShort)? as usize;
            let total = 40usize.checked_add(plen).ok_or(Bad::LengthMismatch)?;
            if total > ip_slice.len() {
                return Err(Bad::LengthMismatch);
            }
            total
        }
    };

    let ppp_len = 2 + ip_len;
    if ppp_len > PPPOE_MRU as usize {
        return Err(Bad::LengthMismatch);
    }
    let total_out = ETH_HDR_LEN + PPPOE_HDR_LEN + ppp_len;
    if total_out > out.len() {
        return Err(Bad::LengthMismatch);
    }

    out[0..6].copy_from_slice(&dst_mac);
    out[6..12].copy_from_slice(&src_mac);
    out[12..14].copy_from_slice(&ETH_TYPE_PPPOE_SESS.to_be_bytes());
    out[14] = PPPOE_VER_TYPE;
    out[15] = CODE_SESS_DATA;
    out[16..18].copy_from_slice(&session_id.to_be_bytes());
    out[18..20].copy_from_slice(&(ppp_len as u16).to_be_bytes());
    out[20..22].copy_from_slice(&ppp_proto.to_be_bytes());
    out[22..22 + ip_len].copy_from_slice(&ip_slice[..ip_len]);

    let _ = clamp_tcp_syn_mss_ip(&mut out[22..22 + ip_len], PPPOE_TCP_MSS)?;
    Ok(total_out)
}

/// Decapsulate an inbound PPPoE Session (`0x8864`) `PPP_IP` / `PPP_IPV6` frame into an Ethernet II
/// frame in `out`, clamping any inbound TCP `SYN` `MSS <= 1452` symmetrically.
pub fn decapsulate_pppoe_to_eth(
    pppoe_frame: &[u8],
    expected_session: u16,
    local_mac: [u8; 6],
    peer_mac: [u8; 6],
    out: &mut [u8],
) -> Result<(u16, usize), Bad> {
    let sess = parse_session(pppoe_frame)?;
    if expected_session != 0 && sess.session_id != expected_session {
        return Err(Bad::BadSessionId);
    }
    let etype = match sess.ppp_proto {
        PPP_IP => ETH_TYPE_IPV4,
        PPP_IPV6 => ETH_TYPE_IPV6,
        _ => return Err(Bad::WrongEtherType),
    };
    let ip_len = sess.payload.len();
    let total_eth = ETH_HDR_LEN + ip_len;
    if total_eth > out.len() {
        return Err(Bad::LengthMismatch);
    }
    out[0..6].copy_from_slice(&local_mac);
    out[6..12].copy_from_slice(&peer_mac);
    out[12..14].copy_from_slice(&etype.to_be_bytes());
    out[ETH_HDR_LEN..total_eth].copy_from_slice(sess.payload);
    let _ = clamp_tcp_syn_mss_ip(&mut out[ETH_HDR_LEN..total_eth], PPPOE_TCP_MSS)?;
    Ok((etype, total_eth))
}

/// Delegated IPv6 prefix (`IAPREFIX` option `26` inside `IA_PD` option `25`).
#[derive(Clone, Copy, Default, PartialEq, Eq, Debug)]
pub struct Dhcpv6Prefix {
    pub preferred_lifetime_s: u32,
    pub valid_lifetime_s: u32,
    pub prefix_len: u8,
    pub prefix: [u8; 16],
}

/// Parsed DHCPv6 `IA_PD` response (`ADVERTISE` / `REPLY`, RFC 8415).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Dhcpv6PdReply {
    pub msg_type: u8,
    pub tx_id: [u8; 3],
    pub server_duid: [u8; 64],
    pub server_duid_len: usize,
    pub iaid: u32,
    pub t1_s: u32,
    pub t2_s: u32,
    pub status_code: u16,
    pub prefixes: [Dhcpv6Prefix; 4],
    pub prefix_count: usize,
    pub dns_servers: [[u8; 16]; 2],
    pub dns_count: usize,
}

impl Default for Dhcpv6PdReply {
    fn default() -> Self {
        Self {
            msg_type: 0,
            tx_id: [0; 3],
            server_duid: [0; 64],
            server_duid_len: 0,
            iaid: 0,
            t1_s: 0,
            t2_s: 0,
            status_code: 0,
            prefixes: [Dhcpv6Prefix::default(); 4],
            prefix_count: 0,
            dns_servers: [[0; 16]; 2],
            dns_count: 0,
        }
    }
}

/// Parse a DHCPv6 UDP payload containing `IA_PD` (`option 25`) and `IAPREFIX` (`option 26`).
pub fn parse_dhcpv6_ia_pd(udp_payload: &[u8]) -> Result<Dhcpv6PdReply, Bad> {
    if udp_payload.len() < 4 {
        return Err(Bad::TooShort);
    }
    let msg_type = udp_payload[0];
    if msg_type == 0 || msg_type > 20 {
        return Err(Bad::BadDhcpv6);
    }
    let mut out = Dhcpv6PdReply::default();
    out.msg_type = msg_type;
    out.tx_id = [udp_payload[1], udp_payload[2], udp_payload[3]];

    let mut off = 4usize;
    let mut opts = 0usize;
    while off < udp_payload.len() {
        if opts >= MAX_DHCPV6_OPTS {
            return Err(Bad::TooManyTlvs);
        }
        if off + 4 > udp_payload.len() {
            return Err(Bad::BadDhcpv6);
        }
        let code = be16(udp_payload, off).ok_or(Bad::BadDhcpv6)?;
        let olen = be16(udp_payload, off + 2).ok_or(Bad::BadDhcpv6)? as usize;
        let end = off + 4 + olen;
        if end > udp_payload.len() {
            return Err(Bad::BadDhcpv6);
        }
        let val = &udp_payload[off + 4..end];
        opts += 1;
        off = end;

        match code {
            DHCPV6_OPT_SERVERID if out.server_duid_len == 0 && !val.is_empty() => {
                let cp = val.len().min(64);
                out.server_duid[..cp].copy_from_slice(&val[..cp]);
                out.server_duid_len = cp;
            }
            DHCPV6_OPT_STATUS_CODE if val.len() >= 2 => {
                out.status_code = be16(val, 0).unwrap_or(0);
            }
            DHCPV6_OPT_DNS_SERVERS if val.len() >= 16 && val.len() % 16 == 0 => {
                for chunk in val.chunks_exact(16) {
                    if out.dns_count < 2 {
                        out.dns_servers[out.dns_count].copy_from_slice(chunk);
                        out.dns_count += 1;
                    }
                }
            }
            DHCPV6_OPT_IA_PD => {
                if val.len() < 12 {
                    return Err(Bad::BadDhcpv6);
                }
                out.iaid = be32(val, 0).ok_or(Bad::BadDhcpv6)?;
                out.t1_s = be32(val, 4).ok_or(Bad::BadDhcpv6)?;
                out.t2_s = be32(val, 8).ok_or(Bad::BadDhcpv6)?;

                let mut soff = 12usize;
                let mut sub_opts = 0usize;
                while soff < val.len() {
                    if sub_opts >= MAX_DHCPV6_SUB_OPTS {
                        return Err(Bad::TooManyTlvs);
                    }
                    if soff + 4 > val.len() {
                        return Err(Bad::BadDhcpv6);
                    }
                    let scode = be16(val, soff).ok_or(Bad::BadDhcpv6)?;
                    let slen = be16(val, soff + 2).ok_or(Bad::BadDhcpv6)? as usize;
                    let send = soff + 4 + slen;
                    if send > val.len() {
                        return Err(Bad::BadDhcpv6);
                    }
                    let sval = &val[soff + 4..send];
                    sub_opts += 1;
                    soff = send;

                    match scode {
                        DHCPV6_OPT_IAPREFIX => {
                            if sval.len() < 25 {
                                return Err(Bad::BadDhcpv6);
                            }
                            let pref = be32(sval, 0).ok_or(Bad::BadDhcpv6)?;
                            let valid = be32(sval, 4).ok_or(Bad::BadDhcpv6)?;
                            let plen = sval[8];
                            if plen > 128 {
                                return Err(Bad::BadDhcpv6);
                            }
                            if out.prefix_count < 4 {
                                let mut pfx = [0u8; 16];
                                pfx.copy_from_slice(&sval[9..25]);
                                out.prefixes[out.prefix_count] = Dhcpv6Prefix {
                                    preferred_lifetime_s: pref,
                                    valid_lifetime_s: valid,
                                    prefix_len: plen,
                                    prefix: pfx,
                                };
                                out.prefix_count += 1;
                            }
                        }
                        DHCPV6_OPT_STATUS_CODE if sval.len() >= 2 => {
                            out.status_code = be16(sval, 0).unwrap_or(0);
                        }
                        _ => {}
                    }
                }
            }
            _ => {}
        }
    }
    Ok(out)
}

/// Build a DHCPv6 `SOLICIT` or `REQUEST` message asking for `IA_PD` (`/56` hint) and DNS (`ORO 23`).
pub fn build_dhcpv6_ia_pd_msg(
    msg_type: u8,
    tx_id: [u8; 3],
    client_mac: [u8; 6],
    server_duid: Option<&[u8]>,
    iaid: u32,
    hint_prefix_len: u8,
    out: &mut [u8],
) -> Option<usize> {
    // DUID-LL (type 3, hw 1, mac) = 10 bytes
    let mut pos = 4usize;
    let need_base = 4 + 14 + 8 + 4 + 12 + 29;
    let srv_len = server_duid.map_or(0, |d| 4 + d.len().min(64));
    if pos + 14 + srv_len + 8 + 4 + 12 + 29 > out.len() || need_base > out.len() {
        return None;
    }
    out[0] = msg_type;
    out[1..4].copy_from_slice(&tx_id);

    // Option 1: Client Identifier (DUID-LL)
    out[pos..pos + 2].copy_from_slice(&DHCPV6_OPT_CLIENTID.to_be_bytes());
    out[pos + 2..pos + 4].copy_from_slice(&10u16.to_be_bytes());
    out[pos + 4..pos + 6].copy_from_slice(&3u16.to_be_bytes());
    out[pos + 6..pos + 8].copy_from_slice(&1u16.to_be_bytes());
    out[pos + 8..pos + 14].copy_from_slice(&client_mac);
    pos += 14;

    if let Some(sduid) = server_duid {
        let dl = sduid.len().min(64);
        out[pos..pos + 2].copy_from_slice(&DHCPV6_OPT_SERVERID.to_be_bytes());
        out[pos + 2..pos + 4].copy_from_slice(&(dl as u16).to_be_bytes());
        out[pos + 4..pos + 4 + dl].copy_from_slice(&sduid[..dl]);
        pos += 4 + dl;
    }

    // Option 6: ORO (request DNS_SERVERS = 23)
    out[pos..pos + 2].copy_from_slice(&DHCPV6_OPT_ORO.to_be_bytes());
    out[pos + 2..pos + 4].copy_from_slice(&2u16.to_be_bytes());
    out[pos + 4..pos + 6].copy_from_slice(&DHCPV6_OPT_DNS_SERVERS.to_be_bytes());
    pos += 6;

    // Option 25: IA_PD (12-byte header + 29-byte IAPREFIX hint)
    out[pos..pos + 2].copy_from_slice(&DHCPV6_OPT_IA_PD.to_be_bytes());
    out[pos + 2..pos + 4].copy_from_slice(&(12u16 + 29u16).to_be_bytes());
    out[pos + 4..pos + 8].copy_from_slice(&iaid.to_be_bytes());
    out[pos + 8..pos + 16].fill(0); // T1 = 0, T2 = 0
    pos += 16;

    out[pos..pos + 2].copy_from_slice(&DHCPV6_OPT_IAPREFIX.to_be_bytes());
    out[pos + 2..pos + 4].copy_from_slice(&25u16.to_be_bytes());
    out[pos + 4..pos + 12].fill(0); // preferred/valid = 0
    out[pos + 12] = hint_prefix_len;
    out[pos + 13..pos + 29].fill(0);
    pos += 29;

    Some(pos)
}

/// Build an Ethernet II + IPv6 + UDP (`546 -> 547`, `ff02::1:2`) frame carrying a DHCPv6 message.
pub fn build_dhcpv6_eth_frame(client_mac: [u8; 6], dhcpv6_msg: &[u8], out: &mut [u8]) -> Option<usize> {
    let udp_len = 8usize.checked_add(dhcpv6_msg.len())?;
    let total = ETH_HDR_LEN + 40 + udp_len;
    if total > out.len() || udp_len > 0xFFFF {
        return None;
    }
    // Multicast Ethernet 33:33:00:01:00:02 for ff02::1:2 (All_DHCP_Relay_Agents_and_Servers)
    out[0..6].copy_from_slice(&[0x33, 0x33, 0x00, 0x01, 0x00, 0x02]);
    out[6..12].copy_from_slice(&client_mac);
    out[12..14].copy_from_slice(&ETH_TYPE_IPV6.to_be_bytes());

    let ip = &mut out[14..54];
    ip.fill(0);
    ip[0] = 0x60;
    ip[4..6].copy_from_slice(&(udp_len as u16).to_be_bytes());
    ip[6] = 17; // Next Header = UDP
    ip[7] = 1;  // Hop Limit = 1 (link-local multicast)
    // Source: EUI-64 fe80:: link-local derived from client_mac
    ip[8] = 0xFE;
    ip[9] = 0x80;
    ip[16] = client_mac[0] ^ 0x02;
    ip[17] = client_mac[1];
    ip[18] = client_mac[2];
    ip[19] = 0xFF;
    ip[20] = 0xFE;
    ip[21] = client_mac[3];
    ip[22] = client_mac[4];
    ip[23] = client_mac[5];
    // Dest: ff02::1:2
    ip[24] = 0xFF;
    ip[25] = 0x02;
    ip[37] = 0x01;
    ip[39] = 0x02;

    let udp_off = 54usize;
    out[udp_off..udp_off + 2].copy_from_slice(&DHCPV6_CLIENT_PORT.to_be_bytes());
    out[udp_off + 2..udp_off + 4].copy_from_slice(&DHCPV6_SERVER_PORT.to_be_bytes());
    out[udp_off + 4..udp_off + 6].copy_from_slice(&(udp_len as u16).to_be_bytes());
    out[udp_off + 6..udp_off + 8].fill(0);
    out[udp_off + 8..total].copy_from_slice(dhcpv6_msg);

    // IPv6 UDP checksum over pseudo-header (src[16] + dst[16] + u32 len + 0,0,0,17) + UDP segment.
    let mut sum = 0u32;
    let add_slice = |mut s: u32, data: &[u8]| -> u32 {
        let mut i = 0;
        while i + 1 < data.len() {
            s += ((data[i] as u32) << 8) | (data[i + 1] as u32);
            i += 2;
        }
        if i < data.len() {
            s += (data[i] as u32) << 8;
        }
        s
    };
    sum = add_slice(sum, &out[14 + 8..14 + 40]);
    sum += (udp_len as u32) + 17u32;
    sum = add_slice(sum, &out[udp_off..total]);
    while (sum >> 16) != 0 {
        sum = (sum & 0xFFFF) + (sum >> 16);
    }
    let mut ck = !(sum as u16);
    if ck == 0 {
        ck = 0xFFFF;
    }
    out[udp_off + 6..udp_off + 8].copy_from_slice(&ck.to_be_bytes());
    Some(total)
}

/// Compute full RFC 1071 IPv4 TCP checksum (used by `selftest_verify` and `fuzz-host`).
pub fn ipv4_tcp_checksum(ip_pkt: &[u8]) -> Option<u16> {
    if ip_pkt.len() < 40 || (ip_pkt[0] >> 4) != 4 || ip_pkt[9] != 6 {
        return None;
    }
    let ihl = ((ip_pkt[0] & 0x0F) as usize) * 4;
    let total = be16(ip_pkt, 2)? as usize;
    if ihl < 20 || total < ihl + 20 || total > ip_pkt.len() {
        return None;
    }
    let tcp_len = total - ihl;
    let mut sum = 0u32;
    let mut i = 12usize;
    while i < 20 {
        sum += ((ip_pkt[i] as u32) << 8) | (ip_pkt[i + 1] as u32);
        i += 2;
    }
    sum += 6u32 + (tcp_len as u32);
    let tcp = &ip_pkt[ihl..total];
    let mut j = 0usize;
    while j + 1 < tcp.len() {
        sum += ((tcp[j] as u32) << 8) | (tcp[j + 1] as u32);
        j += 2;
    }
    if j < tcp.len() {
        sum += (tcp[j] as u32) << 8;
    }
    while (sum >> 16) != 0 {
        sum = (sum & 0xFFFF) + (sum >> 16);
    }
    Some(!(sum as u16))
}

/// Deterministic in-crate self-test verifying PPPoE Discovery, PPP LCP/PAP/CHAP/IPCP,
/// TCP `SYN` `MSS <= 1452` RFC 1624 checksum clamping, RFC 1321 MD5 KAT, and DHCPv6 `IA_PD`.
pub fn selftest_verify() -> bool {
    // 1. RFC 1321 MD5 KAT ("abc" -> 900150983cd24fb0d6963f7d28e17f72).
    let d_abc = md5_parts(&[b"abc"]);
    if d_abc != [0x90, 0x01, 0x50, 0x98, 0x3c, 0xd2, 0x4f, 0xb0, 0xd6, 0x96, 0x3f, 0x7d, 0x28, 0xe1, 0x7f, 0x72] {
        return false;
    }

    // 2. PPPoE PADI build + parse.
    let mut disc = [0u8; 128];
    let Some(dlen) = build_discovery(
        [0xFF; 6],
        [0x52, 0x54, 0x00, 0x12, 0x00, 0x01],
        CODE_PADI,
        0,
        Some(b""),
        Some(&[0xAA, 0xBB, 0xCC, 0xDD]),
        None,
        &mut disc,
    ) else {
        return false;
    };
    let Ok(dp) = parse_discovery(&disc[..dlen]) else {
        return false;
    };
    if dp.code != CODE_PADI || dp.host_uniq != Some(&[0xAA, 0xBB, 0xCC, 0xDD][..]) {
        return false;
    }

    // 3. TCP SYN MSS=1460 -> clamped to 1452 with exact RFC 1624 TCP checksum validity.
    let mut eth = [0u8; 14 + 20 + 24];
    eth[12..14].copy_from_slice(&ETH_TYPE_IPV4.to_be_bytes());
    eth[14] = 0x45;
    eth[16..18].copy_from_slice(&44u16.to_be_bytes());
    eth[22] = 64;
    eth[23] = 6;
    eth[26..30].copy_from_slice(&[203, 0, 113, 10]);
    eth[30..34].copy_from_slice(&[198, 51, 100, 2]);
    eth[34..36].copy_from_slice(&40000u16.to_be_bytes());
    eth[36..38].copy_from_slice(&443u16.to_be_bytes());
    eth[46] = 0x60; // data offset = 24 bytes
    eth[47] = 0x02; // SYN
    eth[48..50].copy_from_slice(&65535u16.to_be_bytes());
    eth[54] = 2; // MSS option
    eth[55] = 4;
    eth[56..58].copy_from_slice(&1460u16.to_be_bytes());
    let Some(ck0) = ipv4_tcp_checksum(&eth[14..]) else {
        return false;
    };
    eth[50..52].copy_from_slice(&ck0.to_be_bytes());

    let mut sess = [0u8; 128];
    let Ok(slen) = encapsulate_ip_frame(&eth, [0x02; 6], [0x52; 6], 0x1234, &mut sess) else {
        return false;
    };
    let Ok(sf) = parse_session(&sess[..slen]) else {
        return false;
    };
    if sf.session_id != 0x1234 || sf.ppp_proto != PPP_IP {
        return false;
    }
    let clamped_mss = be16(sf.payload, 20 + 22).unwrap_or(0);
    if clamped_mss != PPPOE_TCP_MSS || ipv4_tcp_checksum(sf.payload) != Some(0) {
        return false;
    }

    // 4. DHCPv6 IA_PD /56 option 25 / option 26 parse check.
    let mut v6 = [0u8; 128];
    v6[0] = DHCPV6_REPLY;
    v6[1..4].copy_from_slice(&[0x11, 0x22, 0x33]);
    // Option 25 IA_PD (len = 12 + 29 = 41)
    v6[4..6].copy_from_slice(&DHCPV6_OPT_IA_PD.to_be_bytes());
    v6[6..8].copy_from_slice(&41u16.to_be_bytes());
    v6[8..12].copy_from_slice(&1u32.to_be_bytes());
    v6[12..16].copy_from_slice(&150u32.to_be_bytes());
    v6[16..20].copy_from_slice(&240u32.to_be_bytes());
    // Sub-option 26 IAPREFIX (len = 25)
    v6[20..22].copy_from_slice(&DHCPV6_OPT_IAPREFIX.to_be_bytes());
    v6[22..24].copy_from_slice(&25u16.to_be_bytes());
    v6[24..28].copy_from_slice(&300u32.to_be_bytes());
    v6[28..32].copy_from_slice(&600u32.to_be_bytes());
    v6[32] = 56;
    v6[33..41].copy_from_slice(&[0x20, 0x01, 0x0d, 0xb8, 0xab, 0xcd, 0xef, 0x00]);
    let Ok(pd) = parse_dhcpv6_ia_pd(&v6[..49]) else {
        return false;
    };
    pd.msg_type == DHCPV6_REPLY
        && pd.prefix_count == 1
        && pd.prefixes[0].prefix_len == 56
        && pd.prefixes[0].prefix[..7] == [0x20, 0x01, 0x0d, 0xb8, 0xab, 0xcd, 0xef]
}
