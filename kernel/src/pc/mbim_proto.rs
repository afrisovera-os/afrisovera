//! Pure `#![no_std]` `#![forbid(unsafe_code)]` USB-IF `CDC-MBIM` 1.0 (`0x02`/`0x0E`) framing
//! and Basic Connect control message parser (`SC-11a` Condition 2).
//!
//! Clean-room implementation from the USB-IF "Universal Serial Bus Communications Class Subclass
//! Specification for Mobile Broadband Interface Model (MBIM)" 1.0 (sections 3.2, 3.3, 6.4, 9,
//! and 10.5). Zero `unsafe`, zero external crates, zero heap allocation, and zero retention or
//! formatting of subscriber/hardware privacy fields (`IMSI`, `ICCID`, `IMEI`, cell IDs, or APN
//! credentials). Physical CDC-MBIM modems are marked "not yet tried on real hardware" per
//! `docs/driver-standard.md` Section 7.

#![forbid(unsafe_code)]
#![allow(dead_code)]

/// USB interface class/subclass/protocol constants for CDC-MBIM 1.0.
pub const USB_CLASS_CDC: u8 = 0x02;
pub const USB_SUBCLASS_MBIM: u8 = 0x0E;
pub const USB_PROTO_MBIM: u8 = 0x00;
pub const USB_CLASS_CDC_DATA: u8 = 0x0A;
pub const USB_PROTO_MBIM_DATA: u8 = 0x02;
pub const CS_INTERFACE: u8 = 0x24;
pub const CS_MBIM_FUNC_DESC: u8 = 0x1B;

/// "NCMH", the NTH16 signature, as a little-endian u32.
pub const NTH16_SIG: u32 = 0x484D_434E;
/// "IPS\0", the MBIM NDP16 raw-IP signature for session 0, as a little-endian u32.
pub const NDP16_IPS0_SIG: u32 = 0x0053_5049;
/// Mask for the 3-byte "IPS" prefix of an MBIM NDP16 signature.
pub const NDP16_IPS_MASK: u32 = 0x00FF_FFFF;

pub const NTH16_LEN: usize = 12;
pub const MAX_NDPS: usize = 8;
pub const MAX_DATAGRAMS: usize = 64;
pub const MIN_IPV4_LEN: usize = 20;
pub const MIN_IPV6_LEN: usize = 40;
pub const MAX_IP_DATAGRAM: usize = 1500;
pub const ETH_HDR_LEN: usize = 14;
pub const ETH_TYPE_IPV4: u16 = 0x0800;
pub const ETH_TYPE_IPV6: u16 = 0x86DD;
pub const ETH_TYPE_ARP: u16 = 0x0806;

/// MBIM Control Message Types (USB-IF MBIM 1.0 Table 9-1).
pub const MBIM_OPEN_MSG: u32 = 0x0000_0001;
pub const MBIM_CLOSE_MSG: u32 = 0x0000_0002;
pub const MBIM_COMMAND_MSG: u32 = 0x0000_0003;
pub const MBIM_HOST_ERROR_MSG: u32 = 0x0000_0004;
pub const MBIM_OPEN_DONE: u32 = 0x8000_0001;
pub const MBIM_CLOSE_DONE: u32 = 0x8000_0002;
pub const MBIM_COMMAND_DONE: u32 = 0x8000_0003;
pub const MBIM_FUNCTION_ERROR_MSG: u32 = 0x8000_0004;
pub const MBIM_INDICATE_STATUS_MSG: u32 = 0x8000_0007;

/// MBIM Basic Connect Device Service UUID (`a289cc33-bcbb-8b4f-b6b0-133ec2aae6df`).
pub const UUID_BASIC_CONNECT: [u8; 16] = [
    0xA2, 0x89, 0xCC, 0x33, 0xBC, 0xBB, 0x8B, 0x4F,
    0xB6, 0xB0, 0x13, 0x3E, 0xC2, 0xAA, 0xE6, 0xDF,
];

/// MBIM Basic Connect Command IDs (USB-IF MBIM 1.0 Table 10-3).
pub const CID_DEVICE_CAPS: u32 = 1;
pub const CID_SUBSCRIBER_READY_STATUS: u32 = 2;
pub const CID_RADIO_STATE: u32 = 3;
pub const CID_REGISTER_STATE: u32 = 9;
pub const CID_PACKET_SERVICE: u32 = 10;
pub const CID_CONNECT: u32 = 12;
pub const CID_IP_CONFIGURATION: u32 = 15;

pub const CMD_QUERY: u32 = 0;
pub const CMD_SET: u32 = 1;

pub const STATUS_SUCCESS: u32 = 0;
pub const READY_STATE_NOT_INITIALIZED: u32 = 0;
pub const READY_STATE_INITIALIZED: u32 = 1;
pub const ACTIVATION_ACTIVATED: u32 = 1;
pub const ACTIVATION_DEACTIVATED: u32 = 3;
pub const IP_TYPE_IPV4: u32 = 1;
pub const IP_TYPE_IPV6: u32 = 2;
pub const IP_TYPE_IPV4V6: u32 = 3;

/// MBIM Functional Descriptor (`0x24 / 0x1B`, USB-IF MBIM 1.0 Table 6-3).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct MbimFuncDesc {
    pub bcd_mbim_version: u16,
    pub max_ctrl_msg: u16,
    pub num_filters: u8,
    pub max_filter_size: u8,
    pub max_seg_size: u16,
    pub bm_network_caps: u8,
}

/// Parse the 12-byte CDC-MBIM Functional Descriptor.
pub fn parse_mbim_func_desc(desc: &[u8]) -> Option<MbimFuncDesc> {
    if desc.len() < 12 || desc[0] < 12 || desc[1] != CS_INTERFACE || desc[2] != CS_MBIM_FUNC_DESC {
        return None;
    }
    let max_ctrl_msg = u16::from_le_bytes([desc[5], desc[6]]);
    if max_ctrl_msg < 64 {
        return None;
    }
    Some(MbimFuncDesc {
        bcd_mbim_version: u16::from_le_bytes([desc[3], desc[4]]),
        max_ctrl_msg,
        num_filters: desc[7],
        max_filter_size: desc[8],
        max_seg_size: u16::from_le_bytes([desc[9], desc[10]]),
        bm_network_caps: desc[11],
    })
}

/// Reason an MBIM NTB16 block was rejected.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Bad {
    Short,
    Header,
    NdpIndex,
    NdpSignature,
    NdpLength,
    NdpLoop,
    TooManyNdps,
}

impl Bad {
    pub const fn name(self) -> &'static str {
        match self {
            Bad::Short => "too short",
            Bad::Header => "bad NTH16 header",
            Bad::NdpIndex => "bad NDP16 index",
            Bad::NdpSignature => "bad NDP16 signature",
            Bad::NdpLength => "bad NDP16 length",
            Bad::NdpLoop => "NDP16 cycle detected",
            Bad::TooManyNdps => "more than 8 NDPs",
        }
    }
}

/// Summary of one parsed MBIM NTB16 block.
#[derive(Clone, Copy, Default, PartialEq, Eq, Debug)]
pub struct Got {
    pub datagrams: usize,
    pub dropped: usize,
    pub skipped: usize,
    pub ndps: usize,
    pub bad: Option<Bad>,
}

#[inline]
fn le16(b: &[u8], at: usize) -> Option<usize> {
    let s = b.get(at..at.checked_add(2)?)?;
    Some(u16::from_le_bytes([s[0], s[1]]) as usize)
}

#[inline]
fn le32(b: &[u8], at: usize) -> Option<u32> {
    let s = b.get(at..at.checked_add(4)?)?;
    Some(u32::from_le_bytes([s[0], s[1], s[2], s[3]]))
}

/// Validate a raw IPv4 or IPv6 datagram slice and return its EtherType (`0x0800` or `0x86DD`)
/// and exact IP packet length.
pub fn validate_raw_ip(pkt: &[u8]) -> Option<(u16, usize)> {
    let first = *pkt.first()?;
    match first >> 4 {
        4 => {
            if pkt.len() < MIN_IPV4_LEN {
                return None;
            }
            let ihl = ((first & 0x0F) as usize) * 4;
            let total = u16::from_be_bytes([pkt[2], pkt[3]]) as usize;
            if ihl < MIN_IPV4_LEN || total < ihl || total > pkt.len() || total > MAX_IP_DATAGRAM {
                return None;
            }
            Some((ETH_TYPE_IPV4, total))
        }
        6 => {
            if pkt.len() < MIN_IPV6_LEN {
                return None;
            }
            let plen = u16::from_be_bytes([pkt[4], pkt[5]]) as usize;
            let total = MIN_IPV6_LEN.checked_add(plen)?;
            if total > pkt.len() || total > MAX_IP_DATAGRAM {
                return None;
            }
            Some((ETH_TYPE_IPV6, total))
        }
        _ => None,
    }
}

/// Parse an MBIM NTB16 block (`"NCMH"` + `"IPS<sess>"` NDPs) and yield each valid IPv4/IPv6
/// raw datagram `(session_id, ethertype, raw_ip_bytes)`.
///
/// Strictly bounds every offset, block length, and NDP pointer, and tracks visited NDP offsets
/// so cyclic NDP chains cannot loop.
pub fn parse_ips_ntb(rx: &[u8], mut put_ip: impl FnMut(u8, u16, &[u8]) -> bool) -> Got {
    let mut g = Got::default();
    if rx.len() < NTH16_LEN {
        g.bad = Some(Bad::Short);
        return g;
    }
    if le32(rx, 0) != Some(NTH16_SIG) || le16(rx, 4) != Some(NTH16_LEN) {
        g.bad = Some(Bad::Header);
        return g;
    }
    let said = le16(rx, 8).unwrap_or(0);
    let blen = if said == 0 { rx.len() } else { said.min(rx.len()) };
    if blen < NTH16_LEN {
        g.bad = Some(Bad::Short);
        return g;
    }
    let b = &rx[..blen];
    let mut ndp = le16(b, 10).unwrap_or(0);
    let mut seen_datagrams = 0usize;
    let mut visited = [0usize; MAX_NDPS];

    loop {
        if ndp < NTH16_LEN || ndp % 4 != 0 || ndp.checked_add(8).map_or(true, |e| e > blen) {
            g.bad = Some(Bad::NdpIndex);
            return g;
        }
        if visited[..g.ndps].contains(&ndp) {
            g.bad = Some(Bad::NdpLoop);
            return g;
        }
        if g.ndps == MAX_NDPS {
            g.bad = Some(Bad::TooManyNdps);
            return g;
        }
        visited[g.ndps] = ndp;
        g.ndps += 1;

        let sig = le32(b, ndp).unwrap_or(0);
        if (sig & NDP16_IPS_MASK) != NDP16_IPS0_SIG {
            g.bad = Some(Bad::NdpSignature);
            return g;
        }
        let session_id = (sig >> 24) as u8;
        let nlen = le16(b, ndp + 4).unwrap_or(0);
        let nend = match ndp.checked_add(nlen) {
            Some(e) if nlen >= 16 && nlen % 4 == 0 && e <= blen => e,
            _ => {
                g.bad = Some(Bad::NdpLength);
                return g;
            }
        };
        let next = le16(b, ndp + 6).unwrap_or(0);
        let mut e = ndp + 8;
        while let Some(stop) = e.checked_add(4) {
            if stop > nend {
                break;
            }
            let (di, dl) = (le16(b, e).unwrap_or(0), le16(b, e + 2).unwrap_or(0));
            e = stop;
            if di == 0 || dl == 0 {
                break;
            }
            seen_datagrams += 1;
            if seen_datagrams > MAX_DATAGRAMS {
                g.skipped += 1;
                continue;
            }
            let fits = di >= NTH16_LEN
                && di.checked_add(dl).map_or(false, |end| end <= blen)
                && dl <= MAX_IP_DATAGRAM;
            if !fits {
                g.skipped += 1;
                continue;
            }
            let raw = &b[di..di + dl];
            let Some((ethertype, exact_len)) = validate_raw_ip(raw) else {
                g.skipped += 1;
                continue;
            };
            if put_ip(session_id, ethertype, &raw[..exact_len]) {
                g.datagrams += 1;
            } else {
                g.dropped += 1;
            }
        }
        if next == 0 {
            return g;
        }
        ndp = next;
    }
}

/// Parse an MBIM NTB16 block and synthesize 14-byte Ethernet II headers around each extracted
/// raw IPv4/IPv6 datagram (`dst_mac`, `src_mac`, `ethertype`) for `nic.rs` / `virtio.rs`.
pub fn parse_ips_as_eth(
    rx: &[u8],
    dst_mac: [u8; 6],
    src_mac: [u8; 6],
    mut put_eth: impl FnMut(u8, &[u8]) -> bool,
) -> Got {
    let mut eth = [0u8; ETH_HDR_LEN + MAX_IP_DATAGRAM];
    eth[0..6].copy_from_slice(&dst_mac);
    eth[6..12].copy_from_slice(&src_mac);
    parse_ips_ntb(rx, |sess, etype, ip| {
        if ip.len() > MAX_IP_DATAGRAM {
            return false;
        }
        eth[12..14].copy_from_slice(&etype.to_be_bytes());
        eth[ETH_HDR_LEN..ETH_HDR_LEN + ip.len()].copy_from_slice(ip);
        put_eth(sess, &eth[..ETH_HDR_LEN + ip.len()])
    })
}

/// Strip the 14-byte Ethernet II header from an outgoing L2 frame and validate its IPv4/IPv6
/// payload for CDC-MBIM `IPS\0` encapsulation.
pub fn strip_eth_for_ips(eth: &[u8]) -> Option<(u16, &[u8])> {
    if eth.len() < ETH_HDR_LEN + MIN_IPV4_LEN {
        return None;
    }
    let etype = u16::from_be_bytes([eth[12], eth[13]]);
    let ip = &eth[ETH_HDR_LEN..];
    let (v_etype, exact_len) = validate_raw_ip(ip)?;
    if etype != v_etype {
        return None;
    }
    Some((etype, &ip[..exact_len]))
}

#[inline]
fn up(x: usize, a: usize) -> usize {
    let a = a.max(4);
    (x + a - 1) & !(a - 1)
}

/// Encapsulate one Ethernet II IPv4/IPv6 frame into an MBIM NTB16 (`"NCMH"` + `"IPS<sess>"`) block.
/// Returns the serialized block length, or `None` if the frame is not IPv4/IPv6 or does not fit.
pub fn build_ips_ntb(
    eth_frame: &[u8],
    session_id: u8,
    seq: u16,
    out_align: usize,
    out_div: usize,
    out_rem: usize,
    out_max: usize,
    mps: usize,
    out: &mut [u8],
) -> Option<usize> {
    let (_, ip) = strip_eth_for_ips(eth_frame)?;
    let align = if out_align.is_power_of_two() && out_align >= 4 { out_align } else { 4 };
    let div = if out_div.is_power_of_two() && out_div >= 1 { out_div } else { 4 };
    let rem = if out_rem < div { out_rem } else { 0 };
    let ndp = up(NTH16_LEN, align);
    let mut d = ndp + 16;
    d += (rem + div - d % div) % div;
    let mut end = d + ip.len();
    if mps > 0 && end % mps == 0 {
        end += 1;
    }
    if end > out.len() || end > out_max || end > 0xFFFF {
        return None;
    }
    out[..end].fill(0);
    let w16 = |o: &mut [u8], at: usize, v: usize| o[at..at + 2].copy_from_slice(&(v as u16).to_le_bytes());
    out[0..4].copy_from_slice(&NTH16_SIG.to_le_bytes());
    w16(out, 4, NTH16_LEN);
    w16(out, 6, seq as usize);
    w16(out, 8, end);
    w16(out, 10, ndp);
    let sig = NDP16_IPS0_SIG | ((session_id as u32) << 24);
    out[ndp..ndp + 4].copy_from_slice(&sig.to_le_bytes());
    w16(out, ndp + 4, 16);
    w16(out, ndp + 6, 0);
    w16(out, ndp + 8, d);
    w16(out, ndp + 10, ip.len());
    out[d..d + ip.len()].copy_from_slice(ip);
    Some(end)
}

/// Synthesize a 42-byte Ethernet ARP reply for a point-to-point MBIM interface when the L3 stack
/// resolves its gateway or peer IPv4 address.
pub fn synth_arp_reply(
    eth_req: &[u8],
    local_ip: [u8; 4],
    peer_mac: [u8; 6],
    out: &mut [u8; 42],
) -> bool {
    if eth_req.len() < 42 || u16::from_be_bytes([eth_req[12], eth_req[13]]) != ETH_TYPE_ARP {
        return false;
    }
    let htype = u16::from_be_bytes([eth_req[14], eth_req[15]]);
    let ptype = u16::from_be_bytes([eth_req[16], eth_req[17]]);
    let op = u16::from_be_bytes([eth_req[20], eth_req[21]]);
    if htype != 1 || ptype != ETH_TYPE_IPV4 || eth_req[18] != 6 || eth_req[19] != 4 || op != 1 {
        return false;
    }
    let mut sha = [0u8; 6];
    let mut spa = [0u8; 4];
    let mut tpa = [0u8; 4];
    sha.copy_from_slice(&eth_req[22..28]);
    spa.copy_from_slice(&eth_req[28..32]);
    tpa.copy_from_slice(&eth_req[38..42]);
    if tpa == [0; 4] || tpa == local_ip {
        return false;
    }
    out[0..6].copy_from_slice(&sha);
    out[6..12].copy_from_slice(&peer_mac);
    out[12..14].copy_from_slice(&ETH_TYPE_ARP.to_be_bytes());
    out[14..16].copy_from_slice(&1u16.to_be_bytes());
    out[16..18].copy_from_slice(&ETH_TYPE_IPV4.to_be_bytes());
    out[18] = 6;
    out[19] = 4;
    out[20..22].copy_from_slice(&2u16.to_be_bytes());
    out[22..28].copy_from_slice(&peer_mac);
    out[28..32].copy_from_slice(&tpa);
    out[32..38].copy_from_slice(&sha);
    out[38..42].copy_from_slice(&spa);
    true
}

/// Errors returned by the MBIM control message parser.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ControlErr {
    TooShort,
    LengthMismatch,
    UnsupportedType,
    BadFragment,
    BadInfoBounds,
}

/// Parsed MBIM control response or status indication.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum MbimControlMsg<'a> {
    OpenDone { tx_id: u32, status: u32 },
    CloseDone { tx_id: u32, status: u32 },
    CommandDone {
        tx_id: u32,
        service_uuid: [u8; 16],
        cid: u32,
        status: u32,
        info: &'a [u8],
    },
    IndicateStatus {
        tx_id: u32,
        service_uuid: [u8; 16],
        cid: u32,
        info: &'a [u8],
    },
    FunctionError { tx_id: u32, error_code: u32 },
    HostError { tx_id: u32, error_code: u32 },
}

/// Parse an MBIM control message received over `GET_ENCAPSULATED_RESPONSE`.
pub fn parse_control_msg(raw: &[u8]) -> Result<MbimControlMsg<'_>, ControlErr> {
    if raw.len() < 12 {
        return Err(ControlErr::TooShort);
    }
    let msg_type = le32(raw, 0).ok_or(ControlErr::TooShort)?;
    let msg_len = le32(raw, 4).ok_or(ControlErr::TooShort)? as usize;
    let tx_id = le32(raw, 8).ok_or(ControlErr::TooShort)?;
    if msg_len < 12 || msg_len > raw.len() {
        return Err(ControlErr::LengthMismatch);
    }
    let m = &raw[..msg_len];
    match msg_type {
        MBIM_OPEN_DONE => {
            if m.len() < 16 {
                return Err(ControlErr::TooShort);
            }
            let status = le32(m, 12).ok_or(ControlErr::TooShort)?;
            Ok(MbimControlMsg::OpenDone { tx_id, status })
        }
        MBIM_CLOSE_DONE => {
            if m.len() < 16 {
                return Err(ControlErr::TooShort);
            }
            let status = le32(m, 12).ok_or(ControlErr::TooShort)?;
            Ok(MbimControlMsg::CloseDone { tx_id, status })
        }
        MBIM_FUNCTION_ERROR_MSG | MBIM_HOST_ERROR_MSG => {
            if m.len() < 16 {
                return Err(ControlErr::TooShort);
            }
            let error_code = le32(m, 12).ok_or(ControlErr::TooShort)?;
            if msg_type == MBIM_FUNCTION_ERROR_MSG {
                Ok(MbimControlMsg::FunctionError { tx_id, error_code })
            } else {
                Ok(MbimControlMsg::HostError { tx_id, error_code })
            }
        }
        MBIM_COMMAND_DONE => {
            if m.len() < 48 {
                return Err(ControlErr::TooShort);
            }
            let total_frags = le32(m, 12).ok_or(ControlErr::TooShort)?;
            let cur_frag = le32(m, 16).ok_or(ControlErr::TooShort)?;
            if total_frags == 0 || cur_frag >= total_frags {
                return Err(ControlErr::BadFragment);
            }
            let mut uuid = [0u8; 16];
            uuid.copy_from_slice(&m[20..36]);
            let cid = le32(m, 36).ok_or(ControlErr::TooShort)?;
            let status = le32(m, 40).ok_or(ControlErr::TooShort)?;
            let info_len = le32(m, 44).ok_or(ControlErr::TooShort)? as usize;
            let info_end = 48usize.checked_add(info_len).ok_or(ControlErr::BadInfoBounds)?;
            if info_end > m.len() {
                return Err(ControlErr::BadInfoBounds);
            }
            Ok(MbimControlMsg::CommandDone {
                tx_id,
                service_uuid: uuid,
                cid,
                status,
                info: &m[48..info_end],
            })
        }
        MBIM_INDICATE_STATUS_MSG => {
            if m.len() < 44 {
                return Err(ControlErr::TooShort);
            }
            let total_frags = le32(m, 12).ok_or(ControlErr::TooShort)?;
            let cur_frag = le32(m, 16).ok_or(ControlErr::TooShort)?;
            if total_frags == 0 || cur_frag >= total_frags {
                return Err(ControlErr::BadFragment);
            }
            let mut uuid = [0u8; 16];
            uuid.copy_from_slice(&m[20..36]);
            let cid = le32(m, 36).ok_or(ControlErr::TooShort)?;
            let info_len = le32(m, 40).ok_or(ControlErr::TooShort)? as usize;
            let info_end = 44usize.checked_add(info_len).ok_or(ControlErr::BadInfoBounds)?;
            if info_end > m.len() {
                return Err(ControlErr::BadInfoBounds);
            }
            Ok(MbimControlMsg::IndicateStatus {
                tx_id,
                service_uuid: uuid,
                cid,
                info: &m[44..info_end],
            })
        }
        _ => Err(ControlErr::UnsupportedType),
    }
}

/// Non-identifying summary of `CID_DEVICE_CAPS` (IMEI/DeviceId is intentionally excluded).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct DeviceCapsSummary {
    pub device_type: u32,
    pub cellular_class: u32,
    pub data_class: u32,
    pub max_sessions: u32,
}

pub fn parse_device_caps(info: &[u8]) -> Option<DeviceCapsSummary> {
    if info.len() < 36 {
        return None;
    }
    Some(DeviceCapsSummary {
        device_type: le32(info, 0)?,
        cellular_class: le32(info, 4)?,
        data_class: le32(info, 12)?,
        max_sessions: le32(info, 28)?,
    })
}

/// Non-identifying summary of `CID_SUBSCRIBER_READY_STATUS` (IMSI/ICCID are never extracted).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct SubscriberReadySummary {
    pub ready_state: u32,
    pub subscriber_id_present: bool,
    pub sim_iccid_present: bool,
}

pub fn parse_subscriber_ready(info: &[u8]) -> Option<SubscriberReadySummary> {
    if info.len() < 24 {
        return None;
    }
    let ready_state = le32(info, 0)?;
    let sub_len = le32(info, 8)?;
    let icc_len = le32(info, 16)?;
    Some(SubscriberReadySummary {
        ready_state,
        subscriber_id_present: sub_len > 0,
        sim_iccid_present: icc_len > 0,
    })
}

/// `CID_RADIO_STATE` status.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct RadioState {
    pub hw_radio_on: bool,
    pub sw_radio_on: bool,
}

pub fn parse_radio_state(info: &[u8]) -> Option<RadioState> {
    if info.len() < 8 {
        return None;
    }
    Some(RadioState {
        hw_radio_on: le32(info, 0)? != 0,
        sw_radio_on: le32(info, 4)? != 0,
    })
}

/// Non-identifying summary of `CID_REGISTER_STATE` (tower/provider strings are never extracted).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct RegisterStateSummary {
    pub nw_error: u32,
    pub register_state: u32,
    pub register_mode: u32,
    pub available_data_classes: u32,
}

pub fn parse_register_state(info: &[u8]) -> Option<RegisterStateSummary> {
    if info.len() < 16 {
        return None;
    }
    Some(RegisterStateSummary {
        nw_error: le32(info, 0)?,
        register_state: le32(info, 4)?,
        register_mode: le32(info, 8)?,
        available_data_classes: le32(info, 12)?,
    })
}

/// `CID_PACKET_SERVICE` status.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct PacketServiceSummary {
    pub nw_error: u32,
    pub packet_service_state: u32,
    pub highest_data_class: u32,
    pub uplink_speed_bps: u64,
    pub downlink_speed_bps: u64,
}

pub fn parse_packet_service(info: &[u8]) -> Option<PacketServiceSummary> {
    if info.len() < 28 {
        return None;
    }
    let up_lo = le32(info, 12)? as u64;
    let up_hi = le32(info, 16)? as u64;
    let dn_lo = le32(info, 20)? as u64;
    let dn_hi = le32(info, 24)? as u64;
    Some(PacketServiceSummary {
        nw_error: le32(info, 0)?,
        packet_service_state: le32(info, 4)?,
        highest_data_class: le32(info, 8)?,
        uplink_speed_bps: up_lo | (up_hi << 32),
        downlink_speed_bps: dn_lo | (dn_hi << 32),
    })
}

/// `CID_CONNECT` status.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct ConnectSummary {
    pub session_id: u32,
    pub activation_state: u32,
    pub voice_call_state: u32,
    pub ip_type: u32,
    pub nw_error: u32,
}

pub fn parse_connect_status(info: &[u8]) -> Option<ConnectSummary> {
    if info.len() < 36 {
        return None;
    }
    Some(ConnectSummary {
        session_id: le32(info, 0)?,
        activation_state: le32(info, 4)?,
        voice_call_state: le32(info, 8)?,
        ip_type: le32(info, 12)?,
        nw_error: le32(info, 32)?,
    })
}

/// Parsed IP configuration from `CID_IP_CONFIGURATION` (USB-IF MBIM 1.0 Section 10.5.14).
#[derive(Clone, Copy, Default, PartialEq, Eq, Debug)]
pub struct IpConfig {
    pub session_id: u32,
    pub ipv4_avail: bool,
    pub ipv6_avail: bool,
    pub ipv4_addr: [u8; 4],
    pub ipv4_prefix_len: u8,
    pub ipv4_gw: [u8; 4],
    pub ipv4_dns: [[u8; 4]; 2],
    pub ipv4_mtu: u32,
    pub ipv6_addr: [u8; 16],
    pub ipv6_prefix_len: u8,
    pub ipv6_gw: [u8; 16],
    pub ipv6_dns: [[u8; 16]; 2],
    pub ipv6_mtu: u32,
}

/// Parse `CID_IP_CONFIGURATION` reply buffer with strict offset/count bounds checking.
pub fn parse_ip_config(info: &[u8]) -> Option<IpConfig> {
    if info.len() < 60 {
        return None;
    }
    let mut cfg = IpConfig::default();
    cfg.session_id = le32(info, 0)?;
    let v4_avail = le32(info, 4)?;
    let v6_avail = le32(info, 8)?;
    cfg.ipv4_avail = (v4_avail & 1) != 0;
    cfg.ipv6_avail = (v6_avail & 1) != 0;

    let v4_cnt = le32(info, 12)? as usize;
    let v4_off = le32(info, 16)? as usize;
    let v6_cnt = le32(info, 20)? as usize;
    let v6_off = le32(info, 24)? as usize;
    let v4_gw_off = le32(info, 28)? as usize;
    let v6_gw_off = le32(info, 32)? as usize;
    let v4_dns_cnt = le32(info, 36)? as usize;
    let v4_dns_off = le32(info, 40)? as usize;
    let v6_dns_cnt = le32(info, 44)? as usize;
    let v6_dns_off = le32(info, 48)? as usize;
    cfg.ipv4_mtu = le32(info, 52)?;
    cfg.ipv6_mtu = le32(info, 56)?;

    if cfg.ipv4_avail && v4_cnt > 0 {
        let end = v4_off.checked_add(8)?;
        if v4_off < 60 || end > info.len() {
            return None;
        }
        let plen = le32(info, v4_off)?;
        if plen > 32 {
            return None;
        }
        cfg.ipv4_prefix_len = plen as u8;
        cfg.ipv4_addr.copy_from_slice(&info[v4_off + 4..v4_off + 8]);
    }
    if (v4_avail & 2) != 0 && v4_gw_off != 0 {
        let end = v4_gw_off.checked_add(4)?;
        if v4_gw_off < 60 || end > info.len() {
            return None;
        }
        cfg.ipv4_gw.copy_from_slice(&info[v4_gw_off..end]);
    }
    if (v4_avail & 4) != 0 && v4_dns_cnt > 0 {
        let take = v4_dns_cnt.min(2);
        let bytes = v4_dns_cnt.checked_mul(4)?;
        let end = v4_dns_off.checked_add(bytes)?;
        if v4_dns_off < 60 || end > info.len() {
            return None;
        }
        for i in 0..take {
            let at = v4_dns_off + i * 4;
            cfg.ipv4_dns[i].copy_from_slice(&info[at..at + 4]);
        }
    }

    if cfg.ipv6_avail && v6_cnt > 0 {
        let end = v6_off.checked_add(20)?;
        if v6_off < 60 || end > info.len() {
            return None;
        }
        let plen = le32(info, v6_off)?;
        if plen > 128 {
            return None;
        }
        cfg.ipv6_prefix_len = plen as u8;
        cfg.ipv6_addr.copy_from_slice(&info[v6_off + 4..v6_off + 20]);
    }
    if (v6_avail & 2) != 0 && v6_gw_off != 0 {
        let end = v6_gw_off.checked_add(16)?;
        if v6_gw_off < 60 || end > info.len() {
            return None;
        }
        cfg.ipv6_gw.copy_from_slice(&info[v6_gw_off..end]);
    }
    if (v6_avail & 4) != 0 && v6_dns_cnt > 0 {
        let take = v6_dns_cnt.min(2);
        let bytes = v6_dns_cnt.checked_mul(16)?;
        let end = v6_dns_off.checked_add(bytes)?;
        if v6_dns_off < 60 || end > info.len() {
            return None;
        }
        for i in 0..take {
            let at = v6_dns_off + i * 16;
            cfg.ipv6_dns[i].copy_from_slice(&info[at..at + 16]);
        }
    }

    Some(cfg)
}

/// Build `MBIM_OPEN_MSG` (16 bytes).
pub fn build_open_msg(tx_id: u32, max_ctrl: u32, out: &mut [u8]) -> Option<usize> {
    if out.len() < 16 {
        return None;
    }
    out[0..4].copy_from_slice(&MBIM_OPEN_MSG.to_le_bytes());
    out[4..8].copy_from_slice(&16u32.to_le_bytes());
    out[8..12].copy_from_slice(&tx_id.to_le_bytes());
    out[12..16].copy_from_slice(&max_ctrl.to_le_bytes());
    Some(16)
}

/// Build `MBIM_CLOSE_MSG` (12 bytes).
pub fn build_close_msg(tx_id: u32, out: &mut [u8]) -> Option<usize> {
    if out.len() < 12 {
        return None;
    }
    out[0..4].copy_from_slice(&MBIM_CLOSE_MSG.to_le_bytes());
    out[4..8].copy_from_slice(&12u32.to_le_bytes());
    out[8..12].copy_from_slice(&tx_id.to_le_bytes());
    Some(12)
}

/// Build `MBIM_COMMAND_MSG` for Basic Connect (`UUID_BASIC_CONNECT`).
pub fn build_basic_command(
    tx_id: u32,
    cid: u32,
    cmd_type: u32,
    info: &[u8],
    out: &mut [u8],
) -> Option<usize> {
    let total = 48usize.checked_add(info.len())?;
    if total > out.len() {
        return None;
    }
    out[0..4].copy_from_slice(&MBIM_COMMAND_MSG.to_le_bytes());
    out[4..8].copy_from_slice(&(total as u32).to_le_bytes());
    out[8..12].copy_from_slice(&tx_id.to_le_bytes());
    out[12..16].copy_from_slice(&1u32.to_le_bytes()); // TotalFragments = 1
    out[16..20].copy_from_slice(&0u32.to_le_bytes()); // CurrentFragment = 0
    out[20..36].copy_from_slice(&UUID_BASIC_CONNECT);
    out[36..40].copy_from_slice(&cid.to_le_bytes());
    out[40..44].copy_from_slice(&cmd_type.to_le_bytes());
    out[44..48].copy_from_slice(&(info.len() as u32).to_le_bytes());
    out[48..total].copy_from_slice(info);
    Some(total)
}

/// Build `CID_CONNECT` (`ActivationCommand = 1` activate or `0` deactivate) payload + command.
/// Credentials are zeroed in temporary scratch before returning.
pub fn build_connect_set(
    tx_id: u32,
    session_id: u32,
    activate: bool,
    apn_ascii: &[u8],
    ip_type: u32,
    out: &mut [u8],
) -> Option<usize> {
    let apn_bytes = apn_ascii.len().min(64);
    let apn_utf16_len = apn_bytes * 2;
    let info_len = 60 + apn_utf16_len;
    if info_len > 256 {
        return None;
    }
    let mut info = [0u8; 256];
    info[0..4].copy_from_slice(&session_id.to_le_bytes());
    let cmd = if activate { 1u32 } else { 0u32 };
    info[4..8].copy_from_slice(&cmd.to_le_bytes());
    if apn_utf16_len > 0 {
        info[8..12].copy_from_slice(&60u32.to_le_bytes()); // AccessStringOffset
        info[12..16].copy_from_slice(&(apn_utf16_len as u32).to_le_bytes());
        for (i, &b) in apn_ascii[..apn_bytes].iter().enumerate() {
            info[60 + i * 2] = b;
            info[60 + i * 2 + 1] = 0;
        }
    }
    // UserName, Password offsets/lengths stay 0 (never stored/printed); Compression=0, AuthProtocol=0.
    info[40..44].copy_from_slice(&ip_type.to_le_bytes());
    // ContextType = MBIMContextTypeInternet (`7e5e2a7e-4e6f-7272-736b-656e7e5e2a7e`)
    info[44..60].copy_from_slice(&[
        0x7E, 0x5E, 0x2A, 0x7E, 0x4E, 0x6F, 0x72, 0x72,
        0x73, 0x6B, 0x65, 0x6E, 0x7E, 0x5E, 0x2A, 0x7E,
    ]);
    let res = build_basic_command(tx_id, CID_CONNECT, CMD_SET, &info[..info_len], out);
    info.fill(0);
    res
}

/// Deterministic in-crate self-test verifying `NTH16`/`IPS\0` round-trip, L2 synthesis/stripping,
/// cycle protection, and `CID_IP_CONFIGURATION` / `COMMAND_DONE` parsing.
pub fn selftest_verify() -> bool {
    let mut eth_in = [0u8; 54];
    eth_in[0..6].copy_from_slice(&[0x52, 0x54, 0x00, 0x11, 0x22, 0x33]);
    eth_in[6..12].copy_from_slice(&[0x52, 0x54, 0x00, 0x44, 0x55, 0x66]);
    eth_in[12..14].copy_from_slice(&ETH_TYPE_IPV4.to_be_bytes());
    eth_in[14] = 0x45;
    eth_in[16..18].copy_from_slice(&40u16.to_be_bytes());
    eth_in[22] = 64;
    eth_in[23] = 6;
    eth_in[26..30].copy_from_slice(&[100, 64, 1, 2]);
    eth_in[30..34].copy_from_slice(&[1, 1, 1, 1]);

    let mut ntb = [0u8; 256];
    let Some(nlen) = build_ips_ntb(&eth_in, 0, 1, 16, 4, 0, 16384, 64, &mut ntb) else {
        return false;
    };
    if nlen % 64 == 0 {
        return false;
    }
    let mut got_eth = [0u8; 128];
    let mut got_len = 0usize;
    let g = parse_ips_as_eth(
        &ntb[..nlen],
        [0x52, 0x54, 0x00, 0x44, 0x55, 0x66],
        [0x02, 0xAF, 0x00, 0x00, 0x00, 0x01],
        |sess, fr| {
            if sess != 0 || fr.len() > got_eth.len() {
                return false;
            }
            got_eth[..fr.len()].copy_from_slice(fr);
            got_len = fr.len();
            true
        },
    );
    if g.bad.is_some() || g.datagrams != 1 || got_len != 54 || got_eth[14..54] != eth_in[14..54] {
        return false;
    }

    // Cyclic NDP16 test: self-looping wNextNdpIndex must terminate cleanly with Bad::NdpLoop.
    let mut loop_ntb = [0u8; 64];
    loop_ntb[0..4].copy_from_slice(&NTH16_SIG.to_le_bytes());
    loop_ntb[4..6].copy_from_slice(&12u16.to_le_bytes());
    loop_ntb[8..10].copy_from_slice(&64u16.to_le_bytes());
    loop_ntb[10..12].copy_from_slice(&12u16.to_le_bytes());
    loop_ntb[12..16].copy_from_slice(&NDP16_IPS0_SIG.to_le_bytes());
    loop_ntb[16..18].copy_from_slice(&16u16.to_le_bytes());
    loop_ntb[18..20].copy_from_slice(&12u16.to_le_bytes()); // points back to self
    let lg = parse_ips_ntb(&loop_ntb, |_, _, _| true);
    if lg.bad != Some(Bad::NdpLoop) {
        return false;
    }

    // CID_IP_CONFIGURATION parse check.
    let mut cmd_done = [0u8; 140];
    cmd_done[0..4].copy_from_slice(&MBIM_COMMAND_DONE.to_le_bytes());
    cmd_done[4..8].copy_from_slice(&136u32.to_le_bytes());
    cmd_done[8..12].copy_from_slice(&7u32.to_le_bytes());
    cmd_done[12..16].copy_from_slice(&1u32.to_le_bytes());
    cmd_done[16..20].copy_from_slice(&0u32.to_le_bytes());
    cmd_done[20..36].copy_from_slice(&UUID_BASIC_CONNECT);
    cmd_done[36..40].copy_from_slice(&CID_IP_CONFIGURATION.to_le_bytes());
    cmd_done[40..44].copy_from_slice(&STATUS_SUCCESS.to_le_bytes());
    cmd_done[44..48].copy_from_slice(&88u32.to_le_bytes());
    let info = &mut cmd_done[48..136];
    info[4..8].copy_from_slice(&7u32.to_le_bytes()); // addr + gw + dns available
    info[12..16].copy_from_slice(&1u32.to_le_bytes()); // 1 IPv4 addr
    info[16..20].copy_from_slice(&60u32.to_le_bytes()); // at offset 60
    info[28..32].copy_from_slice(&68u32.to_le_bytes()); // gw at 68
    info[36..40].copy_from_slice(&1u32.to_le_bytes()); // 1 DNS
    info[40..44].copy_from_slice(&72u32.to_le_bytes()); // dns at 72
    info[52..56].copy_from_slice(&1428u32.to_le_bytes()); // MTU
    info[60..64].copy_from_slice(&24u32.to_le_bytes());
    info[64..68].copy_from_slice(&[100, 64, 5, 9]);
    info[68..72].copy_from_slice(&[100, 64, 5, 1]);
    info[72..76].copy_from_slice(&[1, 1, 1, 1]);

    let Ok(MbimControlMsg::CommandDone { cid: CID_IP_CONFIGURATION, info: parsed_info, .. }) =
        parse_control_msg(&cmd_done[..136])
    else {
        return false;
    };
    let Some(ipcfg) = parse_ip_config(parsed_info) else {
        return false;
    };
    ipcfg.ipv4_avail
        && ipcfg.ipv4_addr == [100, 64, 5, 9]
        && ipcfg.ipv4_gw == [100, 64, 5, 1]
        && ipcfg.ipv4_dns[0] == [1, 1, 1, 1]
        && ipcfg.ipv4_mtu == 1428
}
