//! AfriLink Multi-WAN `< 2 s` Failover, Starlink LEO Satellite Profile, PPPoE, and
//! CDC-MBIM Uplink Coordinator (`SC-11a` Condition 4).
//!
//! Pure `#![no_std]` `#![forbid(unsafe_code)]` state machine operating over `[NicSlot; 8]`.
//! Zero heap allocation, zero SIMD, and immediate zeroing of temporary PPPoE credentials.

#![forbid(unsafe_code)]
#![allow(dead_code)]

use crate::mbim_proto;
use crate::pppoe_proto;

pub const MAX_WANS: usize = 8;
pub const DEFAULT_PROBE_INTERVAL_MS: u64 = 500;
pub const DEFAULT_FAILOVER_MISSES: u8 = 3; // 3 * 500 ms = 1500 ms (< 2 s)
pub const DEFAULT_FAILBACK_HOLD_MS: u64 = 2000;
pub const DEFAULT_FAILBACK_HITS: u8 = 3;
pub const STARLINK_HANDOVER_GRACE_MS: u64 = 18_000;
pub const STARLINK_DISH_IP: [u8; 4] = [192, 168, 100, 1];
pub const PROBE_PING_ID: u16 = 0xAF11;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum WanRole {
    Unused,
    Primary,
    Backup,
}

impl WanRole {
    pub const fn name(self) -> &'static str {
        match self {
            WanRole::Unused => "unused",
            WanRole::Primary => "primary",
            WanRole::Backup => "backup",
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum WanProfile {
    Ethernet,
    Starlink,
    CellularMbim,
    CellularUsbNet,
    Pppoe,
    WifiWan,
}

impl WanProfile {
    pub const fn name(self) -> &'static str {
        match self {
            WanProfile::Ethernet => "ethernet",
            WanProfile::Starlink => "starlink",
            WanProfile::CellularMbim => "cellular-mbim",
            WanProfile::CellularUsbNet => "cellular-usbnet",
            WanProfile::Pppoe => "pppoe",
            WanProfile::WifiWan => "wifi-wan",
        }
    }

    pub fn from_str(s: &str) -> Option<Self> {
        if s.eq_ignore_ascii_case("ethernet") || s.eq_ignore_ascii_case("eth") {
            Some(WanProfile::Ethernet)
        } else if s.eq_ignore_ascii_case("starlink") || s.eq_ignore_ascii_case("leo") {
            Some(WanProfile::Starlink)
        } else if s.eq_ignore_ascii_case("cellular-mbim") || s.eq_ignore_ascii_case("mbim") {
            Some(WanProfile::CellularMbim)
        } else if s.eq_ignore_ascii_case("cellular-usbnet") || s.eq_ignore_ascii_case("usbnet") {
            Some(WanProfile::CellularUsbNet)
        } else if s.eq_ignore_ascii_case("pppoe") || s.eq_ignore_ascii_case("fiber") {
            Some(WanProfile::Pppoe)
        } else if s.eq_ignore_ascii_case("wifi-wan") || s.eq_ignore_ascii_case("wifi") {
            Some(WanProfile::WifiWan)
        } else {
            None
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum WanState {
    Down,
    Connecting,
    Up,
    Degraded,
    Handover,
}

impl WanState {
    pub const fn name(self) -> &'static str {
        match self {
            WanState::Down => "down",
            WanState::Connecting => "connecting",
            WanState::Up => "up",
            WanState::Degraded => "degraded",
            WanState::Handover => "handover",
        }
    }

    pub const fn routable(self) -> bool {
        matches!(self, WanState::Up | WanState::Handover)
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum PppoePhase {
    Idle,
    PadiSent,
    PadrSent,
    LcpSent,
    AuthSent,
    IpcpSent,
    Established,
    Terminated,
}

impl PppoePhase {
    pub const fn name(self) -> &'static str {
        match self {
            PppoePhase::Idle => "idle",
            PppoePhase::PadiSent => "padi",
            PppoePhase::PadrSent => "padr",
            PppoePhase::LcpSent => "lcp",
            PppoePhase::AuthSent => "auth",
            PppoePhase::IpcpSent => "ipcp",
            PppoePhase::Established => "established",
            PppoePhase::Terminated => "terminated",
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum DhcpPhase {
    Idle,
    DiscoverSent,
    RequestSent,
    Bound,
    RenewSent,
}

#[derive(Clone, Copy)]
pub struct PppoeRuntime {
    pub phase: PppoePhase,
    pub session_id: u16,
    pub ac_mac: [u8; 6],
    pub ac_cookie: [u8; 64],
    pub ac_cookie_len: usize,
    pub host_uniq: [u8; 4],
    pub lcp_magic: u32,
    pub ppp_id: u8,
    pub auth_proto: u16,
    pub last_tx_ms: u64,
    pub mss_clamped_tx: u64,
    pub mss_clamped_rx: u64,
    pub creds_wiped: bool,
    pub pending_user: [u8; 64],
    pub pending_user_len: usize,
    pub pending_secret: [u8; 64],
    pub pending_secret_len: usize,
}

impl PppoeRuntime {
    pub const fn new() -> Self {
        Self {
            phase: PppoePhase::Idle,
            session_id: 0,
            ac_mac: [0; 6],
            ac_cookie: [0; 64],
            ac_cookie_len: 0,
            host_uniq: [0xAF, 0x11, 0x00, 0x01],
            lcp_magic: 0xAF11_2026,
            ppp_id: 1,
            auth_proto: 0,
            last_tx_ms: 0,
            mss_clamped_tx: 0,
            mss_clamped_rx: 0,
            creds_wiped: false,
            pending_user: [0; 64],
            pending_user_len: 0,
            pending_secret: [0; 64],
            pending_secret_len: 0,
        }
    }

    pub fn wipe_creds(&mut self) {
        pppoe_proto::wipe_bytes(&mut self.pending_user);
        pppoe_proto::wipe_bytes(&mut self.pending_secret);
        self.pending_user_len = 0;
        self.pending_secret_len = 0;
        self.creds_wiped = true;
    }

    pub fn set_ephemeral_creds(&mut self, user: &[u8], secret: &[u8]) {
        self.wipe_creds();
        let ulen = user.len().min(self.pending_user.len());
        let slen = secret.len().min(self.pending_secret.len());
        self.pending_user[..ulen].copy_from_slice(&user[..ulen]);
        self.pending_secret[..slen].copy_from_slice(&secret[..slen]);
        self.pending_user_len = ulen;
        self.pending_secret_len = slen;
        self.creds_wiped = false;
    }
}

#[derive(Clone, Copy)]
pub struct WanEntry {
    pub configured: bool,
    pub if_idx: usize,
    pub role: WanRole,
    pub profile: WanProfile,
    pub state: WanState,
    pub carrier_up: bool,
    pub mtu: u16,
    pub ip: [u8; 4],
    pub mask: [u8; 4],
    pub gw: [u8; 4],
    pub dns: [u8; 4],
    pub gw_mac: [u8; 6],
    pub gw_known: bool,
    pub cgnat_detected: bool,

    // DHCPv4 state (supports Starlink 5 s -> 300 s lease transitions)
    pub dhcp_enabled: bool,
    pub dhcp_phase: DhcpPhase,
    pub dhcp_lease_s: u32,
    pub dhcp_obtained_ms: u64,
    pub dhcp_t1_ms: u64,
    pub dhcp_last_tx_ms: u64,
    pub dhcp_xid: u32,
    pub dhcp_srv_ip: [u8; 4],
    pub dhcp_srv_mac: [u8; 6],
    pub dhcp_offered_ip: [u8; 4],
    pub dhcp_transitions: u32,

    // DHCPv6 IA_PD (/56 prefix delegation)
    pub dhcpv6_enabled: bool,
    pub dhcpv6_bound: bool,
    pub dhcpv6_tx_id: [u8; 3],
    pub dhcpv6_last_tx_ms: u64,
    pub dhcpv6_duid: [u8; 64],
    pub dhcpv6_duid_len: usize,
    pub ipv6_pd_prefix: [u8; 16],
    pub ipv6_pd_len: u8,
    pub ipv6_pd_valid_s: u32,
    pub ipv6_pd_dns: [u8; 16],

    // Starlink dish static route + 18 s LEO handover grace
    pub dish_route_active: bool,
    pub dish_mac: [u8; 6],
    pub dish_known: bool,
    pub dish_arp_last_tx_ms: u64,
    pub handover_grace_ms: u64,
    pub handover_started_ms: Option<u64>,
    pub handovers_survived: u32,

    // Health probing
    pub probe_enabled: bool,
    pub probe_target_explicit: bool,
    pub probe_target: [u8; 4],
    pub probe_interval_ms: u64,
    pub failover_misses: u8,
    pub last_probe_tx_ms: u64,
    pub last_probe_rx_ms: u64,
    pub consec_misses: u8,
    pub consec_hits: u8,
    pub probe_seq: u16,
    pub probes_tx: u64,
    pub probes_rx: u64,
    pub out_since_ms: Option<u64>,
    pub recover_since_ms: Option<u64>,

    // PPPoE & MBIM runtime
    pub pppoe: PppoeRuntime,
    pub mbim_open: bool,
    pub mbim_activated: bool,
    pub mbim_session_id: u32,
}

impl WanEntry {
    pub const fn empty(if_idx: usize) -> Self {
        Self {
            configured: false,
            if_idx,
            role: WanRole::Unused,
            profile: WanProfile::Ethernet,
            state: WanState::Down,
            carrier_up: true,
            mtu: 1500,
            ip: [0; 4],
            mask: [0; 4],
            gw: [0; 4],
            dns: [0; 4],
            gw_mac: [0; 6],
            gw_known: false,
            cgnat_detected: false,
            dhcp_enabled: false,
            dhcp_phase: DhcpPhase::Idle,
            dhcp_lease_s: 0,
            dhcp_obtained_ms: 0,
            dhcp_t1_ms: 0,
            dhcp_last_tx_ms: 0,
            dhcp_xid: 0x3903_F326 ^ ((if_idx as u32) + 1),
            dhcp_srv_ip: [0; 4],
            dhcp_srv_mac: [0; 6],
            dhcp_offered_ip: [0; 4],
            dhcp_transitions: 0,
            dhcpv6_enabled: false,
            dhcpv6_bound: false,
            dhcpv6_tx_id: [0xAF, 0x06, if_idx as u8],
            dhcpv6_last_tx_ms: 0,
            dhcpv6_duid: [0; 64],
            dhcpv6_duid_len: 0,
            ipv6_pd_prefix: [0; 16],
            ipv6_pd_len: 0,
            ipv6_pd_valid_s: 0,
            ipv6_pd_dns: [0; 16],
            dish_route_active: false,
            dish_mac: [0; 6],
            dish_known: false,
            dish_arp_last_tx_ms: 0,
            handover_grace_ms: STARLINK_HANDOVER_GRACE_MS,
            handover_started_ms: None,
            handovers_survived: 0,
            probe_enabled: false,
            probe_target_explicit: false,
            probe_target: [0; 4],
            probe_interval_ms: DEFAULT_PROBE_INTERVAL_MS,
            failover_misses: DEFAULT_FAILOVER_MISSES,
            last_probe_tx_ms: 0,
            last_probe_rx_ms: 0,
            consec_misses: 0,
            consec_hits: 0,
            probe_seq: 0,
            probes_tx: 0,
            probes_rx: 0,
            out_since_ms: None,
            recover_since_ms: None,
            pppoe: PppoeRuntime::new(),
            mbim_open: false,
            mbim_activated: false,
            mbim_session_id: 0,
        }
    }

    pub fn is_up(&self) -> bool {
        self.configured && self.carrier_up && self.state == WanState::Up && self.ip != [0; 4]
    }

    pub fn is_routable(&self) -> bool {
        self.configured && self.carrier_up && self.state.routable() && self.ip != [0; 4]
    }
}

/// Pure RFC 6598 CGNAT (`100.64.0.0/10`) check.
#[inline]
pub const fn is_cgnat(ip: [u8; 4]) -> bool {
    ip[0] == 100 && ip[1] >= 64 && ip[1] <= 127
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum RouteEvent {
    Failover { from_if: usize, to_if: usize, latency_ms: u64 },
    Failback { from_if: usize, to_if: usize, latency_ms: u64 },
    ActiveSet { if_idx: usize },
    LeaseUpdated { if_idx: usize, ip: [u8; 4], mask: [u8; 4], gw: [u8; 4], dns: [u8; 4], lease_s: u32, cgnat: bool },
    Dhcpv6PdUpdated { if_idx: usize, prefix_len: u8 },
    HandoverEnter { if_idx: usize },
    HandoverRecover { if_idx: usize },
    HandoverTimeout { if_idx: usize },
    PppoeEstablished { if_idx: usize, session_id: u16, ip: [u8; 4], dns: [u8; 4] },
}

pub struct StepEvents {
    pub items: [Option<RouteEvent>; 16],
    pub len: usize,
}

impl StepEvents {
    pub const fn new() -> Self {
        Self { items: [None; 16], len: 0 }
    }

    pub fn push(&mut self, ev: RouteEvent) {
        if self.len < self.items.len() {
            self.items[self.len] = Some(ev);
            self.len += 1;
        }
    }

    pub fn as_slice(&self) -> &[Option<RouteEvent>] {
        &self.items[..self.len]
    }
}

pub struct AfriLinkManager {
    pub enabled: bool,
    pub wans: [WanEntry; MAX_WANS],
    pub active_wan: Option<usize>,
    pub failback_hold_ms: u64,
    pub failback_hits_needed: u8,
    pub failover_count: u32,
    pub failback_count: u32,
    pub last_failover_latency_ms: u64,
    pub last_failback_latency_ms: u64,
    pub last_tick_ms: u64,
}

impl AfriLinkManager {
    pub const fn new() -> Self {
        Self {
            enabled: false,
            wans: [
                WanEntry::empty(0),
                WanEntry::empty(1),
                WanEntry::empty(2),
                WanEntry::empty(3),
                WanEntry::empty(4),
                WanEntry::empty(5),
                WanEntry::empty(6),
                WanEntry::empty(7),
            ],
            active_wan: None,
            failback_hold_ms: DEFAULT_FAILBACK_HOLD_MS,
            failback_hits_needed: DEFAULT_FAILBACK_HITS,
            failover_count: 0,
            failback_count: 0,
            last_failover_latency_ms: 0,
            last_failback_latency_ms: 0,
            last_tick_ms: 0,
        }
    }

    pub fn wipe_all_secrets(&mut self) {
        for w in &mut self.wans {
            w.pppoe.wipe_creds();
        }
    }

    /// Configure an interface's WAN role and profile.
    pub fn configure_wan(&mut self, if_idx: usize, role: WanRole, profile: WanProfile) -> bool {
        if if_idx >= MAX_WANS {
            return false;
        }
        self.enabled = true;
        let w = &mut self.wans[if_idx];
        if role == WanRole::Unused {
            w.pppoe.wipe_creds();
            *w = WanEntry::empty(if_idx);
            if self.active_wan == Some(if_idx) {
                self.active_wan = self.best_routable_wan(None);
            }
            return true;
        }
        w.configured = true;
        w.if_idx = if_idx;
        w.role = role;
        w.profile = profile;
        w.mtu = match profile {
            WanProfile::Pppoe => pppoe_proto::PPPOE_MRU,
            WanProfile::CellularMbim => 1428,
            _ => 1500,
        };
        if profile == WanProfile::Starlink {
            w.handover_grace_ms = STARLINK_HANDOVER_GRACE_MS;
        }
        if w.ip != [0; 4] {
            w.cgnat_detected = is_cgnat(w.ip);
            if profile == WanProfile::Starlink {
                w.dish_route_active = true;
            }
            if w.state == WanState::Down {
                w.state = WanState::Up;
            }
        }
        self.recompute_initial_active(None);
        true
    }

    pub fn set_static_ip(
        &mut self,
        if_idx: usize,
        ip: [u8; 4],
        mask: [u8; 4],
        gw: [u8; 4],
        dns: [u8; 4],
        now_ms: u64,
    ) -> bool {
        if if_idx >= MAX_WANS || !self.wans[if_idx].configured {
            return false;
        }
        let w = &mut self.wans[if_idx];
        w.ip = ip;
        w.mask = mask;
        w.gw = gw;
        w.dns = if dns == [0; 4] { gw } else { dns };
        w.cgnat_detected = is_cgnat(ip);
        w.state = WanState::Up;
        w.consec_misses = 0;
        w.last_probe_rx_ms = now_ms;
        if w.probe_target == [0; 4] && gw != [0; 4] {
            w.probe_target = gw;
        }
        if w.profile == WanProfile::Starlink {
            w.dish_route_active = true;
        }
        self.recompute_initial_active(None);
        true
    }

    pub fn start_dhcpv4(&mut self, if_idx: usize, enable_v6_pd: bool, now_ms: u64) -> bool {
        if if_idx >= MAX_WANS || !self.wans[if_idx].configured {
            return false;
        }
        let w = &mut self.wans[if_idx];
        w.dhcp_enabled = true;
        w.dhcp_phase = DhcpPhase::DiscoverSent;
        w.dhcp_last_tx_ms = now_ms.saturating_sub(1000);
        w.dhcpv6_enabled = enable_v6_pd;
        w.dhcpv6_last_tx_ms = now_ms.saturating_sub(1000);
        if w.state == WanState::Down {
            w.state = WanState::Connecting;
        }
        true
    }

    pub fn start_probes(&mut self, if_idx: usize, target: [u8; 4], interval_ms: u64, misses: u8, now_ms: u64) -> bool {
        if if_idx >= MAX_WANS || !self.wans[if_idx].configured {
            return false;
        }
        let w = &mut self.wans[if_idx];
        w.probe_enabled = true;
        if target != [0; 4] {
            w.probe_target = target;
            w.probe_target_explicit = true;
        } else if w.probe_target == [0; 4] {
            w.probe_target = w.gw;
            w.probe_target_explicit = false;
        }
        w.probe_interval_ms = interval_ms.clamp(100, 10_000);
        w.failover_misses = misses.max(1);
        w.last_probe_tx_ms = now_ms.saturating_sub(w.probe_interval_ms);
        w.last_probe_rx_ms = now_ms;
        w.consec_misses = 0;
        true
    }

    pub fn start_pppoe(&mut self, if_idx: usize, role: WanRole, user: &[u8], secret: &[u8], now_ms: u64) -> bool {
        if !self.configure_wan(if_idx, role, WanProfile::Pppoe) {
            return false;
        }
        let w = &mut self.wans[if_idx];
        w.state = WanState::Connecting;
        w.mtu = pppoe_proto::PPPOE_MRU;
        w.pppoe = PppoeRuntime::new();
        w.pppoe.host_uniq = [0xAF, 0x11, 0x00, (if_idx as u8).wrapping_add(1)];
        w.pppoe.set_ephemeral_creds(user, secret);
        w.pppoe.phase = PppoePhase::PadiSent;
        w.pppoe.last_tx_ms = now_ms.saturating_sub(500);
        true
    }

    /// Return the Starlink interface holding `/32` static route to `192.168.100.1`, if any.
    pub fn starlink_dish_route(&self) -> Option<(usize, [u8; 4], [u8; 6], bool)> {
        self.wans.iter().find(|w| {
            w.configured
                && w.profile == WanProfile::Starlink
                && w.dish_route_active
                && w.ip != [0; 4]
        }).map(|w| (w.if_idx, w.ip, w.dish_mac, w.dish_known))
    }

    fn recompute_initial_active(&mut self, events: Option<&mut StepEvents>) {
        if let Some(cur) = self.active_wan {
            if self.wans[cur].is_routable()
                && (self.wans[cur].role == WanRole::Primary || self.failover_count > 0)
            {
                return;
            }
        }
        let prev = self.active_wan;
        let next = self.best_routable_wan(None);
        self.active_wan = next;
        if let (Some(evs), Some(best)) = (events, next) {
            if prev != Some(best) {
                evs.push(RouteEvent::ActiveSet { if_idx: best });
            }
        }
    }

    fn best_routable_wan(&self, prefer_not: Option<usize>) -> Option<usize> {
        let mut best: Option<usize> = None;
        for w in &self.wans {
            if Some(w.if_idx) == prefer_not || !w.is_routable() {
                continue;
            }
            best = match best {
                None => Some(w.if_idx),
                Some(b) => {
                    let bw = &self.wans[b];
                    let better_role = (w.role == WanRole::Primary) && (bw.role != WanRole::Primary);
                    let same_role_healthier = w.role == bw.role && w.state == WanState::Up && bw.state != WanState::Up;
                    if better_role || same_role_healthier {
                        Some(w.if_idx)
                    } else {
                        Some(b)
                    }
                }
            };
        }
        if best.is_none() {
            if let Some(p) = prefer_not {
                if self.wans[p].is_routable() {
                    return Some(p);
                }
            }
        }
        best
    }

    /// Update WAN link carrier status from `nic::link_up_on` and advance probes, DHCP renewals,
    /// Starlink `18 s` LEO handover grace, PPPoE handshake retries, and `< 2 s` failover/failback.
    pub fn step_tick(
        &mut self,
        now_ms: u64,
        macs: &[[u8; 6]; MAX_WANS],
        carriers: &[bool; MAX_WANS],
        emit: &mut dyn FnMut(usize, &[u8]),
    ) -> StepEvents {
        let mut events = StepEvents::new();
        if !self.enabled {
            return events;
        }
        self.last_tick_ms = now_ms;

        // 1. Update carrier state & per-WAN protocol timers.
        let mut primary_up_idx: Option<usize> = None;
        for (k, pw) in self.wans.iter().enumerate() {
            if pw.configured && carriers[k] && pw.role == WanRole::Primary && pw.state == WanState::Up && pw.ip != [0; 4] {
                primary_up_idx = Some(k);
                break;
            }
        }
        for i in 0..MAX_WANS {
            let w = &mut self.wans[i];
            if !w.configured {
                continue;
            }
            let was_carrier = w.carrier_up;
            w.carrier_up = carriers[i];
            if was_carrier && !w.carrier_up {
                w.out_since_ms = Some(now_ms);
                w.state = WanState::Down;
                w.consec_hits = 0;
            }

            let mac = macs[i];

            // PPPoE discovery/session handshake retransmit (bounded)
            if w.profile == WanProfile::Pppoe && w.carrier_up {
                match w.pppoe.phase {
                    PppoePhase::PadiSent if now_ms.saturating_sub(w.pppoe.last_tx_ms) >= 400 => {
                        let mut out = [0u8; 128];
                        if let Some(n) = pppoe_proto::build_discovery(
                            [0xFF; 6],
                            mac,
                            pppoe_proto::CODE_PADI,
                            0,
                            Some(b""),
                            Some(&w.pppoe.host_uniq),
                            None,
                            &mut out,
                        ) {
                            w.pppoe.last_tx_ms = now_ms;
                            emit(i, &out[..n]);
                        }
                    }
                    PppoePhase::PadrSent if now_ms.saturating_sub(w.pppoe.last_tx_ms) >= 400 => {
                        let mut out = [0u8; 160];
                        let cookie = (w.pppoe.ac_cookie_len > 0).then_some(&w.pppoe.ac_cookie[..w.pppoe.ac_cookie_len]);
                        if let Some(n) = pppoe_proto::build_discovery(
                            w.pppoe.ac_mac,
                            mac,
                            pppoe_proto::CODE_PADR,
                            0,
                            Some(b""),
                            Some(&w.pppoe.host_uniq),
                            cookie,
                            &mut out,
                        ) {
                            w.pppoe.last_tx_ms = now_ms;
                            emit(i, &out[..n]);
                        }
                    }
                    PppoePhase::LcpSent if now_ms.saturating_sub(w.pppoe.last_tx_ms) >= 400 => {
                        let mut lcp = [0u8; 32];
                        let mut out = [0u8; 128];
                        if let Some(ln) = pppoe_proto::build_lcp_cfg_req(w.pppoe.ppp_id, pppoe_proto::PPPOE_MRU, w.pppoe.lcp_magic, &mut lcp) {
                            if let Some(n) = pppoe_proto::build_session(w.pppoe.ac_mac, mac, w.pppoe.session_id, pppoe_proto::PPP_LCP, &lcp[..ln], &mut out) {
                                w.pppoe.last_tx_ms = now_ms;
                                emit(i, &out[..n]);
                            }
                        }
                    }
                    PppoePhase::IpcpSent if now_ms.saturating_sub(w.pppoe.last_tx_ms) >= 400 => {
                        let mut ipcp = [0u8; 32];
                        let mut out = [0u8; 128];
                        if let Some(inlen) = pppoe_proto::build_ipcp_cfg_req(w.pppoe.ppp_id, w.ip, Some(w.dns), &mut ipcp) {
                            if let Some(n) = pppoe_proto::build_session(w.pppoe.ac_mac, mac, w.pppoe.session_id, pppoe_proto::PPP_IPCP, &ipcp[..inlen], &mut out) {
                                w.pppoe.last_tx_ms = now_ms;
                                emit(i, &out[..n]);
                            }
                        }
                    }
                    _ => {}
                }
            }

            // DHCPv4 state & Starlink T1 lease renewal (supports 5 s -> 300 s transition without teardown)
            if w.dhcp_enabled && w.carrier_up {
                if w.dhcp_phase == DhcpPhase::Bound && w.dhcp_t1_ms > 0 && now_ms.saturating_sub(w.dhcp_obtained_ms) >= w.dhcp_t1_ms {
                    w.dhcp_phase = DhcpPhase::RenewSent;
                    w.dhcp_last_tx_ms = now_ms.saturating_sub(500);
                }
                let tx_gap = now_ms.saturating_sub(w.dhcp_last_tx_ms);
                match w.dhcp_phase {
                    DhcpPhase::DiscoverSent if tx_gap >= 500 => {
                        let mut buf = [0u8; 360];
                        if let Some(n) = build_dhcpv4_frame(mac, w.dhcp_xid, 1, [0; 4], [0; 4], [0; 4], [0xFF; 6], &mut buf) {
                            w.dhcp_last_tx_ms = now_ms;
                            emit(i, &buf[..n]);
                        }
                    }
                    DhcpPhase::RequestSent if tx_gap >= 500 => {
                        let mut buf = [0u8; 360];
                        if let Some(n) = build_dhcpv4_frame(mac, w.dhcp_xid, 3, [0; 4], w.dhcp_offered_ip, w.dhcp_srv_ip, [0xFF; 6], &mut buf) {
                            w.dhcp_last_tx_ms = now_ms;
                            emit(i, &buf[..n]);
                        }
                    }
                    DhcpPhase::RenewSent if tx_gap >= 500 => {
                        let mut buf = [0u8; 360];
                        let dst_mac = if w.dhcp_srv_mac != [0; 6] { w.dhcp_srv_mac } else { [0xFF; 6] };
                        if let Some(n) = build_dhcpv4_frame(mac, w.dhcp_xid, 3, w.ip, w.ip, w.dhcp_srv_ip, dst_mac, &mut buf) {
                            w.dhcp_last_tx_ms = now_ms;
                            emit(i, &buf[..n]);
                        }
                    }
                    _ => {}
                }
            }

            // DHCPv6 IA_PD (/56 Solicit/Request)
            if w.dhcpv6_enabled && w.carrier_up && !w.dhcpv6_bound && now_ms.saturating_sub(w.dhcpv6_last_tx_ms) >= 750 {
                let mut msg = [0u8; 160];
                let mut frame = [0u8; 256];
                let srv = (w.dhcpv6_duid_len > 0).then_some(&w.dhcpv6_duid[..w.dhcpv6_duid_len]);
                let mtype = if srv.is_some() { pppoe_proto::DHCPV6_REQUEST } else { pppoe_proto::DHCPV6_SOLICIT };
                if let Some(mlen) = pppoe_proto::build_dhcpv6_ia_pd_msg(mtype, w.dhcpv6_tx_id, mac, srv, 1, 56, &mut msg) {
                    if let Some(flen) = pppoe_proto::build_dhcpv6_eth_frame(mac, &msg[..mlen], &mut frame) {
                        w.dhcpv6_last_tx_ms = now_ms;
                        emit(i, &frame[..flen]);
                    }
                }
            }

            // Starlink 192.168.100.1/32 dish ARP resolution
            if w.profile == WanProfile::Starlink && w.dish_route_active && !w.dish_known && w.ip != [0; 4]
                && now_ms.saturating_sub(w.dish_arp_last_tx_ms) >= 500
            {
                let arp = build_arp_req(mac, w.ip, STARLINK_DISH_IP);
                w.dish_arp_last_tx_ms = now_ms;
                emit(i, &arp);
            }

            // Periodic non-blocking ICMP health probe
            if w.probe_enabled && w.carrier_up && w.ip != [0; 4] && w.probe_target != [0; 4] {
                if !w.gw_known && w.gw != [0; 4] && w.profile != WanProfile::Pppoe && w.profile != WanProfile::CellularMbim {
                    let arp = build_arp_req(mac, w.ip, w.gw);
                    if now_ms.saturating_sub(w.last_probe_tx_ms) >= w.probe_interval_ms {
                        w.last_probe_tx_ms = now_ms;
                        emit(i, &arp);
                    }
                    continue;
                }
                if now_ms.saturating_sub(w.last_probe_tx_ms) >= w.probe_interval_ms {
                    // Check whether the previous probe timed out (not answered before next probe tick)
                    if w.probes_tx > 0 && w.last_probe_rx_ms < w.last_probe_tx_ms {
                        w.consec_misses = w.consec_misses.saturating_add(1);
                        w.consec_hits = 0;
                        w.recover_since_ms = None;
                        if w.out_since_ms.is_none() {
                            w.out_since_ms = Some(w.last_probe_tx_ms);
                        }
                        if w.consec_misses >= w.failover_misses {
                            if w.profile == WanProfile::Starlink && Some(i) == self.active_wan {
                                // Only enter Handover from Up when no healthier Primary is already up.
                                let primary_healthy = primary_up_idx.is_some_and(|p| p != i);
                                if !primary_healthy {
                                    if w.state == WanState::Up {
                                        w.state = WanState::Handover;
                                        w.handover_started_ms = Some(now_ms);
                                        events.push(RouteEvent::HandoverEnter { if_idx: i });
                                    } else if w.state == WanState::Handover {
                                        if let Some(h0) = w.handover_started_ms {
                                            if now_ms.saturating_sub(h0) > w.handover_grace_ms {
                                                w.state = WanState::Degraded;
                                                w.handover_started_ms = None;
                                                events.push(RouteEvent::HandoverTimeout { if_idx: i });
                                            }
                                        }
                                    }
                                } else if w.state == WanState::Up || w.state == WanState::Handover {
                                    w.state = WanState::Degraded;
                                    w.handover_started_ms = None;
                                }
                            } else if w.state == WanState::Up || w.state == WanState::Handover {
                                w.state = WanState::Degraded;
                                w.handover_started_ms = None;
                            }
                        }
                    }

                    // Send next ICMP Echo probe (will be PPPoE-wrapped by TX path if PPPoE)
                    let dst_mac = if w.profile == WanProfile::Pppoe {
                        w.pppoe.ac_mac
                    } else if w.gw_known {
                        w.gw_mac
                    } else {
                        [0xFF; 6]
                    };
                    if dst_mac != [0; 6] {
                        w.probe_seq = w.probe_seq.wrapping_add(1);
                        let mut icmp = [0u8; 64];
                        let n = build_icmp_echo_frame(dst_mac, mac, w.ip, w.probe_target, PROBE_PING_ID, w.probe_seq, &mut icmp);
                        w.last_probe_tx_ms = now_ms;
                        w.probes_tx += 1;
                        if w.profile == WanProfile::Pppoe && w.pppoe.phase == PppoePhase::Established && w.pppoe.session_id != 0 {
                            let mut ppp = [0u8; 128];
                            if let Ok(pn) = pppoe_proto::encapsulate_ip_frame(&icmp[..n], dst_mac, mac, w.pppoe.session_id, &mut ppp) {
                                emit(i, &ppp[..pn]);
                            }
                        } else {
                            emit(i, &icmp[..n]);
                        }
                    }
                }
            }
        }

        // 2. Evaluate active WAN failover (< 2 s) and primary failback.
        match self.active_wan {
            None => {
                if let Some(best) = self.best_routable_wan(None) {
                    self.active_wan = Some(best);
                    events.push(RouteEvent::ActiveSet { if_idx: best });
                }
            }
            Some(cur) => {
                let cur_ok = self.wans[cur].is_routable();
                if !cur_ok {
                    if let Some(next) = self.best_routable_wan(Some(cur)) {
                        let lat = self.wans[cur].out_since_ms.map_or(0, |t0| now_ms.saturating_sub(t0));
                        self.active_wan = Some(next);
                        self.failover_count += 1;
                        self.last_failover_latency_ms = lat;
                        events.push(RouteEvent::Failover { from_if: cur, to_if: next, latency_ms: lat });
                    }
                } else if self.wans[cur].role != WanRole::Primary {
                    if self.failover_count == 0 {
                        if let Some(prim) = self.wans.iter().find(|p| p.configured && p.role == WanRole::Primary && p.is_up()).map(|p| p.if_idx) {
                            self.active_wan = Some(prim);
                            events.push(RouteEvent::ActiveSet { if_idx: prim });
                        }
                    } else if let Some(prim) = self.wans.iter().find(|p| {
                        p.configured
                            && p.role == WanRole::Primary
                            && p.is_up()
                            && p.consec_hits >= self.failback_hits_needed
                            && p.recover_since_ms.is_some_and(|t| now_ms.saturating_sub(t) >= self.failback_hold_ms)
                    }).map(|p| p.if_idx) {
                        let lat = self.wans[prim].recover_since_ms.map_or(0, |t| now_ms.saturating_sub(t));
                        self.active_wan = Some(prim);
                        self.failback_count += 1;
                        self.last_failback_latency_ms = lat;
                        events.push(RouteEvent::Failback { from_if: cur, to_if: prim, latency_ms: lat });
                    }
                }
            }
        }

        events
    }

    /// Process one received Ethernet frame arriving on `if_idx`.
    /// Returns `(consumed, Option<usize> decapsulated_eth_len_written_to_decap_buf, StepEvents)`.
    pub fn on_rx_frame(
        &mut self,
        if_idx: usize,
        local_mac: [u8; 6],
        fr: &[u8],
        now_ms: u64,
        decap_out: &mut [u8],
        emit: &mut dyn FnMut(usize, &[u8]),
    ) -> (bool, Option<usize>, StepEvents) {
        let mut events = StepEvents::new();
        if !self.enabled || if_idx >= MAX_WANS || fr.len() < 14 {
            return (false, None, events);
        }
        if !self.wans[if_idx].configured {
            return (false, None, events);
        }
        let etype = u16::from_be_bytes([fr[12], fr[13]]);

        // 1. PPPoE Discovery (0x8863) & PPPoE Session (0x8864)
        if self.wans[if_idx].profile == WanProfile::Pppoe {
            if etype == pppoe_proto::ETH_TYPE_PPPOE_DISC {
                self.handle_pppoe_disc(if_idx, local_mac, fr, now_ms, emit);
                return (true, None, events);
            }
            if etype == pppoe_proto::ETH_TYPE_PPPOE_SESS {
                let (consumed, dlen) = self.handle_pppoe_sess(if_idx, local_mac, fr, now_ms, decap_out, &mut events, emit);
                return (consumed, dlen, events);
            }
        }

        // 2. ARP learner for WAN gateway and Starlink dish (192.168.100.1)
        if etype == 0x0806 && fr.len() >= 42 {
            let op = u16::from_be_bytes([fr[20], fr[21]]);
            if op == 2 {
                let mut sha = [0u8; 6];
                let mut spa = [0u8; 4];
                sha.copy_from_slice(&fr[22..28]);
                spa.copy_from_slice(&fr[28..32]);
                let w = &mut self.wans[if_idx];
                if spa == w.gw && spa != [0; 4] {
                    w.gw_mac = sha;
                    w.gw_known = true;
                }
                if spa == STARLINK_DISH_IP && w.profile == WanProfile::Starlink {
                    w.dish_mac = sha;
                    w.dish_known = true;
                }
            }
        }

        // 3. DHCPv4 OFFER / ACK on managed WAN interface
        if let Some(consumed) = self.maybe_handle_dhcpv4(if_idx, local_mac, fr, now_ms, &mut events, emit) {
            if consumed {
                self.recompute_initial_active(Some(&mut events));
                return (true, None, events);
            }
        }

        // 4. DHCPv6 ADVERTISE / REPLY (IA_PD Option 25 / IAPREFIX Option 26)
        if etype == pppoe_proto::ETH_TYPE_IPV6 && self.maybe_handle_dhcpv6(if_idx, local_mac, fr, now_ms, &mut events, emit) {
            return (true, None, events);
        }

        // 5. ICMP Echo Reply probe response
        if etype == 0x0800 && self.maybe_handle_probe_reply(if_idx, fr, now_ms, &mut events) {
            return (true, None, events);
        }

        (false, None, events)
    }

    fn record_probe_hit(&mut self, if_idx: usize, now_ms: u64, events: &mut StepEvents) {
        let w = &mut self.wans[if_idx];
        w.last_probe_rx_ms = now_ms;
        w.probes_rx += 1;
        w.consec_misses = 0;
        w.out_since_ms = None;
        w.consec_hits = w.consec_hits.saturating_add(1);
        if w.recover_since_ms.is_none() {
            w.recover_since_ms = Some(now_ms);
        }
        if w.state == WanState::Handover {
            w.state = WanState::Up;
            w.handover_started_ms = None;
            w.handovers_survived += 1;
            events.push(RouteEvent::HandoverRecover { if_idx });
        } else if w.state == WanState::Degraded && w.ip != [0; 4] {
            w.state = WanState::Up;
        }
    }

    fn maybe_handle_probe_reply(&mut self, if_idx: usize, fr: &[u8], now_ms: u64, events: &mut StepEvents) -> bool {
        if fr.len() < 14 + 20 + 8 || (fr[14] >> 4) != 4 || fr[23] != 1 {
            return false;
        }
        let ihl = ((fr[14] & 0x0F) as usize) * 4;
        if ihl < 20 || fr.len() < 14 + ihl + 8 {
            return false;
        }
        let icmp = &fr[14 + ihl..];
        if icmp[0] != 0 || icmp[1] != 0 {
            return false;
        }
        let id = u16::from_be_bytes([icmp[4], icmp[5]]);
        if id != PROBE_PING_ID {
            return false;
        }
        let w = &self.wans[if_idx];
        if fr[26..30] != w.probe_target || fr[30..34] != w.ip {
            return false;
        }
        self.record_probe_hit(if_idx, now_ms, events);
        true
    }

    fn handle_pppoe_disc(&mut self, if_idx: usize, local_mac: [u8; 6], fr: &[u8], now_ms: u64, emit: &mut dyn FnMut(usize, &[u8])) {
        let Ok(pkt) = pppoe_proto::parse_discovery(fr) else { return };
        let w = &mut self.wans[if_idx];
        match pkt.code {
            pppoe_proto::CODE_PADO if w.pppoe.phase == PppoePhase::PadiSent => {
                if pkt.host_uniq.is_some_and(|hu| hu != w.pppoe.host_uniq) {
                    return;
                }
                w.pppoe.ac_mac = pkt.src_mac;
                w.pppoe.ac_cookie_len = 0;
                if let Some(c) = pkt.ac_cookie {
                    let cp = c.len().min(w.pppoe.ac_cookie.len());
                    w.pppoe.ac_cookie[..cp].copy_from_slice(&c[..cp]);
                    w.pppoe.ac_cookie_len = cp;
                }
                let cookie = (w.pppoe.ac_cookie_len > 0).then_some(&w.pppoe.ac_cookie[..w.pppoe.ac_cookie_len]);
                let mut out = [0u8; 160];
                if let Some(n) = pppoe_proto::build_discovery(
                    w.pppoe.ac_mac,
                    local_mac,
                    pppoe_proto::CODE_PADR,
                    0,
                    Some(b""),
                    Some(&w.pppoe.host_uniq),
                    cookie,
                    &mut out,
                ) {
                    w.pppoe.phase = PppoePhase::PadrSent;
                    w.pppoe.last_tx_ms = now_ms;
                    emit(if_idx, &out[..n]);
                }
            }
            pppoe_proto::CODE_PADS if w.pppoe.phase == PppoePhase::PadrSent && pkt.session_id != 0 => {
                if pkt.host_uniq.is_some_and(|hu| hu != w.pppoe.host_uniq) {
                    return;
                }
                w.pppoe.session_id = pkt.session_id;
                w.pppoe.ac_mac = pkt.src_mac;
                w.pppoe.phase = PppoePhase::LcpSent;
                w.pppoe.ppp_id = 1;
                let mut lcp = [0u8; 32];
                let mut out = [0u8; 128];
                if let Some(ln) = pppoe_proto::build_lcp_cfg_req(w.pppoe.ppp_id, pppoe_proto::PPPOE_MRU, w.pppoe.lcp_magic, &mut lcp) {
                    if let Some(n) = pppoe_proto::build_session(w.pppoe.ac_mac, local_mac, w.pppoe.session_id, pppoe_proto::PPP_LCP, &lcp[..ln], &mut out) {
                        w.pppoe.last_tx_ms = now_ms;
                        emit(if_idx, &out[..n]);
                    }
                }
            }
            pppoe_proto::CODE_PADT if pkt.session_id == w.pppoe.session_id => {
                w.pppoe.phase = PppoePhase::Terminated;
                w.pppoe.wipe_creds();
                w.state = WanState::Down;
            }
            _ => {}
        }
    }

    fn handle_pppoe_sess(
        &mut self,
        if_idx: usize,
        local_mac: [u8; 6],
        fr: &[u8],
        now_ms: u64,
        decap_out: &mut [u8],
        events: &mut StepEvents,
        emit: &mut dyn FnMut(usize, &[u8]),
    ) -> (bool, Option<usize>) {
        let sess_id = self.wans[if_idx].pppoe.session_id;
        let Ok(sf) = pppoe_proto::parse_session(fr) else {
            return (true, None);
        };
        if sess_id == 0 || sf.session_id != sess_id {
            return (true, None);
        }
        match sf.ppp_proto {
            pppoe_proto::PPP_IP | pppoe_proto::PPP_IPV6 => {
                let ac_mac = self.wans[if_idx].pppoe.ac_mac;
                if let Ok((_, eth_len)) = pppoe_proto::decapsulate_pppoe_to_eth(fr, sess_id, local_mac, ac_mac, decap_out) {
                    self.wans[if_idx].pppoe.mss_clamped_rx += 1;
                    if decap_out.len() >= 14 && &decap_out[12..14] == &[0x08, 0x00] {
                        if self.maybe_handle_probe_reply(if_idx, &decap_out[..eth_len], now_ms, events) {
                            return (true, None);
                        }
                    }
                    return (false, Some(eth_len));
                }
                (true, None)
            }
            pppoe_proto::PPP_LCP => {
                if let Ok(ctrl) = pppoe_proto::parse_ppp_ctrl(sf.payload) {
                    let w = &mut self.wans[if_idx];
                    let mut out = [0u8; 192];
                    let mut rep = [0u8; 128];
                    match ctrl.code {
                        pppoe_proto::PPP_CFG_REQ => {
                            if let Ok(opts) = pppoe_proto::parse_lcp_opts(ctrl.data) {
                                if let Some(ap) = opts.auth_proto {
                                    w.pppoe.auth_proto = ap;
                                }
                            }
                            if let Some(rn) = pppoe_proto::build_ppp_ctrl(pppoe_proto::PPP_CFG_ACK, ctrl.id, ctrl.data, &mut rep) {
                                if let Some(n) = pppoe_proto::build_session(w.pppoe.ac_mac, local_mac, sess_id, pppoe_proto::PPP_LCP, &rep[..rn], &mut out) {
                                    emit(if_idx, &out[..n]);
                                }
                            }
                        }
                        pppoe_proto::PPP_CFG_ACK if w.pppoe.phase == PppoePhase::LcpSent => {
                            if w.pppoe.auth_proto == pppoe_proto::PPP_PAP {
                                w.pppoe.phase = PppoePhase::AuthSent;
                                w.pppoe.ppp_id = w.pppoe.ppp_id.wrapping_add(1);
                                let mut pap = [0u8; 280];
                                let built = pppoe_proto::build_pap_auth_req(
                                    w.pppoe.ppp_id,
                                    &w.pppoe.pending_user[..w.pppoe.pending_user_len],
                                    &w.pppoe.pending_secret[..w.pppoe.pending_secret_len],
                                    &mut pap,
                                );
                                w.pppoe.wipe_creds();
                                if let Some(pn) = built {
                                    if let Some(n) = pppoe_proto::build_session(w.pppoe.ac_mac, local_mac, sess_id, pppoe_proto::PPP_PAP, &pap[..pn], &mut out) {
                                        w.pppoe.last_tx_ms = now_ms;
                                        emit(if_idx, &out[..n]);
                                    }
                                }
                                pppoe_proto::wipe_bytes(&mut pap);
                                pppoe_proto::wipe_bytes(&mut out);
                            } else if w.pppoe.auth_proto == pppoe_proto::PPP_CHAP {
                                w.pppoe.phase = PppoePhase::AuthSent;
                            } else {
                                w.pppoe.wipe_creds();
                                w.pppoe.phase = PppoePhase::IpcpSent;
                                w.pppoe.ppp_id = w.pppoe.ppp_id.wrapping_add(1);
                                let mut ipcp = [0u8; 32];
                                if let Some(inlen) = pppoe_proto::build_ipcp_cfg_req(w.pppoe.ppp_id, [0; 4], Some([0; 4]), &mut ipcp) {
                                    if let Some(n) = pppoe_proto::build_session(w.pppoe.ac_mac, local_mac, sess_id, pppoe_proto::PPP_IPCP, &ipcp[..inlen], &mut out) {
                                        w.pppoe.last_tx_ms = now_ms;
                                        emit(if_idx, &out[..n]);
                                    }
                                }
                            }
                        }
                        pppoe_proto::PPP_ECHO_REQ => {
                            let mut body = [0u8; 64];
                            body[0..4].copy_from_slice(&w.pppoe.lcp_magic.to_be_bytes());
                            let extra = ctrl.data.len().saturating_sub(4).min(60);
                            if extra > 0 {
                                body[4..4 + extra].copy_from_slice(&ctrl.data[4..4 + extra]);
                            }
                            if let Some(rn) = pppoe_proto::build_ppp_ctrl(pppoe_proto::PPP_ECHO_REP, ctrl.id, &body[..4 + extra], &mut rep) {
                                if let Some(n) = pppoe_proto::build_session(w.pppoe.ac_mac, local_mac, sess_id, pppoe_proto::PPP_LCP, &rep[..rn], &mut out) {
                                    emit(if_idx, &out[..n]);
                                }
                            }
                        }
                        pppoe_proto::PPP_TERM_REQ => {
                            if let Some(rn) = pppoe_proto::build_ppp_ctrl(pppoe_proto::PPP_TERM_ACK, ctrl.id, &[], &mut rep) {
                                if let Some(n) = pppoe_proto::build_session(w.pppoe.ac_mac, local_mac, sess_id, pppoe_proto::PPP_LCP, &rep[..rn], &mut out) {
                                    emit(if_idx, &out[..n]);
                                }
                            }
                            w.pppoe.wipe_creds();
                            w.pppoe.phase = PppoePhase::Terminated;
                            w.state = WanState::Down;
                        }
                        _ => {}
                    }
                }
                (true, None)
            }
            pppoe_proto::PPP_PAP => {
                let ok = pppoe_proto::parse_pap_result(sf.payload).unwrap_or(false);
                let w = &mut self.wans[if_idx];
                w.pppoe.wipe_creds();
                if ok {
                    w.pppoe.phase = PppoePhase::IpcpSent;
                    w.pppoe.ppp_id = w.pppoe.ppp_id.wrapping_add(1);
                    let mut ipcp = [0u8; 32];
                    let mut out = [0u8; 128];
                    if let Some(inlen) = pppoe_proto::build_ipcp_cfg_req(w.pppoe.ppp_id, [0; 4], Some([0; 4]), &mut ipcp) {
                        if let Some(n) = pppoe_proto::build_session(w.pppoe.ac_mac, local_mac, sess_id, pppoe_proto::PPP_IPCP, &ipcp[..inlen], &mut out) {
                            w.pppoe.last_tx_ms = now_ms;
                            emit(if_idx, &out[..n]);
                        }
                    }
                } else {
                    w.pppoe.phase = PppoePhase::Terminated;
                    w.state = WanState::Down;
                }
                (true, None)
            }
            pppoe_proto::PPP_CHAP => {
                let w = &mut self.wans[if_idx];
                if let Ok(ch) = pppoe_proto::parse_chap_challenge(sf.payload) {
                    let mut resp = [0u8; 280];
                    let mut out = [0u8; 320];
                    let built = pppoe_proto::build_chap_response(
                        ch.id,
                        &w.pppoe.pending_secret[..w.pppoe.pending_secret_len],
                        ch.challenge,
                        &w.pppoe.pending_user[..w.pppoe.pending_user_len],
                        &mut resp,
                    );
                    w.pppoe.wipe_creds();
                    if let Some(rn) = built {
                        if let Some(n) = pppoe_proto::build_session(w.pppoe.ac_mac, local_mac, sess_id, pppoe_proto::PPP_CHAP, &resp[..rn], &mut out) {
                            w.pppoe.last_tx_ms = now_ms;
                            emit(if_idx, &out[..n]);
                        }
                    }
                    pppoe_proto::wipe_bytes(&mut resp);
                } else if let Ok(ok) = pppoe_proto::parse_chap_result(sf.payload) {
                    w.pppoe.wipe_creds();
                    if ok {
                        w.pppoe.phase = PppoePhase::IpcpSent;
                        w.pppoe.ppp_id = w.pppoe.ppp_id.wrapping_add(1);
                        let mut ipcp = [0u8; 32];
                        let mut out = [0u8; 128];
                        if let Some(inlen) = pppoe_proto::build_ipcp_cfg_req(w.pppoe.ppp_id, [0; 4], Some([0; 4]), &mut ipcp) {
                            if let Some(n) = pppoe_proto::build_session(w.pppoe.ac_mac, local_mac, sess_id, pppoe_proto::PPP_IPCP, &ipcp[..inlen], &mut out) {
                                w.pppoe.last_tx_ms = now_ms;
                                emit(if_idx, &out[..n]);
                            }
                        }
                    } else {
                        w.pppoe.phase = PppoePhase::Terminated;
                        w.state = WanState::Down;
                    }
                }
                (true, None)
            }
            pppoe_proto::PPP_IPCP => {
                if let Ok(ctrl) = pppoe_proto::parse_ppp_ctrl(sf.payload) {
                    let w = &mut self.wans[if_idx];
                    let mut out = [0u8; 160];
                    let mut rep = [0u8; 128];
                    match ctrl.code {
                        pppoe_proto::PPP_CFG_REQ => {
                            if let Ok(opts) = pppoe_proto::parse_ipcp_opts(ctrl.data) {
                                if let Some(gw) = opts.ip {
                                    w.gw = gw;
                                    w.gw_mac = w.pppoe.ac_mac;
                                    w.gw_known = true;
                                }
                            }
                            if let Some(rn) = pppoe_proto::build_ppp_ctrl(pppoe_proto::PPP_CFG_ACK, ctrl.id, ctrl.data, &mut rep) {
                                if let Some(n) = pppoe_proto::build_session(w.pppoe.ac_mac, local_mac, sess_id, pppoe_proto::PPP_IPCP, &rep[..rn], &mut out) {
                                    emit(if_idx, &out[..n]);
                                }
                            }
                        }
                        pppoe_proto::PPP_CFG_NAK => {
                            if let Ok(opts) = pppoe_proto::parse_ipcp_opts(ctrl.data) {
                                if let Some(ip) = opts.ip {
                                    w.ip = ip;
                                    w.mask = [255, 255, 255, 255];
                                    w.cgnat_detected = is_cgnat(ip);
                                }
                                if let Some(d1) = opts.dns1 {
                                    w.dns = d1;
                                }
                            }
                            w.pppoe.ppp_id = w.pppoe.ppp_id.wrapping_add(1);
                            if let Some(inlen) = pppoe_proto::build_ipcp_cfg_req(w.pppoe.ppp_id, w.ip, Some(w.dns), &mut rep) {
                                if let Some(n) = pppoe_proto::build_session(w.pppoe.ac_mac, local_mac, sess_id, pppoe_proto::PPP_IPCP, &rep[..inlen], &mut out) {
                                    w.pppoe.last_tx_ms = now_ms;
                                    emit(if_idx, &out[..n]);
                                }
                            }
                        }
                        pppoe_proto::PPP_CFG_ACK => {
                            if let Ok(opts) = pppoe_proto::parse_ipcp_opts(ctrl.data) {
                                if let Some(ip) = opts.ip {
                                    w.ip = ip;
                                    w.mask = [255, 255, 255, 255];
                                    w.cgnat_detected = is_cgnat(ip);
                                }
                                if let Some(d1) = opts.dns1 {
                                    w.dns = d1;
                                }
                            }
                            w.pppoe.phase = PppoePhase::Established;
                            w.state = WanState::Up;
                            w.consec_misses = 0;
                            w.last_probe_rx_ms = now_ms;
                            if w.probe_target == [0; 4] {
                                w.probe_target = w.gw;
                            }
                            let ev = RouteEvent::PppoeEstablished {
                                if_idx,
                                session_id: sess_id,
                                ip: w.ip,
                                dns: w.dns,
                            };
                            events.push(ev);
                            self.recompute_initial_active(Some(events));
                        }
                        _ => {}
                    }
                }
                (true, None)
            }
            _ => (true, None),
        }
    }

    fn maybe_handle_dhcpv4(
        &mut self,
        if_idx: usize,
        local_mac: [u8; 6],
        fr: &[u8],
        now_ms: u64,
        events: &mut StepEvents,
        emit: &mut dyn FnMut(usize, &[u8]),
    ) -> Option<bool> {
        if fr.len() < 14 + 20 + 8 + 240 || fr[12] != 0x08 || fr[13] != 0x00 || (fr[14] >> 4) != 4 || fr[23] != 17 {
            return None;
        }
        let ihl = ((fr[14] & 0x0F) as usize) * 4;
        if ihl < 20 || fr.len() < 14 + ihl + 8 + 240 {
            return None;
        }
        let udp = &fr[14 + ihl..];
        let sport = u16::from_be_bytes([udp[0], udp[1]]);
        let dport = u16::from_be_bytes([udp[2], udp[3]]);
        if sport != 67 || dport != 68 {
            return None;
        }
        let bootp = &udp[8..];
        if bootp.len() < 240 || bootp[0] != 2 {
            return None;
        }
        let xid = u32::from_be_bytes([bootp[4], bootp[5], bootp[6], bootp[7]]);
        let w = &mut self.wans[if_idx];
        if !w.dhcp_enabled || xid != w.dhcp_xid {
            return None;
        }
        if bootp[28..34] != local_mac || bootp[236..240] != [99, 130, 83, 99] {
            return None;
        }
        let yiaddr = [bootp[16], bootp[17], bootp[18], bootp[19]];
        let mut msg_type = 0u8;
        let mut mask = [255, 255, 255, 0];
        let mut gw = [0; 4];
        let mut dns = [0; 4];
        let mut srv_id = [0; 4];
        let mut lease_s = 300u32;

        let opts = &bootp[240..];
        let mut i = 0usize;
        let mut steps = 0usize;
        while i < opts.len() && steps < 64 {
            steps += 1;
            let code = opts[i];
            if code == 255 {
                break;
            }
            if code == 0 {
                i += 1;
                continue;
            }
            if i + 1 >= opts.len() {
                break;
            }
            let olen = opts[i + 1] as usize;
            if i + 2 + olen > opts.len() {
                break;
            }
            let val = &opts[i + 2..i + 2 + olen];
            match code {
                53 if olen >= 1 => msg_type = val[0],
                1 if olen >= 4 => mask.copy_from_slice(&val[..4]),
                3 if olen >= 4 => gw.copy_from_slice(&val[..4]),
                6 if olen >= 4 => dns.copy_from_slice(&val[..4]),
                51 if olen >= 4 => lease_s = u32::from_be_bytes([val[0], val[1], val[2], val[3]]),
                54 if olen >= 4 => srv_id.copy_from_slice(&val[..4]),
                _ => {}
            }
            i += 2 + olen;
        }
        if srv_id == [0; 4] {
            srv_id.copy_from_slice(&fr[26..30]);
        }
        let mut srv_mac = [0u8; 6];
        srv_mac.copy_from_slice(&fr[6..12]);

        match msg_type {
            2 if w.dhcp_phase == DhcpPhase::DiscoverSent => {
                w.dhcp_offered_ip = yiaddr;
                w.dhcp_srv_ip = srv_id;
                w.dhcp_srv_mac = srv_mac;
                w.dhcp_phase = DhcpPhase::RequestSent;
                let mut req = [0u8; 360];
                if let Some(n) = build_dhcpv4_frame(local_mac, w.dhcp_xid, 3, [0; 4], yiaddr, srv_id, [0xFF; 6], &mut req) {
                    w.dhcp_last_tx_ms = now_ms;
                    emit(if_idx, &req[..n]);
                }
                Some(true)
            }
            5 if matches!(w.dhcp_phase, DhcpPhase::RequestSent | DhcpPhase::RenewSent | DhcpPhase::DiscoverSent) => {
                w.dhcp_phase = DhcpPhase::Bound;
                w.ip = yiaddr;
                w.mask = mask;
                w.gw = gw;
                w.dns = if dns == [0; 4] { gw } else { dns };
                w.dhcp_srv_ip = srv_id;
                w.dhcp_srv_mac = srv_mac;
                w.gw_mac = srv_mac;
                w.gw_known = srv_mac != [0; 6] && gw == srv_id;
                w.dhcp_lease_s = lease_s.max(2);
                w.dhcp_obtained_ms = now_ms;
                w.dhcp_t1_ms = (w.dhcp_lease_s as u64).saturating_mul(500);
                w.dhcp_transitions += 1;
                w.cgnat_detected = is_cgnat(yiaddr);
                w.state = WanState::Up;
                w.consec_misses = 0;
                w.last_probe_rx_ms = now_ms;
                if (!w.probe_target_explicit || w.probe_target == [0; 4]) && gw != [0; 4] {
                    w.probe_target = gw;
                }
                if w.profile == WanProfile::Starlink {
                    w.dish_route_active = true;
                }
                events.push(RouteEvent::LeaseUpdated {
                    if_idx,
                    ip: w.ip,
                    mask: w.mask,
                    gw: w.gw,
                    dns: w.dns,
                    lease_s: w.dhcp_lease_s,
                    cgnat: w.cgnat_detected,
                });
                Some(true)
            }
            _ => None,
        }
    }

    fn maybe_handle_dhcpv6(
        &mut self,
        if_idx: usize,
        local_mac: [u8; 6],
        fr: &[u8],
        now_ms: u64,
        events: &mut StepEvents,
        emit: &mut dyn FnMut(usize, &[u8]),
    ) -> bool {
        if fr.len() < 14 + 40 + 8 + 4 || (fr[14] >> 4) != 6 || fr[20] != 17 {
            return false;
        }
        let sport = u16::from_be_bytes([fr[54], fr[55]]);
        let dport = u16::from_be_bytes([fr[56], fr[57]]);
        if sport != pppoe_proto::DHCPV6_SERVER_PORT || dport != pppoe_proto::DHCPV6_CLIENT_PORT {
            return false;
        }
        let ulen = u16::from_be_bytes([fr[58], fr[59]]) as usize;
        if ulen < 12 || 54 + ulen > fr.len() {
            return false;
        }
        let Ok(pd) = pppoe_proto::parse_dhcpv6_ia_pd(&fr[62..54 + ulen]) else {
            return true;
        };
        let w = &mut self.wans[if_idx];
        if !w.dhcpv6_enabled || pd.tx_id != w.dhcpv6_tx_id {
            return true;
        }
        match pd.msg_type {
            pppoe_proto::DHCPV6_ADVERTISE if pd.prefix_count > 0 => {
                let dl = pd.server_duid_len.min(64);
                w.dhcpv6_duid[..dl].copy_from_slice(&pd.server_duid[..dl]);
                w.dhcpv6_duid_len = dl;
                let mut msg = [0u8; 160];
                let mut frame = [0u8; 256];
                if let Some(mlen) = pppoe_proto::build_dhcpv6_ia_pd_msg(
                    pppoe_proto::DHCPV6_REQUEST,
                    w.dhcpv6_tx_id,
                    local_mac,
                    Some(&w.dhcpv6_duid[..dl]),
                    pd.iaid,
                    pd.prefixes[0].prefix_len,
                    &mut msg,
                ) {
                    if let Some(flen) = pppoe_proto::build_dhcpv6_eth_frame(local_mac, &msg[..mlen], &mut frame) {
                        w.dhcpv6_last_tx_ms = now_ms;
                        emit(if_idx, &frame[..flen]);
                    }
                }
                true
            }
            pppoe_proto::DHCPV6_REPLY if pd.prefix_count > 0 => {
                w.dhcpv6_bound = true;
                w.ipv6_pd_prefix = pd.prefixes[0].prefix;
                w.ipv6_pd_len = pd.prefixes[0].prefix_len;
                w.ipv6_pd_valid_s = pd.prefixes[0].valid_lifetime_s;
                if pd.dns_count > 0 {
                    w.ipv6_pd_dns = pd.dns_servers[0];
                }
                events.push(RouteEvent::Dhcpv6PdUpdated {
                    if_idx,
                    prefix_len: w.ipv6_pd_len,
                });
                true
            }
            _ => true,
        }
    }
}

fn inet_csum(data: &[u8]) -> u16 {
    let mut sum = 0u32;
    let mut i = 0;
    while i + 1 < data.len() {
        sum += ((data[i] as u32) << 8) | (data[i + 1] as u32);
        i += 2;
    }
    if i < data.len() {
        sum += (data[i] as u32) << 8;
    }
    while (sum >> 16) != 0 {
        sum = (sum & 0xFFFF) + (sum >> 16);
    }
    !(sum as u16)
}

pub fn build_arp_req(our_mac: [u8; 6], our_ip: [u8; 4], target_ip: [u8; 4]) -> [u8; 42] {
    let mut f = [0u8; 42];
    f[0..6].copy_from_slice(&[0xFF; 6]);
    f[6..12].copy_from_slice(&our_mac);
    f[12] = 0x08;
    f[13] = 0x06;
    f[14..16].copy_from_slice(&1u16.to_be_bytes());
    f[16..18].copy_from_slice(&0x0800u16.to_be_bytes());
    f[18] = 6;
    f[19] = 4;
    f[20..22].copy_from_slice(&1u16.to_be_bytes());
    f[22..28].copy_from_slice(&our_mac);
    f[28..32].copy_from_slice(&our_ip);
    f[38..42].copy_from_slice(&target_ip);
    f
}

pub fn build_icmp_echo_frame(
    dst_mac: [u8; 6],
    src_mac: [u8; 6],
    src_ip: [u8; 4],
    dst_ip: [u8; 4],
    id: u16,
    seq: u16,
    out: &mut [u8],
) -> usize {
    let icmp_len = 8 + 8;
    let ip_total = 20 + icmp_len;
    let total = 14 + ip_total;
    if out.len() < total {
        return 0;
    }
    out[..total].fill(0);
    out[0..6].copy_from_slice(&dst_mac);
    out[6..12].copy_from_slice(&src_mac);
    out[12..14].copy_from_slice(&0x0800u16.to_be_bytes());
    out[14] = 0x45;
    out[16..18].copy_from_slice(&(ip_total as u16).to_be_bytes());
    out[18..20].copy_from_slice(&seq.to_be_bytes());
    out[22] = 64;
    out[23] = 1; // ICMP
    out[26..30].copy_from_slice(&src_ip);
    out[30..34].copy_from_slice(&dst_ip);
    let ipck = inet_csum(&out[14..34]);
    out[24..26].copy_from_slice(&ipck.to_be_bytes());

    let icmp = &mut out[34..total];
    icmp[0] = 8; // Echo Request
    icmp[4..6].copy_from_slice(&id.to_be_bytes());
    icmp[6..8].copy_from_slice(&seq.to_be_bytes());
    icmp[8..16].copy_from_slice(b"AFRILINK");
    let ick = inet_csum(icmp);
    icmp[2..4].copy_from_slice(&ick.to_be_bytes());
    total
}

fn build_dhcpv4_frame(
    our_mac: [u8; 6],
    xid: u32,
    msg_type: u8,
    ciaddr: [u8; 4],
    req_ip: [u8; 4],
    srv_id: [u8; 4],
    dst_mac: [u8; 6],
    out: &mut [u8],
) -> Option<usize> {
    let bootp_len = 240 + 32;
    let udp_len = 8 + bootp_len;
    let ip_total = 20 + udp_len;
    let total = 14 + ip_total;
    if out.len() < total {
        return None;
    }
    out[..total].fill(0);
    out[0..6].copy_from_slice(&dst_mac);
    out[6..12].copy_from_slice(&our_mac);
    out[12..14].copy_from_slice(&0x0800u16.to_be_bytes());
    out[14] = 0x45;
    out[16..18].copy_from_slice(&(ip_total as u16).to_be_bytes());
    out[22] = 64;
    out[23] = 17; // UDP
    out[26..30].copy_from_slice(&ciaddr);
    out[30..34].copy_from_slice(if srv_id != [0; 4] && ciaddr != [0; 4] { &srv_id } else { &[255; 4] });
    let ipck = inet_csum(&out[14..34]);
    out[24..26].copy_from_slice(&ipck.to_be_bytes());

    out[34..36].copy_from_slice(&68u16.to_be_bytes());
    out[36..38].copy_from_slice(&67u16.to_be_bytes());
    out[38..40].copy_from_slice(&(udp_len as u16).to_be_bytes());
    // UDP checksum 0 (legal on IPv4)

    let b = &mut out[42..total];
    b[0] = 1; // BOOTREQUEST
    b[1] = 1; // Ethernet
    b[2] = 6; // MAC len
    b[4..8].copy_from_slice(&xid.to_be_bytes());
    b[10] = if ciaddr == [0; 4] { 0x80 } else { 0x00 }; // broadcast only when unbound
    b[12..16].copy_from_slice(&ciaddr);
    b[28..34].copy_from_slice(&our_mac);
    b[236..240].copy_from_slice(&[99, 130, 83, 99]); // magic cookie

    let mut pos = 240usize;
    b[pos] = 53;
    b[pos + 1] = 1;
    b[pos + 2] = msg_type;
    pos += 3;
    if req_ip != [0; 4] {
        b[pos] = 50;
        b[pos + 1] = 4;
        b[pos + 2..pos + 6].copy_from_slice(&req_ip);
        pos += 6;
    }
    if srv_id != [0; 4] {
        b[pos] = 54;
        b[pos + 1] = 4;
        b[pos + 2..pos + 6].copy_from_slice(&srv_id);
        pos += 6;
    }
    b[pos] = 55;
    b[pos + 1] = 3;
    b[pos + 2] = 1;
    b[pos + 3] = 3;
    b[pos + 4] = 6;
    pos += 5;
    b[pos] = 255;

    Some(total)
}

/// Pure in-crate self-test exercising Multi-WAN `< 2 s` failover, Starlink `5 s -> 300 s`
/// CGNAT + `/32` `192.168.100.1` dish route + `18 s` LEO handover grace + failback,
/// PPPoE secret wipe + MSS clamping, and `mbim_proto` / `pppoe_proto` codecs.
pub fn selftest_verify() -> bool {
    selftest_verify_step().is_ok()
}

/// Step-coded version of `selftest_verify` returning `Err(step)` on mismatch.
pub fn selftest_verify_step() -> Result<(), u8> {
    if !mbim_proto::selftest_verify() {
        return Err(1);
    }
    if !pppoe_proto::selftest_verify() {
        return Err(2);
    }

    let mut mgr = AfriLinkManager::new();
    mgr.enabled = true;
    let macs = [[0x52, 0x54, 0x00, 0x12, 0x00, 0x01]; MAX_WANS];
    let carriers = [true; MAX_WANS];

    // Configure eth0 as Primary PPPoE & eth1 as Backup Starlink.
    let mut secret = *b"top-secret-chap-key";
    if !mgr.start_pppoe(0, WanRole::Primary, b"isp-user", &secret, 0) {
        return Err(3);
    }
    pppoe_proto::wipe_bytes(&mut secret);
    if !mgr.configure_wan(1, WanRole::Backup, WanProfile::Starlink) {
        return Err(4);
    }

    // Bring eth0 up at IP [203, 0, 113, 10] and eth1 up at Starlink CGNAT [100, 64, 5, 10].
    mgr.set_static_ip(0, [203, 0, 113, 10], [255, 255, 255, 255], [203, 0, 113, 1], [203, 0, 113, 53], 100);
    mgr.wans[0].gw_mac = [0x02, 0xAA, 0xBB, 0xCC, 0xDD, 0x01];
    mgr.wans[0].gw_known = true;
    mgr.wans[0].pppoe.ac_mac = [0x02, 0xAA, 0xBB, 0xCC, 0xDD, 0x01];
    mgr.wans[0].pppoe.phase = PppoePhase::Established;
    mgr.wans[0].pppoe.session_id = 0x11A0;
    mgr.start_probes(0, [203, 0, 113, 1], 500, 3, 100);

    mgr.set_static_ip(1, [100, 64, 5, 10], [255, 192, 0, 0], [100, 64, 5, 1], [1, 1, 1, 1], 100);
    mgr.wans[1].gw_mac = [0x02, 0xAA, 0xBB, 0xCC, 0xDD, 0x02];
    mgr.wans[1].gw_known = true;
    mgr.start_probes(1, [100, 64, 5, 1], 500, 3, 100);

    if mgr.active_wan != Some(0) || !mgr.wans[1].cgnat_detected || mgr.starlink_dish_route().is_none() {
        return Err(5);
    }

    // Wipe creds verification
    mgr.wans[0].pppoe.wipe_creds();
    if !mgr.wans[0].pppoe.pending_secret.iter().all(|&b| b == 0) {
        return Err(6);
    }

    // Simulate dead eth0 while eth1 keeps answering probes -> failover in <= 2000 ms (3 misses * 500 ms = 1500 ms).
    let mut failed_over = false;
    for t in [100u64, 600, 1100, 1600, 2100] {
        // Answer eth1 probe cleanly at t - 10 if tx happened
        if t > 100 {
            mgr.wans[1].last_probe_rx_ms = t;
            mgr.wans[1].consec_misses = 0;
            mgr.wans[1].consec_hits += 1;
        }
        let evs = mgr.step_tick(t, &macs, &carriers, &mut |_, _| {});
        for e in evs.as_slice().iter().flatten() {
            if matches!(e, RouteEvent::Failover { from_if: 0, to_if: 1, latency_ms } if *latency_ms < 2000) {
                failed_over = true;
            }
        }
    }
    if !failed_over || mgr.active_wan != Some(1) || mgr.last_failover_latency_ms >= 2000 {
        return Err(7);
    }

    // Simulate 15 s Starlink LEO handover while active -> enters Handover at 1.5 s, holds cleanly past 15 s, recovers before 18 s.
    for step in 1..=30u64 {
        let t = 2100 + step * 500; // up to +15000 ms
        let _ = mgr.step_tick(t, &macs, &carriers, &mut |_, _| {});
        if mgr.active_wan != Some(1) {
            return Err(8);
        }
    }
    if mgr.wans[1].state != WanState::Handover {
        return Err(9);
    }
    // Probe reply arrives at +15.2 s -> recovers to Up cleanly!
    let mut decap = [0u8; 64];
    let mut reply = [0u8; 64];
    reply[12..14].copy_from_slice(&0x0800u16.to_be_bytes());
    reply[14] = 0x45;
    reply[23] = 1;
    reply[26..30].copy_from_slice(&[100, 64, 5, 1]);
    reply[30..34].copy_from_slice(&[100, 64, 5, 10]);
    reply[34] = 0; // Echo Reply
    reply[38..40].copy_from_slice(&PROBE_PING_ID.to_be_bytes());
    let (_, _, rec_evs) = mgr.on_rx_frame(1, macs[1], &reply[..42], 17_300, &mut decap, &mut |_, _| {});
    if mgr.wans[1].state != WanState::Up || mgr.wans[1].handovers_survived != 1 || rec_evs.len == 0 {
        return Err(10);
    }

    // Now test 18 s handover timeout (> 18 s -> Degraded)
    for step in 1..=42u64 {
        let t = 18_000 + step * 500;
        let _ = mgr.step_tick(t, &macs, &carriers, &mut |_, _| {});
    }
    if mgr.wans[1].state != WanState::Degraded {
        return Err(11);
    }

    // Recover eth0 (Primary) -> automatic failback (while eth1 remains Up and answering probes)
    mgr.wans[1].last_probe_rx_ms = 40_000;
    mgr.wans[1].consec_misses = 0;
    mgr.wans[1].state = WanState::Up;
    for k in 0..4u64 {
        let t = 40_100 + k * 800;
        mgr.wans[1].last_probe_rx_ms = t;
        mgr.wans[1].consec_misses = 0;
        let mut eth0_rep = [0u8; 64];
        eth0_rep[12..14].copy_from_slice(&0x0800u16.to_be_bytes());
        eth0_rep[14] = 0x45;
        eth0_rep[23] = 1;
        eth0_rep[26..30].copy_from_slice(&[203, 0, 113, 1]);
        eth0_rep[30..34].copy_from_slice(&[203, 0, 113, 10]);
        eth0_rep[34] = 0;
        eth0_rep[38..40].copy_from_slice(&PROBE_PING_ID.to_be_bytes());
        let _ = mgr.on_rx_frame(0, macs[0], &eth0_rep[..42], t, &mut decap, &mut |_, _| {});
        let _ = mgr.step_tick(t + 50, &macs, &carriers, &mut |_, _| {});
    }
    if mgr.active_wan == Some(0) && mgr.failback_count >= 1 {
        Ok(())
    } else {
        Err(12)
    }
}
