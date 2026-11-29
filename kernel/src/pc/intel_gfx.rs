//! Intel HD Graphics 520 (Skylake GT2, `8086:1916`) Stage G1 read-only display engine probe.
//!
//! Clean-room `#![no_std]` driver written strictly from:
//! - Intel Open Source HD Graphics Programmer's Reference Manuals (Skylake Gen9 PRM Vol 2c Registers & Vol 12 Display Engine)
//! - PCI Local Bus Specification 3.0 and UEFI 2.10 / VESA Enhanced EDID 1.4 specifications
//!
//! Stage G1 ONLY (hardware status: not yet tried on real HP ENVY `8086:1916` hardware):
//! - Maps BAR0 (`GTTMMADR`, `>= 16 MiB`) via `mmio::map(..., Kind::Uncached, "intel-gfx")` only when
//!   PCI memory decoding is already active and BAR0 size >= 16 MiB.
//! - Leaves `kernel/src/pc/screen.rs` and `gop-display` 100% untouched.
//! - Exposes read-only `gfx` / `gfx info` (Power Wells, Pipes A/B/C, Primary Plane 1A, `GGC`/`BDSM`,
//!   and bounded read-only GMBUS EDID fed into `edid::parse`) plus `gfx selftest`.

use core::ptr::{read_volatile, write_volatile};
use core::sync::atomic::{AtomicBool, Ordering};

use crate::edid::{self, Edid};
use crate::hwdb::{self, Part};
use crate::intel_gfx_proto::{
    self, bar0_size_ok, decode_bar_size_64, decode_pwm, gmbus_read_edid, plan_pwm_write,
    pwm_percent, read_snapshot, tile_name, GmbusErr, Layout, PwmWriteError, RegIo,
    BLC_PWM_PCH_CTL1, BLC_PWM_PCH_CTL2, BLC_PWM_PCH_DUTY, GMBUS0, GMBUS1, GMBUS2, GMBUS3,
    GMBUS2_HW_RDY, GMBUS2_INUSE, GMBUS2_NAK, MIN_GTTMMADR_BYTES, PCI_REG_BDSM, PCI_REG_CMD,
    PCI_REG_GGC, PIPE_FRMCOUNT_A, PIPE_SRCSZ_A, PLANE_CTL_1_A, PLANE_STRIDE_1_A, PLANE_SURF_1_A,
    PWR_WELL_CTL2, TRANS_CONF_A, TRANS_CONF_EDP,
};
use crate::{mmio, pci, timer};

pub(crate) const BINDS: &[Part] = &[
    hwdb::pci(0x8086, 0x1916, "Intel HD Graphics 520 (Skylake GT2)"),
    hwdb::pci(0x8086, 0x1912, "Intel HD Graphics 530 (Skylake GT2)"),
    hwdb::pci(0x8086, 0x191B, "Intel HD Graphics 530 (Skylake GT2 Mobile)"),
    hwdb::pci(0x8086, 0x1926, "Intel Iris Graphics 540 (Skylake GT3e)"),
];

static PRESENT: AtomicBool = AtomicBool::new(false);
static mut BDF: (u8, u8, u8) = (0, 0, 0);
static mut DEV_ID: u16 = 0;
static mut BAR0_PHYS: u64 = 0;
static mut MMIO_VIRT: u64 = 0;
static mut GGC_VAL: u32 = 0;
static mut BDSM_VAL: u32 = 0;
static mut SKIP_REASON: Option<&'static str> = None;

struct MmioIo {
    base: u64,
    deadline: Option<u64>,
}

impl RegIo for MmioIo {
    fn rd32(&mut self, off: u64) -> u32 {
        if off + 4 > MIN_GTTMMADR_BYTES {
            return 0;
        }
        // SAFETY: `self.base` is the 16 MiB GTTMMADR virtual address from `mmio::map`.
        unsafe { read_volatile((self.base + off) as *const u32) } // c2: an mmio::map address (virtual)
    }

    fn wr32(&mut self, off: u64, val: u32) {
        if off + 4 > MIN_GTTMMADR_BYTES {
            return;
        }
        // SAFETY: `self.base` is the 16 MiB GTTMMADR virtual address from `mmio::map`; callers write only GMBUS.
        unsafe { write_volatile((self.base + off) as *mut u32, val) } // c2: an mmio::map address (virtual)
    }

    fn past_deadline(&self) -> bool {
        timer::past(self.deadline)
    }
}

/// Safely probe PCI BAR0 size before `cpu::sti()`, preserving original BAR0 and command register.
fn probe_bar0_size(b: u8, d: u8, f: u8, cmd: u32) -> u64 {
    let orig_lo = pci::cfg_read32(b, d, f, 0x10);
    if orig_lo & 0x1 != 0 {
        return 0; // I/O BAR is never GTTMMADR
    }
    let is_64 = orig_lo & 0x6 == 0x4;
    let orig_hi = if is_64 { pci::cfg_read32(b, d, f, 0x14) } else { 0 };
    pci::cfg_write32(b, d, f, PCI_REG_CMD, cmd & !0x2);
    pci::cfg_write32(b, d, f, 0x10, 0xFFFF_FFFF);
    let sz_lo = pci::cfg_read32(b, d, f, 0x10);
    let sz_hi = if is_64 {
        pci::cfg_write32(b, d, f, 0x14, 0xFFFF_FFFF);
        pci::cfg_read32(b, d, f, 0x14)
    } else {
        0
    };
    pci::cfg_write32(b, d, f, 0x10, orig_lo);
    if is_64 {
        pci::cfg_write32(b, d, f, 0x14, orig_hi);
    }
    pci::cfg_write32(b, d, f, PCI_REG_CMD, cmd);
    decode_bar_size_64(is_64, sz_lo, sz_hi)
}

/// Probe for verified Skylake GT2 graphics at boot (quiet `A0-5` return when absent).
pub fn init() {
    let Some((b, d, f)) = pci::find_by(8, |b, d, f, id| hwdb::pci_part(BINDS, b, d, f, id).is_some()) else {
        return;
    };
    let id = pci::cfg_read32(b, d, f, 0);
    let class = pci::cfg_read32(b, d, f, 8) >> 24;
    if class != 0x03 {
        // SAFETY: boot single core before `sti`.
        unsafe { SKIP_REASON = Some("PCI class is not display (0x03)") };
        return;
    }
    let cmd = pci::cfg_read32(b, d, f, PCI_REG_CMD);
    if cmd & 0x2 == 0 {
        // SAFETY: boot single core before `sti`.
        unsafe { SKIP_REASON = Some("PCI memory decoding is off") };
        crate::kprintln!("[intel-gfx] 8086:{:04x} skipped: PCI memory decoding off; gop-display stays active", id >> 16);
        return;
    }
    let bar0 = pci::bar_mem(b, d, f, 0);
    let bar0_lo = pci::cfg_read32(b, d, f, 0x10);
    if bar0 == 0 || bar0_lo & 0x1 != 0 || bar0.checked_add(MIN_GTTMMADR_BYTES).is_none() {
        // SAFETY: boot single core before `sti`.
        unsafe { SKIP_REASON = Some("BAR0 address invalid or I/O space") };
        crate::kprintln!("[intel-gfx] 8086:{:04x} skipped: unusable BAR0; gop-display stays active", id >> 16);
        return;
    }
    let bar_sz = probe_bar0_size(b, d, f, cmd);
    if !bar0_size_ok(bar_sz) {
        // SAFETY: boot single core before `sti`.
        unsafe { SKIP_REASON = Some("BAR0 size below 16 MiB") };
        crate::kprintln!("[intel-gfx] 8086:{:04x} skipped: BAR0 size {:#x} < 16 MiB; gop-display stays active", id >> 16, bar_sz);
        return;
    }
    let Some(virt) = mmio::map(bar0, MIN_GTTMMADR_BYTES, mmio::Kind::Uncached, "intel-gfx") else {
        // SAFETY: boot single core before `sti`.
        unsafe { SKIP_REASON = Some("mmio::map refused BAR0 (RAM overlap or out of tables)") };
        crate::kprintln!("[intel-gfx] 8086:{:04x} skipped: mmio::map refused BAR0 {:#x}; gop-display stays active", id >> 16, bar0);
        return;
    };
    let ggc = pci::cfg_read32(b, d, f, PCI_REG_GGC);
    let bdsm = pci::cfg_read32(b, d, f, PCI_REG_BDSM);
    let dev_id = (id >> 16) as u16;
    // SAFETY: single-threaded boot before `sti`; published by `PRESENT.store(..., Release)`.
    unsafe {
        BDF = (b, d, f);
        DEV_ID = dev_id;
        BAR0_PHYS = bar0;
        MMIO_VIRT = virt as u64; // c2: an mmio::map address (virtual)
        GGC_VAL = ggc;
        BDSM_VAL = bdsm;
    }
    PRESENT.store(true, Ordering::Release);
    crate::kprintln!(
        "[intel-gfx] 8086:{:04x} at {:02x}:{:02x}.{} BAR0 {:#x} (Stage G1 read-only; gop-display active; not yet tried on real HP ENVY 8086:1916 hardware)",
        dev_id,
        b,
        d,
        f,
        bar0
    );
}

pub fn present() -> bool {
    PRESENT.load(Ordering::Acquire)
}

pub fn at() -> Option<(u8, u8, u8)> {
    if present() {
        // SAFETY: immutable once PRESENT is true.
        Some(unsafe { BDF })
    } else {
        None
    }
}

pub fn bar0() -> u64 {
    if present() {
        // SAFETY: immutable once PRESENT is true.
        unsafe { BAR0_PHYS }
    } else {
        0
    }
}

fn any_display() -> Option<(u8, u8, u8, u32)> {
    let mut idv = 0u32;
    let at = pci::find_by(8, |b, d, f, id| {
        idv = id;
        pci::cfg_read32(b, d, f, 8) >> 24 == 0x03
    })?;
    Some((at.0, at.1, at.2, idv))
}

/// `gfx` / `gfx info`: read-only Stage G1 display engine telemetry and GMBUS EDID check.
pub fn info() {
    if !present() {
        // SAFETY: boot-only static read.
        if let Some(why) = unsafe { SKIP_REASON } {
            crate::kprintln!("gfx: Skylake Intel graphics skipped ({}); gop-display active", why);
            return;
        }
        match any_display() {
            Some((b, d, f, did)) => crate::kprintln!(
                "gfx: no supported Skylake Gen9 Intel graphics (display is {:04x}:{:04x} at {:02x}:{:02x}.{}); gop-display active",
                did & 0xFFFF,
                did >> 16,
                b,
                d,
                f
            ),
            None => crate::kprintln!("gfx: no display controller on PCI; gop-display active"),
        }
        return;
    }

    // SAFETY: PRESENT is true, so BDF/DEV_ID/BAR0_PHYS/MMIO_VIRT/GGC_VAL/BDSM_VAL are immutable.
    let (bdf, dev_id, bar0, base, ggc, bdsm) = unsafe { (BDF, DEV_ID, BAR0_PHYS, MMIO_VIRT, GGC_VAL, BDSM_VAL) };
    let mut io = MmioIo { base, deadline: None };
    let snap = read_snapshot(&mut io, ggc, bdsm);

    crate::kprintln!(
        "gfx: 8086:{:04x} at {:02x}:{:02x}.{}, BAR0 {:#x} (Stage G1 read-only; gop-display active; not yet tried on real HP ENVY 8086:1916 hardware)",
        dev_id,
        bdf.0,
        bdf.1,
        bdf.2,
        bar0
    );
    crate::kprintln!(
        "gfx: stolen GGC {:#06x} (data {} MiB, GGTT {} MiB), BDSM {:#010x}",
        snap.stolen.ggc,
        snap.stolen.data_mib,
        snap.stolen.ggtt_mib,
        snap.stolen.bdsm_base
    );
    let on_off = |b: bool| if b { "on" } else { "off" };
    crate::kprintln!(
        "gfx: power wells (0x45404={:#010x}): PW1 {}, PW2 {}, MiscIO {}, DDI-A/eDP {}, DDI-B {}, DDI-C {}, DDI-D {}",
        snap.wells.raw,
        on_off(snap.wells.pw1),
        on_off(snap.wells.pw2),
        on_off(snap.wells.misc_io),
        on_off(snap.wells.ddi_a_edp),
        on_off(snap.wells.ddi_b),
        on_off(snap.wells.ddi_c),
        on_off(snap.wells.ddi_d)
    );
    for p in snap.pipes {
        crate::kprintln!(
            "gfx: pipe {}: {} (state {}), {}x{}, frame {}",
            p.letter,
            on_off(p.enabled),
            on_off(p.state_on),
            p.width,
            p.height,
            p.frmcount
        );
    }
    crate::kprintln!(
        "gfx: transcoder eDP (0x7F008): {}; plane 1A: {} fmt {:#04x} ({}), stride {} B, surf {:#010x}",
        on_off(snap.edp_trans_on),
        on_off(snap.plane_a.enabled),
        snap.plane_a.fmt,
        tile_name(snap.plane_a.tile),
        snap.plane_a.stride_bytes,
        snap.plane_a.surf_ggtt
    );

    let mut edid_buf = [0u8; 128];
    let mut found_edid: Option<(u8, Edid)> = None;
    for pin in [2u8, 5, 4, 3, 6] {
        let mut gmbus_io = MmioIo { base, deadline: timer::deadline_us(20_000) };
        if gmbus_read_edid(&mut gmbus_io, pin, &mut edid_buf).is_ok() {
            let parsed = edid::parse(&edid_buf);
            if matches!(parsed, Edid::Size(_, _) | Edid::NoSize) {
                found_edid = Some((pin, parsed));
                break;
            }
        }
    }
    match found_edid {
        Some((pin, Edid::Size(w, h))) => {
            crate::kprintln!("gfx: gmbus port {} EDID: {}x{} mm (checksum ok)", pin, w, h);
        }
        Some((pin, Edid::NoSize)) => {
            crate::kprintln!("gfx: gmbus port {} EDID: valid block, no physical size", pin);
        }
        _ => {
            crate::kprintln!("gfx: gmbus: no DDC EDID response (eDP panels use DP AUX; GOP EDID remains active)");
        }
    }
}

pub fn command(arg: &str) {
    match arg.trim() {
        "" | "info" => info(),
        "selftest" => selftest(),
        _ => crate::kprintln!("gfx: gfx [info] | gfx selftest (Stage G1 read-only)"),
    }
}

/// Built-in Stage G1 self-test over an in-memory mock Gen9 MMIO register block (`gfx selftest`).
pub fn selftest() {
    struct MockGen9 {
        pwr_well_ctl2: u32,
        trans_conf_a: u32,
        pipe_srcsz_a: u32,
        pipe_frmcount_a: u32,
        trans_conf_edp: u32,
        plane_ctl_1_a: u32,
        plane_stride_1_a: u32,
        plane_surf_1_a: u32,
        blc_ctl1: u32,
        blc_ctl2: u32,
        blc_duty: u32,
        gmbus0: u32,
        gmbus1: u32,
        gmbus2: u32,
        edid_bytes: [u8; 128],
        gmbus_idx: usize,
        force_nak: bool,
        force_timeout: bool,
    }

    impl MockGen9 {
        fn new(edid_bytes: [u8; 128]) -> Self {
            Self {
                pwr_well_ctl2: 0x1000_0005, // PW1 + DDI-A/eDP + MiscIO (PW2 off)
                trans_conf_a: 0xC000_0000,
                pipe_srcsz_a: (1919 << 16) | 1079,
                pipe_frmcount_a: 42,
                trans_conf_edp: 0xC000_0000,
                plane_ctl_1_a: 0x8400_0000, // enabled, BGRX8888 (0x4), linear
                plane_stride_1_a: 120,      // 120 * 64 = 7680 B (1920 * 4)
                plane_surf_1_a: 0x0010_0000,
                blc_ctl1: 0x8000_0000,
                blc_ctl2: (9765 << 16) | 4882,
                blc_duty: 0,
                gmbus0: 0,
                gmbus1: 0,
                gmbus2: 0,
                edid_bytes,
                gmbus_idx: 0,
                force_nak: false,
                force_timeout: false,
            }
        }
    }

    impl RegIo for MockGen9 {
        fn rd32(&mut self, off: u64) -> u32 {
            match off {
                PWR_WELL_CTL2 => self.pwr_well_ctl2,
                TRANS_CONF_A => self.trans_conf_a,
                PIPE_SRCSZ_A => self.pipe_srcsz_a,
                PIPE_FRMCOUNT_A => self.pipe_frmcount_a,
                TRANS_CONF_EDP => self.trans_conf_edp,
                PLANE_CTL_1_A => self.plane_ctl_1_a,
                PLANE_STRIDE_1_A => self.plane_stride_1_a,
                PLANE_SURF_1_A => self.plane_surf_1_a,
                BLC_PWM_PCH_CTL1 => self.blc_ctl1,
                BLC_PWM_PCH_CTL2 => self.blc_ctl2,
                BLC_PWM_PCH_DUTY => self.blc_duty,
                GMBUS2 => {
                    if self.force_timeout {
                        return 0;
                    }
                    if self.force_nak {
                        return GMBUS2_NAK;
                    }
                    self.gmbus2
                }
                GMBUS3 => {
                    if self.gmbus_idx + 4 <= 128 {
                        let w = u32::from_le_bytes([
                            self.edid_bytes[self.gmbus_idx],
                            self.edid_bytes[self.gmbus_idx + 1],
                            self.edid_bytes[self.gmbus_idx + 2],
                            self.edid_bytes[self.gmbus_idx + 3],
                        ]);
                        self.gmbus_idx += 4;
                        if self.gmbus_idx >= 128 {
                            self.gmbus2 = 0;
                        }
                        w
                    } else {
                        0
                    }
                }
                _ => 0,
            }
        }

        fn wr32(&mut self, off: u64, val: u32) {
            match off {
                BLC_PWM_PCH_CTL2 => self.blc_ctl2 = val,
                BLC_PWM_PCH_DUTY => self.blc_duty = val,
                GMBUS0 => self.gmbus0 = val,
                GMBUS1 => {
                    self.gmbus1 = val;
                    if val & intel_gfx_proto::GMBUS_SW_RDY != 0 && self.gmbus0 != 0 && !self.force_nak && !self.force_timeout {
                        self.gmbus_idx = 0;
                        self.gmbus2 = GMBUS2_HW_RDY;
                    }
                }
                _ => {}
            }
        }

        fn past_deadline(&self) -> bool {
            self.force_timeout
        }
    }

    let mut pass = 0u32;
    let mut fail = 0u32;
    let mut chk = |name: &str, ok: bool| {
        if ok {
            pass += 1;
        } else {
            fail += 1;
        }
        crate::kprintln!("gfx selftest: {}: {}", name, if ok { "ok" } else { "FAILED" });
    };

    // 1. Skylake GT2 BINDS match & non-Intel VGA rejection
    let binds_ok = hwdb::id_part(BINDS, 0x8086, 0x1916).is_some()
        && hwdb::id_part(BINDS, 0x8086, 0x1912).is_some()
        && hwdb::id_part(BINDS, 0x8086, 0x191B).is_some()
        && hwdb::id_part(BINDS, 0x8086, 0x1926).is_some()
        && hwdb::id_part(BINDS, 0x1234, 0x1111).is_none()
        && hwdb::id_part(BINDS, 0x8086, 0x2723).is_none();
    chk("skylake BINDS", binds_ok);

    // 2. PCI BAR0 size decoding
    let bar_ok = bar0_size_ok(decode_bar_size_64(true, 0xFF00_0004, 0xFFFF_FFFF))
        && !bar0_size_ok(decode_bar_size_64(true, 0xFFC0_0004, 0xFFFF_FFFF))
        && !bar0_size_ok(decode_bar_size_64(false, 0xFFFF_FFF0, 0))
        && !bar0_size_ok(0);
    chk("bar0 size >= 16 MiB", bar_ok);

    // Build valid 128-byte EDID (293 x 165 mm, matching HP ENVY panel)
    let mut edid_blk = [0u8; 128];
    edid_blk[..8].copy_from_slice(&[0x00, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0x00]);
    edid_blk[21] = 29;
    edid_blk[22] = 17;
    edid_blk[54] = 0x02;
    edid_blk[55] = 0x3A;
    edid_blk[66] = (293 & 0xFF) as u8;
    edid_blk[67] = (165 & 0xFF) as u8;
    edid_blk[68] = (((293 >> 8) as u8) << 4) | ((165 >> 8) as u8 & 0x0F);
    let sum = edid_blk[..127].iter().fold(0u8, |a, &x| a.wrapping_add(x));
    edid_blk[127] = 0u8.wrapping_sub(sum);

    // 3. Mock Gen9 MMIO gfx info snapshot
    let mut mock = MockGen9::new(edid_blk);
    let snap = read_snapshot(&mut mock, 0x0280, 0x9D80_0000); // 64 MiB stolen, 4 MiB GGTT
    let snap_ok = snap.wells.pw1
        && !snap.wells.pw2
        && snap.wells.ddi_a_edp
        && snap.edp_trans_on
        && snap.pipes[0].enabled
        && snap.pipes[0].width == 1920
        && snap.pipes[0].height == 1080
        && snap.pipes[0].frmcount == 42
        && snap.plane_a.enabled
        && snap.plane_a.stride_bytes == 7680
        && snap.plane_a.surf_ggtt == 0x0010_0000
        && snap.stolen.data_mib == 64
        && snap.stolen.ggtt_mib == 4
        && snap.stolen.bdsm_base == 0x9D80_0000;
    chk("mock Gen9 gfx info", snap_ok);

    // 4. Active-high PWM write (Packed + Split)
    let p_hi = plan_pwm_write(Layout::Packed, mock.rd32(BLC_PWM_PCH_CTL1), mock.rd32(BLC_PWM_PCH_CTL2), 0, 50);
    let mut active_ok = false;
    if let Ok(plan) = p_hi {
        mock.wr32(plan.reg_off, plan.write_val);
        let (_, inv, duty, period) = decode_pwm(Layout::Packed, mock.rd32(BLC_PWM_PCH_CTL1), mock.rd32(BLC_PWM_PCH_CTL2), 0);
        let p_split = plan_pwm_write(Layout::Split, 0x8000_0000, 30000, 15000, 25);
        active_ok = !inv && period == 9765 && duty == 4882 && pwm_percent(inv, duty, period) == Some(50)
            && matches!(p_split, Ok(ps) if ps.new_duty == 7500 && ps.reg_off == BLC_PWM_PCH_DUTY);
    }
    chk("pwm active-high set", active_ok);

    // 5. Bit-29 inverted PWM write (`duty = period - lit`, clamped >= 10%)
    mock.blc_ctl1 = 0xA000_0000; // bit 31 on + bit 29 inverted
    mock.blc_ctl2 = (9765 << 16) | 4882;
    let inv20 = plan_pwm_write(Layout::Packed, mock.blc_ctl1, mock.blc_ctl2, 0, 20);
    let inv100 = plan_pwm_write(Layout::Packed, mock.blc_ctl1, mock.blc_ctl2, 0, 100);
    let inv10 = plan_pwm_write(Layout::Packed, mock.blc_ctl1, mock.blc_ctl2, 0, 10);
    let inv_ok = matches!(inv20, Ok(p) if p.inverted && p.new_duty == 9765 - 1953 && p.actual_pct == 20)
        && matches!(inv100, Ok(p) if p.inverted && p.new_duty == 0 && p.actual_pct == 100)
        && matches!(inv10, Ok(p) if p.inverted && p.new_duty == 9765 - 977 && p.actual_pct == 10 && (9765 - p.new_duty) * 100 >= 9765 * 10);
    chk("pwm inverted bit-29 set", inv_ok);

    // 6. Safety refusals (< 10%, > 100%, CTL1 bit 31 == 0, period == 0, duty > period)
    let ref_ok = plan_pwm_write(Layout::Packed, 0x8000_0000, (9765 << 16) | 4882, 0, 0) == Err(PwmWriteError::BelowMin)
        && plan_pwm_write(Layout::Packed, 0x8000_0000, (9765 << 16) | 4882, 0, 9) == Err(PwmWriteError::BelowMin)
        && plan_pwm_write(Layout::Packed, 0xA000_0000, (9765 << 16) | 4882, 0, 5) == Err(PwmWriteError::BelowMin)
        && plan_pwm_write(Layout::Packed, 0x8000_0000, (9765 << 16) | 4882, 0, 101) == Err(PwmWriteError::AboveMax)
        && plan_pwm_write(Layout::Packed, 0x2000_0000, (9765 << 16) | 4882, 0, 50) == Err(PwmWriteError::PwmOff)
        && plan_pwm_write(Layout::Packed, 0x8000_0000, 0, 0, 50) == Err(PwmWriteError::BadValues)
        && plan_pwm_write(Layout::Packed, 0x8000_0000, (100 << 16) | 200, 0, 50) == Err(PwmWriteError::BadValues);
    chk("pwm safety refusals", ref_ok);

    // 7. GMBUS EDID read -> edid::parse
    let mut got_edid = [0u8; 128];
    let g_ok = gmbus_read_edid(&mut mock, 2, &mut got_edid).is_ok()
        && edid::parse(&got_edid) == Edid::Size(293, 165);
    chk("gmbus edid -> edid::parse", g_ok);

    // 8. GMBUS NAK, INUSE, and deadline timeout
    mock.force_nak = true;
    let nak_ok = gmbus_read_edid(&mut mock, 2, &mut got_edid) == Err(GmbusErr::Nak);
    mock.force_nak = false;
    mock.force_timeout = true;
    let to_ok = gmbus_read_edid(&mut mock, 2, &mut got_edid) == Err(GmbusErr::Timeout);
    mock.force_timeout = false;
    mock.gmbus2 = GMBUS2_INUSE;
    let busy_ok = gmbus_read_edid(&mut mock, 2, &mut got_edid) == Err(GmbusErr::Busy);
    chk("gmbus nak & timeout", nak_ok && to_ok && busy_ok);

    // 9. hwdb registration
    let hwdb_ok = matches!(hwdb::how_of("intel-gfx"), Some(hwdb::How::Pci(_)))
        && hwdb::id_part(BINDS, 0x8086, 0x1916).is_some_and(|p| p.name.contains("HD Graphics 520"));
    chk("hwdb intel-gfx row", hwdb_ok);

    crate::kprintln!("gfx selftest: {} of {} passed", pass, pass + fail);
}
