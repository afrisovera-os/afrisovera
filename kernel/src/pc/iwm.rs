//! The Intel Wireless 7265 / 3165 driver, power-up to "alive" (Wi-Fi W5, plan WIFI_W5_PLAN.md, the architect's
//! OK TO BUILD of 21 Nov 2026). `wifi up` finds the card, loads Intel's firmware through the firmware store (size and
//! sha256 checked against fwdb.rs's row for this exact PCI id), runs the INIT image to ALIVE, reads the NVM (MAC
//! address, channels, antennas), runs the calibration, then runs the REGULAR image to ALIVE. `wifi diag` prints each
//! step again with the registers; `wifi down` stops the card and gives every frame back.
//!
//! Facts from the published OpenBSD iwm driver (ISC), read for facts only (WIFI_W5_REFERENCE.md and
//! WIFI_W5_REGISTERS.md in the notes folder); every line here is written fresh.
//!
//! Rules kept here (the architect's):
//! - Polled. No interrupt is enabled at the PCI level and nothing runs in the timer interrupt; every wait is a bounded
//!   poll from the shell command, with interrupts on. Masked time added: none.
//! - DMA memory comes from the frame pool at `wifi up` (aligned contiguous runs), is checked against the chip's
//!   36-bit reach (`dma_check`), and is all given back at `wifi down` or on a failed bring-up; `wifi down` prints the
//!   frame count before `wifi up` and after.
//! - The firmware upload returns only after ALIVE. A refused file, a timeout or a bad status stops at that step with
//!   its registers.
//! - The MAC address is shown as its first three bytes only (the maker's prefix).
#![allow(dead_code)]

use core::fmt::Write;
use core::ptr::{addr_of, addr_of_mut, read_volatile, write_volatile};
use core::sync::atomic::{fence, Ordering};

use crate::iwm_fw::{self, Image};
use crate::iwm_reg::*;
use crate::iwm_rx::{self, Packet};

const PAGE: usize = 4096;
const RX_COUNT: usize = 1 << RX_RING_LOG;
/// The upload staging buffer: one DMA transfer at most.
const STAGE_FRAMES: usize = FH_TB_MAX / PAGE;
/// The chip's DMA reach.
const DMA_LIMIT: u64 = 1 << 36;
/// Asili v0 BINDS (pc/hwdb.rs): `find` and `hwscan` decide from this table.
pub(crate) const BINDS: &[crate::hwdb::Part] = &[
    crate::hwdb::pci(0x8086, 0x095A, "Intel Wireless 7265"),
    crate::hwdb::pci(0x8086, 0x095B, "Intel Wireless 7265"),
    crate::hwdb::pci(0x8086, 0x3165, "Intel Wireless 3165"),
    crate::hwdb::pci(0x8086, 0x3166, "Intel Wireless 3165"),
    crate::hwdb::pci(0x8086, 0x24FB, "Intel Dual Band Wireless-AC 3168"),
];

// ---- timing ---------------------------------------------------------------------------------------------------------

fn now_us() -> u64 {
    (crate::timer::cycles() as u128 * 1_000_000 / crate::timer::hz().max(1) as u128) as u64
}

fn delay_us(us: u64) {
    let end = now_us() + us;
    while now_us() < end {
        core::hint::spin_loop();
    }
}

// ---- the step log `wifi diag` prints again ---------------------------------------------------------------------------

const LINES: usize = 40;
const LINE: usize = 160;

struct Log {
    text: [[u8; LINE]; LINES],
    len: [usize; LINES],
    n: usize,
}

static mut LOG: Log = Log { text: [[0; LINE]; LINES], len: [0; LINES], n: 0 };

struct Line {
    b: [u8; LINE],
    n: usize,
}

impl Write for Line {
    fn write_str(&mut self, s: &str) -> core::fmt::Result {
        for &c in s.as_bytes() {
            if self.n < LINE {
                self.b[self.n] = c;
                self.n += 1;
            }
        }
        Ok(())
    }
}

/// Print one step line and keep it for `wifi diag`.
fn say(args: core::fmt::Arguments) {
    let mut l = Line { b: [0; LINE], n: 0 };
    let _ = l.write_fmt(args);
    let s = core::str::from_utf8(&l.b[..l.n]).unwrap_or("?");
    crate::kprintln!("wifi up: {}", s);
    // SAFETY: shell context only (wifi up and wifi diag), one at a time.
    unsafe {
        let log = &mut *addr_of_mut!(LOG);
        if log.n < LINES {
            log.text[log.n][..l.n].copy_from_slice(&l.b[..l.n]);
            log.len[log.n] = l.n;
            log.n += 1;
        }
    }
}

macro_rules! step {
    ($($t:tt)*) => { say(format_args!($($t)*)) };
}

fn log_clear() {
    // SAFETY: shell context only.
    unsafe { (*addr_of_mut!(LOG)).n = 0 };
}

// ---- DMA memory -------------------------------------------------------------------------------------------------------

#[derive(Clone, Copy)]
struct Run {
    pa: usize,
    frames: usize,
}

impl Run {
    fn bytes(&self) -> &'static mut [u8] {
        // SAFETY: a run of frames this driver holds from the pool (identity-mapped RAM) until `free_all`.
        unsafe { core::slice::from_raw_parts_mut(self.pa as *mut u8, self.frames * PAGE) }
    }
    fn end(&self) -> u64 {
        (self.pa + self.frames * PAGE) as u64
    }
}

struct Mem {
    /// the command queue's 256 TFDs (32 KiB)
    tfds: Run,
    /// the one command being sent
    cmd: Run,
    /// the scheduler's byte-count tables, 31 queues of 320 entries
    bc: Run,
    /// the keep-warm page
    kw: Run,
    /// 64 receive buffer descriptors
    rbd: Run,
    /// the receive status the chip writes (closed_rb_num)
    stat: Run,
    /// 64 receive buffers of 4 KiB
    rxb: Run,
    /// firmware upload staging, one DMA transfer
    stage: Run,
    /// W6: the scan station's queue (256 TFDs), so the scheduler's ring base is real even though a passive scan
    /// never fills it
    aux: Run,
    /// W6: the INIT run's calibration sections, kept to send back after the REGULAR image's ALIVE
    phydb: Run,
    /// W6: frames heard during a scan, waiting for the station (HEARD_SLOTS slots of HEARD_SLOT bytes)
    heard: Run,
    /// W7: data/management TX ring (256 TFDs, 32 KiB)
    tx_tfds: Run,
    /// W7: per-slot TX command + MAC header DMA staging (256 * 256 bytes)
    tx_cmds: Run,
    /// W7: per-slot TX payload DMA staging (256 * 2048 bytes)
    tx_data: Run,
}

/// W6: one heard frame's slot: its length (u16), signal (i16), channel (u16), then the frame.
const HEARD_SLOT: usize = 2560;
const HEARD_SLOTS: usize = 16;
const HEARD_FRAMES: usize = HEARD_SLOT * HEARD_SLOTS / PAGE;
const PHYDB_FRAMES: usize = 4;
const TX_CMDS_FRAMES: usize = TX_RING * 256 / PAGE;
const TX_DATA_FRAMES: usize = TX_RING * 2048 / PAGE;
const RUNS: usize = 14;

const PLAN: [(&str, usize, usize); RUNS] = [
    ("the command ring", TX_RING * TFD_SIZE / PAGE, PAGE),
    ("the command buffer", 1, PAGE),
    ("the byte-count tables", (BC_QUEUES * BC_ENTRIES * 2).div_ceil(PAGE), PAGE),
    ("the keep-warm page", 1, PAGE),
    ("the receive descriptors", 1, PAGE),
    ("the receive status", 1, PAGE),
    ("the receive buffers", RX_COUNT, PAGE),
    ("the upload buffer", STAGE_FRAMES, PAGE),
    ("the scan station's ring", TX_RING * TFD_SIZE / PAGE, PAGE),
    ("the calibration store", PHYDB_FRAMES, PAGE),
    ("the heard frames", HEARD_FRAMES, PAGE),
    ("the data TX ring", TX_RING * TFD_SIZE / PAGE, PAGE),
    ("the data TX headers", TX_CMDS_FRAMES, PAGE),
    ("the data TX payloads", TX_DATA_FRAMES, PAGE),
];

fn alloc_all() -> Result<Mem, &'static str> {
    let mut got = [Run { pa: 0, frames: 0 }; RUNS];
    for (i, &(what, n, align)) in PLAN.iter().enumerate() {
        match crate::frame::alloc_run(n, align) {
            Some(pa) => got[i] = Run { pa, frames: n },
            None => {
                for r in got.iter().take(i) {
                    crate::frame::free_run(r.pa, r.frames);
                }
                return Err(what);
            }
        }
    }
    Ok(Mem {
        tfds: got[0],
        cmd: got[1],
        bc: got[2],
        kw: got[3],
        rbd: got[4],
        stat: got[5],
        rxb: got[6],
        stage: got[7],
        aux: got[8],
        phydb: got[9],
        heard: got[10],
        tx_tfds: got[11],
        tx_cmds: got[12],
        tx_data: got[13],
    })
}

impl Mem {
    fn runs(&self) -> [(&'static str, Run); RUNS] {
        [
            (PLAN[0].0, self.tfds),
            (PLAN[1].0, self.cmd),
            (PLAN[2].0, self.bc),
            (PLAN[3].0, self.kw),
            (PLAN[4].0, self.rbd),
            (PLAN[5].0, self.stat),
            (PLAN[6].0, self.rxb),
            (PLAN[7].0, self.stage),
            (PLAN[8].0, self.aux),
            (PLAN[9].0, self.phydb),
            (PLAN[10].0, self.heard),
            (PLAN[11].0, self.tx_tfds),
            (PLAN[12].0, self.tx_cmds),
            (PLAN[13].0, self.tx_data),
        ]
    }
    fn free_all(&self) {
        for (_, r) in self.runs() {
            r.bytes().fill(0);
            crate::frame::free_run(r.pa, r.frames);
        }
    }
    /// Every region inside the chip's 36-bit reach and 4 KiB aligned: (outside, total, first outside).
    fn dma_check(&self) -> (usize, usize, &'static str) {
        let mut bad = (0, "");
        for (name, r) in self.runs() {
            if r.pa % PAGE != 0 || r.end() > DMA_LIMIT {
                if bad.0 == 0 {
                    bad.1 = name;
                }
                bad.0 += 1;
            }
        }
        (bad.0, RUNS, bad.1)
    }
    fn frames(&self) -> usize {
        self.runs().iter().map(|(_, r)| r.frames).sum()
    }
}

/// The address the chip uses for a run (W6: every device address W6 writes goes through here, so C2's `phys_of`
/// replaces one line).
fn dev_addr(r: Run) -> u64 {
    r.pa as u64
}

// ---- the device ---------------------------------------------------------------------------------------------------------

struct Dev {
    bar: u64,
    at: (u8, u8, u8),
    device: u16,
    hw_rev: u32,
    mem: Mem,
    cmd_cur: usize,
    rx_read: usize,
    rfkill: bool,
    phy_sku: u32,
    error_table: u32,
    init_complete: bool,
    calib_results: u32,
    errors: u32,
    reply: [u8; 2056],
    reply_len: usize,
    nvm_hw: [u8; 2048],
    nvm_sw: [u8; 2048],
    nvm: Option<iwm_rx::NvmInfo>,
    up: bool,
    // W6 --
    /// the command queue (0 with DQA, 9 without) and the scan station's queue (1 with DQA)
    cmdq: u32,
    auxq: u32,
    fwf: FwFeatures,
    /// the INIT run's calibration sections: (type, group, offset into `phydb`, length)
    phydb: [(u16, u16, u32, u16); PHYDB_MAX],
    phydb_n: usize,
    phydb_used: usize,
    phydb_lost: u32,
    scan: ScanState,
    assoc: AssocState,
    beacon_timing: [BeaconTiming; 4],
}

#[derive(Clone, Copy, Default)]
struct BeaconTiming {
    valid: bool,
    bssid: [u8; 6],
    dtim_period: u8,
    dtim_count: u8,
    sys_time: u32,
    beacon_tsf: u64,
}

/// What the firmware file says it can do (W6/W7 read these from its TLVs).
#[derive(Clone, Copy, Default)]
struct FwFeatures {
    dqa: bool,
    lar: bool,
    lar_v3: bool,
    mcc_get_current: bool,
    ct_kill: bool,
    sta_type: bool,
    umac_scan: bool,
    binding_cdb: bool,
    quota_ll: bool,
    dynamic_quota: bool,
    dw_bc_table: bool,
    n_scan_channels: usize,
    regular_calib: (u32, u32),
}

/// W7: association and data TX queue state.
#[derive(Clone, Copy, Default)]
struct AssocState {
    active: bool,
    associated: bool,
    mac_added: bool,
    binding_added: bool,
    sta_added: bool,
    queue_added: bool,
    quota_added: bool,
    dataq: u32,
    tx_cur: usize,
    tx_tail: usize,
    in_flight: usize,
    channel: u8,
    bssid: [u8; 6],
    te_uid: u32,
    te_started: bool,
    tx_frames: u32,
    tx_ok: u32,
    tx_fail: u32,
}

/// The passive scan's state and its counts (`wifi diag` prints the counts; no frame content).
#[derive(Clone, Copy, Default)]
struct ScanState {
    running: bool,
    started_us: u64,
    done: Option<iwm_rx::ScanDone>,
    timed_out: bool,
    took_ms: u64,
    last_phy: Option<iwm_rx::RxPhy>,
    frames: u32,
    bad: u32,
    passed_up: u32,
    stash_full: u32,
    heard_h: usize,
    heard_n: usize,
    scans: u32,
    heal_checked: bool,
}

/// The aux station's id and the calibration groups (if_iwmvar.h; WIFI_W6_REFERENCE.md).
const AUX_STA_ID: u8 = 1;
const NUM_PAPD_GROUPS: u16 = 9;
const NUM_TXP_GROUPS: u16 = 9;
const PHYDB_MAX: usize = 2 + NUM_PAPD_GROUPS as usize + NUM_TXP_GROUPS as usize;
/// A scan of 40 channels at 110 ms each takes about 4.4 s; give up at 10.
const SCAN_LIMIT_US: u64 = 10_000_000;

static mut DEV: Option<Dev> = None;
/// The frame pool's count before the last `wifi up` (the architect's frames check).
static mut FRAMES_BEFORE: usize = 0;
/// Last W7 join step that failed (`join_inner` or firmware error before join).
static mut LAST_JOIN_ERR: Option<&'static str> = None;
/// Scan self-heal rate limiter and counter (kept across `iwm::up()` restarts so the 60 s limit holds).
static mut SCAN_HEAL: crate::iwm_cmd::ScanHealGate = crate::iwm_cmd::ScanHealGate::new();

fn mmio(bar: u64, off: u32) -> *mut u32 {
    (bar + off as u64) as *mut u32
}

impl Dev {
    fn r(&self, off: u32) -> u32 {
        // SAFETY: BAR0 is mapped uncached by `wifi up` before any register access; `off` is inside its 8 KiB.
        unsafe { read_volatile(mmio(self.bar, off)) }
    }
    fn w(&self, off: u32, v: u32) {
        // SAFETY: as `r`.
        unsafe { write_volatile(mmio(self.bar, off), v) }
    }
    fn set(&self, off: u32, bits: u32) {
        self.w(off, self.r(off) | bits);
    }
    fn clear(&self, off: u32, bits: u32) {
        self.w(off, self.r(off) & !bits);
    }
    /// Wait until `(reg & mask) == want`, in 10 us steps, for at most `us`.
    fn poll(&self, reg: u32, mask: u32, want: u32, us: u64) -> bool {
        let end = now_us() + us;
        loop {
            if self.r(reg) & mask == want {
                return true;
            }
            if now_us() >= end {
                return false;
            }
            delay_us(10);
        }
    }

    // -- MAC access, periphery and chip memory --
    fn lock(&self) -> bool {
        self.set(CSR_GP_CNTRL, GP_MAC_ACCESS_REQ);
        self.poll(CSR_GP_CNTRL, GP_MAC_CLOCK_READY | GP_GOING_TO_SLEEP, GP_MAC_CLOCK_READY, 150_000)
    }
    fn unlock(&self) {
        self.clear(CSR_GP_CNTRL, GP_MAC_ACCESS_REQ);
    }
    fn prph_r(&self, a: u32) -> u32 {
        self.w(HBUS_TARG_PRPH_RADDR, prph_addr(a));
        self.r(HBUS_TARG_PRPH_RDAT)
    }
    fn prph_w(&self, a: u32, v: u32) {
        self.w(HBUS_TARG_PRPH_WADDR, prph_addr(a));
        self.w(HBUS_TARG_PRPH_WDAT, v);
    }
    fn prph_set(&self, a: u32, bits: u32) {
        self.prph_w(a, self.prph_r(a) | bits);
    }
    fn prph_clear(&self, a: u32, bits: u32) {
        self.prph_w(a, self.prph_r(a) & !bits);
    }
    fn mem_w(&self, a: u32, v: u32) {
        self.w(HBUS_TARG_MEM_WADDR, a);
        self.w(HBUS_TARG_MEM_WDAT, v);
    }
    fn mem_r(&self, a: u32) -> u32 {
        self.w(HBUS_TARG_MEM_RADDR, a);
        self.r(HBUS_TARG_MEM_RDAT)
    }
    fn regs(&self) -> (u32, u32, u32, u32) {
        (self.r(CSR_GP_CNTRL), self.r(CSR_HW_IF_CONFIG), self.r(CSR_INT), self.r(CSR_FH_INT_STATUS))
    }
    fn say_regs(&self) {
        let (gp, hw, int, fh) = self.regs();
        step!("  registers: GP_CNTRL {:#010x} HW_IF_CONFIG {:#010x} INT {:#010x} FH_INT_STATUS {:#010x}", gp, hw, int, fh);
        if int & 0x0200_0000 != 0 && self.error_table != 0 && self.lock() {
            let valid = self.mem_r(self.error_table);
            let err_id = self.mem_r(self.error_table + 4);
            let pc = self.mem_r(self.error_table + 8);
            let blink1 = self.mem_r(self.error_table + 16);
            let data1 = self.mem_r(self.error_table + 32);
            self.unlock();
            step!("  fw_error: valid={} id={:#x} pc={:#x} blink1={:#x} data1={:#x}", valid, err_id, pc, blink1, data1);
        }
    }

    // -- power --
    fn set_hw_ready(&self) -> bool {
        self.set(CSR_HW_IF_CONFIG, HW_IF_NIC_READY);
        let ok = self.poll(CSR_HW_IF_CONFIG, HW_IF_NIC_READY, HW_IF_NIC_READY, 50);
        if ok {
            self.set(CSR_MBOX_SET, MBOX_OS_ALIVE);
        }
        ok
    }
    fn prepare_card(&self) -> bool {
        if self.set_hw_ready() {
            return true;
        }
        self.set(CSR_DBG_LINK_PWR_MGMT, RESET_LINK_PWR_MGMT_DISABLED);
        delay_us(1000);
        for _ in 0..10 {
            self.set(CSR_HW_IF_CONFIG, HW_IF_PREPARE);
            let end = now_us() + 150_000;
            while now_us() < end {
                if self.set_hw_ready() {
                    return true;
                }
                delay_us(200);
            }
            delay_us(25_000);
        }
        false
    }
    /// Is ASPM L1 on in the PCIe link control register? (Then the chip's L0s is set off.)
    fn aspm_l1(&self) -> bool {
        let (b, d, f) = self.at;
        let mut p = (crate::pci::cfg_read32(b, d, f, 0x34) & 0xFC) as u8;
        for _ in 0..48 {
            if p < 0x40 {
                return false;
            }
            let h = crate::pci::cfg_read32(b, d, f, p);
            if h & 0xFF == 0x10 {
                let Some(lc) = p.checked_add(0x10) else { return false };
                return crate::pci::cfg_read32(b, d, f, lc) & 0x2 != 0;
            }
            p = ((h >> 8) & 0xFC) as u8;
        }
        false
    }
    fn apm_init(&self) -> Result<(), &'static str> {
        self.set(CSR_GIO_CHICKEN_BITS, GIO_CHICKEN_DIS_L0S_EXIT_TIMER | GIO_CHICKEN_L1A_NO_L0S_RX);
        self.set(CSR_DBG_HPET_MEM, HPET_MEM_VAL);
        self.set(CSR_HW_IF_CONFIG, HW_IF_HAP_WAKE_L1A);
        if self.aspm_l1() {
            self.set(CSR_GIO, GIO_L0S);
        } else {
            self.clear(CSR_GIO, GIO_L0S);
        }
        self.set(CSR_GP_CNTRL, GP_INIT_DONE);
        if !self.poll(CSR_GP_CNTRL, GP_MAC_CLOCK_READY, GP_MAC_CLOCK_READY, 25_000) {
            return Err("the MAC clock did not come up");
        }
        if !self.lock() {
            return Err("no MAC access (the chip did not wake)");
        }
        self.prph_w(APMG_CLK_EN, APMG_CLK_DMA_CLK_RQT);
        delay_us(20);
        self.prph_set(APMG_PCIDEV_STT, APMG_PCIDEV_STT_L1_ACT_DIS);
        self.prph_w(APMG_RTC_INT_STT, APMG_RTC_INT_STT_RFKILL);
        self.unlock();
        Ok(())
    }
    fn start_hw(&mut self) -> Result<(), &'static str> {
        if !self.prepare_card() {
            return Err("the card did not say NIC_READY");
        }
        self.w(CSR_RESET, RESET_SW_RESET);
        delay_us(5000);
        self.apm_init()?;
        self.w(CSR_INT_MASK, 0);
        self.w(CSR_INT, 0xFFFF_FFFF);
        self.rfkill = self.r(CSR_GP_CNTRL) & GP_HW_RF_KILL_SW == 0;
        Ok(())
    }
    fn stop_device(&mut self) {
        self.w(CSR_INT_MASK, 0);
        self.w(CSR_INT, 0xFFFF_FFFF);
        if self.lock() {
            for ch in 0..8 {
                self.w(fh_tx_config(ch), 0);
                let idle = (1 << ch) << 16;
                self.poll(FH_TSSR_TX_STATUS, idle, idle, 4000);
            }
            self.w(FH_RCSR_CHNL0_CONFIG, 0);
            self.poll(FH_RSSR_RX_STATUS, RSSR_CHNL0_IDLE, RSSR_CHNL0_IDLE, 10_000);
            self.prph_w(APMG_CLK_DIS, APMG_CLK_DMA_CLK_RQT);
            self.unlock();
        }
        delay_us(5);
        self.set(CSR_RESET, RESET_STOP_MASTER);
        self.poll(CSR_RESET, RESET_MASTER_DISABLED, RESET_MASTER_DISABLED, 100);
        self.clear(CSR_GP_CNTRL, GP_INIT_DONE);
        self.w(CSR_RESET, RESET_SW_RESET);
        delay_us(5000);
        self.w(CSR_INT_MASK, 0);
        self.w(CSR_INT, 0xFFFF_FFFF);
        // the rings start empty next time (keep phydb intact between INIT and REGULAR!)
        let phydb_pa = self.mem.phydb.pa;
        for (_, r) in self.mem.runs() {
            if r.pa != phydb_pa {
                r.bytes().fill(0);
            }
        }
        self.cmd_cur = 0;
        self.rx_read = 0;
        self.up = false;
        self.scan = ScanState { scans: self.scan.scans, ..ScanState::default() };
        self.assoc = AssocState { dataq: crate::iwm_cmd::DQA_MIN_MGMT_QUEUE, ..AssocState::default() };
    }

    // -- rings --
    fn nic_init(&mut self) -> Result<(), &'static str> {
        self.apm_init()?;
        if !self.lock() {
            return Err("no MAC access for the NIC set-up");
        }
        self.prph_w(APMG_PS_CTRL, self.prph_r(APMG_PS_CTRL) & !APMG_PS_CTRL_MSK_PWR_SRC); // power from VMAIN
        self.unlock();
        // the MAC's step and dash from CSR_HW_REV, the radio's type, step and dash from the firmware's PHY_SKU
        let (rev, phy) = (self.hw_rev, self.phy_sku);
        let v = (rev & 0x3) | (((rev >> 2) & 0x3) << 2) | ((phy & 0x3) << 10) | (((phy >> 4) & 0x3) << 12) | (((phy >> 2) & 0x3) << 14);
        self.w(CSR_HW_IF_CONFIG, (self.r(CSR_HW_IF_CONFIG) & !HW_IF_CONFIG_FIELDS) | v | HW_IF_MAC_SI | HW_IF_RADIO_SI);
        if !self.lock() {
            return Err("no MAC access for the NIC set-up");
        }
        self.prph_set(APMG_PS_CTRL, APMG_PS_CTRL_EARLY_PWR_OFF_RESET_DIS);
        // receive: 64 descriptors, each the address of a 4 KiB buffer shifted by 8
        let rbd = self.mem.rbd.bytes();
        for i in 0..RX_COUNT {
            let a = ((self.mem.rxb.pa + i * PAGE) >> 8) as u32;
            rbd[4 * i..4 * i + 4].copy_from_slice(&a.to_le_bytes());
        }
        fence(Ordering::SeqCst);
        self.w(FH_RCSR_CHNL0_CONFIG, 0);
        self.w(FH_RSCSR_CHNL0_STTS_WPTR, (self.mem.stat.pa >> 4) as u32);
        self.w(FH_RSCSR_CHNL0_RBDCB_BASE, (self.mem.rbd.pa >> 8) as u32);
        self.w(FH_RCSR_CHNL0_CONFIG, RX_CONFIG);
        self.w(CSR_INT_COALESCING, INT_COALESCING_DEF);
        // transmit: the scheduler off until ALIVE, the keep-warm page, the command queue's ring
        self.prph_w(SCD_TXFACT, 0);
        self.w(FH_KW_MEM_ADDR, (self.mem.kw.pa >> 4) as u32);
        self.w(fh_cbbc_queue(self.cmdq), (dev_addr(self.mem.tfds) >> 8) as u32);
        self.w(fh_cbbc_queue(self.auxq), (dev_addr(self.mem.aux) >> 8) as u32);
        self.w(fh_cbbc_queue(self.assoc.dataq), (dev_addr(self.mem.tx_tfds) >> 8) as u32);
        self.prph_set(SCD_GP_CTRL, SCD_GP_AUTO_ACTIVE_MODE | SCD_GP_ENABLE_31_QUEUES);
        self.unlock();
        self.w(FH_RSCSR_CHNL0_WPTR, 8);
        self.set(CSR_MAC_SHADOW_REG_CTRL, SHADOW_REG_CTRL_ALL);
        Ok(())
    }

    /// One packet buffer after another from where we last read to where the chip has closed, each walked; `f` sees
    /// every packet and returns true to stop waiting. Then the chip is told which descriptors are free again.
    fn rx_poll(&mut self, f: &mut dyn FnMut(&mut Self, &Packet<'static>) -> bool) -> bool {
        // SAFETY: the receive status frame is ours (DMA memory the chip writes); a volatile read of its first u16.
        let closed = unsafe { read_volatile(self.mem.stat.pa as *const u16) } as usize & 0xFFF;
        let closed = closed % RX_COUNT;
        let mut hit = false;
        let mut moved = false;
        while self.rx_read != closed {
            let at = self.mem.rxb.pa + self.rx_read * PAGE;
            // SAFETY: one of our receive buffers; the chip has closed it, so it does not write it now.
            let buf: &'static [u8] = unsafe { core::slice::from_raw_parts(at as *const u8, PAGE) };
            iwm_rx::walk(buf, |p| {
                if f(&mut *self, &p) {
                    hit = true;
                }
            });
            // SAFETY: as above; the buffer goes back to the chip, cleared of its first packet header.
            unsafe { core::ptr::write_bytes(at as *mut u8, 0, 8) };
            self.rx_read = (self.rx_read + 1) % RX_COUNT;
            moved = true;
        }
        if moved {
            let last = if closed == 0 { RX_COUNT - 1 } else { closed - 1 };
            self.w(FH_RSCSR_CHNL0_WPTR, (last & !7) as u32);
        }
        hit
    }

    /// Notifications the chip sends on its own, whatever we are waiting for.
    fn note(&mut self, p: &Packet<'static>) {
        match p.code {
            iwm_rx::INIT_COMPLETE_NOTIF => self.init_complete = true,
            iwm_rx::CALIB_RES_NOTIF_PHY_DB => {
                if let Ok((kind, data)) = iwm_rx::parse_phy_db(p.data) {
                    self.calib_results += 1;
                    self.keep_phy_db(kind, data);
                }
            }
            iwm_rx::REPLY_RX_PHY_CMD => self.scan.last_phy = iwm_rx::parse_rx_phy(p.data).ok(),
            iwm_rx::REPLY_RX_MPDU_CMD => self.heard_frame(p.data),
            iwm_rx::TIME_EVENT_NOTIFICATION => {
                if let Ok(n) = iwm_rx::parse_time_event_notif(p.data) {
                    if n.unique_id == self.assoc.te_uid && n.action == crate::iwm_cmd::ACTION_ADD && n.status == 1 {
                        self.assoc.te_started = true;
                    } else if n.unique_id == self.assoc.te_uid && (n.action == 2 || n.status == 0) {
                        self.assoc.te_uid = 0;
                    }
                }
            }
            iwm_rx::TX_CMD => {
                if let Ok(r) = iwm_rx::parse_tx_resp(p.data) {
                    if r.status == 1 || r.status == 2 {
                        self.assoc.tx_ok += 1;
                    } else {
                        self.assoc.tx_fail += 1;
                    }
                    let target = (r.ssn as usize) % TX_RING;
                    let mut steps = 0usize;
                    while self.assoc.in_flight > 0 && self.assoc.tx_tail != target && steps < TX_RING {
                        self.assoc.tx_tail = (self.assoc.tx_tail + 1) % TX_RING;
                        self.assoc.in_flight -= 1;
                        steps += 1;
                    }
                }
            }
            iwm_rx::SCAN_ITERATION_COMPLETE if self.scan.running => {
                self.scan.done = iwm_rx::parse_scan_done(p.data).ok();
                if self.scan.done.is_some() {
                    self.scan.running = false;
                    self.scan.took_ms = (now_us() - self.scan.started_us) / 1000;
                }
            }
            iwm_rx::REPLY_ERROR => self.errors += 1,
            _ => {}
        }
    }

    /// Poll the receive ring for at most `us`, until `want` says a packet is the one.
    fn wait(&mut self, us: u64, want: &mut dyn FnMut(&mut Self, &Packet<'static>) -> bool) -> bool {
        let end = now_us() + us;
        loop {
            let mut matched = false;
            let got = self.rx_poll(&mut |d: &mut Self, p: &Packet<'static>| {
                d.note(p);
                if !matched && want(d, p) {
                    matched = true;
                }
                matched
            });
            if got {
                return true;
            }
            if now_us() >= end {
                return false;
            }
            delay_us(50);
        }
    }

    // -- firmware upload --
    fn load_chunk(&self, dst: u32, len: usize) -> bool {
        let pa = self.mem.stage.pa as u64;
        self.w(CSR_INT, INT_FH_TX);
        if !self.lock() {
            return false;
        }
        self.w(fh_tx_config(SRVC_CHNL), 0);
        self.w(FH_SRVC_CHNL_SRAM_ADDR, dst);
        self.w(fh_tfdib_ctrl0(SRVC_CHNL), pa as u32);
        self.w(fh_tfdib_ctrl1(SRVC_CHNL), (((pa >> 32) as u32) << 28) | len as u32);
        self.w(fh_tx_buf_sts(SRVC_CHNL), TX_BUF_STS_ONE_TFDB);
        self.w(fh_tx_config(SRVC_CHNL), TX_CONFIG_ENABLE | TX_CONFIG_CIRQ_HOST_ENDTFD);
        self.unlock();
        let ok = self.poll(CSR_INT, INT_FH_TX, INT_FH_TX, 1_000_000);
        self.w(CSR_INT, INT_FH_TX);
        self.w(CSR_FH_INT_STATUS, self.r(CSR_FH_INT_STATUS));
        ok
    }

    /// Upload one image of `fw` (from `file`), start its CPU and wait for ALIVE.
    fn load_image(&mut self, file: &[u8], fw: &iwm_fw::Fw, img: Image, name: &str) -> Result<iwm_rx::Alive, ()> {
        self.w(CSR_INT, 0xFFFF_FFFF);
        if let Err(why) = self.nic_init() {
            step!("{} image: {}", name, why);
            self.say_regs();
            return Err(());
        }
        self.w(CSR_UCODE_DRV_GP1_CLR, GP1_SW_BIT_RFKILL | GP1_CMD_BLOCKED);
        self.w(CSR_INT, 0xFFFF_FFFF);
        self.w(CSR_INT_MASK, INT_INI_SET_MASK);
        let (mut sections, mut bytes, mut nchunks) = (0usize, 0usize, 0usize);
        for s in fw.image(img).iter() {
            if s.is_separator() {
                break; // one CPU: its sections end at the first separator
            }
            let data = fw.bytes(file, s);
            for c in iwm_rx::chunks(s.devoff, data.len(), FH_TB_MAX) {
                self.mem.stage.bytes()[..c.len].copy_from_slice(&data[c.from..c.from + c.len]);
                fence(Ordering::SeqCst);
                let ext = (FW_MEM_EXTENDED_START..=FW_MEM_EXTENDED_END).contains(&c.dst);
                if ext && self.lock() {
                    self.prph_set(LMPM_CHICK, LMPM_CHICK_EXTENDED_ADDR_SPACE);
                    self.unlock();
                }
                let ok = self.load_chunk(c.dst, c.len);
                if ext && self.lock() {
                    self.prph_clear(LMPM_CHICK, LMPM_CHICK_EXTENDED_ADDR_SPACE);
                    self.unlock();
                }
                if !ok {
                    step!("{} image: the DMA of {} bytes to {:#x} did not finish (1 s)", name, c.len, c.dst);
                    self.say_regs();
                    return Err(());
                }
                nchunks += 1;
                bytes += c.len;
            }
            sections += 1;
        }
        self.mem.stage.bytes().fill(0);
        step!("{} image: {} sections, {} bytes in {} DMA transfers", name, sections, bytes, nchunks);
        // run it: the CPU leaves reset, and its first word is ALIVE
        self.w(CSR_RESET, 0);
        let mut alive = None;
        let got = self.wait(1_000_000, &mut |_d: &mut Self, p: &Packet<'static>| {
            if p.code == iwm_rx::ALIVE {
                alive = Some(iwm_rx::parse_alive(p.data));
                true
            } else {
                false
            }
        });
        match (got, alive) {
            (true, Some(Ok(a))) if a.ok() => {
                self.error_table = a.error_table;
                step!("{} image: ALIVE (layout {}, firmware {}.{}, scheduler at {:#x})", name, a.layout, a.ucode_major, a.ucode_minor, a.scd_base);
                Ok(a)
            }
            (true, Some(Ok(a))) => {
                step!("{} image: ALIVE with status {:#06x}, not 0xcafe (error table at {:#x})", name, a.status, a.error_table);
                self.say_regs();
                Err(())
            }
            (true, _) => {
                step!("{} image: an ALIVE of a length no layout has", name);
                Err(())
            }
            (false, _) => {
                step!("{} image: no ALIVE within 1 s", name);
                self.say_regs();
                Err(())
            }
        }
    }

    /// The scheduler and the command queue, once the firmware is alive.
    fn post_alive(&mut self) -> Result<(), &'static str> {
        if !self.lock() {
            return Err("no MAC access after ALIVE");
        }
        let base = self.prph_r(SCD_SRAM_BASE_ADDR);
        self.w(HBUS_TARG_MEM_WADDR, base + SCD_CONTEXT_OFFSET);
        for _ in (SCD_CONTEXT_OFFSET..SCD_SRAM_CLEAR_END).step_by(4) {
            self.w(HBUS_TARG_MEM_WDAT, 0); // the address moves on by itself
        }
        self.prph_w(SCD_DRAM_BASE_ADDR, (self.mem.bc.pa >> 10) as u32);
        self.prph_w(SCD_CHAINEXT_EN, 0);
        let q = self.cmdq;
        self.prph_w(scd_queue_status_bits(q), 1 << SCD_STTS_ACT_EN);
        self.prph_clear(SCD_AGGR_SEL, 1 << q);
        self.w(HBUS_TARG_WRPTR, q << 8);
        self.prph_w(scd_queue_rdptr(q), 0);
        let ctx = base + SCD_CONTEXT_OFFSET + 8 * q;
        self.mem_w(ctx, 0);
        self.mem_w(ctx + 4, (SCD_FRAME_LIMIT & 0x7F) | ((SCD_FRAME_LIMIT << 16) & 0x007F_0000));
        self.prph_w(scd_queue_status_bits(q), (1 << SCD_STTS_ACTIVE) | TX_FIFO_CMD | (1 << SCD_STTS_WSL) | SCD_STTS_REG_MSK);
        self.prph_set(SCD_EN_CTRL, 1 << q);
        self.prph_w(SCD_TXFACT, 0xFF);
        for ch in 0..8 {
            self.w(fh_tx_config(ch), TX_CONFIG_ENABLE | TX_CONFIG_CREDIT_ENABLE);
        }
        self.set(FH_TX_CHICKEN_BITS, TX_CHICKEN_SCD_AUTO_RETRY_EN);
        self.prph_clear(APMG_PCIDEV_STT, APMG_PCIDEV_STT_L1_ACT_DIS);
        self.unlock();
        Ok(())
    }

    /// Send one command and wait for its reply (1 s). The reply's data is kept in `reply`.
    fn command(&mut self, code: u8, payload: &[u8]) -> Result<(), &'static str> {
        self.send(None, code, payload, 1_000_000)
    }

    /// A wide command (group `group`), as `command`.
    fn command_wide(&mut self, (group, opcode): (u8, u8), payload: &[u8]) -> Result<(), &'static str> {
        self.send(Some(group), opcode, payload, 1_000_000)
    }

    /// One command with a legacy or a wide header on the firmware's command queue; its reply within `us`.
    fn send(&mut self, group: Option<u8>, code: u8, payload: &[u8], us: u64) -> Result<(), &'static str> {
        let idx = self.cmd_cur;
        let q = self.cmdq;
        let cmd = self.mem.cmd.bytes();
        let built = match group {
            None => iwm_rx::command(code, idx as u8, q as u8, payload, cmd),
            Some(g) => crate::iwm_cmd::command_wide(g, code, idx as u8, q as u8, payload, cmd),
        };
        let Some(n) = built else {
            return Err("a command too long for its buffer");
        };
        let Some(t) = iwm_rx::tfd(&[(dev_addr(self.mem.cmd), n)]) else {
            return Err("a command outside the chip's DMA reach");
        };
        if !crate::iwm_cmd::write_tfd(self.mem.tfds.bytes(), q, self.cmdq, idx, &t) {
            return Err("a descriptor for a queue other than the command queue (refused)");
        }
        let bc = self.mem.bc.bytes();
        let qbase = q as usize * BC_ENTRIES * 2;
        let e = iwm_rx::byte_count(n).to_le_bytes();
        bc[qbase + idx * 2..qbase + idx * 2 + 2].copy_from_slice(&e);
        if idx < 64 {
            bc[qbase + (256 + idx) * 2..qbase + (256 + idx) * 2 + 2].copy_from_slice(&e);
        }
        fence(Ordering::SeqCst);
        if !self.lock() {
            return Err("no MAC access to send a command");
        }
        self.cmd_cur = (idx + 1) % TX_RING;
        self.w(HBUS_TARG_WRPTR, self.cmd_cur as u32 | (q << 8));
        let mut failed = false;
        let got = self.wait(us, &mut |d: &mut Self, p: &Packet<'static>| {
            if p.is_reply() && p.qid as u32 == q && p.idx as usize == idx {
                let k = p.data.len().min(d.reply.len());
                d.reply[..k].copy_from_slice(&p.data[..k]);
                d.reply_len = k;
                failed = p.flags & iwm_rx::CMD_FAILED != 0;
                true
            } else {
                false
            }
        });
        self.unlock();
        match (got, failed) {
            (false, _) => Err("no reply in time"),
            (true, true) => Err("the chip says the command failed"),
            (true, false) => Ok(()),
        }
    }

    /// The first 2 KiB of an NVM section (all the fields we read lie there) into `out`. Returns the bytes read.
    fn nvm_read(&mut self, section: u16, out: &mut [u8; 2048]) -> Result<usize, &'static str> {
        self.command(iwm_rx::NVM_ACCESS_CMD, &iwm_rx::nvm_read_payload(section, 0, 2048))?;
        let r = self.reply;
        match iwm_rx::parse_nvm(&r[..self.reply_len]) {
            Ok(c) if c.section == section && c.offset == 0 => {
                out[..c.bytes.len()].copy_from_slice(c.bytes);
                Ok(c.bytes.len())
            }
            Ok(_) => Err("the answer is for another section or offset"),
            Err(iwm_rx::Why::BadStatus(_)) => Err("the chip says the section cannot be read"),
            Err(_) => Err("an answer the NVM layout does not allow"),
        }
    }

    // ---- W6: the calibration sections, the heard frames, the set-up after REGULAR's ALIVE, the scan ----

    /// Keep one INIT calibration section (the latest of each type and group) for the REGULAR image.
    fn keep_phy_db(&mut self, kind: u16, data: &[u8]) {
        use crate::iwm_cmd::{PHY_DB_CALIB_CHG_PAPD as PAPD, PHY_DB_CALIB_CHG_TXP as TXP};
        let group = if kind == PAPD || kind == TXP {
            match data.get(..2) {
                Some(g) => u16::from_le_bytes([g[0], g[1]]),
                None => {
                    self.phydb_lost += 1;
                    return;
                }
            }
        } else {
            0
        };
        let fits = (kind == PAPD && group < NUM_PAPD_GROUPS) || (kind == TXP && group < NUM_TXP_GROUPS) || group == 0;
        let room = PHYDB_FRAMES * PAGE - self.phydb_used;
        if !fits || data.len() > room || data.len() > u16::MAX as usize {
            self.phydb_lost += 1;
            return;
        }
        let store = self.mem.phydb.bytes();
        store[self.phydb_used..self.phydb_used + data.len()].copy_from_slice(data);
        let entry = (kind, group, self.phydb_used as u32, data.len() as u16);
        self.phydb_used += data.len();
        match self.phydb[..self.phydb_n].iter().position(|e| e.0 == kind && e.1 == group) {
            Some(i) => self.phydb[i] = entry, // a newer copy: the older bytes stay unused until wifi down
            None if self.phydb_n < PHYDB_MAX => {
                self.phydb[self.phydb_n] = entry;
                self.phydb_n += 1;
            }
            None => self.phydb_lost += 1,
        }
    }

    /// One RX_MPDU: kept for the station when it is a good frame with its PHY facts and the scan's stash has room.
    /// Keeps `last_phy` across subframes so 802.11n/ac A-MPDUs do not drop frames after subframe 1.
    fn heard_frame(&mut self, d: &[u8]) {
        self.scan.frames += 1;
        let (Ok(f), Some(phy)) = (iwm_rx::parse_rx_mpdu(d), self.scan.last_phy) else {
            self.scan.bad += 1;
            return;
        };
        if f.len() >= 36 && (f[0] == 0x80 || f[0] == 0x50) {
            let mut bssid = [0u8; 6];
            bssid.copy_from_slice(&f[16..22]);
            let tsf = u64::from_le_bytes([f[24], f[25], f[26], f[27], f[28], f[29], f[30], f[31]]);
            let (mut dtim_count, mut dtim_period) = (0u8, 1u8);
            let mut at = 36usize;
            while at + 2 <= f.len() {
                let id = f[at];
                let len = f[at + 1] as usize;
                let next = at + 2 + len;
                if next > f.len() {
                    break;
                }
                if id == 5 && len >= 2 {
                    dtim_count = f[at + 2];
                    dtim_period = f[at + 3].max(1);
                    break;
                }
                at = next;
            }
            let slot = self
                .beacon_timing
                .iter()
                .position(|t| t.valid && t.bssid == bssid)
                .or_else(|| self.beacon_timing.iter().position(|t| !t.valid))
                .unwrap_or(0);
            self.beacon_timing[slot] = BeaconTiming {
                valid: true,
                bssid,
                dtim_period,
                dtim_count,
                sys_time: phy.system_timestamp,
                beacon_tsf: tsf,
            };
        }
        if f.len() > HEARD_SLOT - 6 {
            self.scan.bad += 1;
            return;
        }
        if self.scan.heard_n == HEARD_SLOTS {
            self.scan.stash_full += 1;
            return;
        }
        let i = (self.scan.heard_h + self.scan.heard_n) % HEARD_SLOTS;
        let slot = &mut self.mem.heard.bytes()[i * HEARD_SLOT..(i + 1) * HEARD_SLOT];
        slot[0..2].copy_from_slice(&(f.len() as u16).to_le_bytes());
        slot[2..4].copy_from_slice(&phy.signal.to_le_bytes());
        slot[4..6].copy_from_slice(&phy.channel.to_le_bytes());
        slot[6..6 + f.len()].copy_from_slice(f);
        self.scan.heard_n += 1;
    }

    /// The oldest kept frame into `dst`: its length, signal (dBm) and channel. The slot is cleared.
    fn pop_heard(&mut self, dst: &mut [u8]) -> Option<(usize, i16, u16)> {
        if self.scan.heard_n == 0 {
            return None;
        }
        let i = self.scan.heard_h;
        let slot = &mut self.mem.heard.bytes()[i * HEARD_SLOT..(i + 1) * HEARD_SLOT];
        let len = u16::from_le_bytes([slot[0], slot[1]]) as usize;
        let signal = i16::from_le_bytes([slot[2], slot[3]]);
        let channel = u16::from_le_bytes([slot[4], slot[5]]);
        self.scan.heard_h = (i + 1) % HEARD_SLOTS;
        self.scan.heard_n -= 1;
        if len > dst.len() || len > HEARD_SLOT - 6 {
            slot.fill(0);
            self.scan.bad += 1;
            return None;
        }
        dst[..len].copy_from_slice(&slot[6..6 + len]);
        slot.fill(0);
        self.scan.passed_up += 1;
        Some((len, signal, channel))
    }

    /// The calibration sections back to the firmware, in the reference's order: CFG, NCH, every PAPD group, every
    /// TXP group. Each is sent and its reply waited for briefly (the reference does not wait); 1 ms between groups.
    fn send_phy_db(&mut self) -> Result<usize, &'static str> {
        use crate::iwm_cmd::*;
        let mut sent = 0;
        let order = [
            (PHY_DB_CFG, 1u16),
            (PHY_DB_CALIB_NCH, 1),
            (PHY_DB_CALIB_CHG_PAPD, NUM_PAPD_GROUPS),
            (PHY_DB_CALIB_CHG_TXP, NUM_TXP_GROUPS),
        ];
        for (kind, groups) in order {
            for g in 0..groups {
                let found = self.phydb[..self.phydb_n].iter().find(|e| e.0 == kind && e.1 == g).copied();
                let Some((_, _, off, len)) = found else {
                    if kind == PHY_DB_CFG || kind == PHY_DB_CALIB_NCH {
                        return Err("a calibration section the INIT run did not give");
                    }
                    continue; // a group the INIT run left out: the reference skips an empty one too
                };
                let mut buf = [0u8; PAGE - 4];
                let data = &self.mem.phydb.bytes()[off as usize..off as usize + len as usize];
                let Some(n) = phy_db(kind, data, &mut buf) else {
                    return Err("a calibration section too long for a command");
                };
                if let Err(why) = self.send(None, PHY_DB_CMD, &buf[..n], 500_000) {
                    step!("PHY_DB_CMD kind={} group={} failed: {}", kind, g, why);
                    return Err("PHY_DB_CMD");
                }
                sent += 1;
                if kind == PHY_DB_CALIB_CHG_PAPD || kind == PHY_DB_CALIB_CHG_TXP {
                    delay_us(1000);
                }
            }
        }
        Ok(sent)
    }

    /// After the REGULAR image's ALIVE: the reference's set-up for a station that only listens. No data queue is
    /// enabled; the scan station's queue is the only one besides the command queue (the architect's Q1 rule).
    fn setup_regular(&mut self) -> Result<(), &'static str> {
        use crate::iwm_cmd::*;
        let f = self.fwf;
        let tx = self.valid_tx();
        self.command(iwm_rx::TX_ANT_CONFIGURATION_CMD, &(tx as u32).to_le_bytes()).map_err(|_| "TX_ANT_CONFIGURATION")?;
        let n = self.send_phy_db()?;
        step!("calibration: {} sections back to the firmware ({} could not be kept)", n, self.phydb_lost);
        let mut phy = [0u8; 12];
        phy[..4].copy_from_slice(&self.phy_sku.to_le_bytes());
        phy[4..8].copy_from_slice(&f.regular_calib.0.to_le_bytes());
        phy[8..12].copy_from_slice(&f.regular_calib.1.to_le_bytes());
        if let Err(why) = self.send(None, iwm_rx::PHY_CONFIGURATION_CMD, &phy, 5_000_000) {
            step!(
                "PHY_CONFIGURATION: {} (sku={:#x}, calib=({:#x},{:#x}))",
                why,
                self.phy_sku,
                f.regular_calib.0,
                f.regular_calib.1
            );
            return Err("PHY_CONFIGURATION");
        }
        self.command(iwm_rx::BT_CONFIG, &[3, 0, 0, 0, 0x10, 0, 0, 0]).map_err(|_| "BT_CONFIG")?;
        if !f.dqa {
            return Err("a firmware without DQA (scanning here needs it)");
        }
        self.command_wide(DQA_ENABLE, &dqa_enable(self.cmdq)).map_err(|_| "DQA_ENABLE")?;
        // the scan station and its queue
        if !self.lock() {
            return Err("no MAC access for the scan station's queue");
        }
        self.w(HBUS_TARG_WRPTR, self.auxq << 8);
        self.unlock();
        let cfg = scd_queue_cfg(AUX_STA_ID, self.auxq as u8, TX_FIFO_MCAST, MAX_TID_COUNT);
        self.command(SCD_QUEUE_CFG, &cfg).map_err(|_| "SCD_QUEUE_CFG for the scan station's queue")?;
        self.command(ADD_STA, &add_aux_sta(AUX_STA_ID, self.auxq)).map_err(|_| "ADD_STA (the scan station)")?;
        if !add_sta_ok(&self.reply[..self.reply_len]) {
            return Err("the firmware refused the scan station");
        }
        let rx = self.valid_rx();
        for id in 0..3u32 {
            self.command(PHY_CONTEXT_CMD, &phy_context_add(id, 1, rx, tx)).map_err(|_| "PHY_CONTEXT")?;
        }
        self.command(REPLY_THERMAL_MNG_BACKOFF, &[0; 4]).map_err(|_| "THERMAL_MNG_BACKOFF")?;
        if f.ct_kill {
            self.command_wide(TEMP_REPORTING_THRESHOLDS, &temp_thresholds()).map_err(|_| "TEMP_REPORTING_THRESHOLDS")?;
        }
        self.command(POWER_TABLE_CMD, &power_table()).map_err(|_| "POWER_TABLE")?;
        if f.lar {
            self.command(MCC_UPDATE_CMD, &mcc_update(f.mcc_get_current)).map_err(|_| "MCC_UPDATE")?;
            if f.lar_v3 {
                match mcc_reply_v3(&self.reply[..self.reply_len]) {
                    Some(n) => step!("regulatory: the firmware answers for the world (ZZ) with {} channels", n),
                    None => return Err("an MCC reply of a length its channel count does not allow"),
                }
            }
        }
        Ok(())
    }

    /// The antennas the firmware and the NVM both allow (TX, then RX).
    fn valid_tx(&self) -> u8 {
        let fw = ((self.phy_sku >> 16) & 0xF) as u8;
        let nvm = self.nvm.map_or(0xF, |n| n.antennas().0);
        if fw & nvm != 0 {
            fw & nvm
        } else {
            fw
        }
    }
    fn valid_rx(&self) -> u8 {
        let fw = ((self.phy_sku >> 20) & 0xF) as u8;
        let nvm = self.nvm.map_or(0xF, |n| n.antennas().1);
        if fw & nvm != 0 {
            fw & nvm
        } else {
            fw
        }
    }

    /// Start a passive scan of every channel the NVM marks valid. Refused with the radio switch off.
    fn scan_start(&mut self) -> Result<usize, &'static str> {
        if !self.up {
            return Err("the chip is not up");
        }
        if self.r(CSR_GP_CNTRL) & GP_HW_RF_KILL_SW == 0 {
            self.rfkill = true;
            return Err("the radio switch is off (RF-kill)");
        }
        if self.scan.running {
            return Err("a scan is already running");
        }
        let Some(nvm) = self.nvm else { return Err("no NVM card info") };
        let mut chans = [0u8; 39];
        let mut n = 0;
        for (i, &c) in iwm_rx::CHANNELS.iter().enumerate() {
            if nvm.flags[i] & iwm_rx::CH_VALID != 0 && n < self.fwf.n_scan_channels.min(39) {
                chans[n] = c;
                n += 1;
            }
        }
        let setup = crate::iwm_cmd::ScanSetup {
            channels: &chans[..n],
            n_scan_channels: self.fwf.n_scan_channels,
            tx_ant: self.valid_tx(),
            rx_ant: self.valid_rx(),
            band_5ghz: nvm.sku & iwm_rx::SKU_52GHZ != 0,
            aux_sta: AUX_STA_ID,
        };
        let mut req = [0u8; 2048];
        let Some(len) = crate::iwm_cmd::lmac_scan(&setup, &mut req) else {
            return Err("no channel to scan, or more than the firmware takes");
        };
        if !crate::iwm_cmd::lmac_scan_is_passive(&req[..len], self.fwf.n_scan_channels) {
            return Err("the scan request is not passive; not sent");
        }
        self.scan = ScanState { scans: self.scan.scans + 1, started_us: now_us(), running: true, ..ScanState::default() };
        self.mem.heard.bytes().fill(0);
        if let Err(why) = self.command(crate::iwm_cmd::SCAN_OFFLOAD_REQUEST_CMD, &req[..len]) {
            self.scan.running = false;
            return Err(why);
        }
        Ok(n)
    }

    /// Move the receive ring along (from a command, interrupts on); the scan ends by its notification or at 10 s.
    fn poll_rx(&mut self) {
        self.rx_poll(&mut |d: &mut Self, p: &Packet<'static>| {
            d.note(p);
            false
        });
        if self.scan.running && now_us() - self.scan.started_us > SCAN_LIMIT_US {
            self.scan.running = false;
            self.scan.timed_out = true;
            self.scan.took_ms = SCAN_LIMIT_US / 1000;
        }
    }

    // ---- W7: join, transmit, associate, leave ----------------------------------------------------------------------

    fn join_inner(&mut self, b: &crate::wlan::frame::BssInfo) -> Result<(), &'static str> {
        use crate::iwm_cmd::*;
        let Some(nvm) = self.nvm else { return Err("no NVM") };
        let (rx, tx_ant) = (self.valid_rx(), self.valid_tx());
        self.assoc.channel = b.channel;
        self.assoc.bssid = b.bssid;
        self.assoc.te_uid = 0;
        self.assoc.te_started = false;

        self.command(PHY_CONTEXT_CMD, &phy_context_cmd(0, ACTION_MODIFY, b.channel, rx, tx_ant)).map_err(|_| "PHY_CONTEXT")?;
        let mac_cmd = mac_ctx_cmd(ACTION_ADD, nvm.mac, b.bssid, b.channel, b.beacon_int, false, 0, false, b.channel >= 36);
        self.command(MAC_CONTEXT_CMD, &mac_cmd).map_err(|_| "MAC_CONTEXT")?;
        self.assoc.mac_added = true;
        let mut bcmd = [0u8; BINDING_LEN_CDB];
        let blen = binding_cmd(ACTION_ADD, 0, 0, self.fwf.binding_cdb, &mut bcmd);
        self.command(BINDING_CONTEXT_CMD, &bcmd[..blen]).map_err(|_| "BINDING")?;
        self.assoc.binding_added = true;
        if !self.assoc.queue_added {
            if !self.lock() {
                return Err("no MAC access for TX queue");
            }
            self.w(HBUS_TARG_WRPTR, (self.assoc.dataq << 8) | (self.assoc.tx_cur as u32));
            self.unlock();
            let scd = scd_queue_cfg_ssn(STATION_ID, self.assoc.dataq as u8, TX_FIFO_BE, TID_NON_QOS, true, self.assoc.tx_cur as u16);
            self.command(SCD_QUEUE_CFG, &scd).map_err(|_| "SCD_QUEUE_CFG")?;
            self.assoc.queue_added = true;
        }
        let sta = add_sta_cmd(false, b.bssid, 1 << self.assoc.dataq, 0, 0, 0);
        self.command(ADD_STA, &sta).map_err(|_| "ADD_STA")?;
        if iwm_rx::parse_add_sta_resp(&self.reply[..self.reply_len]) != Ok(true) {
            return Err("ADD_STA refused");
        }
        self.assoc.sta_added = true;
        self.command(LQ_CMD, &lq_cmd(STATION_ID, b.channel, tx_ant)).map_err(|_| "LQ_CMD")?;
        let _ = self.command(REPLY_BEACON_FILTERING_CMD, &[0u8; BEACON_FILTER_LEN]);
        self.command(MAC_PM_POWER_TABLE, &mac_power_cmd(0)).map_err(|_| "MAC_POWER")?;
        self.command(MCAST_FILTER_CMD, &mcast_filter_cmd(b.bssid, true)).map_err(|_| "MCAST_FILTER")?;
        let dur = (b.beacon_int.max(100) as u32).saturating_mul(20);
        self.command(TIME_EVENT_CMD, &time_event_cmd(ACTION_ADD, 0, dur, 50, 0)).map_err(|_| "TIME_EVENT")?;
        if let Ok(resp) = iwm_rx::parse_time_event_resp(&self.reply[..self.reply_len]) {
            self.assoc.te_uid = resp.unique_id;
            let _ = self.wait(500_000, &mut |d: &mut Self, _p: &Packet<'static>| d.assoc.te_started);
        }
        self.assoc.active = true;
        self.assoc.associated = false;
        Ok(())
    }

    fn join_bss(&mut self, b: &crate::wlan::frame::BssInfo) -> bool {
        // SAFETY: shell/command context only.
        unsafe { *addr_of_mut!(LAST_JOIN_ERR) = None };
        if self.r(CSR_INT) & (INT_SW_ERR | INT_HW_ERR) != 0 {
            self.say_regs();
            // SAFETY: shell/command context only.
            unsafe { *addr_of_mut!(LAST_JOIN_ERR) = Some("Radio firmware error (re-run wifi up)") };
            return false;
        }
        self.leave_bss();
        if let Err(why) = self.join_inner(b) {
            step!("join_bss failed at {}", why);
            self.say_regs();
            // SAFETY: shell/command context only.
            unsafe { *addr_of_mut!(LAST_JOIN_ERR) = Some(why) };
            self.leave_bss();
            return false;
        }
        true
    }

    fn tx_frame(&mut self, frame: &[u8]) -> bool {
        use crate::iwm_cmd::*;
        if !self.up || !self.assoc.active || frame.len() < 24 || frame.len() > 2048 {
            return false;
        }
        if self.assoc.in_flight >= TX_RING - 1 {
            self.poll_rx();
            if self.assoc.in_flight >= TX_RING - 1 {
                return false;
            }
        }
        let fc0 = frame[0];
        let fc1 = frame[1];
        let is_mgmt = (fc0 & 0x0C) == 0x00;
        let has_qos = (fc0 & 0x0C) == 0x08 && (fc0 & 0x80) != 0;
        let from_to_ds = (fc1 & 0x03) == 0x03;
        let hdr_len = 24 + if from_to_ds { 6 } else { 0 } + if has_qos { 2 } else { 0 };
        if hdr_len > frame.len() {
            return false;
        }
        let mh_pad = if hdr_len & 3 != 0 { 2 } else { 0 };
        let payload = &frame[hdr_len..];
        let unicast = (frame[4] & 1) == 0;
        let idx = self.assoc.tx_cur;
        let q = self.assoc.dataq;

        let cmd_off = idx * 256;
        let cmd_pa = dev_addr(self.mem.tx_cmds) + cmd_off as u64;
        let dram_pa = cmd_pa + 240;
        let txc = tx_cmd(&TxCmdParams {
            frame_len: frame.len() as u16,
            hdr_len: hdr_len as u8,
            is_mgmt,
            unicast,
            channel: self.assoc.channel,
            tx_ant: self.valid_tx(),
            dram_pa,
        });
        let cmds = self.mem.tx_cmds.bytes();
        let slot = &mut cmds[cmd_off..cmd_off + 256];
        slot.fill(0);
        slot[0..4].copy_from_slice(&[TX_CMD, 0, idx as u8, q as u8]);
        slot[4..4 + TX_CMD_LEN].copy_from_slice(&txc);
        slot[4 + TX_CMD_LEN..4 + TX_CMD_LEN + hdr_len].copy_from_slice(&frame[..hdr_len]);

        let tb1_pa = cmd_pa + TB0_SIZE as u64;
        let tb1_len = 4 + TX_CMD_LEN + hdr_len + mh_pad - TB0_SIZE;
        let tfd_opt = if !payload.is_empty() {
            let data_off = idx * 2048;
            let data_pa = dev_addr(self.mem.tx_data) + data_off as u64;
            self.mem.tx_data.bytes()[data_off..data_off + payload.len()].copy_from_slice(payload);
            iwm_rx::tfd(&[(cmd_pa, TB0_SIZE), (tb1_pa, tb1_len), (data_pa, payload.len())])
        } else {
            iwm_rx::tfd(&[(cmd_pa, TB0_SIZE), (tb1_pa, tb1_len)])
        };
        let Some(tfd) = tfd_opt else { return false };
        if !write_tfd_tx(self.mem.tx_tfds.bytes(), q, self.assoc.dataq, idx, &tfd) {
            return false;
        }
        let bc = self.mem.bc.bytes();
        let qbase = q as usize * BC_ENTRIES * 2;
        let e = tx_byte_count(frame.len(), STATION_ID, self.fwf.dw_bc_table).to_le_bytes();
        bc[qbase + idx * 2..qbase + idx * 2 + 2].copy_from_slice(&e);
        if idx < 64 {
            bc[qbase + (256 + idx) * 2..qbase + (256 + idx) * 2 + 2].copy_from_slice(&e);
        }
        fence(Ordering::SeqCst);
        if !self.lock() {
            return false;
        }
        self.assoc.tx_cur = (idx + 1) % TX_RING;
        self.assoc.in_flight += 1;
        self.assoc.tx_frames += 1;
        self.w(HBUS_TARG_WRPTR, self.assoc.tx_cur as u32 | (q << 8));
        self.unlock();
        true
    }

    fn mark_associated(&mut self, b: &crate::wlan::frame::BssInfo, aid: u16) -> bool {
        use crate::iwm_cmd::*;
        if !self.up || !self.assoc.active {
            return false;
        }
        let Some(nvm) = self.nvm else { return false };
        let sta = add_sta_cmd(true, b.bssid, 1 << self.assoc.dataq, 0, 0, aid);
        let _ = self.command(ADD_STA, &sta);
        let timing = self
            .beacon_timing
            .iter()
            .find(|t| t.valid && t.bssid == b.bssid && t.sys_time != 0)
            .map(|t| crate::iwm_cmd::AssocTiming {
                dtim_period: t.dtim_period,
                dtim_count: t.dtim_count,
                sys_time: t.sys_time,
                beacon_tsf: t.beacon_tsf,
            });
        let mac_cmd = mac_ctx_cmd_timed(ACTION_MODIFY, nvm.mac, b.bssid, b.channel, b.beacon_int, true, aid, false, b.channel >= 36, timing);
        if self.command(MAC_CONTEXT_CMD, &mac_cmd).is_err() {
            return false;
        }
        if !self.fwf.dynamic_quota {
            let mut tq = [0u8; TIME_QUOTA_LEN_V2];
            let tq_len = time_quota_cmd(0, true, self.fwf.quota_ll, &mut tq);
            if self.command(TIME_QUOTA_CMD, &tq[..tq_len]).is_err() {
                return false;
            }
            self.assoc.quota_added = true;
        }
        let _ = self.command(LQ_CMD, &lq_cmd(STATION_ID, b.channel, self.valid_tx()));
        let _ = self.command(MCAST_FILTER_CMD, &mcast_filter_cmd(b.bssid, true));
        let _ = self.command(MAC_PM_POWER_TABLE, &mac_power_cmd(0));
        let _ = self.send(None, REPLY_SF_CFG_CMD, &sf_cfg_cmd(1), 100_000);
        self.assoc.associated = true;
        true
    }

    fn leave_bss(&mut self) {
        use crate::iwm_cmd::*;
        if !self.assoc.active
            && !self.assoc.mac_added
            && !self.assoc.binding_added
            && !self.assoc.sta_added
            && !self.assoc.quota_added
            && self.assoc.te_uid == 0
        {
            return;
        }
        if self.up && self.r(CSR_INT) & (INT_SW_ERR | INT_HW_ERR) == 0 {
            if self.assoc.te_uid != 0 {
                let _ = self.command(TIME_EVENT_CMD, &time_event_cmd(ACTION_REMOVE, 0, 0, 0, self.assoc.te_uid));
            }
            if self.assoc.quota_added {
                let mut tq = [0u8; TIME_QUOTA_LEN_V2];
                let tq_len = time_quota_cmd(0, false, self.fwf.quota_ll, &mut tq);
                let _ = self.command(TIME_QUOTA_CMD, &tq[..tq_len]);
            }
            let mac = self.nvm.map_or([0; 6], |n| n.mac);
            let ch = self.assoc.channel.max(1);
            if self.assoc.associated && self.assoc.mac_added {
                let mac_cmd = mac_ctx_cmd(ACTION_MODIFY, mac, self.assoc.bssid, ch, 100, false, 0, false, ch >= 36);
                let _ = self.command(MAC_CONTEXT_CMD, &mac_cmd);
            }
            if self.assoc.sta_added {
                let _ = self.command(TXPATH_FLUSH, &tx_path_flush_cmd(STATION_ID as u32, 0xFFFF));
                let _ = self.command(REMOVE_STA, &rm_sta_cmd(STATION_ID));
            }
            if self.assoc.binding_added {
                let mut bcmd = [0u8; BINDING_LEN_CDB];
                let blen = binding_cmd(ACTION_REMOVE, 0, 0, self.fwf.binding_cdb, &mut bcmd);
                let _ = self.command(BINDING_CONTEXT_CMD, &bcmd[..blen]);
            }
            if self.assoc.mac_added {
                let mac_cmd = mac_ctx_cmd(ACTION_REMOVE, mac, self.assoc.bssid, ch, 100, false, 0, false, ch >= 36);
                let _ = self.command(MAC_CONTEXT_CMD, &mac_cmd);
            }
        }
        self.assoc.active = false;
        self.assoc.associated = false;
        self.assoc.mac_added = false;
        self.assoc.binding_added = false;
        self.assoc.sta_added = false;
        self.assoc.quota_added = false;
        self.assoc.channel = 0;
        self.assoc.bssid = [0; 6];
        self.assoc.te_uid = 0;
        self.assoc.te_started = false;
        if !self.up {
            self.assoc = AssocState { dataq: DQA_MIN_MGMT_QUEUE, ..AssocState::default() };
        }
    }

    /// INIT image: BT config, NVM, the calibration. REGULAR image after.
    fn bring_up(&mut self, file: &[u8]) -> bool {
        let fw = match iwm_fw::parse(file) {
            Ok(fw) => fw,
            Err(why) => {
                step!("the firmware file is not one this driver reads: {:?}", why);
                return false;
            }
        };
        self.phy_sku = fw.phy_sku.unwrap_or(0);
        {
            use crate::iwm_cmd::*;
            self.fwf = FwFeatures {
                dqa: fw.has_capa(CAPA_DQA_SUPPORT),
                lar: fw.has_capa(CAPA_LAR_SUPPORT),
                lar_v3: fw.has_capa(CAPA_LAR_SUPPORT_V3),
                mcc_get_current: fw.has_api(API_WIFI_MCC_UPDATE),
                ct_kill: fw.has_capa(CAPA_CT_KILL_BY_FW),
                sta_type: fw.has_api(API_STA_TYPE),
                umac_scan: fw.has_capa(CAPA_UMAC_SCAN),
                binding_cdb: fw.has_capa(CAPA_BINDING_CDB_SUPPORT),
                quota_ll: fw.has_api(API_QUOTA_LOW_LATENCY),
                dynamic_quota: fw.has_capa(CAPA_DYNAMIC_QUOTA),
                dw_bc_table: fw.flags & UCODE_TLV_FLAGS_DW_BC_TABLE != 0,
                n_scan_channels: fw.n_scan_channels as usize,
                regular_calib: fw.image(Image::Regular).calib.unwrap_or((0, 0)),
            };
            // the command queue the firmware expects (both 7265 files: DQA, queue 0), chosen before any ring is set
            self.cmdq = command_queue(self.fwf.dqa);
            self.auxq = aux_queue(self.fwf.dqa);
        }
        step!(
            "firmware '{}', version {}.{}, {} records; PHY SKU {:#010x}",
            core::str::from_utf8(fw.name()).unwrap_or("?"),
            fw.ver >> 24,
            (fw.ver >> 16) & 0xFF,
            fw.records,
            self.phy_sku
        );
        if fw.num_cpu == Some(2) {
            step!("a firmware for two CPUs; this driver loads one-CPU images only");
            return false;
        }
        step!(
            "firmware features: DQA {} (command queue {}), LAR {}, scan form {}, {} scan channels",
            if self.fwf.dqa { "yes" } else { "no" },
            self.cmdq,
            if self.fwf.lar { "yes" } else { "no" },
            if self.fwf.umac_scan { "UMAC" } else { "LMAC" },
            self.fwf.n_scan_channels
        );
        if self.fwf.umac_scan || self.fwf.sta_type {
            step!("a firmware with the UMAC scan or the newer station command; this driver has neither yet");
            return false;
        }
        if let Err(why) = self.start_hw() {
            step!("power-up: {}", why);
            self.say_regs();
            return false;
        }
        step!("power-up: NIC ready, MAC clock up; radio switch {}", if self.rfkill { "OFF (RF-kill): the firmware still loads, the radio stays off" } else { "on" });
        if self.load_image(file, &fw, Image::Init, "INIT").is_err() {
            return false;
        }
        if let Err(why) = self.post_alive() {
            step!("INIT image: {}", why);
            return false;
        }
        // Bluetooth coexistence (the 7000 family wants it before the NVM): Wi-Fi mode, high-band retention
        if let Err(why) = self.command(iwm_rx::BT_CONFIG, &[3, 0, 0, 0, 0x10, 0, 0, 0]) {
            step!("BT_CONFIG: {}", why);
            return false;
        }
        let (mut hw, mut sw) = ([0u8; 2048], [0u8; 2048]);
        let hn = match self.nvm_read(iwm_rx::NVM_HW, &mut hw) {
            Ok(n) => n,
            Err(why) => {
                step!("NVM hardware section: {}", why);
                return false;
            }
        };
        let sn = match self.nvm_read(iwm_rx::NVM_SW, &mut sw) {
            Ok(n) => n,
            Err(why) => {
                step!("NVM software section: {}", why);
                return false;
            }
        };
        match iwm_rx::parse_nvm_info(&hw[..hn], &sw[..sn]) {
            Ok(info) => {
                let (c24, c5) = info.valid();
                let (tx, rx) = info.antennas();
                step!(
                    "NVM: MAC {:02x}:{:02x}:{:02x}:..:..:.. (the rest is not shown), version {:#06x}, SKU {:#06x}, {} channels at 2.4 GHz and {} at 5 GHz, antennas TX {:#x} RX {:#x}",
                    info.mac[0], info.mac[1], info.mac[2], info.version, info.sku, c24, c5, tx, rx
                );
                self.nvm = Some(info);
            }
            Err(_) => {
                step!("NVM: the sections are too short for the 7000 layout ({} and {} bytes)", hn, sn);
                return false;
            }
        }
        self.nvm_hw = hw;
        self.nvm_sw = sw;
        // smart FIFO off for the INIT image (state 3, everything else 0)
        let mut sf = [0u8; 92];
        sf[0] = 3;
        if let Err(why) = self.command(iwm_rx::REPLY_SF_CFG_CMD, &sf) {
            step!("SF_CFG: {}", why);
            return false;
        }
        // the antennas the firmware and the NVM both allow, then the PHY config with the INIT image's triggers
        let fw_tx = (self.phy_sku >> 16) & 0xF;
        let nvm_tx = self.nvm.map_or(0xF, |n| n.antennas().0 as u32);
        let tx = if fw_tx & nvm_tx != 0 { fw_tx & nvm_tx } else { fw_tx };
        if let Err(why) = self.command(iwm_rx::TX_ANT_CONFIGURATION_CMD, &tx.to_le_bytes()) {
            step!("TX_ANT_CONFIGURATION: {}", why);
            return false;
        }
        let (flow, event) = fw.image(Image::Init).calib.unwrap_or((0, 0));
        let mut phy = [0u8; 12];
        phy[..4].copy_from_slice(&self.phy_sku.to_le_bytes());
        phy[4..8].copy_from_slice(&flow.to_le_bytes());
        phy[8..12].copy_from_slice(&event.to_le_bytes());
        self.init_complete = false;
        self.calib_results = 0;
        self.phydb_n = 0;
        self.phydb_used = 0;
        self.phydb_lost = 0;
        if let Err(why) = self.command(iwm_rx::PHY_CONFIGURATION_CMD, &phy) {
            step!("PHY_CONFIGURATION: {}", why);
            return false;
        }
        let done = self.wait(4_000_000, &mut |d: &mut Self, _p: &Packet<'static>| d.init_complete && d.calib_results > 0);
        if !done && !(self.init_complete && self.calib_results > 0) {
            step!(
                "calibration: not finished within 4 s (INIT_COMPLETE {}, {} calibration results)",
                if self.init_complete { "seen" } else { "not seen" },
                self.calib_results
            );
            self.say_regs();
            return false;
        }
        step!("calibration: INIT_COMPLETE, {} calibration results", self.calib_results);
        // the regular image
        self.stop_device();
        if let Err(why) = self.start_hw() {
            step!("power-up for the regular image: {}", why);
            self.say_regs();
            return false;
        }
        if self.load_image(file, &fw, Image::Regular, "REGULAR").is_err() {
            return false;
        }
        if let Err(why) = self.post_alive() {
            step!("REGULAR image: {}", why);
            return false;
        }
        if let Err(why) = self.setup_regular() {
            step!("set-up after ALIVE: {}", why);
            self.say_regs();
            return false;
        }
        self.up = true;
        step!(
            "the chip is up and listening only: command queue {}, scan station queue {}, no data queue; {} firmware error reports seen",
            self.cmdq, self.auxq, self.errors
        );
        true
    }
}

// ---- the commands -------------------------------------------------------------------------------------------------------

fn find() -> Option<((u8, u8, u8), u16)> {
    let at = crate::pci::find_by(255, |b, d, f, id| crate::hwdb::pci_part(BINDS, b, d, f, id).is_some())?;
    let id = crate::pci::cfg_read32(at.0, at.1, at.2, 0);
    Some((at, (id >> 16) as u16))
}

fn frames_used() -> usize {
    crate::frame::used_frames()
}

/// Whether an Intel Wi-Fi chip AfriSovera drives (7265 or 3165) is on the PCI bus.
pub fn present() -> bool {
    find().is_some()
}

/// The PCI function this driver is running, for `hwscan`.
pub fn at() -> Option<(u8, u8, u8)> {
    with_dev(|d| d.at)
}

/// `wifi up`
pub fn up() {
    if crate::report::capturing() {
        crate::kprintln!("wifi up: refused from the network; run it at this PC");
        return;
    }
    down_quiet();
    log_clear();
    let Some((at, device)) = find() else {
        step!("no Intel Wi-Fi chip AfriSovera drives on this PC (Wireless 7265 or 3165; `wifi` lists the chips)");
        return;
    };
    let (b, d, f) = at;
    let bar = crate::pci::bar_mem(b, d, f, 0);
    if bar == 0 || !crate::mmu::map_mmio(bar, 0x2000, "intel-wifi") {
        step!("8086:{:04x} at {:02x}:{:02x}.{} has no usable BAR0", device, b, d, f);
        return;
    }
    crate::pci::enable(b, d, f, 0x406); // memory decoding, bus mastering, INTx off (polled)
    // SAFETY: shell context, one command at a time.
    unsafe { *addr_of_mut!(FRAMES_BEFORE) = frames_used() };
    let mem = match alloc_all() {
        Ok(m) => m,
        Err(what) => {
            step!("not enough free memory in one piece for {}; nothing was changed", what);
            return;
        }
    };
    let mut dev = Dev {
        bar,
        at,
        device,
        hw_rev: 0,
        mem,
        cmd_cur: 0,
        rx_read: 0,
        rfkill: false,
        phy_sku: 0,
        error_table: 0,
        init_complete: false,
        calib_results: 0,
        errors: 0,
        reply: [0; 2056],
        reply_len: 0,
        nvm_hw: [0; 2048],
        nvm_sw: [0; 2048],
        nvm: None,
        up: false,
        cmdq: crate::iwm_cmd::OLD_CMD_QUEUE,
        auxq: crate::iwm_cmd::OLD_AUX_QUEUE,
        fwf: FwFeatures::default(),
        phydb: [(0, 0, 0, 0); PHYDB_MAX],
        phydb_n: 0,
        phydb_used: 0,
        phydb_lost: 0,
        scan: ScanState::default(),
        assoc: AssocState { dataq: crate::iwm_cmd::DQA_MIN_MGMT_QUEUE, ..AssocState::default() },
        beacon_timing: [BeaconTiming::default(); 4],
    };
    dev.hw_rev = dev.r(CSR_HW_REV);
    let (bad, total, first) = dev.mem.dma_check();
    step!(
        "8086:{:04x} at {:02x}:{:02x}.{}, BAR0 {:#x}, CSR_HW_REV {:#06x} (type {:#05x}, step {}, dash {}); {} frames of DMA memory",
        device, b, d, f, bar, dev.hw_rev, dev.hw_rev & 0xFFF0, (dev.hw_rev >> 2) & 3, dev.hw_rev & 3, dev.mem.frames()
    );
    if bad == 0 {
        step!("dma_check: all {} regions page aligned and below 64 GiB (the chip's 36-bit reach)", total);
    } else {
        step!("dma_check: {} of {} regions outside the chip's reach (first: {}); stopped", bad, total, first);
        dev.mem.free_all();
        return;
    }
    let Some(name) = iwm_rx::firmware_for(device, dev.hw_rev) else {
        step!("no firmware file for this device and revision; stopped");
        dev.mem.free_all();
        return;
    };
    let Some(row) = crate::fwdb::by_name(name) else {
        step!("{} is not in the firmware list; stopped", name);
        dev.mem.free_all();
        return;
    };
    step!("firmware {} (picked by CSR_HW_REV); checking its size and sha256", name);
    let mut from = [0u8; 32];
    let pci = crate::fwdb::Dev::PciId { vendor: 0x8086, device };
    let mut reached = false;
    let r = crate::fwdb::send(row, pci, |file| {
        reached = true;
        dev.bring_up(file)
    }, &mut from);
    if let Err(why) = r {
        if !reached {
            step!("firmware {}: {}", name, why); // the store's own reason: missing, wrong size, wrong hash
        }
    }
    if dev.up {
        // SAFETY: shell context.
        unsafe { *addr_of_mut!(DEV) = Some(dev) };
        if crate::wifinet::attach_radio() {
            step!("the station has the radio: `wifi scan` listens (passive: nothing is sent), `wifi down` stops it");
        } else {
            step!("the station could not take the radio; `wifi scan` will not reach it");
        }
    } else {
        dev.stop_device();
        dev.mem.free_all();
        step!("stopped; every frame given back ({} used before, {} now)", unsafe { *addr_of!(FRAMES_BEFORE) }, frames_used());
    }
}

fn down_quiet() -> bool {
    crate::wifinet::detach_radio(); // the station lets go of the radio before the chip stops
    // SAFETY: shell context.
    let held = unsafe { (*addr_of_mut!(DEV)).take() };
    match held {
        Some(mut d) => {
            d.stop_device();
            d.mem.free_all();
            true
        }
        None => false,
    }
}

/// `wifi down`
pub fn down() {
    if down_quiet() {
        let (before, now) = (unsafe { *addr_of!(FRAMES_BEFORE) }, frames_used());
        crate::kprintln!(
            "wifi down: the chip is stopped and its DMA memory given back; frames used before wifi up {}, now {}: {}",
            before, now, if before == now { "equal" } else { "NOT equal" }
        );
    } else {
        crate::kprintln!("wifi down: the chip was not up");
    }
}

// ---- W6: what wifiradio.rs's radio uses (commands only, interrupts on) -------------------------------------------------

fn with_dev<R>(f: impl FnOnce(&mut Dev) -> R) -> Option<R> {
    // SAFETY: shell context only: `wifi up`, `wifi down` and the station's command loop, one at a time, interrupts on.
    unsafe { (*addr_of_mut!(DEV)).as_mut().filter(|d| d.up).map(f) }
}

/// The card's own MAC address from the NVM, once `wifi up` has finished.
pub fn mac() -> Option<[u8; 6]> {
    with_dev(|d| d.nvm.map(|n| n.mac)).flatten()
}

/// Start a passive scan: the number of channels it listens on, or why not.
pub fn scan_start() -> Result<usize, &'static str> {
    with_dev(|d| d.scan_start()).unwrap_or(Err("the chip is not up"))
}

/// Move the receive ring along.
pub fn poll() {
    with_dev(|d| d.poll_rx());
}

/// The next heard frame: its length, signal (dBm) and channel.
pub fn pop(dst: &mut [u8]) -> Option<(usize, i16, u16)> {
    with_dev(|d| d.pop_heard(dst)).flatten()
}

/// Is a scan still running (no end notification yet and under 10 s)?
pub fn scan_running() -> bool {
    with_dev(|d| d.scan.running).unwrap_or(false)
}

/// W7: join `bss` on the Intel 7265.
pub fn join(b: &crate::wlan::frame::BssInfo) -> bool {
    with_dev(|d| d.join_bss(b)).unwrap_or(false)
}

/// W7: exact step that failed in the last `join` call, if any.
pub fn last_join_err() -> Option<&'static str> {
    // SAFETY: shell/command context only.
    unsafe { *addr_of!(LAST_JOIN_ERR) }
}

/// Last `wifi up` diagnostic line (or a short fallback when `wifi up` has not run yet).
pub fn last_step() -> &'static str {
    // SAFETY: shell/boot/UI context only.
    let log = unsafe { &*addr_of!(LOG) };
    if log.n == 0 {
        return "radio not started yet";
    }
    let idx = log.n - 1;
    core::str::from_utf8(&log.text[idx][..log.len[idx]]).unwrap_or("radio bring-up stopped")
}

/// True when the Intel Wi-Fi chip is brought up and has no latched firmware/hardware error.
pub fn healthy() -> bool {
    with_dev(|d| d.r(CSR_INT) & (INT_SW_ERR | INT_HW_ERR) == 0).unwrap_or(false)
}

/// If the last scan finished with fewer than 20 frames while disconnected and 60 s elapsed since the last heal,
/// mark this scan handled and return its frame count so `wifinet` can re-run `iwm::up()`.
pub fn take_scan_heal(connected: bool, now_ms: u64) -> Option<u32> {
    with_dev(|d| {
        let finished = !d.scan.running && (d.scan.done.is_some() || d.scan.timed_out);
        if !finished || d.scan.heal_checked {
            return None;
        }
        d.scan.heal_checked = true;
        // SAFETY: shell/command/UI context only, one caller at a time, interrupts on.
        let gate = unsafe { &mut *addr_of_mut!(SCAN_HEAL) };
        if gate.should_heal(true, connected, d.scan.frames, now_ms) {
            Some(d.scan.frames)
        } else {
            None
        }
    })
    .flatten()
}

/// W7: transmit one 802.11 management or data frame.
pub fn tx(frame: &[u8]) -> bool {
    with_dev(|d| d.tx_frame(frame)).unwrap_or(false)
}

/// W7: mark association complete with `aid`.
pub fn associated(b: &crate::wlan::frame::BssInfo, aid: u16) -> bool {
    with_dev(|d| d.mark_associated(b, aid)).unwrap_or(false)
}

/// W7: tear down any active BSS association.
pub fn leave() {
    with_dev(|d| d.leave_bss());
}

/// `wifi diag`: the last `wifi up`'s steps again, then the chip's state now.
pub fn diag() {
    // SAFETY: shell context.
    let log = unsafe { &*addr_of!(LOG) };
    if log.n == 0 {
        crate::kprintln!("wifi diag: `wifi up` has not run in this boot");
    } else {
        crate::kprintln!("wifi diag: the last wifi up, step by step:");
        for i in 0..log.n {
            crate::kprintln!("  {}", core::str::from_utf8(&log.text[i][..log.len[i]]).unwrap_or("?"));
        }
    }
    // SAFETY: shell context.
    match unsafe { (*addr_of!(DEV)).as_ref() } {
        Some(d) => {
            let (gp, hw, int, fh) = d.regs();
            crate::kprintln!(
                "wifi diag: up; CSR_HW_REV {:#06x}, GP_CNTRL {:#010x}, HW_IF_CONFIG {:#010x}, INT {:#010x}, FH_INT_STATUS {:#010x}; radio switch {}; {} frames of DMA memory held",
                d.hw_rev, gp, hw, int, fh, if gp & GP_HW_RF_KILL_SW == 0 { "OFF" } else { "on" }, d.mem.frames()
            );
            // counts only: no network name, no BSSID (the security engineer's rule)
            let s = d.scan;
            let a = d.assoc;
            crate::kprintln!(
                "wifi diag: queues: command {}, aux {}, data {} (tx {}, ok {}, fail {}, in_flight {})",
                d.cmdq, d.auxq, a.dataq, a.tx_frames, a.tx_ok, a.tx_fail, a.in_flight
            );
            crate::kprintln!(
                "wifi diag: aux queue {}: enabled for the scan station, {} frames queued by the driver",
                d.auxq,
                crate::iwm_cmd::queued_tfds(d.mem.aux.bytes())
            );
            crate::kprintln!(
                "wifi diag: scans {}; last: {} in {} ms, channels scanned {}; frames heard {}, passed to the station {}, refused {}, stash full {}",
                s.scans,
                if s.running { "running" } else if s.timed_out { "no end notice (10 s limit)" } else if s.done.is_some() { "ended" } else { "none yet" },
                s.took_ms,
                s.done.map_or(0, |x| x.scanned),
                s.frames,
                s.passed_up,
                s.bad,
                s.stash_full
            );
        }
        None => crate::kprintln!("wifi diag: the chip is not up; frames used now {}", frames_used()),
    }
    // SAFETY: shell context.
    let heal = unsafe { *addr_of!(SCAN_HEAL) };
    if heal.count > 0 {
        crate::kprintln!(
            "wifi diag: scan self-heal: restarted card {} time(s) after {} frame(s) heard",
            heal.count, heal.last_frames
        );
    }
}

/// Start `iwm` SoftAP (`MAC_TYPE_AP = 6`) on an NVM-permitted non-DFS 2.4 GHz channel (`1, 6, 11`).
/// Fails closed cleanly when no `iwm` card is up or firmware/NVM declines AP mode.
pub fn start_ap(channel: u8) -> Result<[u8; 6], &'static str> {
    if !crate::iwm_cmd::is_allowed_ap_channel(channel) {
        return Err("channel refused: only non-DFS 2.4 GHz channels 1, 6, 11 are permitted");
    }
    let Some(res) = with_dev(|d| d.start_ap_inner(channel)) else {
        return Err("no Intel iwm card active (failing closed to wired/VLAN router; not yet tried on real hardware)");
    };
    res
}

/// Tear down any active `iwm` SoftAP context.
pub fn stop_ap() {
    let _ = with_dev(|d| d.leave_bss());
}

impl Dev {
    fn start_ap_inner(&mut self, channel: u8) -> Result<[u8; 6], &'static str> {
        use crate::iwm_cmd::*;
        if !self.up {
            return Err("Intel iwm chip is not up (not yet tried on real hardware)");
        }
        if self.r(CSR_GP_CNTRL) & GP_HW_RF_KILL_SW == 0 {
            self.rfkill = true;
            return Err("radio switch is off (RF-kill)");
        }
        let Some(nvm) = self.nvm else {
            return Err("no NVM card info (not yet tried on real hardware)");
        };
        let Some(ch_idx) = iwm_rx::CHANNELS.iter().position(|&c| c == channel) else {
            return Err("channel refused: not in 2.4 GHz table");
        };
        let ch_flags = nvm.flags[ch_idx];
        if (ch_flags & iwm_rx::CH_VALID) == 0 || (ch_flags & iwm_rx::CH_RADAR) != 0 {
            return Err("NVM marks channel invalid or radar/DFS restricted");
        }
        let Some(mac_cmd) = mac_ap_ctx_cmd(ACTION_ADD, nvm.mac, nvm.mac, channel, 100, 1) else {
            return Err("channel refused: only non-DFS 2.4 GHz channels 1, 6, 11 are permitted");
        };
        self.leave_bss();
        let (rx, tx_ant) = (self.valid_rx(), self.valid_tx());
        self.assoc.channel = channel;
        self.assoc.bssid = nvm.mac;
        if self.command(PHY_CONTEXT_CMD, &phy_context_cmd(0, ACTION_MODIFY, channel, rx, tx_ant)).is_err() {
            self.leave_bss();
            return Err("PHY_CONTEXT declined AP channel (not yet tried on real hardware)");
        }
        if self.command(MAC_CONTEXT_CMD, &mac_cmd).is_err() {
            self.leave_bss();
            return Err("MAC_CONTEXT(MAC_TYPE_AP) declined by firmware (failing closed to wired/VLAN router; not yet tried on real hardware)");
        }
        self.assoc.mac_added = true;
        let mut bcmd = [0u8; BINDING_LEN_CDB];
        let blen = binding_cmd(ACTION_ADD, 0, 0, self.fwf.binding_cdb, &mut bcmd);
        if self.command(BINDING_CONTEXT_CMD, &bcmd[..blen]).is_err() {
            self.leave_bss();
            return Err("BINDING_CONTEXT declined AP mode (not yet tried on real hardware)");
        }
        self.assoc.binding_added = true;
        self.assoc.active = true;
        Ok(nvm.mac)
    }
}
