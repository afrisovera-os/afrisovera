//! Intel Serial IO (LPSS) Synopsys DesignWare APB I2C host controller driver.
//!
//! Clean-room `#![no_std]` driver written strictly from public specifications:
//! - Intel 100/200/300/500/600 Series Chipset PCH Datasheet (Serial IO I2C, LPSS Private Registers)
//! - Synopsys DesignWare DW_apb_i2c Databook (MMIO registers `0x00..0xFC`)
//! - PCI Local Bus Specification (PM Capability D3hot -> D0)
//!
//! Covers Sunrise Point-LP (`8086:9d60..9d65`, HP ENVY), Sunrise Point-H (`8086:a160..a161`),
//! Cannon Point (`8086:9de8..9deb`), Comet Point (`8086:02e8..02eb`), Tiger Point (`8086:a0e8..a0eb`),
//! and Alder Lake (`8086:51e8..51eb`, `8086:51c5..51c6`, `8086:54e8..54eb`, `8086:7acc..7acf`, Dell).

use core::ptr::{read_volatile, write_volatile};
use core::sync::atomic::{AtomicBool, Ordering};
use crate::hwdb::{self, Part};
use crate::{mmio, pci, timer};

pub(crate) const BINDS: &[Part] = &[
    hwdb::pci(0x8086, 0x9D60, "Intel Sunrise Point-LP Serial IO I2C 0"),
    hwdb::pci(0x8086, 0x9D61, "Intel Sunrise Point-LP Serial IO I2C 1"),
    hwdb::pci(0x8086, 0x9D62, "Intel Sunrise Point-LP Serial IO I2C 2"),
    hwdb::pci(0x8086, 0x9D63, "Intel Sunrise Point-LP Serial IO I2C 3"),
    hwdb::pci(0x8086, 0x9D64, "Intel Sunrise Point-LP Serial IO I2C 4"),
    hwdb::pci(0x8086, 0x9D65, "Intel Sunrise Point-LP Serial IO I2C 5"),
    hwdb::pci(0x8086, 0xA160, "Intel Sunrise Point-H Serial IO I2C 0"),
    hwdb::pci(0x8086, 0xA161, "Intel Sunrise Point-H Serial IO I2C 1"),
    hwdb::pci(0x8086, 0x9DE8, "Intel Cannon Point-LP Serial IO I2C 0"),
    hwdb::pci(0x8086, 0x9DE9, "Intel Cannon Point-LP Serial IO I2C 1"),
    hwdb::pci(0x8086, 0x9DEA, "Intel Cannon Point-LP Serial IO I2C 2"),
    hwdb::pci(0x8086, 0x9DEB, "Intel Cannon Point-LP Serial IO I2C 3"),
    hwdb::pci(0x8086, 0x02E8, "Intel Comet Point-LP Serial IO I2C 0"),
    hwdb::pci(0x8086, 0x02E9, "Intel Comet Point-LP Serial IO I2C 1"),
    hwdb::pci(0x8086, 0x02EA, "Intel Comet Point-LP Serial IO I2C 2"),
    hwdb::pci(0x8086, 0x02EB, "Intel Comet Point-LP Serial IO I2C 3"),
    hwdb::pci(0x8086, 0xA0E8, "Intel Tiger Point-LP Serial IO I2C 0"),
    hwdb::pci(0x8086, 0xA0E9, "Intel Tiger Point-LP Serial IO I2C 1"),
    hwdb::pci(0x8086, 0xA0EA, "Intel Tiger Point-LP Serial IO I2C 2"),
    hwdb::pci(0x8086, 0xA0EB, "Intel Tiger Point-LP Serial IO I2C 3"),
    hwdb::pci(0x8086, 0x51E8, "Intel Alder Lake-P Serial IO I2C 0"),
    hwdb::pci(0x8086, 0x51E9, "Intel Alder Lake-P Serial IO I2C 1"),
    hwdb::pci(0x8086, 0x51EA, "Intel Alder Lake-P Serial IO I2C 2"),
    hwdb::pci(0x8086, 0x51EB, "Intel Alder Lake-P Serial IO I2C 3"),
    hwdb::pci(0x8086, 0x51C5, "Intel Alder Lake-P Serial IO I2C 4"),
    hwdb::pci(0x8086, 0x51C6, "Intel Alder Lake-P Serial IO I2C 5"),
    hwdb::pci(0x8086, 0x54E8, "Intel Alder Lake-N Serial IO I2C 0"),
    hwdb::pci(0x8086, 0x54E9, "Intel Alder Lake-N Serial IO I2C 1"),
    hwdb::pci(0x8086, 0x54EA, "Intel Alder Lake-N Serial IO I2C 2"),
    hwdb::pci(0x8086, 0x54EB, "Intel Alder Lake-N Serial IO I2C 3"),
    hwdb::pci(0x8086, 0x7ACC, "Intel Alder Lake-S Serial IO I2C 0"),
    hwdb::pci(0x8086, 0x7ACD, "Intel Alder Lake-S Serial IO I2C 1"),
    hwdb::pci(0x8086, 0x7ACE, "Intel Alder Lake-S Serial IO I2C 2"),
    hwdb::pci(0x8086, 0x7ACF, "Intel Alder Lake-S Serial IO I2C 3"),
    hwdb::pci(0x8086, 0x7A4C, "Intel Raptor Lake-S Serial IO I2C 0"),
    hwdb::pci(0x8086, 0x7A4D, "Intel Raptor Lake-S Serial IO I2C 1"),
    hwdb::pci(0x8086, 0x7A4E, "Intel Raptor Lake-S Serial IO I2C 2"),
    hwdb::pci(0x8086, 0x7A4F, "Intel Raptor Lake-S Serial IO I2C 3"),
    hwdb::pci(0x8086, 0x7A7C, "Intel Raptor Lake-S Serial IO I2C 4"),
    hwdb::pci(0x8086, 0x7A7D, "Intel Raptor Lake-S Serial IO I2C 5"),
    hwdb::pci(0x8086, 0x7E78, "Intel Meteor Lake-P Serial IO I2C 0"),
    hwdb::pci(0x8086, 0x7E79, "Intel Meteor Lake-P Serial IO I2C 1"),
    hwdb::pci(0x8086, 0x7E7A, "Intel Meteor Lake-P Serial IO I2C 2"),
    hwdb::pci(0x8086, 0x7E7B, "Intel Meteor Lake-P Serial IO I2C 3"),
    hwdb::pci(0x8086, 0x7E50, "Intel Meteor Lake-P Serial IO I2C 4"),
    hwdb::pci(0x8086, 0x7E51, "Intel Meteor Lake-P Serial IO I2C 5"),
];

const IC_CON: u64 = 0x00;
const IC_TAR: u64 = 0x04;
const IC_DATA_CMD: u64 = 0x10;
const IC_SS_SCL_HCNT: u64 = 0x14;
const IC_SS_SCL_LCNT: u64 = 0x18;
const IC_FS_SCL_HCNT: u64 = 0x1C;
const IC_FS_SCL_LCNT: u64 = 0x20;
const IC_INTR_MASK: u64 = 0x30;
const IC_RAW_INTR_STAT: u64 = 0x34;
const IC_CLR_INTR: u64 = 0x40;
const IC_CLR_TX_ABRT: u64 = 0x54;
const IC_ENABLE: u64 = 0x6C;
const IC_STATUS: u64 = 0x70;
const IC_TXFLR: u64 = 0x74;
const IC_RXFLR: u64 = 0x78;
const IC_SDA_HOLD: u64 = 0x7C;
const IC_TX_ABRT_SOURCE: u64 = 0x80;
const IC_ENABLE_STATUS: u64 = 0x9C;
const IC_COMP_PARAM_1: u64 = 0xF4;
const IC_COMP_TYPE: u64 = 0xFC;
const LPSS_PRIV_RESETS: u64 = 0x204;

const DW_COMP_TYPE_VAL: u32 = 0x4457_0140;

const IC_STATUS_TFNF: u32 = 1 << 1;
const IC_STATUS_TFE: u32 = 1 << 2;
const IC_STATUS_RFNE: u32 = 1 << 3;
const IC_STATUS_MST_ACT: u32 = 1 << 5;
const INTR_TX_ABRT: u32 = 1 << 6;

const CMD_READ: u32 = 1 << 8;
const CMD_STOP: u32 = 1 << 9;

pub const MAX_CTRL: usize = 4;
const SPIN_CAP: u32 = 200_000;

#[derive(Clone, Copy)]
pub struct Ctrl {
    pub bdf: (u8, u8, u8),
    pub dev_id: u16,
    pub bar0: u64,
    pub mmio: u64,
    pub tx_depth: usize,
    pub rx_depth: usize,
    pub configured: bool,
    pub target_addr: u16,
    pub speed_hz: u32,
}

const EMPTY_CTRL: Ctrl = Ctrl {
    bdf: (0, 0, 0),
    dev_id: 0,
    bar0: 0,
    mmio: 0,
    tx_depth: 16,
    rx_depth: 16,
    configured: false,
    target_addr: 0,
    speed_hz: 0,
};

static mut CTRLS: [Ctrl; MAX_CTRL] = [EMPTY_CTRL; MAX_CTRL];
static mut NCTRL: usize = 0;
static mut BDFS: [(u8, u8, u8); MAX_CTRL] = [(0, 0, 0); MAX_CTRL];
static PRESENT: AtomicBool = AtomicBool::new(false);

#[inline]
unsafe fn rd32(base: u64, off: u64) -> u32 {
    read_volatile((base + off) as *const u32) // c2: an mmio::map address (virtual)
}

#[inline]
unsafe fn wr32(base: u64, off: u64, v: u32) {
    write_volatile((base + off) as *mut u32, v) // c2: an mmio::map address (virtual)
}

/// Put PCI function into D0 power state if it has a Power Management capability in D3hot.
unsafe fn ensure_d0(b: u8, d: u8, f: u8) {
    let st_cmd = pci::cfg_read32(b, d, f, 0x04);
    if (st_cmd >> 20) & 1 == 0 {
        return;
    }
    let mut ptr = (pci::cfg_read32(b, d, f, 0x34) & 0xFC) as u8;
    for _ in 0..16 {
        if ptr < 0x40 {
            break;
        }
        let cap = pci::cfg_read32(b, d, f, ptr);
        if (cap & 0xFF) == 0x01 {
            let pmcsr = pci::cfg_read32(b, d, f, ptr + 4);
            if pmcsr & 3 != 0 {
                pci::cfg_write32(b, d, f, ptr + 4, pmcsr & !3);
                timer::busywait_ms(10);
            }
            break;
        }
        ptr = ((cap >> 8) & 0xFC) as u8;
    }
}

/// Probe PCI buses `0..8` for Intel Serial IO LPSS DesignWare I2C controllers.
/// Quiet on absent hardware (`A0-5`).
pub fn init() {
    // SAFETY: single-threaded boot probe before interrupts / shell.
    unsafe {
        let mut n = 0usize;
        for b in 0..8u8 {
            for d in 0..32u8 {
                for f in 0..8u8 {
                    let id = pci::cfg_read32(b, d, f, 0);
                    if id & 0xFFFF == 0xFFFF {
                        if f == 0 {
                            break;
                        }
                        continue;
                    }
                    if hwdb::pci_part(BINDS, b, d, f, id).is_none() {
                        continue;
                    }
                    if n >= MAX_CTRL {
                        break;
                    }
                    let bar0 = pci::bar_mem(b, d, f, 0);
                    if bar0 == 0 || (bar0 & !0xFFF) == 0 || bar0 >= 0xFFFF_FFFF_FFFF_F000 {
                        continue;
                    }
                    let Some(virt) = mmio::map(bar0, 0x1000, mmio::Kind::Uncached, "lpss-i2c") else {
                        continue;
                    };
                    ensure_d0(b, d, f);
                    pci::enable(b, d, f, 0x406);
                    let m = virt as u64; // c2: an mmio::map address (virtual)
                    if rd32(m, IC_COMP_TYPE) != DW_COMP_TYPE_VAL {
                        let rst = rd32(m, LPSS_PRIV_RESETS);
                        if rst != u32::MAX && (rst & 3) != 3 {
                            wr32(m, LPSS_PRIV_RESETS, rst | 3);
                            let _ = rd32(m, LPSS_PRIV_RESETS);
                            let dl = timer::deadline_us(2000);
                            for _ in 0..10_000 {
                                if rd32(m, IC_COMP_TYPE) == DW_COMP_TYPE_VAL || timer::past(dl) {
                                    break;
                                }
                            }
                        }
                    }
                    if rd32(m, IC_COMP_TYPE) != DW_COMP_TYPE_VAL {
                        continue;
                    }
                    let p1 = rd32(m, IC_COMP_PARAM_1);
                    let tx_depth = (((p1 >> 16) & 0xFF) as usize + 1).clamp(8, 256);
                    let rx_depth = (((p1 >> 8) & 0xFF) as usize + 1).clamp(8, 256);
                    let dev_id = (id >> 16) as u16;
                    CTRLS[n] = Ctrl {
                        bdf: (b, d, f),
                        dev_id,
                        bar0,
                        mmio: m,
                        tx_depth,
                        rx_depth,
                        configured: false,
                        target_addr: 0,
                        speed_hz: 0,
                    };
                    BDFS[n] = (b, d, f);
                    n += 1;
                }
            }
        }
        NCTRL = n;
        if n > 0 {
            PRESENT.store(true, Ordering::Release);
            crate::kprintln!("[lpss-i2c] {} Serial IO DesignWare I2C controller(s) ready", n);
        }
    }
}

pub fn present() -> bool {
    PRESENT.load(Ordering::Acquire)
}

pub fn count() -> usize {
    // SAFETY: NCTRL is frozen during init before sti.
    unsafe { NCTRL }
}

pub fn mmio_base() -> u64 {
    // SAFETY: boot-frozen CTRLS[0].
    unsafe { if NCTRL > 0 { CTRLS[0].bar0 } else { 0 } }
}

pub fn controllers() -> (&'static [(u8, u8, u8)], usize) {
    // SAFETY: BDFS[..NCTRL] is frozen during init.
    unsafe { (&*core::ptr::addr_of!(BDFS), NCTRL) }
}

pub fn info(idx: usize) -> Option<Ctrl> {
    // SAFETY: read-only copy of boot-frozen CTRLS.
    unsafe { (idx < NCTRL).then_some(CTRLS[idx]) }
}

/// Match an ACPI `_CRS` `ResourceSource` path (e.g. `\_SB_.PCI0.I2C0` or `I2C1`) to a discovered controller.
pub fn find_by_acpi_src(src: &[u8]) -> Option<usize> {
    let n = count();
    if n == 0 {
        return None;
    }
    // Look for `I2C<digit>` in ResourceSource (case-insensitive)
    for i in 0..src.len().saturating_sub(3) {
        if src[i].eq_ignore_ascii_case(&b'I')
            && src[i + 1] == b'2'
            && src[i + 2].eq_ignore_ascii_case(&b'C')
            && src[i + 3].is_ascii_digit()
        {
            let bus_num = src[i + 3] - b'0';
            if let Some(pos) = (0..n).find(|&k| info(k).is_some_and(|c| c.bdf.2 == bus_num)) {
                return Some(pos);
            }
            if (bus_num as usize) < n {
                return Some(bus_num as usize);
            }
        }
    }
    None
}

unsafe fn disable_ctrl(m: u64) -> bool {
    wr32(m, IC_ENABLE, 0);
    let dl = timer::deadline_us(2000);
    for _ in 0..SPIN_CAP {
        if rd32(m, IC_ENABLE_STATUS) & 1 == 0 {
            return true;
        }
        if timer::past(dl) {
            return false;
        }
    }
    false
}

/// Configure controller `idx` for a claimed I2C target (`slave_addr`, 7/10-bit, 100/400 kHz).
pub fn configure_target(idx: usize, addr: u16, addr_10bit: bool, speed_hz: u32) -> bool {
    if idx >= count() {
        return false;
    }
    // SAFETY: CTRLS[idx] mmio is valid and mapped via mmio::map.
    unsafe {
        let m = CTRLS[idx].mmio;
        if !disable_ctrl(m) {
            return false;
        }
        let fast = speed_hz >= 400_000 || speed_hz == 0;
        if fast {
            if rd32(m, IC_FS_SCL_HCNT) == 0 || rd32(m, IC_FS_SCL_LCNT) == 0 {
                wr32(m, IC_FS_SCL_HCNT, 96);
                wr32(m, IC_FS_SCL_LCNT, 176);
            }
        } else if rd32(m, IC_SS_SCL_HCNT) == 0 || rd32(m, IC_SS_SCL_LCNT) == 0 {
            wr32(m, IC_SS_SCL_HCNT, 520);
            wr32(m, IC_SS_SCL_LCNT, 640);
        }
        if rd32(m, IC_SDA_HOLD) == 0 {
            wr32(m, IC_SDA_HOLD, 24);
        }
        let speed_bits = if fast { 2 << 1 } else { 1 << 1 };
        let addr_bit = if addr_10bit { 1 << 4 } else { 0 };
        let con = 1 | speed_bits | addr_bit | (1 << 5) | (1 << 6); // MASTER | SPEED | RESTART_EN | SLAVE_DISABLE
        wr32(m, IC_CON, con);
        wr32(m, IC_TAR, (addr as u32) & 0x3FF);
        wr32(m, IC_INTR_MASK, 0);
        let _ = rd32(m, IC_CLR_INTR);
        wr32(m, IC_ENABLE, 1);
        CTRLS[idx].configured = true;
        CTRLS[idx].target_addr = addr;
        CTRLS[idx].speed_hz = if fast { 400_000 } else { 100_000 };
        true
    }
}

/// Bounded synchronous I2C write-then-read transfer used ONLY during boot initialization (`timeout_ms <= 20`).
pub fn xfer_boot(idx: usize, wr: &[u8], rd: &mut [u8], timeout_ms: u64) -> Result<(), u32> {
    if idx >= count() || (wr.is_empty() && rd.is_empty()) {
        return Err(0xFFFF_0001);
    }
    // SAFETY: controller `idx` mmio is valid; called only at boot before `sti`.
    unsafe {
        let m = CTRLS[idx].mmio;
        let dl = timer::deadline_us(timeout_ms.saturating_mul(1000));
        let mut spins = 0u32;

        // Drain any stale RX bytes before starting
        while rd32(m, IC_STATUS) & IC_STATUS_RFNE != 0 {
            let _ = rd32(m, IC_DATA_CMD);
            spins += 1;
            if spins > SPIN_CAP || timer::past(dl) {
                return Err(0xFFFF_0002);
            }
        }
        let _ = rd32(m, IC_CLR_TX_ABRT);

        // Write phase
        for (i, &b) in wr.iter().enumerate() {
            while rd32(m, IC_STATUS) & IC_STATUS_TFNF == 0 {
                if rd32(m, IC_RAW_INTR_STAT) & INTR_TX_ABRT != 0 {
                    let abrt = rd32(m, IC_TX_ABRT_SOURCE);
                    let _ = rd32(m, IC_CLR_TX_ABRT);
                    return Err(abrt.max(1));
                }
                spins += 1;
                if spins > SPIN_CAP || timer::past(dl) {
                    return Err(0xFFFF_0003);
                }
            }
            let stop = if rd.is_empty() && i + 1 == wr.len() { CMD_STOP } else { 0 };
            wr32(m, IC_DATA_CMD, (b as u32) | stop);
        }

        // Pipelined Read phase (lockstep TX read-command issue and RX FIFO drain so long Report Descriptors fit)
        let mut tx_sent = 0usize;
        let mut rx_got = 0usize;
        let tx_depth = CTRLS[idx].tx_depth;
        while rx_got < rd.len() {
            if rd32(m, IC_RAW_INTR_STAT) & INTR_TX_ABRT != 0 {
                let abrt = rd32(m, IC_TX_ABRT_SOURCE);
                let _ = rd32(m, IC_CLR_TX_ABRT);
                return Err(abrt.max(1));
            }
            while tx_sent < rd.len() && (tx_sent - rx_got) < tx_depth.min(CTRLS[idx].rx_depth) {
                if rd32(m, IC_STATUS) & IC_STATUS_TFNF == 0 {
                    break;
                }
                let stop = if tx_sent + 1 == rd.len() { CMD_STOP } else { 0 };
                wr32(m, IC_DATA_CMD, CMD_READ | stop);
                tx_sent += 1;
            }
            while rx_got < rd.len() && rd32(m, IC_STATUS) & IC_STATUS_RFNE != 0 {
                rd[rx_got] = (rd32(m, IC_DATA_CMD) & 0xFF) as u8;
                rx_got += 1;
            }
            spins += 1;
            if spins > SPIN_CAP || timer::past(dl) {
                return Err(0xFFFF_0004);
            }
        }

        // Wait for controller idle (STOP completed)
        while rd32(m, IC_STATUS) & (IC_STATUS_TFE | IC_STATUS_MST_ACT) != IC_STATUS_TFE {
            if rd32(m, IC_RAW_INTR_STAT) & INTR_TX_ABRT != 0 {
                let abrt = rd32(m, IC_TX_ABRT_SOURCE);
                let _ = rd32(m, IC_CLR_TX_ABRT);
                return Err(abrt.max(1));
            }
            spins += 1;
            if spins > SPIN_CAP || timer::past(dl) {
                return Err(0xFFFF_0005);
            }
        }
        Ok(())
    }
}

/// Non-blocking check for whether controller `idx` is idle and ready to start an async read.
pub fn nb_ready(idx: usize) -> bool {
    if idx >= count() {
        return false;
    }
    // SAFETY: mapped MMIO read.
    unsafe {
        let m = CTRLS[idx].mmio;
        let st = rd32(m, IC_STATUS);
        (st & IC_STATUS_MST_ACT) == 0 && (st & IC_STATUS_TFNF) != 0
    }
}

/// Non-blocking RX FIFO drain + abort check (`Ok(true)` if `rx_got == target_len`, `Err(abrt)` on NACK/abort).
/// Never spins or waits for hardware.
pub fn nb_pump_read(idx: usize, buf: &mut [u8], tx_sent: &mut usize, rx_got: &mut usize, target_len: usize) -> Result<bool, u32> {
    if idx >= count() || target_len > buf.len() {
        return Err(0xFFFF_0001);
    }
    // SAFETY: mapped MMIO read/write, strictly bounded by FIFO depths & `target_len`.
    unsafe {
        let m = CTRLS[idx].mmio;
        if rd32(m, IC_RAW_INTR_STAT) & INTR_TX_ABRT != 0 {
            let abrt = rd32(m, IC_TX_ABRT_SOURCE);
            let _ = rd32(m, IC_CLR_TX_ABRT);
            return Err(abrt.max(1));
        }
        while *rx_got < target_len && rd32(m, IC_STATUS) & IC_STATUS_RFNE != 0 {
            buf[*rx_got] = (rd32(m, IC_DATA_CMD) & 0xFF) as u8;
            *rx_got += 1;
        }
        let max_inflight = CTRLS[idx].tx_depth.min(CTRLS[idx].rx_depth);
        let mut pushed = 0usize;
        while *tx_sent < target_len && (*tx_sent - *rx_got) < max_inflight && pushed < max_inflight {
            if rd32(m, IC_STATUS) & IC_STATUS_TFNF == 0 {
                break;
            }
            let stop = if *tx_sent + 1 == target_len { CMD_STOP } else { 0 };
            wr32(m, IC_DATA_CMD, CMD_READ | stop);
            *tx_sent += 1;
            pushed += 1;
        }
        // On QEMU (or fast completion), RX bytes may already be available immediately without spinning:
        while *rx_got < target_len && rd32(m, IC_STATUS) & IC_STATUS_RFNE != 0 {
            buf[*rx_got] = (rd32(m, IC_DATA_CMD) & 0xFF) as u8;
            *rx_got += 1;
        }
        if rd32(m, IC_RAW_INTR_STAT) & INTR_TX_ABRT != 0 {
            let abrt = rd32(m, IC_TX_ABRT_SOURCE);
            let _ = rd32(m, IC_CLR_TX_ABRT);
            return Err(abrt.max(1));
        }
        Ok(*rx_got >= target_len)
    }
}

/// Non-blocking drain of any stale RX bytes / abort state on controller `idx`.
pub fn nb_clear(idx: usize) {
    if idx >= count() {
        return;
    }
    // SAFETY: mapped MMIO read.
    unsafe {
        let m = CTRLS[idx].mmio;
        let _ = rd32(m, IC_CLR_TX_ABRT);
        for _ in 0..256 {
            if rd32(m, IC_STATUS) & IC_STATUS_RFNE == 0 {
                break;
            }
            let _ = rd32(m, IC_DATA_CMD);
        }
    }
}

/// Snapshot TX/RX FIFO fill levels for diagnostics (`lsi2c`).
pub fn fifo_levels(idx: usize) -> Option<(u32, u32)> {
    if idx >= count() {
        return None;
    }
    // SAFETY: mapped MMIO read.
    unsafe {
        let m = CTRLS[idx].mmio;
        Some((rd32(m, IC_TXFLR), rd32(m, IC_RXFLR)))
    }
}
