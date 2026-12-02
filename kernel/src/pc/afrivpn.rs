//! AfriVPN (pluggable Noise-UDP, SOCKS5, HTTP CONNECT + kill-switch) & AfriMask privacy shield (W17-E).
//!
//! Uses only frozen `vpn_proto` framing/policies and `crate::mesh` AEAD wrappers (`ADR 0007` compliant),
//! keeps static BSS small by boxing `VpnNoiseTunnel` only while a Noise tunnel is up, commits anti-replay
//! state only after AEAD authentication succeeds, and wipes key material via `drbg::wipe` on teardown.

use alloc::boxed::Box;
use alloc::vec::Vec;
use core::ptr::{addr_of, addr_of_mut};

use crate::vpn_proto::{
    self, MaskPersona, MaskTcpParams, ReplayWindow, VpnConfig, VpnProtoKind, WireHeader,
    MSG_DATA, MSG_INIT, MSG_RESP, WIRE_HDR_LEN,
};

struct VpnState {
    cfg: VpnConfig,
    tun_up: bool,
    hs_active: bool,
    noise: Option<Box<crate::mesh::VpnNoiseTunnel>>,
    replay: ReplayWindow,
    tx_counter: u64,
    key_id: u16,
    local_port: u16,
    tx_pkts: u64,
    rx_pkts: u64,
    blocked_leaks: u64,
    persona: MaskPersona,
    jitter: u32,
    ipid: u16,
    factory_mac: Option<[u8; 6]>,
    custom_mac: bool,
}

impl VpnState {
    const fn new() -> Self {
        Self {
            cfg: VpnConfig::empty(),
            tun_up: false,
            hs_active: false,
            noise: None,
            replay: ReplayWindow::new(),
            tx_counter: 0,
            key_id: 1,
            local_port: 51820,
            tx_pkts: 0,
            rx_pkts: 0,
            blocked_leaks: 0,
            persona: MaskPersona::Off,
            jitter: 0,
            ipid: 0x1024,
            factory_mac: None,
            custom_mac: false,
        }
    }
}

static mut STATE: VpnState = VpnState::new();

#[inline]
fn st_ref() -> &'static VpnState {
    // SAFETY: single-core PC kernel context.
    unsafe { &*addr_of!(STATE) }
}

#[inline]
unsafe fn st_mut() -> &'static mut VpnState {
    &mut *addr_of_mut!(STATE)
}

pub fn is_up() -> bool {
    st_ref().tun_up
}

pub fn killswitch_on() -> bool {
    st_ref().cfg.killswitch
}

pub fn noise_active() -> bool {
    let s = st_ref();
    s.tun_up && s.cfg.proto == VpnProtoKind::NoiseUdp && s.noise.is_some()
}

pub fn endpoint() -> ([u8; 4], u16) {
    let s = st_ref();
    (s.cfg.endpoint_ip, s.cfg.endpoint_port)
}

pub fn is_endpoint_ip(ip: [u8; 4]) -> bool {
    let ep = st_ref().cfg.endpoint_ip;
    ep != [0; 4] && ip == ep
}

pub fn local_udp_port() -> u16 {
    st_ref().local_port
}

pub fn tun_dns_ip() -> [u8; 4] {
    let dns = st_ref().cfg.dns_ip;
    if dns != [0; 4] { dns } else { [1, 1, 1, 1] }
}

pub fn tun_ip_or(fallback: [u8; 4]) -> [u8; 4] {
    let s = st_ref();
    if s.tun_up && s.cfg.proto == VpnProtoKind::NoiseUdp && s.cfg.tun_ip != [0; 4] {
        s.cfg.tun_ip
    } else {
        fallback
    }
}

pub fn noise_should_encap(dst_ip: [u8; 4]) -> bool {
    let s = st_ref();
    if !s.tun_up || s.cfg.proto != VpnProtoKind::NoiseUdp || s.noise.is_none() {
        return false;
    }
    if dst_ip[0] == 127 || dst_ip == [0; 4] || dst_ip == [255, 255, 255, 255] {
        return false;
    }
    if s.cfg.endpoint_ip != [0; 4] && dst_ip == s.cfg.endpoint_ip {
        return false;
    }
    !(s.cfg.allow_lan && is_on_link_lan(dst_ip))
}

pub fn stream_proxy_target() -> Option<(VpnProtoKind, [u8; 4], u16, [u8; 64], u8)> {
    let s = st_ref();
    if !s.tun_up {
        return None;
    }
    match s.cfg.proto {
        VpnProtoKind::Socks5 | VpnProtoKind::HttpConnect => {
            if s.cfg.endpoint_ip == [0; 4] || s.cfg.endpoint_port == 0 {
                return None;
            }
            Some((s.cfg.proto, s.cfg.endpoint_ip, s.cfg.endpoint_port, s.cfg.host, s.cfg.host_len))
        }
        VpnProtoKind::NoiseUdp | VpnProtoKind::None => None,
    }
}

pub fn stream_should_proxy(dst_ip: [u8; 4]) -> bool {
    let s = st_ref();
    if !s.tun_up || !matches!(s.cfg.proto, VpnProtoKind::Socks5 | VpnProtoKind::HttpConnect) {
        return false;
    }
    if dst_ip[0] == 127 || dst_ip == [0; 4] {
        return false;
    }
    if s.cfg.endpoint_ip != [0; 4] && dst_ip == s.cfg.endpoint_ip {
        return false;
    }
    !(s.cfg.allow_lan && is_on_link_lan(dst_ip))
}

fn is_on_link_lan(dst_ip: [u8; 4]) -> bool {
    if dst_ip == crate::virtio::dhcp_dns() || dst_ip == crate::virtio::dhcp_gw() {
        return false;
    }
    let wan_ip = crate::virtio::dhcp_ip();
    let wan_mask = crate::virtio::dhcp_mask();
    if wan_ip != [0; 4] && wan_mask != [0; 4] && (0..4).all(|i| (dst_ip[i] & wan_mask[i]) == (wan_ip[i] & wan_mask[i])) {
        return true;
    }
    crate::nic::count() > 1 && dst_ip[0] == 192 && dst_ip[1] == 168 && matches!(dst_ip[2], 50 | 60 | 70)
}

/// Hard leak kill-switch check enforced at every outbound netstack entry point.
pub fn killswitch_blocks_egress(dst_ip: [u8; 4], via_vpn_tunnel: bool, is_vpn_outer: bool) -> bool {
    // SAFETY: single-core PC kernel context.
    unsafe {
        let s = st_mut();
        if !s.cfg.killswitch {
            return false;
        }
        if dst_ip[0] == 127 || dst_ip == [0; 4] || dst_ip == [255, 255, 255, 255] {
            return false;
        }
        if is_vpn_outer && s.cfg.endpoint_ip != [0; 4] && dst_ip == s.cfg.endpoint_ip && (s.tun_up || s.hs_active) {
            return false;
        }
        if via_vpn_tunnel && s.tun_up {
            return false;
        }
        if s.cfg.allow_lan && is_on_link_lan(dst_ip) {
            return false;
        }
        s.blocked_leaks = s.blocked_leaks.saturating_add(1);
        true
    }
}

pub fn note_leak_blocked() {
    // SAFETY: single-core PC kernel context.
    unsafe {
        let s = st_mut();
        s.blocked_leaks = s.blocked_leaks.saturating_add(1);
    }
}

pub fn is_vpn_udp_reply(src_ip: [u8; 4], sport: u16, dport: u16) -> bool {
    let s = st_ref();
    (s.tun_up || s.hs_active)
        && s.cfg.proto == VpnProtoKind::NoiseUdp
        && s.cfg.endpoint_ip != [0; 4]
        && src_ip == s.cfg.endpoint_ip
        && sport == s.cfg.endpoint_port
        && dport == s.local_port
}

/// Encrypt an inner IPv4 packet (`20..`) into `[WireHeader(MSG_DATA) | Noise_AEAD_ciphertext]`.
pub fn encap_ip_packet(inner_ip: &[u8]) -> Option<Vec<u8>> {
    if inner_ip.len() < 20 || (inner_ip[0] >> 4) != 4 {
        return None;
    }
    // SAFETY: single-core PC kernel context.
    unsafe {
        let s = st_mut();
        let tun = s.noise.as_ref()?;
        let counter = s.tx_counter;
        let mut hdr = [0u8; WIRE_HDR_LEN];
        vpn_proto::encode_wire_header(
            WireHeader { msg_type: MSG_DATA, key_id: s.key_id, counter },
            &mut hdr,
        );
        let ct = tun.seal(counter, &hdr, inner_ip)?;
        s.tx_counter = s.tx_counter.checked_add(1)?;
        s.tx_pkts = s.tx_pkts.saturating_add(1);
        let mut out = Vec::with_capacity(WIRE_HDR_LEN + ct.len());
        out.extend_from_slice(&hdr);
        out.extend_from_slice(&ct);
        Some(out)
    }
}

/// Authenticate, decrypt, and validate an inbound encrypted UDP tunnel packet BEFORE committing `ReplayWindow`.
pub fn decap_udp_packet(udp_payload: &[u8]) -> Option<Vec<u8>> {
    let (hdr, ct) = vpn_proto::decode_wire_frame(udp_payload).ok()?;
    if hdr.msg_type != MSG_DATA {
        return None;
    }
    // SAFETY: single-core PC kernel context.
    unsafe {
        let s = st_mut();
        if !s.tun_up || s.cfg.proto != VpnProtoKind::NoiseUdp || hdr.key_id != s.key_id {
            return None;
        }
        let tun = s.noise.as_ref()?;
        let pt = tun.open(hdr.counter, &udp_payload[..WIRE_HDR_LEN], ct)?;
        if pt.len() < 20 || (pt[0] >> 4) != 4 {
            return None;
        }
        let ip_len = u16::from_be_bytes([pt[2], pt[3]]) as usize;
        let ihl = ((pt[0] & 0x0F) as usize) * 4;
        if ihl < 20 || ip_len < ihl || ip_len > pt.len() {
            return None;
        }
        if pt[12] == 127 || pt[16] == 127 {
            return None;
        }
        // AEAD authenticated + IPv4 validated: update anti-replay window only now.
        if !s.replay.check_and_accept(hdr.counter) {
            return None;
        }
        s.rx_pkts = s.rx_pkts.saturating_add(1);
        Some(pt)
    }
}

/// Mask persona + session jitter exported to Dira via Start block `b[37..42]`.
pub fn mask_state() -> (u8, u32) {
    let s = st_ref();
    (s.persona as u8, s.jitter)
}

pub fn tcp_params() -> MaskTcpParams {
    let s = st_ref();
    vpn_proto::tcp_params(s.persona, s.jitter, noise_active())
}

pub fn next_ipid_be() -> [u8; 2] {
    let params = tcp_params();
    if params.zero_ipid {
        return [0, 0];
    }
    // SAFETY: single-core PC kernel context.
    unsafe {
        let s = st_mut();
        s.ipid = s.ipid.wrapping_add(1);
        if s.ipid == 0 {
            s.ipid = 1;
        }
        s.ipid.to_be_bytes()
    }
}

pub fn next_ephemeral_port(hint: u32) -> u16 {
    let p = tcp_params();
    let span = (p.sport_max.saturating_sub(p.sport_min) as u32).saturating_add(1);
    p.sport_min + (hint % span) as u16
}

pub fn factory_or_current_mac() -> [u8; 6] {
    if let Some(m) = st_ref().factory_mac {
        m
    } else {
        crate::virtio::net_mac()
    }
}

/// Volatile-zeroize VPN secret key and drop active encrypted session cleanly.
pub fn wipe_secrets() {
    // SAFETY: single-core PC kernel context.
    unsafe {
        let s = st_mut();
        s.tun_up = false;
        s.hs_active = false;
        s.noise = None;
        s.replay = ReplayWindow::new();
        s.tx_counter = 0;
        crate::drbg::wipe(&mut s.cfg.secret);
        s.cfg.have_secret = false;
    }
}

pub fn down() {
    wipe_secrets();
    crate::kprintln!("[afrivpn] down (secrets zeroized)");
}

pub fn ui_toggle() -> bool {
    if is_up() {
        down();
        return false;
    }
    if st_ref().cfg.is_ready() {
        return bring_up();
    }
    crate::kprintln!("[afrivpn] cannot enable: load a profile first (`vpn load <file>` or `vpn set ...`)");
    false
}

fn bring_up() -> bool {
    // SAFETY: single-core PC kernel context.
    unsafe {
        let s = st_mut();
        if s.tun_up {
            return true;
        }
        if !s.cfg.is_ready() {
            crate::kprintln!("[afrivpn] up refused: incomplete profile");
            return false;
        }
        match s.cfg.proto {
            VpnProtoKind::NoiseUdp => {
                if !s.cfg.have_secret || !s.cfg.have_peer_pub {
                    crate::kprintln!("[afrivpn] up refused: noise-udp requires secret and peer_pub");
                    return false;
                }
                let mut r = [0u8; 4];
                if crate::rng::fill_secret(&mut r).is_err() {
                    crate::kprintln!("[afrivpn] up refused: RNG NoStrongSource");
                    return false;
                }
                let rnd = u32::from_le_bytes(r);
                crate::drbg::wipe(&mut r);
                s.local_port = 49152 + (rnd % 16380) as u16;
                s.key_id = ((rnd >> 16) as u16).max(1);

                let mut msg1 = Vec::new();
                let Some(hs) = crate::mesh::vpn_kk_init_start(&s.cfg.secret, &s.cfg.peer_pub, b"AFRIVPN1", &mut msg1) else {
                    crate::kprintln!("[afrivpn] up failed: noise handshake init");
                    return false;
                };
                let mut init_pkt = Vec::with_capacity(WIRE_HDR_LEN + msg1.len());
                let mut hdr = [0u8; WIRE_HDR_LEN];
                vpn_proto::encode_wire_header(
                    WireHeader { msg_type: MSG_INIT, key_id: s.key_id, counter: 0 },
                    &mut hdr,
                );
                init_pkt.extend_from_slice(&hdr);
                init_pkt.extend_from_slice(&msg1);

                s.hs_active = true;
                let resp = crate::virtio::vpn_udp_handshake(
                    s.cfg.endpoint_ip,
                    s.cfg.endpoint_port,
                    s.local_port,
                    &init_pkt,
                );
                s.hs_active = false;
                let Some(resp_bytes) = resp else {
                    crate::kprintln!("[afrivpn] up failed: no handshake response from {}.{}.{}.{}:{}", s.cfg.endpoint_ip[0], s.cfg.endpoint_ip[1], s.cfg.endpoint_ip[2], s.cfg.endpoint_ip[3], s.cfg.endpoint_port);
                    return false;
                };
                let Ok((rhdr, msg2)) = vpn_proto::decode_wire_frame(&resp_bytes) else {
                    crate::kprintln!("[afrivpn] up failed: malformed handshake response");
                    return false;
                };
                if rhdr.msg_type != MSG_RESP || rhdr.key_id != s.key_id {
                    crate::kprintln!("[afrivpn] up failed: unexpected handshake type/key_id");
                    return false;
                }
                let Some(tun) = crate::mesh::vpn_kk_init_finish(hs, msg2) else {
                    crate::kprintln!("[afrivpn] up failed: noise handshake authentication failed");
                    return false;
                };
                s.noise = Some(Box::new(tun));
                s.replay = ReplayWindow::new();
                s.tx_counter = 0;
                s.tun_up = true;
                crate::kprintln!(
                    "[afrivpn] up proto=noise-udp ep={}.{}.{}.{}:{} tun={}.{}.{}.{} killswitch={}",
                    s.cfg.endpoint_ip[0], s.cfg.endpoint_ip[1], s.cfg.endpoint_ip[2], s.cfg.endpoint_ip[3], s.cfg.endpoint_port,
                    s.cfg.tun_ip[0], s.cfg.tun_ip[1], s.cfg.tun_ip[2], s.cfg.tun_ip[3],
                    s.cfg.killswitch
                );
                true
            }
            VpnProtoKind::Socks5 | VpnProtoKind::HttpConnect => {
                s.noise = None;
                s.replay = ReplayWindow::new();
                s.tx_counter = 0;
                s.tun_up = true;
                crate::kprintln!(
                    "[afrivpn] up proto={} ep={}.{}.{}.{}:{} dns={}.{}.{}.{} killswitch={}",
                    s.cfg.proto.name(),
                    s.cfg.endpoint_ip[0], s.cfg.endpoint_ip[1], s.cfg.endpoint_ip[2], s.cfg.endpoint_ip[3], s.cfg.endpoint_port,
                    tun_dns_ip()[0], tun_dns_ip()[1], tun_dns_ip()[2], tun_dns_ip()[3],
                    s.cfg.killswitch
                );
                true
            }
            VpnProtoKind::None => {
                crate::kprintln!("[afrivpn] up refused: proto=none");
                false
            }
        }
    }
}

fn selftest() {
    let mut pass = 0u32;
    let mut total = 0u32;
    let mut chk = |name: &str, ok: bool| {
        total += 1;
        if ok {
            pass += 1;
        } else {
            crate::kprintln!("  [afrivpn selftest] FAIL: {}", name);
        }
    };

    let c_sk = [0x11u8; 32];
    let s_sk = [0x22u8; 32];
    let e_c = [0x33u8; 32];
    let e_s = [0x44u8; 32];
    let c_pk = crate::mesh::vpn_x25519_pub(&c_sk);
    let s_pk = crate::mesh::vpn_x25519_pub(&s_sk);

    let mut m1 = Vec::new();
    let mut m2 = Vec::new();
    let hs = crate::mesh::vpn_kk_init_start_with_eph(&c_sk, &e_c, &s_pk, b"AFRIVPN1", &mut m1);
    let srv = crate::mesh::vpn_kk_resp_step(&s_sk, &c_pk, &e_s, b"AFRIVPN1", &m1, &mut m2);
    let cli = hs.and_then(|h| crate::mesh::vpn_kk_init_finish(h, &m2));
    chk("noise-kk-handshake", srv.is_some() && cli.is_some());

    if let (Some(cli), Some(srv)) = (cli, srv) {
        let mut aad = [0u8; WIRE_HDR_LEN];
        vpn_proto::encode_wire_header(WireHeader { msg_type: MSG_DATA, key_id: 9, counter: 1 }, &mut aad);
        let pt = b"inner-ipv4-probe";
        let ct_opt = cli.seal(1, &aad, pt);
        chk("noise-seal", ct_opt.is_some());
        if let Some(mut ct) = ct_opt {
            let opened = srv.open(1, &aad, &ct);
            chk("noise-open", opened.as_deref() == Some(pt.as_slice()));
            ct[0] ^= 0xFF;
            let mut rw = ReplayWindow::new();
            let mut rw_try = rw;
            let forged_accepted = rw_try.check_and_accept(1) && srv.open(1, &aad, &ct).is_some();
            if forged_accepted {
                rw = rw_try;
            }
            chk("forged-packet-no-replay-commit", !forged_accepted && !rw.seen_any);
        }
    }

    let mut rep = *b"afrisovera> vpn set secret 0123456789abcdef\nsecret=deadbeef01020304 psk=cafe\npeer_pub=112233\nafrisovera> vpn status\n";
    crate::report::mask_all(&mut rep);
    let no_sec = !rep.windows(8).any(|w| w == b"deadbeef")
        && !rep.windows(4).any(|w| w == b"cafe")
        && !rep.windows(6).any(|w| w == b"112233")
        && !rep.windows(16).any(|w| w == b"0123456789abcdef")
        && rep.windows(10).any(|w| w == b"vpn status");
    chk("report-mask-secrets", no_sec);

    crate::kprintln!("[afrivpn] selftest: {}/{} PASS", pass, total);
}

pub fn cmd(args: &str) {
    let args = args.trim();
    let (sub, rest) = match args.find(' ') {
        Some(i) => (args[..i].trim(), args[i + 1..].trim()),
        None => (args, ""),
    };
    match sub {
        "" | "status" => {
            let s = st_ref();
            crate::kprintln!(
                "[afrivpn] up={} proto={} ep={}.{}.{}.{}:{} tun={}.{}.{}.{} dns={}.{}.{}.{} killswitch={} allow_lan={} secret={} peer_pub={} tx={} rx={} blocked_leaks={}",
                s.tun_up,
                s.cfg.proto.name(),
                s.cfg.endpoint_ip[0], s.cfg.endpoint_ip[1], s.cfg.endpoint_ip[2], s.cfg.endpoint_ip[3], s.cfg.endpoint_port,
                s.cfg.tun_ip[0], s.cfg.tun_ip[1], s.cfg.tun_ip[2], s.cfg.tun_ip[3],
                s.cfg.dns_ip[0], s.cfg.dns_ip[1], s.cfg.dns_ip[2], s.cfg.dns_ip[3],
                s.cfg.killswitch,
                s.cfg.allow_lan,
                if s.cfg.have_secret { "set" } else { "unset" },
                if s.cfg.have_peer_pub { "set" } else { "unset" },
                s.tx_pkts,
                s.rx_pkts,
                s.blocked_leaks
            );
        }
        "load" => {
            if rest.is_empty() {
                crate::kprintln!("usage: vpn load <file>");
                return;
            }
            let Some(bytes) = crate::vfs::read_full(rest) else {
                crate::kprintln!("[afrivpn] could not read '{}'", rest);
                return;
            };
            let parsed = vpn_proto::parse_config(bytes);
            if let Ok(cfg) = parsed {
                if st_ref().tun_up {
                    down();
                } else {
                    // SAFETY: single-core PC kernel context.
                    unsafe { crate::drbg::wipe(&mut st_mut().cfg.secret); }
                }
                // SAFETY: single-core PC kernel context.
                unsafe { st_mut().cfg = cfg; }
                let s = st_ref();
                crate::kprintln!("[afrivpn] loaded '{}' (proto={} killswitch={})", rest, s.cfg.proto.name(), s.cfg.killswitch);
            } else {
                crate::kprintln!("[afrivpn] invalid config '{}': {:?}", rest, parsed.err());
            }
        }
        "set" => {
            let mut it = rest.split_whitespace();
            let (Some(k), Some(v)) = (it.next(), it.next()) else {
                crate::kprintln!("usage: vpn set <key> <value>");
                return;
            };
            if st_ref().tun_up {
                down();
            }
            // SAFETY: single-core PC kernel context.
            let res = unsafe { vpn_proto::set_field(&mut st_mut().cfg, k.as_bytes(), v.as_bytes()) };
            match res {
                Ok(()) => crate::kprintln!("[afrivpn] set {}=ok", k),
                Err(e) => crate::kprintln!("[afrivpn] set {} error: {:?}", k, e),
            }
        }
        "up" => {
            let _ = bring_up();
        }
        "down" => down(),
        "killswitch" => match rest {
            "on" | "1" | "true" => {
                unsafe { st_mut().cfg.killswitch = true; }
                crate::kprintln!("[afrivpn] killswitch=on");
            }
            "off" | "0" | "false" => {
                unsafe { st_mut().cfg.killswitch = false; }
                crate::kprintln!("[afrivpn] killswitch=off");
            }
            _ => crate::kprintln!("usage: vpn killswitch on|off"),
        },
        "selftest" => selftest(),
        _ => {
            crate::kprintln!("vpn: usage: vpn status | load <file> | set <k> <v> | up | down | killswitch on|off | selftest");
        }
    }
}

fn draw_jitter_or_fail() -> Option<u32> {
    let mut b = [0u8; 4];
    crate::rng::fill_secret(&mut b).ok()?;
    let v = u32::from_le_bytes(b);
    crate::drbg::wipe(&mut b);
    Some(v)
}

pub fn privacy_cmd(args: &str) {
    let args = args.trim();
    let (sub, rest) = match args.find(' ') {
        Some(i) => (args[..i].trim(), args[i + 1..].trim()),
        None => (args, ""),
    };
    match sub {
        "" | "status" => {
            let s = st_ref();
            let p = tcp_params();
            let mac = crate::virtio::net_mac();
            crate::kprintln!(
                "[privacy] mask={} resolved={} ttl={} df={} zero_ipid={} mss={} custom_mac={} mac={:02x}:{:02x}:{:02x}:{:02x}:{:02x}:{:02x}",
                s.persona.name(),
                vpn_proto::resolve_persona(s.persona, s.jitter).name(),
                p.ttl,
                p.df,
                p.zero_ipid,
                p.mss,
                s.custom_mac,
                mac[0], mac[1], mac[2], mac[3], mac[4], mac[5]
            );
        }
        "mask" => {
            let Some(p) = MaskPersona::from_bytes(rest.as_bytes()) else {
                crate::kprintln!("usage: privacy mask off|windows|macos|ipad|linux|random");
                return;
            };
            let jit = if p == MaskPersona::Off {
                0
            } else {
                let Some(j) = draw_jitter_or_fail() else {
                    crate::kprintln!("[privacy] mask refused: RNG NoStrongSource");
                    return;
                };
                j
            };
            // SAFETY: single-core PC kernel context.
            unsafe {
                let s = st_mut();
                s.persona = p;
                s.jitter = jit;
            }
            let tp = tcp_params();
            crate::kprintln!(
                "[privacy] mask={} ttl={} df={} zero_ipid={} mss={}",
                p.name(),
                tp.ttl,
                tp.df,
                tp.zero_ipid,
                tp.mss
            );
        }
        "rotate" => {
            let Some(j) = draw_jitter_or_fail() else {
                crate::kprintln!("[privacy] rotate refused: RNG NoStrongSource");
                return;
            };
            // SAFETY: single-core PC kernel context.
            unsafe {
                let s = st_mut();
                if s.persona == MaskPersona::Off {
                    s.persona = MaskPersona::Random;
                }
                s.jitter = j;
            }
            let s = st_ref();
            crate::kprintln!(
                "[privacy] rotated mask={} resolved={}",
                s.persona.name(),
                vpn_proto::resolve_persona(s.persona, s.jitter).name()
            );
        }
        "mac" => match rest {
            "random" => {
                let mut r = [0u8; 6];
                if crate::rng::fill_secret(&mut r).is_err() {
                    crate::kprintln!("[privacy] mac random refused: RNG NoStrongSource");
                    return;
                }
                r[0] = (r[0] & 0xFE) | 0x02;
                // SAFETY: single-core PC kernel context.
                unsafe {
                    let s = st_mut();
                    if s.factory_mac.is_none() {
                        s.factory_mac = Some(crate::virtio::net_mac());
                    }
                    s.custom_mac = true;
                }
                crate::nic::set_mac_on(0, r);
                crate::virtio::set_net_mac(r);
                crate::drbg::wipe(&mut r);
                let cur = crate::virtio::net_mac();
                crate::kprintln!(
                    "[privacy] mac randomized={:02x}:{:02x}:{:02x}:{:02x}:{:02x}:{:02x}",
                    cur[0], cur[1], cur[2], cur[3], cur[4], cur[5]
                );
            }
            "reset" => {
                // SAFETY: single-core PC kernel context.
                let fac = unsafe {
                    let s = st_mut();
                    s.custom_mac = false;
                    s.factory_mac
                };
                if let Some(m) = fac {
                    crate::nic::set_mac_on(0, m);
                    crate::virtio::set_net_mac(m);
                }
                let cur = crate::virtio::net_mac();
                crate::kprintln!(
                    "[privacy] mac reset={:02x}:{:02x}:{:02x}:{:02x}:{:02x}:{:02x}",
                    cur[0], cur[1], cur[2], cur[3], cur[4], cur[5]
                );
            }
            _ => crate::kprintln!("usage: privacy mac random|reset"),
        },
        "selftest" => {
            let p_off = vpn_proto::tcp_params(MaskPersona::Off, 0, false);
            let p_win = vpn_proto::tcp_params(MaskPersona::Windows11, 0, false);
            let p_mac = vpn_proto::tcp_params(MaskPersona::MacOs, 0, false);
            let p_vpn = vpn_proto::tcp_params(MaskPersona::Windows11, 0, true);
            let ok = p_off.ttl == 64 && !p_off.df && p_win.ttl == 128 && p_win.df
                && p_mac.ttl == 64 && p_mac.df && p_mac.zero_ipid && p_vpn.mss == 1360;
            crate::kprintln!("[privacy] selftest: {}", if ok { "PASS" } else { "FAIL" });
        }
        _ => crate::kprintln!("privacy: usage: privacy status | mask off|windows|macos|ipad|linux|random | rotate | mac random|reset | selftest"),
    }
}
