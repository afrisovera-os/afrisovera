//! Realtek wired Ethernet on the PC: multi-instance (`MAX_UNITS = 4`) across RTL8139C+,
//! RTL8111/8168/8169/8101 (100M/1G) and RTL8125/RTL8126 (2.5GbE/5GbE).
//!
//! Written clean-room from Realtek RTL8139C+, RTL8169, and RTL8125 datasheets and OpenBSD
//! `if_rge` (ISC license) register documentation. Standard `16`-byte C+ descriptors (`Desc`:
//! `opts1`, `opts2`, `addr`) are shared across all supported generations.
//!
//! Hardware differences handled cleanly via [`reg_layout`]:
//! - RTL8139C+ (`0x8139` rev `>= 0x20`): `TPPOLL = 0xD9`, `IMR/ISR = 0x3C/0x3E` (16-bit), link bit 2 negated at `0x58`.
//! - RTL8168/8169/8101: `TPPOLL = 0x38` (`0x40` `POLL_NORMAL`), `IMR/ISR = 0x3C/0x3E` (16-bit), link bit 1 at `0x6C`.
//! - RTL8125 (`10ec:8125` 2.5GbE) / RTL8126 (`10ec:8126` 5GbE): `TPPOLL = 0x0090` (`RGE_TXSTART`, bit 0),
//!   32-bit `IMR_V2 = 0x0038`, 32-bit `ISR_V2 = 0x003C` (never write `POLL_NORMAL` to `0x38`), link bit 1 at `0x6C`.
//!
//! Honest hardware status (`docs/driver-standard.md` Section 7):
//! - RTL8139C+ proved on QEMU `rtl8139`.
//! - RTL8125 / RTL8126 register layout verified by driver selftest; not yet tried on real hardware.

use crate::hwdb;
use crate::pci;
use core::ptr::{addr_of, addr_of_mut, read_volatile, write_volatile};

pub const MAX_UNITS: usize = 4;

/// The parts this driver knows (Asili v0 BINDS, pc/hwdb.rs).
pub(crate) const BINDS: &[hwdb::Part] = &[
    hwdb::pci_rev(0x10EC, 0x8139, 0x20, "RTL8139C+ (8139cp)"),
    hwdb::pci(0x10EC, 0x8168, "RTL8111/8168 (r8169)"),
    hwdb::pci(0x10EC, 0x8162, "RTL8111/8168 (r8169)"),
    hwdb::pci(0x10EC, 0x8161, "RTL8111/8168 (r8169)"),
    hwdb::pci(0x10EC, 0x8136, "RTL8101/8102/8103 (r8169)"),
    hwdb::pci(0x10EC, 0x8169, "RTL8169/8110 (r8169)"),
    hwdb::pci(0x10EC, 0x8167, "RTL8169SC/8110SC (r8169)"),
    hwdb::pci(0x10EC, 0x8125, "RTL8125 2.5GbE (rge)"),
    hwdb::pci(0x10EC, 0x8126, "RTL8126 5GbE (rge)"),
    hwdb::pci(0x10EC, 0x3000, "Killer E3000 2.5GbE (rge)"),
    hwdb::pci(0x1186, 0x4300, "D-Link DGE-528T, RTL8169 (r8169)"),
    hwdb::pci(0x1186, 0x4302, "D-Link DGE-530T, RTL8169 (r8169)"),
];

// Shared MMIO offsets across C+ / r8169 / r8125 families.
const IDR0: u64 = 0x00;
const TX_DESC_LO: u64 = 0x20;
const TX_DESC_HI: u64 = 0x24;
const CHIP_CMD: u64 = 0x37;
const INTR_MASK_V1: u64 = 0x3C;
const INTR_STATUS_V1: u64 = 0x3E;
const INTR_MASK_V2: u64 = 0x0038;
const INTR_STATUS_V2: u64 = 0x003C;
const TX_CONFIG: u64 = 0x40;
const RX_CONFIG: u64 = 0x44;
const CFG9346: u64 = 0x50;
const CPLUS_CMD: u64 = 0xE0;
const RX_DESC_LO: u64 = 0xE4;
const RX_DESC_HI: u64 = 0xE8;

const TX_POLL_8139: u64 = 0xD9;
const TX_POLL_8169: u64 = 0x38;
const TX_START_8125: u64 = 0x0090; // RGE_TXSTART (OpenBSD rge / RTL8125/8126)
const MEDIA_STATUS_8139: u64 = 0x58;
const HLT_CLK_8139: u64 = 0x5B;
const PHY_STATUS_8169: u64 = 0x6C; // bit 1: link up (shared by 8168/8169 and 8125/8126)
const RX_MAX_SIZE_8169: u64 = 0xDA;

const CMD_RESET: u8 = 1 << 4;
const CMD_RX_EN: u8 = 1 << 3;
const CMD_TX_EN: u8 = 1 << 2;
const CPLUS_RX_EN: u16 = 1 << 1;
const CPLUS_TX_EN: u16 = 1 << 0;
const POLL_NORMAL: u8 = 1 << 6;
const TXSTART_8125: u8 = 1 << 0;
const RXCFG: u32 = 7 << 13 | 7 << 8 | 1 << 3 | 1 << 1;
const TXCFG: u32 = 3 << 24 | 7 << 8;

const OWN: u32 = 1 << 31;
const EOR: u32 = 1 << 30;
const FS: u32 = 1 << 29;
const LS: u32 = 1 << 28;

const NRX: usize = 32;
const NTX: usize = 8;
const BUF: usize = 2048;
const MIN_FRAME: usize = 60;

const TXR_OFF: usize = 512;
const RXB_OFF: usize = 4096;
const TXB_OFF: usize = RXB_OFF + NRX * BUF;
const DMA_FRAMES: usize = 1 + (NRX * BUF + NTX * BUF) / 4096; // 21 frames = 84 KiB

/// Explicit MMIO layout selected per Realtek PCI device ID.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct RtlRegLayout {
    pub is_8139: bool,
    pub is_8125: bool,
    pub tppoll: u64,
    pub tppoll_val: u8,
    pub imr: u64,
    pub isr: u64,
    pub imr_is_32: bool,
}

/// Select the register layout for PCI device ID `dev_id`.
/// For `RTL8125` (`0x8125`) and `RTL8126` (`0x8126`), `TPPOLL` moves to `0x0090` (`TXSTART`)
/// and `IMR_V2`/`ISR_V2` move to 32-bit `0x0038`/`0x003C`.
pub const fn reg_layout(dev_id: u16) -> RtlRegLayout {
    if dev_id == 0x8139 {
        RtlRegLayout {
            is_8139: true,
            is_8125: false,
            tppoll: TX_POLL_8139,
            tppoll_val: POLL_NORMAL,
            imr: INTR_MASK_V1,
            isr: INTR_STATUS_V1,
            imr_is_32: false,
        }
    } else if dev_id == 0x8125 || dev_id == 0x8126 || dev_id == 0x3000 {
        RtlRegLayout {
            is_8139: false,
            is_8125: true,
            tppoll: TX_START_8125,
            tppoll_val: TXSTART_8125,
            imr: INTR_MASK_V2,
            isr: INTR_STATUS_V2,
            imr_is_32: true,
        }
    } else {
        RtlRegLayout {
            is_8139: false,
            is_8125: false,
            tppoll: TX_POLL_8169,
            tppoll_val: POLL_NORMAL,
            imr: INTR_MASK_V1,
            isr: INTR_STATUS_V1,
            imr_is_32: false,
        }
    }
}

#[derive(Clone, Copy)]
#[repr(C)]
struct Desc {
    opts1: u32,
    opts2: u32,
    addr: u64,
}
#[repr(C, align(256))]
struct RxRing([Desc; NRX]);
#[repr(C, align(256))]
struct TxRing([Desc; NTX]);

const D0: Desc = Desc { opts1: 0, opts2: 0, addr: 0 };
static mut RXR: RxRing = RxRing([D0; NRX]);
static mut TXR: TxRing = TxRing([D0; NTX]);
#[repr(C, align(2048))]
struct Bufs<const N: usize>([[u8; BUF]; N]);
static mut RXB: Bufs<NRX> = Bufs([[0; BUF]; NRX]);
static mut TXB: Bufs<NTX> = Bufs([[0; BUF]; NTX]);

#[derive(Clone, Copy)]
struct Dev {
    bar: u64,
    bar_pa: u64,
    layout: RtlRegLayout,
    rx_next: usize,
    tx_next: usize,
    mac: [u8; 6],
    name: &'static str,
    pci_at: (u8, u8, u8),
    sent: u64,
    received: u64,
    dropping: bool,
    tx_restarts: u64,
    dma_pa: usize,
}

impl Dev {
    const fn empty() -> Self {
        Self {
            bar: 0,
            bar_pa: 0,
            layout: reg_layout(0),
            rx_next: 0,
            tx_next: 0,
            mac: [0; 6],
            name: "",
            pci_at: (0, 0, 0),
            sent: 0,
            received: 0,
            dropping: false,
            tx_restarts: 0,
            dma_pa: 0,
        }
    }

    fn r8(&self, off: u64) -> u8 {
        // SAFETY: BAR mapped uncached at init.
        unsafe { read_volatile((self.bar + off) as *const u8) } // c2: an mmio::map address (virtual)
    }

    fn w8(&self, off: u64, v: u8) {
        // SAFETY: as r8.
        unsafe { write_volatile((self.bar + off) as *mut u8, v) } // c2: an mmio::map address (virtual)
    }

    fn r16(&self, off: u64) -> u16 {
        // SAFETY: as r8.
        unsafe { read_volatile((self.bar + off) as *const u16) } // c2: an mmio::map address (virtual)
    }

    fn w16(&self, off: u64, v: u16) {
        // SAFETY: as r8.
        unsafe { write_volatile((self.bar + off) as *mut u16, v) } // c2: an mmio::map address (virtual)
    }

    fn w32(&self, off: u64, v: u32) {
        // SAFETY: as r8.
        unsafe { write_volatile((self.bar + off) as *mut u32, v) } // c2: an mmio::map address (virtual)
    }

    fn mask_and_ack_irqs(&self) {
        if self.layout.imr_is_32 {
            self.w32(self.layout.imr, 0);
            self.w32(self.layout.isr, 0xFFFF_FFFF);
        } else {
            self.w16(self.layout.imr, 0);
            self.w16(self.layout.isr, 0xFFFF);
        }
    }

    fn mask_irqs(&self) {
        if self.layout.imr_is_32 {
            self.w32(self.layout.imr, 0);
        } else {
            self.w16(self.layout.imr, 0);
        }
    }

    fn link(&self) -> bool {
        if self.layout.is_8139 {
            self.r8(MEDIA_STATUS_8139) & (1 << 2) == 0
        } else {
            self.r8(PHY_STATUS_8169) & (1 << 1) != 0
        }
    }

    unsafe fn rx_desc_ptr(&self, i: usize) -> *mut Desc {
        if self.dma_pa == 0 {
            addr_of_mut!(RXR.0[i])
        } else {
            crate::mem::virt_of(self.dma_pa as u64).cast::<Desc>().add(i)
        }
    }

    unsafe fn tx_desc_ptr(&self, i: usize) -> *mut Desc {
        if self.dma_pa == 0 {
            addr_of_mut!(TXR.0[i])
        } else {
            crate::mem::virt_of(self.dma_pa as u64).add(TXR_OFF).cast::<Desc>().add(i)
        }
    }

    unsafe fn rx_buf_ptr(&self, i: usize) -> *mut u8 {
        if self.dma_pa == 0 {
            addr_of_mut!(RXB.0[i]).cast::<u8>()
        } else {
            crate::mem::virt_of((self.dma_pa + RXB_OFF + i * BUF) as u64)
        }
    }

    unsafe fn tx_buf_ptr(&self, i: usize) -> *mut u8 {
        if self.dma_pa == 0 {
            addr_of_mut!(TXB.0[i]).cast::<u8>()
        } else {
            crate::mem::virt_of((self.dma_pa + TXB_OFF + i * BUF) as u64)
        }
    }

    unsafe fn rxr_dma(&self) -> u64 {
        if self.dma_pa == 0 {
            crate::mem::dma_of_val(addr_of!(RXR))
        } else {
            crate::mem::dma_of(crate::mem::virt_of(self.dma_pa as u64), core::mem::size_of::<RxRing>())
        }
    }

    unsafe fn txr_dma(&self) -> u64 {
        if self.dma_pa == 0 {
            crate::mem::dma_of_val(addr_of!(TXR))
        } else {
            crate::mem::dma_of(crate::mem::virt_of((self.dma_pa + TXR_OFF) as u64), core::mem::size_of::<TxRing>())
        }
    }

    unsafe fn rxb_dma(&self, i: usize) -> u64 {
        if self.dma_pa == 0 {
            crate::mem::dma_of(addr_of!(RXB.0[i]), BUF)
        } else {
            crate::mem::dma_of(crate::mem::virt_of((self.dma_pa + RXB_OFF + i * BUF) as u64), BUF)
        }
    }

    unsafe fn txb_dma(&self, i: usize) -> u64 {
        if self.dma_pa == 0 {
            crate::mem::dma_of(addr_of!(TXB.0[i]), BUF)
        } else {
            crate::mem::dma_of(crate::mem::virt_of((self.dma_pa + TXB_OFF + i * BUF) as u64), BUF)
        }
    }

    unsafe fn fill_rings(&mut self) {
        for i in 0..NRX {
            let end = if i == NRX - 1 { EOR } else { 0 };
            write_volatile(
                self.rx_desc_ptr(i),
                Desc { opts1: OWN | end | BUF as u32, opts2: 0, addr: self.rxb_dma(i) },
            );
        }
        for i in 0..NTX {
            let end = if i == NTX - 1 { EOR } else { 0 };
            write_volatile(self.tx_desc_ptr(i), Desc { opts1: end, opts2: 0, addr: self.txb_dma(i) });
        }
        self.rx_next = 0;
        self.tx_next = 0;
        self.dropping = false;
    }
}

static mut DEVS: [Dev; MAX_UNITS] = [Dev::empty(); MAX_UNITS];
static mut NDEVS: usize = 0;

fn wait(ms: u64, mut done: impl FnMut() -> bool) -> bool {
    let (t0, hz) = (crate::timer::cycles(), crate::timer::hz().max(1));
    loop {
        if done() {
            return true;
        }
        if crate::timer::cycles().wrapping_sub(t0) > hz.saturating_mul(ms) / 1000 {
            return false;
        }
        core::hint::spin_loop();
    }
}

const REG_MS: u64 = 100;
const RESET_MS: u64 = 1_000;
const TX_MS: u64 = 1_000;

fn mem_bar(b: u8, d: u8, f: u8) -> u64 {
    let mut i = 0u8;
    while i < 6 {
        let v = pci::cfg_read32(b, d, f, 0x10 + i * 4);
        if v & 1 == 0 {
            let mut a = (v & !0xF) as u64;
            if v & 0x6 == 0x4 && i < 5 {
                a |= (pci::cfg_read32(b, d, f, 0x14 + i * 4) as u64) << 32;
            }
            if a != 0 {
                return a;
            }
            if v & 0x6 == 0x4 {
                i += 1;
            }
        }
        i += 1;
    }
    0
}

fn init_one(unit: usize, b: u8, d: u8, f: u8, name: &'static str, dev_id: u16) -> bool {
    let bar = mem_bar(b, d, f);
    let regs = if bar == 0 {
        None
    } else {
        crate::mmio::map(bar, 0x1000, crate::mmio::Kind::Uncached, "realtek-nic")
    };
    if regs.is_none() {
        crate::kprintln!("[rtl] {} at {:02x}:{:02x}.{} has no usable register BAR", name, b, d, f);
        return false;
    }
    let dma_pa = if unit == 0 {
        0
    } else {
        let Some(pa) = crate::frame::alloc_run(DMA_FRAMES, 4096) else {
            crate::kprintln!("[rtl] {} at {:02x}:{:02x}.{} no DMA frames", name, b, d, f);
            return false;
        };
        pa
    };
    pci::enable(b, d, f, 0x406);
    let layout = reg_layout(dev_id);
    let dv = unsafe {
        let slot = &mut (*addr_of_mut!(DEVS))[unit];
        *slot = Dev {
            bar: regs.map_or(0, |p| p as u64),
            bar_pa: bar,
            layout,
            rx_next: 0,
            tx_next: 0,
            mac: [0; 6],
            name,
            pci_at: (b, d, f),
            sent: 0,
            received: 0,
            dropping: false,
            tx_restarts: 0,
            dma_pa,
        };
        slot
    };

    dv.mask_irqs();
    dv.w8(CHIP_CMD, CMD_RESET);
    if !wait(RESET_MS, || dv.r8(CHIP_CMD) & CMD_RESET == 0) {
        crate::kprintln!("[rtl] {} did not come out of reset", name);
        *dv = Dev::empty();
        if dma_pa != 0 {
            crate::frame::free_run(dma_pa, DMA_FRAMES);
        }
        return false;
    }
    dv.mask_and_ack_irqs();
    if layout.is_8139 {
        dv.w8(HLT_CLK_8139, b'R');
    }
    let mut mac = [0u8; 6];
    for (i, m) in mac.iter_mut().enumerate() {
        *m = dv.r8(IDR0 + i as u64);
    }
    if mac == [0; 6] || mac == [0xFF; 6] {
        crate::kprintln!("[rtl] {}: no MAC address (the EEPROM left IDR0-5 empty)", name);
        *dv = Dev::empty();
        if dma_pa != 0 {
            crate::frame::free_run(dma_pa, DMA_FRAMES);
        }
        return false;
    }
    dv.mac = mac;
    let (rxa, txa) = unsafe {
        dv.fill_rings();
        core::sync::atomic::fence(core::sync::atomic::Ordering::SeqCst);
        (dv.rxr_dma(), dv.txr_dma())
    };
    dv.w8(CFG9346, 0xC0);
    if layout.is_8139 {
        dv.w16(CPLUS_CMD, dv.r16(CPLUS_CMD) | CPLUS_RX_EN | CPLUS_TX_EN);
    } else {
        dv.w16(RX_MAX_SIZE_8169, BUF as u16);
    }
    dv.w32(TX_DESC_HI, (txa >> 32) as u32);
    dv.w32(TX_DESC_LO, txa as u32);
    dv.w32(RX_DESC_HI, (rxa >> 32) as u32);
    dv.w32(RX_DESC_LO, rxa as u32);
    dv.w32(RX_CONFIG, RXCFG);
    dv.w32(TX_CONFIG, TXCFG);
    dv.w8(CFG9346, 0x00);
    dv.w8(CHIP_CMD, CMD_RX_EN | CMD_TX_EN);
    dv.w32(RX_CONFIG, RXCFG);
    dv.w32(TX_CONFIG, TXCFG);
    if dv.r8(CHIP_CMD) & (CMD_RX_EN | CMD_TX_EN) != CMD_RX_EN | CMD_TX_EN {
        crate::kprintln!("[rtl] {}: receiver and transmitter did not switch on", name);
        *dv = Dev::empty();
        if dma_pa != 0 {
            crate::frame::free_run(dma_pa, DMA_FRAMES);
        }
        return false;
    }
    let (t0, hz) = (crate::timer::cycles(), crate::timer::hz().max(1));
    while !dv.link() && crate::timer::cycles() - t0 < 5 * hz {
        core::hint::spin_loop();
    }
    if layout.is_8125 {
        crate::kprintln!(
            "[rtl] {} at {:02x}:{:02x}.{}, MAC {:02x}:{:02x}:{:02x}:{:02x}:{:02x}:{:02x}, link {} (not yet tried on real hardware)",
            name, b, d, f, mac[0], mac[1], mac[2], mac[3], mac[4], mac[5],
            if dv.link() { "up" } else { "down" }
        );
    } else {
        crate::kprintln!(
            "[rtl] {} at {:02x}:{:02x}.{}, MAC {:02x}:{:02x}:{:02x}:{:02x}:{:02x}:{:02x}, link {}",
            name, b, d, f, mac[0], mac[1], mac[2], mac[3], mac[4], mac[5],
            if dv.link() { "up" } else { "down" }
        );
    }
    true
}

/// Probe and initialize up to `MAX_UNITS` Realtek NICs on PCI buses `0..8`.
pub fn init_all() -> usize {
    // SAFETY: boot, single core.
    if unsafe { NDEVS } > 0 {
        return unsafe { NDEVS };
    }
    let mut found = [(0u8, 0u8, 0u8, "", 0u16); MAX_UNITS];
    let mut nf = 0usize;
    let _ = pci::find_by(8, |b, d, f, id| {
        if let Some(p) = hwdb::pci_part(BINDS, b, d, f, id) {
            if nf < MAX_UNITS {
                found[nf] = (b, d, f, p.name, (id >> 16) as u16);
                nf += 1;
            }
        }
        nf >= MAX_UNITS
    });
    let mut active = 0usize;
    for &(b, d, f, name, dev_id) in &found[..nf] {
        if init_one(active, b, d, f, name, dev_id) {
            active += 1;
        }
    }
    // SAFETY: boot, single core.
    unsafe { NDEVS = active };
    active
}

pub fn init() -> bool {
    init_all() > 0
}

pub fn count() -> usize {
    // SAFETY: boot-time state.
    unsafe { NDEVS }
}

pub fn mac_of(unit: usize) -> [u8; 6] {
    // SAFETY: boot-time state.
    unsafe { if unit < NDEVS { DEVS[unit].mac } else { [0; 6] } }
}

pub fn mac() -> [u8; 6] {
    mac_of(0)
}

/// Update cached/hardware MAC (`IDR0..5`) on unit `unit` for privacy MAC rotation.
pub fn set_mac_on(unit: usize, mac: [u8; 6]) -> bool {
    // SAFETY: single core.
    unsafe {
        if unit >= NDEVS || DEVS[unit].bar == 0 {
            return false;
        }
        let dv = &mut DEVS[unit];
        dv.w8(CFG9346, 0xC0);
        dv.w32(0x00, u32::from_le_bytes([mac[0], mac[1], mac[2], mac[3]]));
        let lo = u16::from_le_bytes([mac[4], mac[5]]) as u32;
        dv.w32(0x04, lo);
        dv.w8(CFG9346, 0x00);
        dv.mac = mac;
        true
    }
}

pub fn link_up_on(unit: usize) -> bool {
    // SAFETY: scalar read.
    unsafe { unit < NDEVS && DEVS[unit].bar != 0 && DEVS[unit].link() }
}

pub fn link_up() -> bool {
    link_up_on(0)
}

unsafe fn restart_unit(dv: &mut Dev) -> bool {
    dv.w8(CHIP_CMD, 0);
    wait(REG_MS, || dv.r8(CHIP_CMD) & (CMD_RX_EN | CMD_TX_EN) == 0);
    dv.fill_rings();
    dv.tx_restarts += 1;
    core::sync::atomic::fence(core::sync::atomic::Ordering::SeqCst);
    let (rxa, txa) = (dv.rxr_dma(), dv.txr_dma());
    dv.w8(CFG9346, 0xC0);
    dv.w32(TX_DESC_HI, (txa >> 32) as u32);
    dv.w32(TX_DESC_LO, txa as u32);
    dv.w32(RX_DESC_HI, (rxa >> 32) as u32);
    dv.w32(RX_DESC_LO, rxa as u32);
    dv.w8(CFG9346, 0x00);
    dv.w8(CHIP_CMD, CMD_RX_EN | CMD_TX_EN);
    dv.w32(RX_CONFIG, RXCFG);
    dv.w32(TX_CONFIG, TXCFG);
    dv.r8(CHIP_CMD) & (CMD_RX_EN | CMD_TX_EN) == CMD_RX_EN | CMD_TX_EN
}

pub fn send_on(unit: usize, frame: &[u8]) -> bool {
    // SAFETY: single core; unit < NDEVS bounds checked.
    unsafe {
        if unit >= NDEVS || frame.len() > BUF {
            return false;
        }
        let dv = &mut (*addr_of_mut!(DEVS))[unit];
        if dv.bar == 0 {
            return false;
        }
        let i = dv.tx_next;
        let dsc = dv.tx_desc_ptr(i);
        if !wait(TX_MS, || read_volatile(addr_of!((*dsc).opts1)) & OWN == 0) {
            crate::kprintln!(
                "[rtl] transmit ring stuck (link {}): dropping the {} queued frames and restarting both rings",
                if dv.link() { "up" } else { "down" },
                NTX
            );
            let ok = restart_unit(dv);
            crate::kprintln!(
                "[rtl] {}",
                if ok { "transmit and receive rings ready again" } else { "receiver and transmitter did not switch on again after the restart" }
            );
            return false;
        }
        let buf = dv.tx_buf_ptr(i);
        core::ptr::copy_nonoverlapping(frame.as_ptr(), buf, frame.len());
        let n = frame.len().max(MIN_FRAME);
        if n > frame.len() {
            core::ptr::write_bytes(buf.add(frame.len()), 0, n - frame.len());
        }
        let end = if i == NTX - 1 { EOR } else { 0 };
        write_volatile(addr_of_mut!((*dsc).addr), dv.txb_dma(i));
        write_volatile(addr_of_mut!((*dsc).opts2), 0);
        core::sync::atomic::fence(core::sync::atomic::Ordering::SeqCst);
        write_volatile(addr_of_mut!((*dsc).opts1), OWN | end | FS | LS | n as u32);
        dv.tx_next = (i + 1) % NTX;
        core::sync::atomic::fence(core::sync::atomic::Ordering::SeqCst);
        dv.w8(dv.layout.tppoll, dv.layout.tppoll_val);
        dv.sent += 1;
        true
    }
}

pub fn send(frame: &[u8]) -> bool {
    send_on(0, frame)
}

pub fn recv_on(unit: usize, dst: &mut [u8]) -> Option<usize> {
    // SAFETY: single core; unit < NDEVS checked.
    unsafe {
        if unit >= NDEVS {
            return None;
        }
        let dv = &mut (*addr_of_mut!(DEVS))[unit];
        if dv.bar == 0 {
            return None;
        }
        let i = dv.rx_next;
        let dsc = dv.rx_desc_ptr(i);
        let st = read_volatile(addr_of!((*dsc).opts1));
        if st & OWN != 0 {
            return None;
        }
        core::sync::atomic::fence(core::sync::atomic::Ordering::SeqCst);
        let (mask, err) = if dv.layout.is_8139 { (0x1FFF, 1u32 << 20) } else { (0x3FFF, 1u32 << 21) };
        let len = ((st & mask) as usize).saturating_sub(4);
        let whole = st & FS != 0 && st & LS != 0 && st & err == 0 && !dv.dropping && len > 0;
        dv.dropping = st & LS == 0;
        let n = len.min(dst.len());
        if whole {
            core::ptr::copy_nonoverlapping(dv.rx_buf_ptr(i), dst.as_mut_ptr(), n);
        }
        let end = if i == NRX - 1 { EOR } else { 0 };
        write_volatile(addr_of_mut!((*dsc).addr), dv.rxb_dma(i));
        write_volatile(addr_of_mut!((*dsc).opts2), 0);
        core::sync::atomic::fence(core::sync::atomic::Ordering::SeqCst);
        write_volatile(addr_of_mut!((*dsc).opts1), OWN | end | BUF as u32);
        dv.rx_next = (i + 1) % NRX;
        if whole {
            dv.received += 1;
            Some(n)
        } else {
            Some(0)
        }
    }
}

pub fn recv(dst: &mut [u8]) -> Option<usize> {
    recv_on(0, dst)
}

pub fn rx_ready_on(unit: usize) -> bool {
    // SAFETY: volatile read of descriptor opts1.
    unsafe {
        if unit >= NDEVS || DEVS[unit].bar == 0 {
            return false;
        }
        let dv = &DEVS[unit];
        read_volatile(addr_of!((*dv.rx_desc_ptr(dv.rx_next)).opts1)) & OWN == 0
    }
}

pub fn rx_ready() -> bool {
    rx_ready_on(0)
}

fn dma_check_unit(dv: &Dev) -> (usize, usize, &'static str) {
    let mut bad = (0usize, "");
    let mut see = |name: &'static str, at: Result<u64, &'static str>, len: u64, align: u64| {
        let (ok, why) = match at {
            Ok(a) => (a % align == 0 && (if align == 8 { a >> 12 == (a + len - 1) >> 12 } else { true }), name),
            Err(why) => (false, why),
        };
        if !ok {
            if bad.0 == 0 {
                bad.1 = why;
            }
            bad.0 += 1;
        }
    };
    unsafe {
        see("the receive ring", crate::mem::dma_check_of(dv.rx_desc_ptr(0), core::mem::size_of::<RxRing>()), core::mem::size_of::<RxRing>() as u64, 256);
        see("the transmit ring", crate::mem::dma_check_of(dv.tx_desc_ptr(0), core::mem::size_of::<TxRing>()), core::mem::size_of::<TxRing>() as u64, 256);
        for i in 0..NRX {
            see("a receive buffer", crate::mem::dma_check_of(dv.rx_buf_ptr(i), BUF), BUF as u64, 8);
        }
        for i in 0..NTX {
            see("a transmit buffer", crate::mem::dma_check_of(dv.tx_buf_ptr(i), BUF), BUF as u64, 8);
        }
    }
    (bad.0, 2 + NRX + NTX, bad.1)
}

pub fn list() {
    // SAFETY: scalar reads.
    let n = unsafe { NDEVS };
    if n == 0 {
        crate::kprintln!("rtl: no Realtek wired NIC (RTL8111/8168, RTL8101, RTL8169, RTL8125, RTL8126, RTL8139C+)");
        return;
    }
    for u in 0..n {
        let dv = unsafe { DEVS[u] };
        let (b, d, f) = dv.pci_at;
        let m = dv.mac;
        let note = if dv.layout.is_8125 { " [not yet tried on real hardware]" } else { "" };
        if u == 0 {
            crate::kprintln!(
                "rtl: {} at {:02x}:{:02x}.{} registers {:#x}, MAC {:02x}:{:02x}:{:02x}:{:02x}:{:02x}:{:02x}, link {}{}",
                dv.name, b, d, f, dv.bar_pa, m[0], m[1], m[2], m[3], m[4], m[5], if link_up_on(u) { "up" } else { "down" }, note
            );
        } else {
            crate::kprintln!(
                "rtl[{}]: {} at {:02x}:{:02x}.{} registers {:#x}, MAC {:02x}:{:02x}:{:02x}:{:02x}:{:02x}:{:02x}, link {}{}",
                u, dv.name, b, d, f, dv.bar_pa, m[0], m[1], m[2], m[3], m[4], m[5], if link_up_on(u) { "up" } else { "down" }, note
            );
        }
        crate::kprintln!("  frames sent {}, received {}", dv.sent, dv.received);
        if dv.tx_restarts > 0 {
            crate::kprintln!("  ring restarts after the transmit ring stopped moving: {}", dv.tx_restarts);
        }
        let (bad, total, first) = dma_check_unit(&dv);
        if bad == 0 {
            crate::kprintln!(
                "  memory: all {} rings and buffers inside their limits (rings 256-byte aligned, buffers 8-byte aligned in one 4 KiB page)",
                total
            );
        } else {
            crate::kprintln!("  memory: {} of {} rings and buffers outside their limits (first: {})", bad, total, first);
        }
    }
}

/// Self-test verifying `RTL8125`/`RTL8126` 16-byte descriptors and moved MMIO offsets
/// (`TPPOLL = 0x0090`, 32-bit `IMR_V2 = 0x0038`, 32-bit `ISR_V2 = 0x003C`).
pub fn selftest() -> bool {
    let l8125 = reg_layout(0x8125);
    let l8126 = reg_layout(0x8126);
    let l8168 = reg_layout(0x8168);
    let l8139 = reg_layout(0x8139);
    let ok = core::mem::size_of::<Desc>() == 16
        && l8125.is_8125
        && !l8125.is_8139
        && l8125.tppoll == 0x0090
        && l8125.tppoll_val == 0x01
        && l8125.imr == 0x0038
        && l8125.isr == 0x003C
        && l8125.imr_is_32
        && l8125.tppoll != l8125.imr
        && l8126 == l8125
        && !l8168.is_8125
        && l8168.tppoll == 0x0038
        && l8168.tppoll_val == 0x40
        && l8168.imr == 0x003C
        && l8168.isr == 0x003E
        && !l8168.imr_is_32
        && l8139.is_8139
        && l8139.tppoll == 0x00D9
        && reg_layout(0x3000) == l8125
        && reg_layout(0x8162) == l8168
        && BINDS.iter().any(|p| matches!(p.bind, hwdb::Bind::PciId { vendor: 0x10EC, device: 0x8125, .. }))
        && BINDS.iter().any(|p| matches!(p.bind, hwdb::Bind::PciId { vendor: 0x10EC, device: 0x8126, .. }))
        && BINDS.iter().any(|p| matches!(p.bind, hwdb::Bind::PciId { vendor: 0x10EC, device: 0x3000, .. }))
        && BINDS.iter().any(|p| matches!(p.bind, hwdb::Bind::PciId { vendor: 0x10EC, device: 0x8162, .. }));
    crate::kprintln!(
        "[rtl] selftest (8125/8126 rge layout, 16-byte Desc, TPPOLL=0x90 IMR_V2=0x38 ISR_V2=0x3C): {}",
        if ok { "PASS" } else { "FAIL" }
    );
    ok
}

pub fn unit_name(unit: usize) -> &'static str {
    // SAFETY: boot-time state.
    unsafe { if unit < NDEVS { DEVS[unit].name } else { "" } }
}

pub fn present() -> bool {
    // SAFETY: scalar read.
    unsafe { NDEVS > 0 }
}

pub fn at() -> Option<(u8, u8, u8)> {
    // SAFETY: scalar reads of boot-time state.
    unsafe { (NDEVS > 0).then_some(DEVS[0].pci_at) }
}

pub fn controllers() -> ([(u8, u8, u8); MAX_UNITS], usize) {
    let mut out = [(0u8, 0u8, 0u8); MAX_UNITS];
    // SAFETY: boot-time state.
    let n = unsafe { NDEVS };
    for i in 0..n {
        out[i] = unsafe { DEVS[i].pci_at };
    }
    (out, n)
}
