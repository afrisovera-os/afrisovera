//! Pure `#![no_std]` `#![forbid(unsafe_code)]` pluggable VPN protocol (`AfriVPN`) and OS/device
//! fingerprint shield (`AfriMask`) parser and state machine (`W17-E`).
//!
//! Clean-room implementation written from public protocol standards only:
//! - RFC 1928 / RFC 1929 (SOCKS5 client negotiation & username/password auth);
//! - RFC 9110 §9.3.6 (HTTP CONNECT tunneling);
//! - RFC 791 / RFC 793 / RFC 9110 TCP/IP & HTTP user-agent/CH-UA identity coherence.
//!
//! Zero external crates, zero WireGuard/OpenVPN GPL code, zero `unsafe`, zero heap allocation.

#![forbid(unsafe_code)]
#![allow(dead_code)]

pub const WIRE_MAGIC: u8 = 0xA7;
pub const WIRE_HDR_LEN: usize = 12;
pub const WIRE_TAG_LEN: usize = 16;

pub const MSG_INIT: u8 = 1;
pub const MSG_RESP: u8 = 2;
pub const MSG_KEEPALIVE: u8 = 3;
pub const MSG_DATA: u8 = 4;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum VpnErr {
    Malformed,
    BadField,
    BadHex,
    BadIp,
    TooLong,
    UnsafeChars,
    AuthRefused,
    ConnectFailed,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[repr(u8)]
pub enum VpnProtoKind {
    None = 0,
    NoiseUdp = 1,
    Socks5 = 2,
    HttpConnect = 3,
}

impl VpnProtoKind {
    pub const fn name(self) -> &'static str {
        match self {
            VpnProtoKind::None => "none",
            VpnProtoKind::NoiseUdp => "noise-udp",
            VpnProtoKind::Socks5 => "socks5",
            VpnProtoKind::HttpConnect => "http-connect",
        }
    }

    pub fn from_bytes(s: &[u8]) -> Option<Self> {
        if s.eq_ignore_ascii_case(b"noise-udp") || s.eq_ignore_ascii_case(b"wg-noise") || s.eq_ignore_ascii_case(b"afritunnel") {
            Some(VpnProtoKind::NoiseUdp)
        } else if s.eq_ignore_ascii_case(b"socks5") {
            Some(VpnProtoKind::Socks5)
        } else if s.eq_ignore_ascii_case(b"http-connect") || s.eq_ignore_ascii_case(b"httpconnect") {
            Some(VpnProtoKind::HttpConnect)
        } else {
            None
        }
    }
}

/// Pluggable VPN client profile loaded from `vpn.conf` or `vpn set <k> <v>`.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct VpnConfig {
    pub proto: VpnProtoKind,
    pub endpoint_ip: [u8; 4],
    pub endpoint_port: u16,
    pub tun_ip: [u8; 4],
    pub dns_ip: [u8; 4],
    pub peer_pub: [u8; 32],
    pub have_peer_pub: bool,
    pub secret: [u8; 32],
    pub have_secret: bool,
    pub host: [u8; 64],
    pub host_len: u8,
    pub user: [u8; 32],
    pub user_len: u8,
    pub killswitch: bool,
    pub allow_lan: bool,
}

impl VpnConfig {
    pub const fn empty() -> Self {
        Self {
            proto: VpnProtoKind::None,
            endpoint_ip: [0; 4],
            endpoint_port: 0,
            tun_ip: [10, 66, 0, 2],
            dns_ip: [10, 66, 0, 1],
            peer_pub: [0; 32],
            have_peer_pub: false,
            secret: [0; 32],
            have_secret: false,
            host: [0; 64],
            host_len: 0,
            user: [0; 32],
            user_len: 0,
            killswitch: false,
            allow_lan: true,
        }
    }

    pub fn host_bytes(&self) -> &[u8] {
        &self.host[..self.host_len as usize]
    }

    pub fn user_bytes(&self) -> &[u8] {
        &self.user[..self.user_len as usize]
    }

    pub fn is_ready(&self) -> bool {
        self.proto != VpnProtoKind::None && self.endpoint_ip != [0, 0, 0, 0] && self.endpoint_port != 0
    }
}

fn trim_ascii(s: &[u8]) -> &[u8] {
    let a = s.iter().position(|c| !c.is_ascii_whitespace()).unwrap_or(s.len());
    let b = s.iter().rposition(|c| !c.is_ascii_whitespace()).map(|i| i + 1).unwrap_or(a);
    &s[a..b]
}

fn has_crlf_or_ctl(s: &[u8]) -> bool {
    s.iter().any(|&c| c < 0x20 || c == 0x7F)
}

pub fn parse_ipv4_bytes(s: &[u8]) -> Option<[u8; 4]> {
    let mut parts = [0u8; 4];
    let mut n = 0usize;
    let mut cur = 0u16;
    let mut digits = 0usize;
    for &b in s {
        if b == b'.' {
            if digits == 0 || cur > 255 || n >= 3 {
                return None;
            }
            parts[n] = cur as u8;
            n += 1;
            cur = 0;
            digits = 0;
        } else if b.is_ascii_digit() {
            cur = cur * 10 + (b - b'0') as u16;
            digits += 1;
            if digits > 3 || cur > 255 {
                return None;
            }
        } else {
            return None;
        }
    }
    if n != 3 || digits == 0 || cur > 255 {
        return None;
    }
    parts[3] = cur as u8;
    Some(parts)
}

pub fn parse_port_bytes(s: &[u8]) -> Option<u16> {
    if s.is_empty() || s.len() > 5 {
        return None;
    }
    let mut v = 0u32;
    for &b in s {
        if !b.is_ascii_digit() {
            return None;
        }
        v = v * 10 + (b - b'0') as u32;
        if v > 65535 {
            return None;
        }
    }
    if v == 0 {
        None
    } else {
        Some(v as u16)
    }
}

pub fn decode_hex32(s: &[u8], out: &mut [u8; 32]) -> bool {
    if s.len() != 64 {
        return false;
    }
    let hex_nibble = |c: u8| -> Option<u8> {
        match c {
            b'0'..=b'9' => Some(c - b'0'),
            b'a'..=b'f' => Some(c - b'a' + 10),
            b'A'..=b'F' => Some(c - b'A' + 10),
            _ => None,
        }
    };
    for i in 0..32 {
        let Some(hi) = hex_nibble(s[i * 2]) else { return false };
        let Some(lo) = hex_nibble(s[i * 2 + 1]) else { return false };
        out[i] = (hi << 4) | lo;
    }
    true
}

fn parse_bool(v: &[u8]) -> Option<bool> {
    if v.eq_ignore_ascii_case(b"on") || v.eq_ignore_ascii_case(b"true") || v == b"1" {
        Some(true)
    } else if v.eq_ignore_ascii_case(b"off") || v.eq_ignore_ascii_case(b"false") || v == b"0" {
        Some(false)
    } else {
        None
    }
}

/// Apply one key/value pair into `cfg`.
pub fn set_field(cfg: &mut VpnConfig, key: &[u8], val: &[u8]) -> Result<(), VpnErr> {
    let k = trim_ascii(key);
    let v = trim_ascii(val);
    if has_crlf_or_ctl(v) {
        return Err(VpnErr::UnsafeChars);
    }
    if k.eq_ignore_ascii_case(b"proto") {
        cfg.proto = VpnProtoKind::from_bytes(v).ok_or(VpnErr::BadField)?;
    } else if k.eq_ignore_ascii_case(b"endpoint") {
        let pos = v.iter().position(|&c| c == b':').ok_or(VpnErr::BadIp)?;
        cfg.endpoint_ip = parse_ipv4_bytes(&v[..pos]).ok_or(VpnErr::BadIp)?;
        cfg.endpoint_port = parse_port_bytes(&v[pos + 1..]).ok_or(VpnErr::BadField)?;
    } else if k.eq_ignore_ascii_case(b"tun_ip") {
        cfg.tun_ip = parse_ipv4_bytes(v).ok_or(VpnErr::BadIp)?;
    } else if k.eq_ignore_ascii_case(b"dns_ip") {
        cfg.dns_ip = parse_ipv4_bytes(v).ok_or(VpnErr::BadIp)?;
    } else if k.eq_ignore_ascii_case(b"peer_pub") {
        if !decode_hex32(v, &mut cfg.peer_pub) {
            return Err(VpnErr::BadHex);
        }
        cfg.have_peer_pub = true;
    } else if k.eq_ignore_ascii_case(b"secret") || k.eq_ignore_ascii_case(b"psk") {
        if !decode_hex32(v, &mut cfg.secret) {
            return Err(VpnErr::BadHex);
        }
        cfg.have_secret = true;
    } else if k.eq_ignore_ascii_case(b"host") || k.eq_ignore_ascii_case(b"sni") {
        if v.len() > cfg.host.len() {
            return Err(VpnErr::TooLong);
        }
        cfg.host[..v.len()].copy_from_slice(v);
        cfg.host_len = v.len() as u8;
    } else if k.eq_ignore_ascii_case(b"user") {
        if v.len() > cfg.user.len() {
            return Err(VpnErr::TooLong);
        }
        cfg.user[..v.len()].copy_from_slice(v);
        cfg.user_len = v.len() as u8;
    } else if k.eq_ignore_ascii_case(b"killswitch") {
        cfg.killswitch = parse_bool(v).ok_or(VpnErr::BadField)?;
    } else if k.eq_ignore_ascii_case(b"allow_lan") {
        cfg.allow_lan = parse_bool(v).ok_or(VpnErr::BadField)?;
    } else {
        return Err(VpnErr::BadField);
    }
    Ok(())
}

/// Parse a multiline `key = value` plugin config profile (`#` comments allowed).
pub fn parse_config(text: &[u8]) -> Result<VpnConfig, VpnErr> {
    if text.len() > 4096 {
        return Err(VpnErr::TooLong);
    }
    let mut cfg = VpnConfig::empty();
    for raw in text.split(|&c| c == b'\n') {
        let line = trim_ascii(raw.strip_suffix(b"\r").unwrap_or(raw));
        if line.is_empty() || line[0] == b'#' || line[0] == b'[' {
            continue;
        }
        let eq = line.iter().position(|&c| c == b'=').ok_or(VpnErr::Malformed)?;
        set_field(&mut cfg, &line[..eq], &line[eq + 1..])?;
    }
    Ok(cfg)
}

/// Sliding 64-packet anti-replay window safe against `counter == u64::MAX` wrap and shifts >= 64.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct ReplayWindow {
    pub last: u64,
    pub bitmap: u64,
    pub seen_any: bool,
}

impl ReplayWindow {
    pub const fn new() -> Self {
        Self { last: 0, bitmap: 0, seen_any: false }
    }

    pub fn check_and_accept(&mut self, seq: u64) -> bool {
        if !self.seen_any {
            self.last = seq;
            self.bitmap = 1;
            self.seen_any = true;
            return true;
        }
        if seq > self.last {
            let diff = seq - self.last;
            self.bitmap = if diff >= 64 { 1 } else { (self.bitmap << diff) | 1 };
            self.last = seq;
            true
        } else {
            let diff = self.last - seq;
            if diff >= 64 {
                return false;
            }
            let mask = 1u64 << diff;
            if (self.bitmap & mask) != 0 {
                return false;
            }
            self.bitmap |= mask;
            true
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct WireHeader {
    pub msg_type: u8,
    pub key_id: u16,
    pub counter: u64,
}

/// Encode the 12-byte encrypted tunnel wire header (`[magic, type, key_id LE, counter LE]`).
pub fn encode_wire_header(hdr: WireHeader, out: &mut [u8; WIRE_HDR_LEN]) {
    out[0] = WIRE_MAGIC;
    out[1] = hdr.msg_type;
    out[2..4].copy_from_slice(&hdr.key_id.to_le_bytes());
    out[4..12].copy_from_slice(&hdr.counter.to_le_bytes());
}

/// Decode and validate a wire tunnel packet header + ciphertext slice (requiring `>= WIRE_TAG_LEN` tag).
pub fn decode_wire_frame(pkt: &[u8]) -> Result<(WireHeader, &[u8]), VpnErr> {
    if pkt.len() < WIRE_HDR_LEN + WIRE_TAG_LEN {
        return Err(VpnErr::Malformed);
    }
    if pkt[0] != WIRE_MAGIC {
        return Err(VpnErr::Malformed);
    }
    let msg_type = pkt[1];
    if !(MSG_INIT..=MSG_DATA).contains(&msg_type) {
        return Err(VpnErr::Malformed);
    }
    let key_id = u16::from_le_bytes([pkt[2], pkt[3]]);
    let counter = u64::from_le_bytes([
        pkt[4], pkt[5], pkt[6], pkt[7], pkt[8], pkt[9], pkt[10], pkt[11],
    ]);
    Ok((WireHeader { msg_type, key_id, counter }, &pkt[WIRE_HDR_LEN..]))
}

pub fn build_socks5_greeting(allow_userpass: bool, out: &mut [u8; 4]) -> usize {
    out[0] = 0x05;
    if allow_userpass {
        out[1] = 2;
        out[2] = 0x00;
        out[3] = 0x02;
        4
    } else {
        out[1] = 1;
        out[2] = 0x00;
        3
    }
}

pub fn parse_socks5_method(resp: &[u8]) -> Result<u8, VpnErr> {
    if resp.len() < 2 {
        return Err(VpnErr::Malformed);
    }
    if resp[0] != 0x05 || resp[1] == 0xFF {
        return Err(VpnErr::AuthRefused);
    }
    Ok(resp[1])
}

pub fn build_socks5_connect_ipv4(ip: [u8; 4], port: u16, out: &mut [u8; 10]) -> usize {
    out[0] = 0x05;
    out[1] = 0x01; // CONNECT
    out[2] = 0x00;
    out[3] = 0x01; // IPv4
    out[4..8].copy_from_slice(&ip);
    out[8..10].copy_from_slice(&port.to_be_bytes());
    10
}

pub fn parse_socks5_reply(resp: &[u8]) -> Result<usize, VpnErr> {
    if resp.len() < 7 {
        return Err(VpnErr::Malformed);
    }
    if resp[0] != 0x05 || resp[1] != 0x00 {
        return Err(VpnErr::ConnectFailed);
    }
    let need = match resp[3] {
        0x01 => 10,
        0x03 => 7 + resp[4] as usize,
        0x04 => 22,
        _ => return Err(VpnErr::Malformed),
    };
    if resp.len() < need {
        return Err(VpnErr::Malformed);
    }
    Ok(need)
}

pub fn build_http_connect(ip: [u8; 4], port: u16, host_hdr: &[u8], out: &mut [u8]) -> Option<usize> {
    if has_crlf_or_ctl(host_hdr) || port == 0 {
        return None;
    }
    let mut n = 0usize;
    fn push(out: &mut [u8], n: &mut usize, s: &[u8]) -> bool {
        if *n + s.len() > out.len() {
            return false;
        }
        out[*n..*n + s.len()].copy_from_slice(s);
        *n += s.len();
        true
    }
    fn push_num(out: &mut [u8], n: &mut usize, mut v: u16) -> bool {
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
        push(out, n, &d[5 - k..])
    }
    let ok = push(out, &mut n, b"CONNECT ")
        && push_num(out, &mut n, ip[0] as u16)
        && push(out, &mut n, b".")
        && push_num(out, &mut n, ip[1] as u16)
        && push(out, &mut n, b".")
        && push_num(out, &mut n, ip[2] as u16)
        && push(out, &mut n, b".")
        && push_num(out, &mut n, ip[3] as u16)
        && push(out, &mut n, b":")
        && push_num(out, &mut n, port)
        && push(out, &mut n, b" HTTP/1.1\r\nHost: ")
        && if host_hdr.is_empty() {
            push_num(out, &mut n, ip[0] as u16)
                && push(out, &mut n, b".")
                && push_num(out, &mut n, ip[1] as u16)
                && push(out, &mut n, b".")
                && push_num(out, &mut n, ip[2] as u16)
                && push(out, &mut n, b".")
                && push_num(out, &mut n, ip[3] as u16)
        } else {
            push(out, &mut n, host_hdr)
        }
        && push(out, &mut n, b"\r\nProxy-Connection: keep-alive\r\n\r\n");
    if ok { Some(n) } else { None }
}

/// Parse an HTTP CONNECT response. `Ok(None)` means headers are incomplete; `Ok(Some(end))` returns the byte offset past `\r\n\r\n`.
pub fn parse_http_connect_reply(resp: &[u8]) -> Result<Option<usize>, VpnErr> {
    if resp.len() > 4096 {
        return Err(VpnErr::TooLong);
    }
    let Some(hdr_end) = resp.windows(4).position(|w| w == b"\r\n\r\n").map(|p| p + 4) else {
        return Ok(None);
    };
    let Some(eol) = resp[..hdr_end].windows(2).position(|w| w == b"\r\n") else {
        return Err(VpnErr::Malformed);
    };
    let status = &resp[..eol];
    if !status.starts_with(b"HTTP/1.") {
        return Err(VpnErr::Malformed);
    }
    let Some(sp) = status.iter().position(|&c| c == b' ') else {
        return Err(VpnErr::Malformed);
    };
    let code_bytes = status[sp + 1..].get(..3).ok_or(VpnErr::Malformed)?;
    if code_bytes != b"200" {
        return Err(VpnErr::ConnectFailed);
    }
    Ok(Some(hdr_end))
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[repr(u8)]
pub enum MaskPersona {
    Off = 0,
    Windows11 = 1,
    MacOs = 2,
    IpadOs = 3,
    Linux = 4,
    Random = 5,
}

impl MaskPersona {
    pub const fn from_u8(v: u8) -> Self {
        match v {
            1 => MaskPersona::Windows11,
            2 => MaskPersona::MacOs,
            3 => MaskPersona::IpadOs,
            4 => MaskPersona::Linux,
            5 => MaskPersona::Random,
            _ => MaskPersona::Off,
        }
    }

    pub const fn name(self) -> &'static str {
        match self {
            MaskPersona::Off => "off",
            MaskPersona::Windows11 => "windows",
            MaskPersona::MacOs => "macos",
            MaskPersona::IpadOs => "ipad",
            MaskPersona::Linux => "linux",
            MaskPersona::Random => "random",
        }
    }

    pub fn from_bytes(s: &[u8]) -> Option<Self> {
        if s.eq_ignore_ascii_case(b"off") {
            Some(MaskPersona::Off)
        } else if s.eq_ignore_ascii_case(b"windows") || s.eq_ignore_ascii_case(b"win") {
            Some(MaskPersona::Windows11)
        } else if s.eq_ignore_ascii_case(b"macos") || s.eq_ignore_ascii_case(b"mac") {
            Some(MaskPersona::MacOs)
        } else if s.eq_ignore_ascii_case(b"ipad") || s.eq_ignore_ascii_case(b"ipados") {
            Some(MaskPersona::IpadOs)
        } else if s.eq_ignore_ascii_case(b"linux") {
            Some(MaskPersona::Linux)
        } else if s.eq_ignore_ascii_case(b"random") {
            Some(MaskPersona::Random)
        } else {
            None
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct MaskTcpParams {
    pub ttl: u8,
    pub df: bool,
    pub zero_ipid: bool,
    pub mss: u16,
    pub sport_min: u16,
    pub sport_max: u16,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct HttpIdentity {
    pub user_agent: &'static [u8],
    pub ch_ua: Option<&'static [u8]>,
    pub ch_platform: Option<&'static [u8]>,
    pub accept_lang: &'static [u8],
}

pub const fn resolve_persona(persona: MaskPersona, jitter: u32) -> MaskPersona {
    match persona {
        MaskPersona::Random => match jitter & 3 {
            0 => MaskPersona::Windows11,
            1 => MaskPersona::MacOs,
            2 => MaskPersona::IpadOs,
            _ => MaskPersona::Linux,
        },
        other => other,
    }
}

pub const fn tcp_params(persona: MaskPersona, jitter: u32, vpn_encap: bool) -> MaskTcpParams {
    let eff = resolve_persona(persona, jitter);
    let mss = if vpn_encap { 1360 } else { 1460 };
    match eff {
        MaskPersona::Off => MaskTcpParams { ttl: 64, df: false, zero_ipid: true, mss, sport_min: 41000, sport_max: 60999 },
        MaskPersona::Windows11 => MaskTcpParams { ttl: 128, df: true, zero_ipid: false, mss, sport_min: 49152, sport_max: 65534 },
        MaskPersona::MacOs | MaskPersona::IpadOs => {
            MaskTcpParams { ttl: 64, df: true, zero_ipid: true, mss, sport_min: 49152, sport_max: 65534 }
        }
        MaskPersona::Linux | MaskPersona::Random => {
            MaskTcpParams { ttl: 64, df: true, zero_ipid: false, mss, sport_min: 32768, sport_max: 60999 }
        }
    }
}

pub const fn http_identity(persona: MaskPersona, jitter: u32) -> HttpIdentity {
    let eff = resolve_persona(persona, jitter);
    let v = ((jitter >> 2) % 3) as usize;
    let lang = match (jitter >> 4) % 3 {
        0 => b"en-US,en;q=0.9".as_slice(),
        1 => b"en-GB,en;q=0.9".as_slice(),
        _ => b"en-US,en;q=0.8".as_slice(),
    };
    match eff {
        MaskPersona::Off => HttpIdentity {
            user_agent: b"Dira/2.0 (AfriSovera)",
            ch_ua: None,
            ch_platform: None,
            accept_lang: b"",
        },
        MaskPersona::Windows11 => {
            const WIN_UAS: [&[u8]; 3] = [
                b"Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36",
                b"Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/132.0.0.0 Safari/537.36",
                b"Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36 Edg/131.0.0.0",
            ];
            HttpIdentity {
                user_agent: WIN_UAS[v],
                ch_ua: Some(b"\"Chromium\";v=\"131\", \"Not_A Brand\";v=\"24\""),
                ch_platform: Some(b"\"Windows\""),
                accept_lang: lang,
            }
        }
        MaskPersona::MacOs => {
            const MAC_UAS: [&[u8]; 3] = [
                b"Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/18.2 Safari/605.1.15",
                b"Mozilla/5.0 (Macintosh; Intel Mac OS X 14_7_1) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/18.1 Safari/605.1.15",
                b"Mozilla/5.0 (Macintosh; Intel Mac OS X 15_2_0) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/18.2 Safari/605.1.15",
            ];
            HttpIdentity {
                user_agent: MAC_UAS[v],
                ch_ua: None,
                ch_platform: None,
                accept_lang: lang,
            }
        }
        MaskPersona::IpadOs => {
            const IPAD_UAS: [&[u8]; 3] = [
                b"Mozilla/5.0 (iPad; CPU OS 18_2 like Mac OS X) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/18.2 Mobile/15E148 Safari/604.1",
                b"Mozilla/5.0 (iPad; CPU OS 18_1 like Mac OS X) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/18.1 Mobile/15E148 Safari/604.1",
                b"Mozilla/5.0 (iPad; CPU OS 17_7 like Mac OS X) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/17.7 Mobile/15E148 Safari/604.1",
            ];
            HttpIdentity {
                user_agent: IPAD_UAS[v],
                ch_ua: None,
                ch_platform: None,
                accept_lang: lang,
            }
        }
        MaskPersona::Linux | MaskPersona::Random => {
            const LIN_UAS: [&[u8]; 3] = [
                b"Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36",
                b"Mozilla/5.0 (X11; Linux x86_64; rv:133.0) Gecko/20100101 Firefox/133.0",
                b"Mozilla/5.0 (X11; Ubuntu; Linux x86_64; rv:132.0) Gecko/20100101 Firefox/132.0",
            ];
            HttpIdentity {
                user_agent: LIN_UAS[v],
                ch_ua: None,
                ch_platform: Some(b"\"Linux\""),
                accept_lang: lang,
            }
        }
    }
}
