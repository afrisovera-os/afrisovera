//! Multi-NIC network interface table (`[NicSlot; MAX_NICS]`, `eth0..eth7`) (`SC-10b-net` Condition 1).
//!
//! Replaces the single-NIC `WHICH: AtomicU8` bottleneck while preserving 100% backwards
//! compatibility for `eth0` (`SLOTS[0]`) as the default primary NIC across all single-NIC suites
//! (`pc-e1000`, `pc-igb`, `pc-rtl`, `pc-usbncm`, `pc-wifi`, `pc-dira-net`, `pc-mesh-sim`, `pc-afrihost`).

use core::sync::atomic::{AtomicUsize, Ordering};

pub const MAX_NICS: usize = 8;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum DriverKind {
    None,
    VirtioPci,
    Intel,
    Realtek,
    Usb,
    Wifi,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum NicZone {
    Wan,
    Lan,
    Dmz,
}

impl NicZone {
    pub const fn name(self) -> &'static str {
        match self {
            NicZone::Wan => "wan",
            NicZone::Lan => "lan",
            NicZone::Dmz => "dmz",
        }
    }

    pub fn to_afriwall(self) -> crate::afriwall::Zone {
        match self {
            NicZone::Wan => crate::afriwall::Zone::Wan,
            NicZone::Lan | NicZone::Dmz => crate::afriwall::Zone::Lan,
        }
    }
}

#[derive(Clone, Copy)]
pub struct NicSlot {
    pub present: bool,
    pub kind: DriverKind,
    /// Driver instance index (or aux virtio index for secondary `virtio-net-pci`).
    pub unit: u8,
    pub zone: NicZone,
    pub mac: [u8; 6],
    pub ip: [u8; 4],
    pub mask: [u8; 4],
    pub mtu: u16,
    pub rx_frames: u64,
    pub tx_frames: u64,
}

impl NicSlot {
    pub const fn empty() -> Self {
        Self {
            present: false,
            kind: DriverKind::None,
            unit: 0,
            zone: NicZone::Wan,
            mac: [0; 6],
            ip: [0; 4],
            mask: [0; 4],
            mtu: 1500,
            rx_frames: 0,
            tx_frames: 0,
        }
    }
}

static mut SLOTS: [NicSlot; MAX_NICS] = [NicSlot::empty(); MAX_NICS];
static NSLOTS: AtomicUsize = AtomicUsize::new(0);
static mut LAN_IP_ASSIGNED: bool = false;

fn push_slot(kind: DriverKind, unit: u8, mac: [u8; 6]) -> Option<usize> {
    // SAFETY: single core boot discovery (or protected W7 late attach).
    unsafe {
        let n = NSLOTS.load(Ordering::Relaxed);
        if n >= MAX_NICS {
            return None;
        }
        let zone = if n == 0 { NicZone::Wan } else { NicZone::Lan };
        let (ip, mask) = if zone == NicZone::Lan && !LAN_IP_ASSIGNED {
            LAN_IP_ASSIGNED = true;
            ([192, 168, 50, 1], [255, 255, 255, 0])
        } else {
            ([0; 4], [0; 4])
        };
        SLOTS[n] = NicSlot {
            present: true,
            kind,
            unit,
            zone,
            mac,
            ip,
            mask,
            mtu: 1500,
            rx_frames: 0,
            tx_frames: 0,
        };
        NSLOTS.store(n + 1, Ordering::Release);
        Some(n)
    }
}

/// Probe and register all wired/USB/Wi-Fi NICs alongside any pre-scanned `virtio-net-pci` MACs.
/// Keeps `eth0` priority ordering identical to the single-NIC boot behavior (`Wifi (if preferred) >
/// VirtioPci 0 > Intel 0 > Realtek 0 > USB > Wifi`) while placing additional NICs into `eth1..eth7`.
pub fn init_with_virtio(virtio_macs: &[[u8; 6]]) -> bool {
    // SAFETY: boot, single core.
    unsafe {
        if NSLOTS.load(Ordering::Relaxed) > 0 {
            return true;
        }
        LAN_IP_ASSIGNED = false;
    }

    let wifi_pref = crate::wifinet::PREFERRED && crate::wifinet::init();
    if wifi_pref {
        let _ = push_slot(DriverKind::Wifi, 0, crate::wifinet::mac());
    }

    for (i, &mac) in virtio_macs.iter().enumerate() {
        let _ = push_slot(DriverKind::VirtioPci, i as u8, mac);
    }

    let n_intel = crate::e1000::init_all();
    for u in 0..n_intel {
        let _ = push_slot(DriverKind::Intel, u as u8, crate::e1000::mac_of(u));
    }

    let n_rtl = crate::rtl8169::init_all();
    for u in 0..n_rtl {
        let _ = push_slot(DriverKind::Realtek, u as u8, crate::rtl8169::mac_of(u));
    }

    for u in 0..crate::xhci::net_cap() {
        if crate::xhci::net_slot_active(u) {
            let _ = push_slot(DriverKind::Usb, u as u8, crate::xhci::net_mac_on(u));
        }
    }

    if !wifi_pref && crate::wifinet::init() {
        let _ = push_slot(DriverKind::Wifi, 0, crate::wifinet::mac());
    }

    let total = count();
    if total > 1 {
        crate::kprintln!("[nic] enumerated {} network interfaces (eth0..eth{}):", total, total - 1);
        for i in 0..total {
            if let Some(s) = slot(i) {
                crate::kprintln!(
                    "  eth{}: {} unit {} zone={} MAC {:02x}:{:02x}:{:02x}:{:02x}:{:02x}:{:02x} link={}",
                    i,
                    short_of(i),
                    s.unit,
                    s.zone.name(),
                    s.mac[0], s.mac[1], s.mac[2], s.mac[3], s.mac[4], s.mac[5],
                    if link_up_on(i) { "up" } else { "down" }
                );
            }
        }
    }
    total > 0
}

pub fn init() -> bool {
    init_with_virtio(&[])
}

pub fn count() -> usize {
    NSLOTS.load(Ordering::Acquire).min(MAX_NICS)
}

pub fn slot(idx: usize) -> Option<NicSlot> {
    if idx >= count() {
        return None;
    }
    // SAFETY: bounds checked.
    let s = unsafe { SLOTS[idx] };
    s.present.then_some(s)
}

pub fn set_mac_on(idx: usize, mac: [u8; 6]) {
    if let Some(s) = slot(idx) {
        match s.kind {
            DriverKind::Intel => { let _ = crate::e1000::set_mac_on(s.unit as usize, mac); }
            DriverKind::Realtek => { let _ = crate::rtl8169::set_mac_on(s.unit as usize, mac); }
            _ => {}
        }
        // SAFETY: single core.
        unsafe { SLOTS[idx].mac = mac };
    }
}

pub fn set_zone(idx: usize, zone: NicZone) -> bool {
    if idx >= count() {
        return false;
    }
    // SAFETY: single core.
    unsafe { SLOTS[idx].zone = zone };
    true
}

pub fn set_ip(idx: usize, ip: [u8; 4], mask: [u8; 4]) -> bool {
    if idx >= count() {
        return false;
    }
    // SAFETY: single core.
    unsafe {
        SLOTS[idx].ip = ip;
        SLOTS[idx].mask = mask;
    }
    true
}

pub fn set_mtu(idx: usize, mtu: u16) -> bool {
    if idx >= count() || mtu < 576 {
        return false;
    }
    // SAFETY: single core.
    unsafe { SLOTS[idx].mtu = mtu };
    true
}

/// Register any hot-plugged USB network adapters not yet present in `SLOTS`.
pub fn sync_usb_slots() {
    for u in 0..crate::xhci::net_cap() {
        if !crate::xhci::net_slot_active(u) {
            continue;
        }
        let already = (0..count()).any(|i| {
            slot(i).is_some_and(|s| s.kind == DriverKind::Usb && s.unit as usize == u)
        });
        if !already {
            let mac = crate::xhci::net_mac_on(u);
            if let Some(idx) = push_slot(DriverKind::Usb, u as u8, mac) {
                let _ = set_zone(idx, NicZone::Wan);
            }
        }
    }
}

pub fn find_by_zone(zone: NicZone) -> Option<usize> {
    (0..count()).find(|&i| slot(i).is_some_and(|s| s.zone == zone))
}

#[inline]
pub fn bump_rx(idx: usize) {
    if idx == 0 && crate::virtio_core::emu_active() {
        return;
    }
    if idx < count() {
        // SAFETY: single core.
        unsafe { SLOTS[idx].rx_frames += 1 };
    }
}

#[inline]
pub fn bump_tx(idx: usize) {
    if idx == 0 && crate::virtio_core::emu_active() {
        return;
    }
    if idx < count() {
        // SAFETY: single core.
        unsafe { SLOTS[idx].tx_frames += 1 };
    }
}

pub fn describe_of(idx: usize) -> &'static str {
    let Some(s) = slot(idx) else { return "nothing" };
    match s.kind {
        DriverKind::VirtioPci => "virtio-net (PCI)",
        DriverKind::Intel => "the Intel NIC (e1000)",
        DriverKind::Realtek => "the Realtek NIC (rtl)",
        DriverKind::Usb if crate::xhci::net_mbim_on(s.unit as usize) => "the USB cellular modem (CDC-MBIM, not yet tried on real hardware)",
        DriverKind::Usb if crate::xhci::net_ncm_on(s.unit as usize) => "the USB Ethernet adapter (CDC-NCM)",
        DriverKind::Usb if crate::xhci::net_rndis_on(s.unit as usize) => "the USB Ethernet adapter (RNDIS)",
        DriverKind::Usb => "the USB Ethernet adapter (CDC-ECM)",
        DriverKind::Wifi => crate::wifinet::describe(),
        DriverKind::None => "nothing",
    }
}

pub fn short_of(idx: usize) -> &'static str {
    let Some(s) = slot(idx) else { return "-" };
    match s.kind {
        DriverKind::VirtioPci => "virtio-pci",
        DriverKind::Intel => "e1000",
        DriverKind::Realtek => "rtl",
        DriverKind::Usb if crate::xhci::net_mbim_on(s.unit as usize) => "usb-mbim",
        DriverKind::Usb if crate::xhci::net_ncm_on(s.unit as usize) => "usb-ncm",
        DriverKind::Usb if crate::xhci::net_rndis_on(s.unit as usize) => "usb-rndis",
        DriverKind::Usb => "usb-ecm",
        DriverKind::Wifi => crate::wifinet::short(),
        DriverKind::None => "-",
    }
}

pub fn mac_of(idx: usize) -> [u8; 6] {
    let Some(s) = slot(idx) else { return [0; 6] };
    match s.kind {
        DriverKind::VirtioPci => s.mac,
        DriverKind::Intel => crate::e1000::mac_of(s.unit as usize),
        DriverKind::Realtek => crate::rtl8169::mac_of(s.unit as usize),
        DriverKind::Usb => crate::xhci::net_mac_on(s.unit as usize),
        DriverKind::Wifi => crate::wifinet::mac(),
        DriverKind::None => [0; 6],
    }
}

pub fn send_on(idx: usize, frame: &[u8]) -> bool {
    let Some(s) = slot(idx) else { return false };
    let ok = match s.kind {
        DriverKind::VirtioPci if s.unit == 0 => crate::virtio_core::pc_eth0_tx_raw(frame),
        DriverKind::VirtioPci => crate::virtio_core::aux_send(s.unit as usize, frame),
        DriverKind::Intel => crate::e1000::send_on(s.unit as usize, frame),
        DriverKind::Realtek => crate::rtl8169::send_on(s.unit as usize, frame),
        DriverKind::Usb => crate::xhci::net_send_on(s.unit as usize, frame),
        DriverKind::Wifi => crate::wifinet::send(frame),
        DriverKind::None => false,
    };
    if ok {
        // SAFETY: single core.
        unsafe { SLOTS[idx].tx_frames += 1 };
    }
    ok
}

pub fn rx_ready_on(idx: usize) -> bool {
    let Some(s) = slot(idx) else { return false };
    match s.kind {
        DriverKind::VirtioPci if s.unit == 0 => false, // eth0 VirtioPci is drained via NET_RX_USED in rx_demux_pump
        DriverKind::VirtioPci => crate::virtio_core::aux_rx_ready(s.unit as usize),
        DriverKind::Intel => crate::e1000::rx_ready_on(s.unit as usize),
        DriverKind::Realtek => crate::rtl8169::rx_ready_on(s.unit as usize),
        DriverKind::Usb => crate::xhci::net_rx_ready_on(s.unit as usize),
        DriverKind::Wifi => crate::wifinet::rx_ready(),
        DriverKind::None => false,
    }
}

pub fn recv_on(idx: usize, dst: &mut [u8]) -> Option<usize> {
    let s = slot(idx)?;
    let r = match s.kind {
        DriverKind::VirtioPci if s.unit == 0 => None,
        DriverKind::VirtioPci => crate::virtio_core::aux_recv(s.unit as usize, dst),
        DriverKind::Intel => crate::e1000::recv_on(s.unit as usize, dst),
        DriverKind::Realtek => crate::rtl8169::recv_on(s.unit as usize, dst),
        DriverKind::Usb => crate::xhci::net_recv_on(s.unit as usize, dst),
        DriverKind::Wifi => crate::wifinet::recv(dst),
        DriverKind::None => None,
    };
    if matches!(r, Some(n) if n > 0) {
        // SAFETY: single core.
        unsafe { SLOTS[idx].rx_frames += 1 };
    }
    r
}

pub fn link_up_on(idx: usize) -> bool {
    let Some(s) = slot(idx) else { return false };
    match s.kind {
        DriverKind::Intel => crate::e1000::link_up_on(s.unit as usize),
        DriverKind::Realtek => crate::rtl8169::link_up_on(s.unit as usize),
        DriverKind::Wifi => crate::wifinet::link_up(),
        DriverKind::VirtioPci => true,
        DriverKind::Usb => crate::xhci::net_slot_active(s.unit as usize),
        DriverKind::None => false,
    }
}

// Backwards-compatible primary `eth0` aliases used by virtio_pci.rs & pc/main.rs.
pub fn describe() -> &'static str {
    describe_of(0)
}
pub fn short() -> &'static str {
    short_of(0)
}
pub fn mac() -> [u8; 6] {
    mac_of(0)
}
pub fn send(frame: &[u8]) -> bool {
    send_on(0, frame)
}
pub fn rx_ready() -> bool {
    let Some(s) = slot(0) else { return false };
    match s.kind {
        DriverKind::Intel => crate::e1000::rx_ready_on(s.unit as usize),
        DriverKind::Realtek => crate::rtl8169::rx_ready_on(s.unit as usize),
        DriverKind::Usb => crate::xhci::net_rx_ready_on(s.unit as usize),
        DriverKind::Wifi => crate::wifinet::rx_ready(),
        _ => false,
    }
}
pub fn recv(dst: &mut [u8]) -> Option<usize> {
    let s = slot(0)?;
    let r = match s.kind {
        DriverKind::Intel => crate::e1000::recv_on(s.unit as usize, dst),
        DriverKind::Realtek => crate::rtl8169::recv_on(s.unit as usize, dst),
        DriverKind::Usb => crate::xhci::net_recv_on(s.unit as usize, dst),
        DriverKind::Wifi => crate::wifinet::recv(dst),
        _ => None,
    };
    if matches!(r, Some(n) if n > 0) {
        unsafe { SLOTS[0].rx_frames += 1 };
    }
    r
}
pub fn link_up() -> bool {
    link_up_on(0)
}

/// W7: switch active primary NIC to Wi-Fi after `wifi up` only when no NIC was chosen at boot.
pub fn set_wifi_if_none() -> bool {
    if count() != 0 {
        return false;
    }
    push_slot(DriverKind::Wifi, 0, crate::wifinet::mac()).is_some()
}

/// Switch active NIC to Wi-Fi when none was picked at boot or when the primary wired NIC has no link.
pub fn set_wifi_active() -> bool {
    if slot(0).is_some_and(|s| s.kind == DriverKind::Wifi) {
        return true;
    }
    if count() == 0 {
        return push_slot(DriverKind::Wifi, 0, crate::wifinet::mac()).is_some();
    }
    if !link_up_on(0) {
        // SAFETY: single core shell context.
        unsafe {
            SLOTS[0].kind = DriverKind::Wifi;
            SLOTS[0].unit = 0;
            SLOTS[0].mac = crate::wifinet::mac();
        }
        return true;
    }
    false
}

/// W7: restore empty slot 0 on `wifi down` if Wi-Fi was attached late.
pub fn clear_wifi_if_late() {
    if count() == 1 && slot(0).is_some_and(|s| s.kind == DriverKind::Wifi) {
        // SAFETY: single core.
        unsafe {
            SLOTS[0] = NicSlot::empty();
            NSLOTS.store(0, Ordering::Release);
        }
    }
}
