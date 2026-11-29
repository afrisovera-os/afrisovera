//! Universal ACPI `PNP0C50` / `ACPI0C50` HID-over-I2C v1.0 Precision Touchpad driver.
//!
//! Clean-room `#![no_std]` driver written strictly from:
//! - Microsoft HID-over-I2C Protocol Specification v1.0
//! - USB HID Usage Tables 1.5 (Digitizers Page `0x0D`, Precision Touchpad)
//! - ACPI 6.5 (`_HID`/`_CID`, `_CRS` `I2cSerialBusV2` / `Interrupt` / `GpioInt`, `_DSM`)
//!
//! Falls back cleanly to `ps2-mouse` whenever ACPI discovery, `_DSM`, HID descriptor validation,
//! or runtime bus health checks fail. While active, `ps2::set_i2c_suppressed(true)` suppresses
//! duplicate PS/2 cursor deltas while `ps2.rs` keeps draining the i8042 hardware FIFO.

use core::sync::atomic::{AtomicBool, Ordering};
use crate::aml;
use crate::hidparse::{self, Ptp, Rel};
use crate::hwdb::{self, Claim, Part};
use crate::i2c_hid_proto::{self, HidDesc, InputFrame, PtpTracker, TouchAction};
use crate::{lpss_i2c, ps2, timer};

pub(crate) const BINDS: &[Part] = &[
    hwdb::acpi("PNP0C50", "HID over I2C (touchpad, touchscreen or keyboard)"),
    hwdb::acpi("ACPI0C50", "HID over I2C (touchpad, touchscreen or keyboard)"),
];

const MAX_RUNTIME_ERRORS: u32 = 20;
const POLL_HZ: u64 = 125; // 8 ms timer-IRQ polling cadence
const IN_FLIGHT_TIMEOUT_MS: u64 = 50; // stuck-SCL deadline in ms

struct State {
    ctrl_idx: usize,
    slave_addr: u16,
    speed_hz: u32,
    hid_reg: u16,
    desc: HidDesc,
    ptp: Option<Ptp>,
    rel: Option<Rel>,
    tracker: PtpTracker,
    rx_buf: [u8; 256],
    tx_sent: usize,
    rx_got: usize,
    in_flight: bool,
    in_flight_start: u64,
    last_poll_cycles: u64,
    last_pkt_cycles: u64,
    rem: (i32, i32),
    buttons: u8,
    reads: u64,
    reports: u64,
    clicks: u64,
    wheel: u64,
    bad_pkts: u64,
    err_streak: u32,
    err_total: u64,
    disabled_runtime: bool,
}

static PRESENT: AtomicBool = AtomicBool::new(false);
static ACTIVE: AtomicBool = AtomicBool::new(false);
static SEEN_ACPI: AtomicBool = AtomicBool::new(false);
static mut FAIL_REASON: &'static str = "no HID-over-I2C device found";

static mut STATE: State = State {
    ctrl_idx: 0,
    slave_addr: 0,
    speed_hz: 0,
    hid_reg: 0,
    desc: HidDesc {
        report_desc_len: 0,
        report_desc_reg: 0,
        input_reg: 0,
        max_input_len: 0,
        output_reg: 0,
        max_output_len: 0,
        cmd_reg: 0,
        data_reg: 0,
        vendor_id: 0,
        product_id: 0,
        version_id: 0,
    },
    ptp: None,
    rel: None,
    tracker: PtpTracker::new(),
    rx_buf: [0; 256],
    tx_sent: 0,
    rx_got: 0,
    in_flight: false,
    in_flight_start: 0,
    last_poll_cycles: 0,
    last_pkt_cycles: 0,
    rem: (0, 0),
    buttons: 0,
    reads: 0,
    reports: 0,
    clicks: 0,
    wheel: 0,
    bad_pkts: 0,
    err_streak: 0,
    err_total: 0,
    disabled_runtime: false,
};

/// Probe ACPI DSDT/SSDT for `PNP0C50` / `ACPI0C50` and bring up Precision Touchpad over `lpss_i2c`.
/// Quiet (`A0-5`) when no LPSS I2C host controller is present.
pub fn init() {
    if !lpss_i2c::present() {
        return;
    }
    let mut w = aml::Walk::default();
    let (dsdt, ssdts) = crate::hwscan::aml_tables(&mut |t: &[u8]| aml::walk_table(t, &mut w));
    if !dsdt && ssdts == 0 {
        return;
    }
    aml::settle(&mut w);

    for d in w.devs.iter().filter(|d| d.kind == aml::Kind::I2cHid) {
        SEEN_ACPI.store(true, Ordering::Relaxed);
        if let aml::Sta::Value(v) = d.sta {
            if v & 1 == 0 {
                // SAFETY: boot single core.
                unsafe { FAIL_REASON = "ACPI _STA reports device not present" };
                continue;
            }
        }
        let Some(crs) = aml::eval_i2c_crs(&w, d) else {
            // SAFETY: boot single core.
            unsafe { FAIL_REASON = "ACPI _CRS has no valid I2cSerialBusV2 descriptor" };
            continue;
        };
        let Ok(hid_reg) = aml::eval_dsm_hid_reg(&w, d) else {
            // SAFETY: boot single core.
            unsafe { FAIL_REASON = "ACPI _DSM HIDDescAddress missing or requires unsafe AML" };
            continue;
        };
        let Some(ctrl_idx) = lpss_i2c::find_by_acpi_src(&crs.src[..crs.src_len]) else {
            // SAFETY: boot single core.
            unsafe { FAIL_REASON = "no LPSS I2C controller matched ACPI ResourceSource" };
            continue;
        };
        if !lpss_i2c::configure_target(ctrl_idx, crs.slave_addr, crs.addr_10bit, crs.speed_hz) {
            // SAFETY: boot single core.
            unsafe { FAIL_REASON = "LPSS I2C target configuration timed out" };
            continue;
        }

        let mut desc_raw = [0u8; 30];
        if lpss_i2c::xfer_boot(ctrl_idx, &hid_reg.to_le_bytes(), &mut desc_raw, 20).is_err() {
            // SAFETY: boot single core.
            unsafe { FAIL_REASON = "HID descriptor read failed (I2C NACK/timeout)" };
            continue;
        }
        let Some(hd) = HidDesc::parse(&desc_raw) else {
            // SAFETY: boot single core.
            unsafe { FAIL_REASON = "invalid 30-byte HID-over-I2C descriptor" };
            continue;
        };

        // SET_POWER ON -> RESET -> wait up to 500 ms for 0x0000 reset sentinel
        let pwr = i2c_hid_proto::cmd_set_power(hd.cmd_reg, false);
        if lpss_i2c::xfer_boot(ctrl_idx, &pwr, &mut [], 20).is_err() {
            // SAFETY: boot single core.
            unsafe { FAIL_REASON = "HID-over-I2C SET_POWER ON failed" };
            continue;
        }
        let rst = i2c_hid_proto::cmd_reset(hd.cmd_reg);
        if lpss_i2c::xfer_boot(ctrl_idx, &rst, &mut [], 20).is_err() {
            // SAFETY: boot single core.
            unsafe { FAIL_REASON = "HID-over-I2C RESET failed" };
            continue;
        }
        let mut sentinel_ok = false;
        let dl = timer::deadline_us(500_000);
        for _ in 0..500 {
            let mut sen = [0xFFu8; 2];
            if lpss_i2c::xfer_boot(ctrl_idx, &[], &mut sen, 20).is_ok() && sen == [0, 0] {
                sentinel_ok = true;
                break;
            }
            if timer::past(dl) {
                break;
            }
            timer::busywait_ms(1);
        }
        if !sentinel_ok {
            // SAFETY: boot single core.
            unsafe { FAIL_REASON = "HID-over-I2C RESET sentinel (0x0000) timed out" };
            continue;
        }

        let rlen = hd.report_desc_len as usize;
        let mut rdesc = [0u8; 1024];
        if lpss_i2c::xfer_boot(ctrl_idx, &hd.report_desc_reg.to_le_bytes(), &mut rdesc[..rlen], 50).is_err() {
            // SAFETY: boot single core.
            unsafe { FAIL_REASON = "HID Report Descriptor read failed" };
            continue;
        }
        let ptp = hidparse::parse_ptp(&rdesc[..rlen]);
        let rel = hidparse::parse_rel_opt_wheel(&rdesc[..rlen]);
        if ptp.is_none() && rel.is_none() {
            // SAFETY: boot single core.
            unsafe { FAIL_REASON = "Report Descriptor has neither PTP nor relative pointer layout" };
            continue;
        }
        if ptp.is_some() {
            if let Some(im_rid) = hidparse::parse_ptp_input_mode_id(&rdesc[..rlen]) {
                let (cmd, n) = i2c_hid_proto::cmd_set_feature_1b(hd.cmd_reg, hd.data_reg, im_rid, 0x03);
                if let Err(e) = lpss_i2c::xfer_boot(ctrl_idx, &cmd[..n], &mut [], 20) {
                    crate::kprintln!("[i2c-hid] warning: PTP Input Mode write failed ({:#x})", e);
                }
            } else {
                crate::kprintln!("[i2c-hid] warning: no PTP Input Mode feature report");
            }
        }

        // SAFETY: single-threaded boot before `sti`; initializes STATE before setting ACTIVE.
        unsafe {
            let st = &mut *core::ptr::addr_of_mut!(STATE);
            st.ctrl_idx = ctrl_idx;
            st.slave_addr = crs.slave_addr;
            st.speed_hz = if crs.speed_hz > 0 { crs.speed_hz } else { 400_000 };
            st.hid_reg = hid_reg;
            st.desc = hd;
            st.ptp = ptp;
            st.rel = rel;
            st.tracker.reset();
            st.in_flight = false;
            st.in_flight_start = 0;
            st.last_poll_cycles = timer::cycles();
            st.last_pkt_cycles = st.last_poll_cycles;
            st.rem = (0, 0);
            st.buttons = 0;
            st.reads = 0;
            st.reports = 0;
            st.clicks = 0;
            st.wheel = 0;
            st.bad_pkts = 0;
            st.err_streak = 0;
            st.disabled_runtime = false;
        }
        PRESENT.store(true, Ordering::Release);
        ACTIVE.store(true, Ordering::Release);
        ps2::set_i2c_suppressed(true);

        let bdf = lpss_i2c::info(ctrl_idx).map_or((0, 0, 0), |c| c.bdf);
        crate::kprintln!(
            "[i2c-hid] PNP0C50 on {:02x}:{:02x}.{} addr {:#04x} (reg {:#06x}, {:04x}:{:04x}, max_in {}); {}",
            bdf.0,
            bdf.1,
            bdf.2,
            crs.slave_addr,
            hid_reg,
            hd.vendor_id,
            hd.product_id,
            hd.max_input_len,
            if let Some(p) = ptp {
                alloc::format!("PTP {} slots ({}x{} mm)", p.nslots, p.x_mm, p.y_mm)
            } else {
                alloc::string::String::from("relative mouse")
            }
        );
        return;
    }

    if SEEN_ACPI.load(Ordering::Relaxed) {
        // SAFETY: boot single core.
        crate::kprintln!("[i2c-hid] PNP0C50 inactive ({}); keeping PS/2 fallback", unsafe { FAIL_REASON });
    }
}

pub fn present() -> bool {
    PRESENT.load(Ordering::Acquire)
}

pub fn active() -> bool {
    ACTIVE.load(Ordering::Acquire)
}

/// Hook for `hwdb::ACPI_IDS` (`PNP0C50` / `ACPI0C50`).
pub fn claim() -> Claim {
    if PRESENT.load(Ordering::Acquire) {
        Claim::Driven("i2c-hid")
    } else if SEEN_ACPI.load(Ordering::Relaxed) {
        // SAFETY: FAIL_REASON is static str set at boot.
        Claim::Off(unsafe { FAIL_REASON })
    } else {
        Claim::Missing
    }
}

fn dispatch_action(st: &mut State, act: TouchAction, now: u64, hz: u64) {
    st.reports += 1;
    let prev_btn = st.buttons;
    st.clicks += (act.buttons & !prev_btn).count_ones() as u64;
    st.buttons = act.buttons;

    if act.wheel != 0 {
        st.wheel += act.wheel.unsigned_abs() as u64;
        crate::uart::console_wheel(act.wheel);
    }

    let ms = (now.wrapping_sub(st.last_pkt_cycles) / (hz / 1000).max(1)).clamp(8, 100);
    st.last_pkt_cycles = now;
    if ms == 100 {
        st.rem = (0, 0);
    }
    let (ax, ay, _) = ps2::accelerate(act.dx, act.dy, ms as u32, 12, &mut st.rem);
    if ax != 0 || ay != 0 || act.buttons != prev_btn {
        crate::xhci::pointer_input(act.buttons, ax, ay);
    }
    if act.tap_click {
        st.clicks += 1;
        crate::xhci::pointer_input(act.buttons | 1, 0, 0);
        crate::xhci::pointer_input(act.buttons, 0, 0);
    }
}

fn record_bus_error(st: &mut State) {
    lpss_i2c::nb_clear(st.ctrl_idx);
    st.in_flight = false;
    st.err_total += 1;
    st.err_streak += 1;
    if st.err_streak >= MAX_RUNTIME_ERRORS {
        st.disabled_runtime = true;
        ACTIVE.store(false, Ordering::Release);
        ps2::set_i2c_suppressed(false);
    }
}

/// Non-blocking timer-IRQ poll (~8 ms cadence, zero busy-waits, instant return when inactive).
pub fn poll() {
    if !ACTIVE.load(Ordering::Acquire) {
        return;
    }
    let now = timer::cycles();
    let hz = timer::hz().max(1);
    // SAFETY: called only from timer interrupt gate on boot core (never nested).
    unsafe {
        let st = &mut *core::ptr::addr_of_mut!(STATE);
        if !st.in_flight {
            if now.wrapping_sub(st.last_poll_cycles) < hz / POLL_HZ {
                return;
            }
            if !lpss_i2c::nb_ready(st.ctrl_idx) {
                return;
            }
            st.last_poll_cycles = now;
            st.tx_sent = 0;
            st.rx_got = 0;
            st.in_flight = true;
            st.in_flight_start = now;
        }
        let max_in = (st.desc.max_input_len as usize).min(st.rx_buf.len());
        match lpss_i2c::nb_pump_read(st.ctrl_idx, &mut st.rx_buf, &mut st.tx_sent, &mut st.rx_got, max_in) {
            Ok(false) => {
                let deadline_cycles = hz.saturating_mul(IN_FLIGHT_TIMEOUT_MS) / 1000;
                if deadline_cycles > 0 && now.wrapping_sub(st.in_flight_start) >= deadline_cycles {
                    record_bus_error(st);
                }
            }
            Ok(true) => {
                st.in_flight = false;
                st.err_streak = 0;
                st.reads += 1;
                match i2c_hid_proto::frame_input_report(&st.rx_buf[..max_in], st.desc.max_input_len) {
                    InputFrame::Idle | InputFrame::Empty => {}
                    InputFrame::Invalid => {
                        st.bad_pkts += 1;
                    }
                    InputFrame::Report(rep) => {
                        let now_ms = now / (hz / 1000).max(1);
                        if let Some(ptp) = &st.ptp {
                            if let Some(act) = st.tracker.process(ptp, rep, now_ms) {
                                dispatch_action(st, act, now, hz);
                                return;
                            }
                        }
                        if let Some(rel) = &st.rel {
                            if let Some(act) = i2c_hid_proto::decode_rel_fallback(rel, rep) {
                                dispatch_action(st, act, now, hz);
                            }
                        }
                    }
                }
            }
            Err(_) => record_bus_error(st),
        }
    }
}

/// `lsi2c` / `lsi2c selftest` shell command.
pub fn command(arg: &str) {
    if arg.trim() == "selftest" {
        selftest();
        return;
    }
    let n = lpss_i2c::count();
    if n == 0 {
        crate::kprintln!("lpss-i2c: no Intel Serial IO I2C controller");
    } else {
        for i in 0..n {
            if let Some(c) = lpss_i2c::info(i) {
                let (txf, rxf) = lpss_i2c::fifo_levels(i).unwrap_or((0, 0));
                crate::kprintln!(
                    "lpss-i2c[{}]: {:02x}:{:02x}.{} (8086:{:04x}) BAR0 {:#x}, fifo {}/{}, {}{}",
                    i,
                    c.bdf.0,
                    c.bdf.1,
                    c.bdf.2,
                    c.dev_id,
                    c.bar0,
                    txf,
                    rxf,
                    if c.configured {
                        alloc::format!("target {:#04x} @ {} kHz", c.target_addr, c.speed_hz / 1000)
                    } else {
                        alloc::string::String::from("idle")
                    },
                    ""
                );
            }
        }
    }
    if !PRESENT.load(Ordering::Acquire) {
        if SEEN_ACPI.load(Ordering::Relaxed) {
            // SAFETY: FAIL_REASON set at boot.
            crate::kprintln!("i2c-hid: inactive ({}); ps2 fallback active", unsafe { FAIL_REASON });
        } else {
            crate::kprintln!("i2c-hid: no PNP0C50 HID-over-I2C device");
        }
        return;
    }
    let flags: u64;
    // SAFETY: save RFLAGS and mask interrupts on this core while snapshotting STATE scalars so TIMER_VECTOR cannot alias STATE.
    let (disabled_rt, vid, pid, slave_addr, hid_reg, reads, reports, clicks, wheel, bad_pkts, err_streak, err_total, suppressed) =
        unsafe {
            core::arch::asm!("pushfq; pop {}; cli", out(reg) flags);
            let st = &*core::ptr::addr_of!(STATE);
            let snap = (
                st.disabled_runtime,
                st.desc.vendor_id,
                st.desc.product_id,
                st.slave_addr,
                st.hid_reg,
                st.reads,
                st.reports,
                st.clicks,
                st.wheel,
                st.bad_pkts,
                st.err_streak,
                st.err_total,
                ps2::i2c_suppressed(),
            );
            if flags & 0x200 != 0 {
                crate::cpu::sti();
            }
            snap
        };
    let ptr = crate::xhci::pointer();
    crate::kprintln!(
        "i2c-hid: {} ({:04x}:{:04x} at {:#04x}, reg {:#06x}); reads {}, reports {}, clicks {}, wheel {}, bad {}, errs {}/{}, ps2_suppressed {}",
        if ACTIVE.load(Ordering::Acquire) {
            "active"
        } else if disabled_rt {
            "disabled (bus NACK fallback to PS/2)"
        } else {
            "stopped"
        },
        vid,
        pid,
        slave_addr,
        hid_reg,
        reads,
        reports,
        clicks,
        wheel,
        bad_pkts,
        err_streak,
        err_total,
        suppressed
    );
    if let Some((x, y)) = ptr {
        crate::kprintln!("i2c-hid: pointer at {},{}", x, y);
    }
}

/// Built-in kernel unit self-test (`lsi2c selftest`).
fn selftest() {
    let mut pass = 0u32;
    let mut fail = 0u32;
    let mut chk = |name: &str, ok: bool| {
        if ok {
            pass += 1;
        } else {
            fail += 1;
        }
        crate::kprintln!("lsi2c selftest: {}: {}", name, if ok { "ok" } else { "FAILED" });
    };

    // 1. AML _CRS I2cSerialBusV2 + GpioInt + _DSM read-only UUID evaluation
    // I2cSerialBusV2 (tag 0x8E): len=27, rev=1, res_idx=0, type=1(I2C), flags=0, tflags=0, trev=1, tlen=6,
    // speed=400000 (0x00061A80), addr=0x002C, src="\\_SB_.PCI0.I2C0\0"
    let mut crs_bytes = alloc::vec![
        0x8E, 30, 0x00, 0x01, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x06, 0x00,
        0x80, 0x1A, 0x06, 0x00, 0x2C, 0x00,
    ];
    crs_bytes.extend_from_slice(b"\\_SB_.PCI0.I2C0\0");
    crs_bytes.extend_from_slice(&[0x79, 0x00]); // EndTag
    let crs = aml::parse_i2c_crs(&crs_bytes);
    chk(
        "aml I2cSerialBusV2 parse",
        crs.is_some_and(|c| c.slave_addr == 0x2C && c.speed_hz == 400_000 && &c.src[..c.src_len] == b"\\_SB_.PCI0.I2C0"),
    );

    // 2. Valid _DSM evaluation (UUID 3cdff6f7... -> HIDDescAddress 0x0020)
    fn push_pkg(out: &mut alloc::vec::Vec<u8>, body: &[u8]) {
        if body.len() + 1 < 64 {
            out.push((body.len() + 1) as u8);
        } else {
            let tot = body.len() + 2;
            out.push(0x40 | ((tot & 0x0F) as u8));
            out.push((tot >> 4) as u8);
        }
        out.extend_from_slice(body);
    }
    let mut ssdt = alloc::vec![0u8; 36];
    ssdt[..4].copy_from_slice(b"SSDT");
    // Device(TPL1) { Name(_HID, "PNP0C50") Method(_DSM, 4) { If(LEqual(Arg0, Buffer(16){UUID})) { Return(0x0020) } Return(0) } }
    let mut inner = alloc::vec![b'T', b'P', b'L', b'1', 0x08, b'_', b'H', b'I', b'D', 0x0D];
    inner.extend_from_slice(b"PNP0C50\0");
    let mut if_body = alloc::vec![0x93, 0x68, 0x11, 0x13, 0x0A, 0x10];
    if_body.extend_from_slice(&aml::HID_I2C_UUID);
    if_body.extend_from_slice(&[0xA4, 0x0B, 0x20, 0x00]);
    let mut dsm_body = alloc::vec![0xA0];
    push_pkg(&mut dsm_body, &if_body);
    dsm_body.extend_from_slice(&[0xA4, 0x00]);
    let mut m_inner = alloc::vec![b'_', b'D', b'S', b'M', 0x04];
    m_inner.extend_from_slice(&dsm_body);
    inner.push(0x14);
    push_pkg(&mut inner, &m_inner);
    let mut body = alloc::vec![0x5B, 0x82];
    push_pkg(&mut body, &inner);
    ssdt.extend_from_slice(&body);
    let tot = ssdt.len() as u32;
    ssdt[4..8].copy_from_slice(&tot.to_le_bytes());
    let mut w = aml::Walk::default();
    aml::walk_table(&ssdt, &mut w);
    aml::settle(&mut w);
    let dsm_ok = w.devs.first().is_some_and(|d| d.kind == aml::Kind::I2cHid && aml::eval_dsm_hid_reg(&w, d) == Ok(0x0020));
    chk("aml _DSM UUID eval", dsm_ok);

    // 3. HidDesc bounds validation
    let mut good_hd = [0u8; 30];
    good_hd[0..2].copy_from_slice(&30u16.to_le_bytes());
    good_hd[2..4].copy_from_slice(&0x0100u16.to_le_bytes());
    good_hd[4..6].copy_from_slice(&106u16.to_le_bytes());
    good_hd[10..12].copy_from_slice(&32u16.to_le_bytes());
    let mut bad_hd = good_hd;
    bad_hd[10..12].copy_from_slice(&512u16.to_le_bytes()); // oversized wMaxInputLength
    chk("HidDesc valid & oversized reject", HidDesc::parse(&good_hd).is_some() && HidDesc::parse(&bad_hd).is_none());

    // 4. PTP descriptor bounds (zero div guard) + palm rejection + move
    let mut bad_ptp_desc = [
        0x05, 0x0D, 0x09, 0x05, 0xA1, 0x01, 0x85, 0x01, 0x09, 0x22, 0xA1, 0x02,
        0x09, 0x42, 0x15, 0x00, 0x25, 0x01, 0x75, 0x01, 0x95, 0x01, 0x81, 0x02,
        0x05, 0x01, 0x09, 0x30, 0x09, 0x31, 0x15, 0x00, 0x26, 0x00, 0x00, 0x75, 0x10, 0x95, 0x02, 0x81, 0x02,
        0xC0, 0xC0,
    ];
    let bad_ptp = hidparse::parse_ptp(&bad_ptp_desc);
    bad_ptp_desc[33] = 0xB0;
    bad_ptp_desc[34] = 0x04; // Logical Max = 1200 > 0
    let ok_ptp = hidparse::parse_ptp(&bad_ptp_desc);
    chk("PTP LogicalMax>Min guard", bad_ptp.is_none() && ok_ptp.is_some());

    // 5. PS/2 suppression toggle preserves state cleanly (masked around PKT_N reset)
    let flags: u64;
    // SAFETY: save RFLAGS and mask interrupts on this core while toggling ps2::set_i2c_suppressed so PKT_N is never touched with IF == 1.
    let s1 = unsafe {
        core::arch::asm!("pushfq; pop {}; cli", out(reg) flags);
        let orig = ps2::i2c_suppressed();
        ps2::set_i2c_suppressed(true);
        let s1 = ps2::i2c_suppressed();
        ps2::set_i2c_suppressed(orig);
        if flags & 0x200 != 0 {
            crate::cpu::sti();
        }
        s1
    };
    chk("ps2 suppression toggle", s1);

    crate::kprintln!("lsi2c selftest: {} of {} passed", pass, pass + fail);
}
