//! Intel e1000 / e1000e / igb / igc wired Ethernet on the PC: multi-instance (`MAX_UNITS = 4`).
//!
//! Unit 0 uses the image's static rings and buffers (`0` extra `.bss` for single-NIC VMs);
//! additional Intel PCI NICs (units `1..MAX_UNITS`) allocate their `84 KiB` DMA region lazily
//! from the `< 4 GiB` `frame::alloc_run` pool so multi-NIC setups satisfy `mem::dma_check_of`.
//! Intel 8254x/82574/82576/I225 software developer's manuals: registers, descriptors, and MDIC.

use crate::hwdb;
use crate::pci;
use core::ptr::{addr_of, addr_of_mut, read_volatile, write_volatile};

pub const MAX_UNITS: usize = 4;

/// The parts this driver knows (Asili v0 BINDS, pc/hwdb.rs).
pub(crate) const BINDS: &[hwdb::Part] = &[
    hwdb::pci(0x8086, 0x100E, "82540EM (e1000)"),
    hwdb::pci(0x8086, 0x100F, "82545EM (e1000)"),
    hwdb::pci(0x8086, 0x10D3, "82574L (e1000e)"),
    hwdb::pci(0x8086, 0x10F5, "82567LM (e1000e)"),
    hwdb::pci(0x8086, 0x1502, "82579LM (e1000e)"),
    hwdb::pci(0x8086, 0x153A, "I217-LM (e1000e)"),
    hwdb::pci(0x8086, 0x15A3, "I218-V (e1000e)"),
    // I219 (2015 onwards: most Intel laptops and desktops); LM and V variants by chipset
    hwdb::pci(0x8086, 0x156F, "I219-LM (e1000e)"),
    hwdb::pci(0x8086, 0x1570, "I219-V (e1000e)"),
    hwdb::pci(0x8086, 0x15B7, "I219-LM (e1000e)"),
    hwdb::pci(0x8086, 0x15B8, "I219-V (e1000e)"),
    hwdb::pci(0x8086, 0x15BB, "I219-LM (e1000e)"),
    hwdb::pci(0x8086, 0x15BC, "I219-V (e1000e)"),
    hwdb::pci(0x8086, 0x15BD, "I219-LM (e1000e)"),
    hwdb::pci(0x8086, 0x15BE, "I219-V (e1000e)"),
    hwdb::pci(0x8086, 0x15D7, "I219-LM (e1000e)"),
    hwdb::pci(0x8086, 0x15D8, "I219-V (e1000e)"),
    hwdb::pci(0x8086, 0x15E3, "I219-LM (e1000e)"),
    hwdb::pci(0x8086, 0x15D6, "I219-V (e1000e)"),
    hwdb::pci(0x8086, 0x0D4E, "I219-LM (e1000e)"),
    hwdb::pci(0x8086, 0x0D4F, "I219-V (e1000e)"),
    hwdb::pci(0x8086, 0x0D4C, "I219-LM (e1000e)"),
    hwdb::pci(0x8086, 0x0D4D, "I219-V (e1000e)"),
    hwdb::pci(0x8086, 0x0D53, "I219-LM (e1000e)"),
    hwdb::pci(0x8086, 0x0D55, "I219-V (e1000e)"),
    hwdb::pci(0x8086, 0x15FB, "I219-LM (e1000e)"),
    hwdb::pci(0x8086, 0x15FC, "I219-V (e1000e)"),
    // Alder / Raptor / Meteor Lake I219 variants
    hwdb::pci(0x8086, 0x1A1C, "I219-LM (e1000e)"),
    hwdb::pci(0x8086, 0x1A1D, "I219-V (e1000e)"),
    hwdb::pci(0x8086, 0x1A1E, "I219-LM (e1000e)"),
    hwdb::pci(0x8086, 0x1A1F, "I219-V (e1000e)"),
    hwdb::pci(0x8086, 0x0DC5, "I219-LM (e1000e)"),
    hwdb::pci(0x8086, 0x0DC6, "I219-V (e1000e)"),
    hwdb::pci(0x8086, 0x0DC7, "I219-LM (e1000e)"),
    hwdb::pci(0x8086, 0x0DC8, "I219-V (e1000e)"),
    hwdb::pci(0x8086, 0x550A, "I219-LM (e1000e)"),
    hwdb::pci(0x8086, 0x550B, "I219-V (e1000e)"),
    hwdb::pci(0x8086, 0x550C, "I219-LM (e1000e)"),
    hwdb::pci(0x8086, 0x550D, "I219-V (e1000e)"),
    // igb / igc family: advanced descriptors, rings at 0xC000 / 0xE000
    hwdb::pci(0x8086, 0x10C9, "82576 (igb)"),
    hwdb::pci(0x8086, 0x150E, "82580 (igb)"),
    hwdb::pci(0x8086, 0x1521, "I350 (igb)"),
    hwdb::pci(0x8086, 0x1533, "I210 (igb)"),
    hwdb::pci(0x8086, 0x1536, "I210 (igb)"),
    hwdb::pci(0x8086, 0x157B, "I210 (igb)"),
    hwdb::pci(0x8086, 0x1539, "I211 (igb)"),
    hwdb::pci(0x8086, 0x15F2, "I225-LM (igc)"),
    hwdb::pci(0x8086, 0x15F3, "I225-V (igc)"),
    hwdb::pci(0x8086, 0x15F8, "I225-I (igc)"),
    hwdb::pci(0x8086, 0x125B, "I226-LM (igc)"),
    hwdb::pci(0x8086, 0x125C, "I226-V (igc)"),
    hwdb::pci(0x8086, 0x125D, "I226-IT (igc)"),
];

fn advanced(name: &str) -> bool {
    name.ends_with("(igb)") || name.ends_with("(igc)")
}

const CTRL: u64 = 0x0000;
const STATUS: u64 = 0x0008;
const IMC: u64 = 0x00D8;
const RCTL: u64 = 0x0100;
const TCTL: u64 = 0x0400;
const TIPG: u64 = 0x0410;
const RDBAL: u64 = 0x2800;
const RDBAH: u64 = 0x2804;
const RDLEN: u64 = 0x2808;
const RDH: u64 = 0x2810;
const RDT: u64 = 0x2818;
const TDBAL: u64 = 0x3800;
const TDBAH: u64 = 0x3804;
const TDLEN: u64 = 0x3808;
const TDH: u64 = 0x3810;
const TDT: u64 = 0x3818;
const MTA: u64 = 0x5200;
const EERD: u64 = 0x0014;
const RAL0: u64 = 0x5400;
const RAH0: u64 = 0x5404;
// igb/igc only
const MDIC: u64 = 0x0020;
const EIMC: u64 = 0x1528;
const SRRCTL: u64 = 0xC00C;
const RXDCTL: u64 = 0xC028;
const TXDCTL: u64 = 0xE028;
const QUEUE_ENABLE: u32 = 1 << 25;
const SRRCTL_ADV_ONEBUF: u32 = 1 << 25;
const ADV_DTYP_DATA: u64 = 0b0011 << 20;
const ADV_DEXT: u64 = 1 << 29;
const RXE: u32 = 1 << 31;

const CTRL_SLU: u32 = 1 << 6;
const CTRL_ASDE: u32 = 1 << 5;
const CTRL_RST: u32 = 1 << 26;
const RCTL_EN: u32 = 1 << 1;
const RCTL_BAM: u32 = 1 << 15;
const RCTL_SECRC: u32 = 1 << 26;
const TCTL_EN: u32 = 1 << 1;
const TCTL_PSP: u32 = 1 << 3;
const DD: u8 = 1 << 0;
const EOP: u8 = 1 << 1;
const CMD_EOP: u8 = 1 << 0;
const CMD_IFCS: u8 = 1 << 1;
const CMD_RS: u8 = 1 << 3;

const NRX: usize = 32;
const NTX: usize = 8;
const BUF: usize = 2048;
/// Page layout inside dynamic `frame::alloc_run(DMA_FRAMES, 4096)` for units `1..MAX_UNITS`:
/// frame 0 offset 0 = RxRing (`512` B), offset 512 = TxRing (`128` B);
/// frames 1..17 = RXB (`32 * 2048 B`); frames 17..21 = TXB (`8 * 2048 B`).
const TXR_OFF: usize = 512;
const RXB_OFF: usize = 4096;
const TXB_OFF: usize = RXB_OFF + NRX * BUF;
const DMA_FRAMES: usize = 1 + (NRX * BUF + NTX * BUF) / 4096; // 21 frames = 84 KiB

#[derive(Clone, Copy)]
#[repr(C)]
struct RxDesc {
    addr: u64,
    len: u16,
    csum: u16,
    status: u8,
    errors: u8,
    special: u16,
}
#[derive(Clone, Copy)]
#[repr(C)]
struct TxDesc {
    addr: u64,
    len: u16,
    cso: u8,
    cmd: u8,
    status: u8,
    css: u8,
    special: u16,
}
#[repr(C, align(128))]
struct RxRing([RxDesc; NRX]);
#[repr(C, align(128))]
struct TxRing([TxDesc; NTX]);

const RX0: RxDesc = RxDesc { addr: 0, len: 0, csum: 0, status: 0, errors: 0, special: 0 };
const TX0: TxDesc = TxDesc { addr: 0, len: 0, cso: 0, cmd: 0, status: 0, css: 0, special: 0 };
static mut RXR: RxRing = RxRing([RX0; NRX]);
static mut TXR: TxRing = TxRing([TX0; NTX]);
#[repr(C, align(2048))]
struct Bufs<const N: usize>([[u8; BUF]; N]);
static mut RXB: Bufs<NRX> = Bufs([[0; BUF]; NRX]);
static mut TXB: Bufs<NTX> = Bufs([[0; BUF]; NTX]);

#[derive(Clone, Copy)]
struct Dev {
    bar: u64,
    bar_pa: u64,
    adv: bool,
    rx_next: usize,
    tx_next: usize,
    mac: [u8; 6],
    name: &'static str,
    pci_at: (u8, u8, u8),
    sent: u64,
    received: u64,
    dropping: bool,
    tx_restarts: u64,
    /// `0` for unit 0 (static rings/buffers); physical base from `frame::alloc_run` for extra units.
    dma_pa: usize,
}

impl Dev {
    const fn empty() -> Self {
        Self {
            bar: 0,
            bar_pa: 0,
            adv: false,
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

    fn q(&self, off: u64) -> u64 {
        match off {
            0x2800..=0x28FF if self.adv => off - 0x2800 + 0xC000,
            0x3800..=0x38FF if self.adv => off - 0x3800 + 0xE000,
            _ => off,
        }
    }

    fn r(&self, off: u64) -> u32 {
        // SAFETY: BAR0 mapped uncached at init.
        unsafe { read_volatile((self.bar + self.q(off)) as *const u32) } // c2: an mmio::map address (virtual)
    }

    fn w(&self, off: u64, v: u32) {
        // SAFETY: as r.
        unsafe { write_volatile((self.bar + self.q(off)) as *mut u32, v) } // c2: an mmio::map address (virtual)
    }

    unsafe fn rx_desc_ptr(&self, i: usize) -> *mut RxDesc {
        if self.dma_pa == 0 {
            addr_of_mut!(RXR.0[i])
        } else {
            crate::mem::virt_of(self.dma_pa as u64).cast::<RxDesc>().add(i)
        }
    }

    unsafe fn tx_desc_ptr(&self, i: usize) -> *mut TxDesc {
        if self.dma_pa == 0 {
            addr_of_mut!(TXR.0[i])
        } else {
            crate::mem::virt_of(self.dma_pa as u64).add(TXR_OFF).cast::<TxDesc>().add(i)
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

    unsafe fn rx_state(&self, i: usize) -> (bool, bool, bool, usize) {
        let dsc = self.rx_desc_ptr(i);
        if self.adv {
            let q1 = read_volatile(dsc.cast::<u64>().add(1));
            let st = q1 as u32;
            (st & 1 != 0, st & 2 != 0, st & RXE != 0, (q1 >> 32) as u16 as usize)
        } else {
            let st = read_volatile(addr_of!((*dsc).status));
            let bad = read_volatile(addr_of!((*dsc).errors)) != 0;
            (st & DD != 0, st & EOP != 0, bad, usize::from(read_volatile(addr_of!((*dsc).len))))
        }
    }
}

static mut DEVS: [Dev; MAX_UNITS] = [Dev::empty(); MAX_UNITS];
static mut NDEVS: usize = 0;

const REG_MS: u64 = 100;
const RESET_MS: u64 = 1_000;
const TX_MS: u64 = 1_000;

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

fn phy_power_up(dv: &Dev) {
    let mdic = |op: u32, reg: u32, data: u32| -> Option<u32> {
        dv.w(MDIC, data & 0xFFFF | reg << 16 | 1 << 21 | op << 26);
        if !wait(REG_MS, || dv.r(MDIC) & 1 << 28 != 0) || dv.r(MDIC) & 1 << 30 != 0 {
            return None;
        }
        Some(dv.r(MDIC) & 0xFFFF)
    };
    if let Some(bmcr) = mdic(2, 0, 0) {
        let _ = mdic(1, 0, bmcr & !(1 << 11) | 1 << 12 | 1 << 9);
    }
}

fn init_one(unit: usize, b: u8, d: u8, f: u8, name: &'static str) -> bool {
    let bar = pci::bar_mem(b, d, f, 0);
    let regs = if bar == 0 {
        None
    } else {
        crate::mmio::map(bar, 0x20000, crate::mmio::Kind::Uncached, "intel-e1000")
    };
    if regs.is_none() {
        crate::kprintln!("[e1000] {} at {:02x}:{:02x}.{} has no usable BAR0", name, b, d, f);
        return false;
    }
    let dma_pa = if unit == 0 {
        0
    } else {
        let Some(pa) = crate::frame::alloc_run(DMA_FRAMES, 4096) else {
            crate::kprintln!("[e1000] {} at {:02x}:{:02x}.{} no DMA frames", name, b, d, f);
            return false;
        };
        pa
    };
    pci::enable(b, d, f, 0x406);
    let adv = advanced(name);
    let dv = unsafe {
        let slot = &mut (*addr_of_mut!(DEVS))[unit];
        *slot = Dev {
            bar: regs.map_or(0, |p| p as u64),
            bar_pa: bar,
            adv,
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

    dv.w(IMC, 0xFFFF_FFFF);
    dv.w(CTRL, dv.r(CTRL) | CTRL_RST);
    if !wait(RESET_MS, || dv.r(CTRL) & CTRL_RST == 0) {
        crate::kprintln!("[e1000] {} did not come out of reset", name);
        *dv = Dev::empty();
        if dma_pa != 0 {
            crate::frame::free_run(dma_pa, DMA_FRAMES);
        }
        return false;
    }
    dv.w(IMC, 0xFFFF_FFFF);
    if adv {
        let (t0, hz) = (crate::timer::cycles(), crate::timer::hz().max(1));
        while crate::timer::cycles() - t0 < hz / 50 {
            core::hint::spin_loop();
        }
        dv.w(EIMC, 0xFFFF_FFFF);
        phy_power_up(dv);
    }
    dv.w(CTRL, dv.r(CTRL) | CTRL_SLU | CTRL_ASDE);
    for i in 0..128 {
        dv.w(MTA + i * 4, 0);
    }
    let (lo, hi) = (dv.r(RAL0), dv.r(RAH0));
    let mut mac = [lo as u8, (lo >> 8) as u8, (lo >> 16) as u8, (lo >> 24) as u8, hi as u8, (hi >> 8) as u8];
    if mac == [0; 6] {
        let dev_id = (pci::cfg_read32(b, d, f, 0) >> 16) as u16;
        let (shift, done) = match dev_id {
            0x100E | 0x100F => (8, 1u32 << 4),
            0x10D3 | 0x10C9 => (2, 1u32 << 1),
            _ => (0, 0),
        };
        let mut ok = done != 0;
        for word in 0..3u32 {
            if !ok {
                break;
            }
            dv.w(EERD, word << shift | 1);
            ok = wait(REG_MS, || dv.r(EERD) & done != 0);
            let v = dv.r(EERD) >> 16;
            mac[word as usize * 2] = v as u8;
            mac[word as usize * 2 + 1] = (v >> 8) as u8;
        }
        if !ok || mac == [0; 6] {
            crate::kprintln!("[e1000] {}: no MAC address (RAL0 empty, EEPROM unreadable)", name);
            *dv = Dev::empty();
            if dma_pa != 0 {
                crate::frame::free_run(dma_pa, DMA_FRAMES);
            }
            return false;
        }
        dv.w(RAL0, u32::from_le_bytes([mac[0], mac[1], mac[2], mac[3]]));
        crate::kprintln!("[e1000] {}: MAC read from the EEPROM", name);
    }
    dv.w(RAH0, u32::from_le_bytes([mac[4], mac[5], 0, 0]) | 1 << 31);
    dv.mac = mac;

    let (rxa, txa) = unsafe {
        for i in 0..NRX {
            write_volatile(dv.rx_desc_ptr(i), RxDesc { addr: dv.rxb_dma(i), ..RX0 });
        }
        for i in 0..NTX {
            write_volatile(dv.tx_desc_ptr(i), TxDesc { addr: dv.txb_dma(i), status: DD, ..TX0 });
        }
        (dv.rxr_dma(), dv.txr_dma())
    };
    if adv {
        dv.w(RXDCTL, 0);
        dv.w(TXDCTL, 0);
    }
    dv.w(RDBAL, rxa as u32);
    dv.w(RDBAH, (rxa >> 32) as u32);
    dv.w(RDLEN, (NRX * 16) as u32);
    dv.w(RDH, 0);
    if adv {
        dv.w(SRRCTL, SRRCTL_ADV_ONEBUF | (BUF / 1024) as u32);
        dv.w(RXDCTL, QUEUE_ENABLE | 1 << 16);
        if !wait(REG_MS, || dv.r(RXDCTL) & QUEUE_ENABLE != 0) {
            crate::kprintln!("[e1000] {}: receive queue did not switch on", name);
            *dv = Dev::empty();
            if dma_pa != 0 {
                crate::frame::free_run(dma_pa, DMA_FRAMES);
            }
            return false;
        }
    }
    dv.w(RDT, NRX as u32 - 1);
    dv.w(RCTL, RCTL_EN | RCTL_BAM | RCTL_SECRC);
    dv.w(TDBAL, txa as u32);
    dv.w(TDBAH, (txa >> 32) as u32);
    dv.w(TDLEN, (NTX * 16) as u32);
    dv.w(TDH, 0);
    dv.w(TDT, 0);
    if adv {
        dv.w(TXDCTL, QUEUE_ENABLE | 1 << 16);
        if !wait(REG_MS, || dv.r(TXDCTL) & QUEUE_ENABLE != 0) {
            crate::kprintln!("[e1000] {}: transmit queue did not switch on", name);
            *dv = Dev::empty();
            if dma_pa != 0 {
                crate::frame::free_run(dma_pa, DMA_FRAMES);
            }
            return false;
        }
    }
    dv.w(TIPG, 0x0060_200A);
    dv.w(TCTL, TCTL_EN | TCTL_PSP | 0x0F << 4 | 0x40 << 12);
    let (t0, hz) = (crate::timer::cycles(), crate::timer::hz().max(1));
    while dv.r(STATUS) & 2 == 0 && crate::timer::cycles() - t0 < 5 * hz {
        core::hint::spin_loop();
    }
    crate::kprintln!(
        "[e1000] {} at {:02x}:{:02x}.{}, MAC {:02x}:{:02x}:{:02x}:{:02x}:{:02x}:{:02x}, link {}",
        name, b, d, f, mac[0], mac[1], mac[2], mac[3], mac[4], mac[5],
        if dv.r(STATUS) & 2 != 0 { "up" } else { "down" }
    );
    true
}

/// Probe and initialize up to `MAX_UNITS` Intel NICs on PCI buses `0..8`.
pub fn init_all() -> usize {
    // SAFETY: boot, single core.
    if unsafe { NDEVS } > 0 {
        return unsafe { NDEVS };
    }
    let mut found = [(0u8, 0u8, 0u8, ""); MAX_UNITS];
    let mut nf = 0usize;
    let _ = pci::find_by(8, |b, d, f, id| {
        if let Some(p) = hwdb::pci_part(BINDS, b, d, f, id) {
            if nf < MAX_UNITS {
                found[nf] = (b, d, f, p.name);
                nf += 1;
            }
        }
        nf >= MAX_UNITS
    });
    let mut active = 0usize;
    for &(b, d, f, name) in &found[..nf] {
        if init_one(active, b, d, f, name) {
            active += 1;
        }
    }
    // SAFETY: boot, single core.
    unsafe { NDEVS = active };
    active
}

/// Backwards-compatible boolean initializer: true if at least one Intel NIC initialized.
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

pub fn link_up_on(unit: usize) -> bool {
    // SAFETY: scalar read.
    unsafe { unit < NDEVS && DEVS[unit].bar != 0 && DEVS[unit].r(STATUS) & 2 != 0 }
}

pub fn link_up() -> bool {
    link_up_on(0)
}

unsafe fn tx_restart_unit(dv: &mut Dev) -> bool {
    let tctl = dv.r(TCTL);
    dv.w(TCTL, tctl & !TCTL_EN);
    if dv.adv {
        dv.w(TXDCTL, 0);
        wait(REG_MS, || dv.r(TXDCTL) & QUEUE_ENABLE == 0);
    }
    for i in 0..NTX {
        write_volatile(dv.tx_desc_ptr(i), TxDesc { addr: dv.txb_dma(i), status: DD, ..TX0 });
    }
    core::sync::atomic::fence(core::sync::atomic::Ordering::SeqCst);
    dv.w(TDH, 0);
    dv.w(TDT, 0);
    dv.tx_next = 0;
    dv.tx_restarts += 1;
    let mut ok = true;
    if dv.adv {
        dv.w(TXDCTL, QUEUE_ENABLE | 1 << 16);
        ok = wait(REG_MS, || dv.r(TXDCTL) & QUEUE_ENABLE != 0);
    }
    dv.w(TCTL, tctl | TCTL_EN);
    ok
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
        if !wait(TX_MS, || read_volatile(addr_of!((*dsc).status)) & DD != 0) {
            let link = if dv.r(STATUS) & 2 != 0 { "up" } else { "down" };
            crate::kprintln!(
                "[e1000] transmit ring stuck (link {}): dropping the {} queued frames and restarting the transmit ring",
                link, NTX
            );
            let ok = tx_restart_unit(dv);
            crate::kprintln!(
                "[e1000] {}",
                if ok { "transmit ring ready again" } else { "transmit queue did not switch on again after the restart" }
            );
            return false;
        }
        core::ptr::copy_nonoverlapping(frame.as_ptr(), dv.tx_buf_ptr(i), frame.len());
        if dv.adv {
            let n = frame.len() as u64;
            let cmd = ((CMD_EOP | CMD_IFCS | CMD_RS) as u64) << 24 | ADV_DEXT;
            let p = dsc.cast::<u64>();
            write_volatile(p, dv.txb_dma(i));
            write_volatile(p.add(1), n | ADV_DTYP_DATA | cmd | n << 46);
        } else {
            write_volatile(
                dsc,
                TxDesc { addr: dv.txb_dma(i), len: frame.len() as u16, cmd: CMD_EOP | CMD_IFCS | CMD_RS, ..TX0 },
            );
        }
        dv.tx_next = (i + 1) % NTX;
        core::sync::atomic::fence(core::sync::atomic::Ordering::SeqCst);
        dv.w(TDT, dv.tx_next as u32);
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
        if !dv.rx_state(i).0 {
            return None;
        }
        core::sync::atomic::fence(core::sync::atomic::Ordering::SeqCst);
        let (_, eop, bad, len) = dv.rx_state(i);
        let whole = eop && !bad && !dv.dropping;
        dv.dropping = !eop;
        let n = len.min(dst.len());
        if whole {
            core::ptr::copy_nonoverlapping(dv.rx_buf_ptr(i), dst.as_mut_ptr(), n);
        }
        write_volatile(dsc, RxDesc { addr: dv.rxb_dma(i), ..RX0 });
        dv.rx_next = (i + 1) % NRX;
        core::sync::atomic::fence(core::sync::atomic::Ordering::SeqCst);
        dv.w(RDT, i as u32);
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
    // SAFETY: volatile read of descriptor status.
    unsafe { unit < NDEVS && DEVS[unit].bar != 0 && DEVS[unit].rx_state(DEVS[unit].rx_next).0 }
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
        see("the receive ring", crate::mem::dma_check_of(dv.rx_desc_ptr(0), core::mem::size_of::<RxRing>()), core::mem::size_of::<RxRing>() as u64, 16);
        see("the transmit ring", crate::mem::dma_check_of(dv.tx_desc_ptr(0), core::mem::size_of::<TxRing>()), core::mem::size_of::<TxRing>() as u64, 16);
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
        crate::kprintln!("e1000: no Intel e1000/e1000e NIC");
        return;
    }
    for u in 0..n {
        let dv = unsafe { DEVS[u] };
        let (b, d, f) = dv.pci_at;
        let m = dv.mac;
        if u == 0 {
            crate::kprintln!(
                "e1000: {} at {:02x}:{:02x}.{} BAR0 {:#x}, MAC {:02x}:{:02x}:{:02x}:{:02x}:{:02x}:{:02x}, link {}",
                dv.name, b, d, f, dv.bar_pa, m[0], m[1], m[2], m[3], m[4], m[5], if link_up_on(u) { "up" } else { "down" }
            );
        } else {
            crate::kprintln!(
                "e1000[{}]: {} at {:02x}:{:02x}.{} BAR0 {:#x}, MAC {:02x}:{:02x}:{:02x}:{:02x}:{:02x}:{:02x}, link {}",
                u, dv.name, b, d, f, dv.bar_pa, m[0], m[1], m[2], m[3], m[4], m[5], if link_up_on(u) { "up" } else { "down" }
            );
        }
        crate::kprintln!("  frames sent {}, received {}", dv.sent, dv.received);
        if dv.tx_restarts > 0 {
            crate::kprintln!("  transmit ring restarts after it stopped moving: {}", dv.tx_restarts);
        }
        let (bad, total, first) = dma_check_unit(&dv);
        if bad == 0 {
            crate::kprintln!(
                "  memory: all {} rings and buffers inside their limits (rings 16-byte aligned, buffers 8-byte aligned in one 4 KiB page)",
                total
            );
        } else {
            crate::kprintln!("  memory: {} of {} rings and buffers outside their limits (first: {})", bad, total, first);
        }
    }
}

pub fn unit_name(unit: usize) -> &'static str {
    // SAFETY: boot-time state.
    unsafe { if unit < NDEVS { DEVS[unit].name } else { "" } }
}

pub fn at() -> Option<(u8, u8, u8)> {
    // SAFETY: boot-time state.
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

pub fn present() -> bool {
    // SAFETY: boot-time state.
    unsafe { NDEVS > 0 }
}

/// Update active hardware MAC filter (`RAL0`/`RAH0`) for privacy MAC rotation.
pub fn set_mac_on(unit: usize, mac: [u8; 6]) -> bool {
    // SAFETY: single core.
    unsafe {
        if unit >= NDEVS || DEVS[unit].bar_pa == 0 {
            return false;
        }
        let dv = &mut DEVS[unit];
        dv.w(RAL0, u32::from_le_bytes([mac[0], mac[1], mac[2], mac[3]]));
        dv.w(RAH0, u32::from_le_bytes([mac[4], mac[5], 0, 0]) | 1 << 31);
        dv.mac = mac;
        true
    }
}
