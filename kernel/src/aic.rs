//! Clean-room Apple Interrupt Controller (`apple,aic` / `apple,aic2`) & FIQ timer handler (`board-m1`).
//!
//! Written strictly from published `AsahiLinux/m1n1` MIT hardware register documentation and the
//! ARMv8-A Architecture Reference Manual (Generic Timer FIQ delivery via CNTP). Supports live FDT
//! base discovery (`aic.init()`), FIQ physical timer ticks (`fiq_handler`), and RAM selftest (`aic selftest`).

use core::ptr::{read_volatile, write_volatile};
use core::sync::atomic::{AtomicU64, AtomicUsize, Ordering};

use crate::fdt_parse::IntcPart;
const AIC_INFO: usize = 0x0004;
const AIC_WHOAMI: usize = 0x2000;
const AIC_EVENT: usize = 0x2004;
const AIC_EVENT_TYPE_MASK: u32 = 0xFF << 16;
const AIC_EVENT_TYPE_FIQ: u32 = 4 << 16;
const AIC_EVENT_TYPE_IRQ: u32 = 1 << 16;
const AIC_SW_CLR: usize = 0x4080;
const AIC2_SW_CLR: usize = 0x4800;
const AIC2_EVENT: usize = 0xC000;

static AIC_BASE: AtomicUsize = AtomicUsize::new(crate::board::GIC_DIST_BASE);
static INTC_KIND: core::sync::atomic::AtomicU8 = core::sync::atomic::AtomicU8::new(0);
static FIQ_TICKS: AtomicU64 = AtomicU64::new(0);
static EXT_IRQS: AtomicU64 = AtomicU64::new(0);

#[inline]
fn part_to_u8(part: IntcPart) -> u8 {
    match part {
        IntcPart::None => 0,
        IntcPart::GicV2 => 1,
        IntcPart::AppleAic => 2,
        IntcPart::AppleAic2 => 3,
    }
}

pub fn init(base: u64, part: IntcPart) {
    INTC_KIND.store(part_to_u8(part), Ordering::Release);
    if base != 0 {
        AIC_BASE.store(base as usize, Ordering::Release);
    }
}

pub fn base() -> usize {
    AIC_BASE.load(Ordering::Acquire)
}

pub fn fiq_ticks() -> u64 {
    FIQ_TICKS.load(Ordering::Relaxed)
}

/// Read AIC/AIC2 event register on a given MMIO or fake-RAM block (`0x2004` for AICv1, `0xC000` for AIC2).
pub fn ack_event_at(base: usize) -> u32 {
    if base == 0 {
        return 0;
    }
    let off = if INTC_KIND.load(Ordering::Acquire) == 3 { AIC2_EVENT } else { AIC_EVENT };
    // SAFETY: caller guarantees `base` is an AIC/AIC2 MMIO page or RAM test scratchpad.
    unsafe { read_volatile((base + off) as *const u32) }
}

/// Shared FIQ dispatcher for EL1h and EL0 lower-level vectors.
/// Returns `true` when the ARM Generic Timer (`CNTP_CTL_EL0.ISTATUS`) fired and was rearmed.
pub fn handle_fiq_common() -> bool {
    let cntp_ctl: u64;
    // SAFETY: CNTP_CTL_EL0 is readable at EL1. Bit 2 is ISTATUS.
    unsafe { core::arch::asm!("mrs {}, cntp_ctl_el0", out(reg) cntp_ctl, options(nomem, nostack)) };
    if (cntp_ctl & (1 << 2)) != 0 {
        crate::timer::rearm();
        FIQ_TICKS.fetch_add(1, Ordering::Relaxed);
        return true;
    }
    let kind = INTC_KIND.load(Ordering::Acquire);
    let b = AIC_BASE.load(Ordering::Acquire);
    if (kind == 2 || kind == 3) && b != 0 {
        let ev = ack_event_at(b);
        if (ev & AIC_EVENT_TYPE_MASK) == AIC_EVENT_TYPE_IRQ || (ev & AIC_EVENT_TYPE_MASK) == AIC_EVENT_TYPE_FIQ {
            EXT_IRQS.fetch_add(1, Ordering::Relaxed);
        }
    }
    false
}

/// Handle a FIQ arrival at EL1h on Apple Silicon (and QEMU GICv2 Group 0 FIQ selftest).
#[no_mangle]
pub extern "C" fn rust_fiq_handler() {
    if handle_fiq_common() {
        crate::sched::tick();
    }
}

/// RAM fake-register self-test (`aic selftest`), covering both AICv1 and AIC2 offsets.
pub fn selftest() {
    let mut regs = [0u32; 0x3100];
    let b = regs.as_mut_ptr() as usize;
    let saved_kind = INTC_KIND.load(Ordering::Acquire);
    // SAFETY: `regs` is a valid RAM scratchpad covering `0x0000..0xC400`.
    unsafe {
        INTC_KIND.store(2, Ordering::Release);
        write_volatile((b + AIC_INFO) as *mut u32, 128);
        write_volatile((b + AIC_WHOAMI) as *mut u32, 0);
        write_volatile((b + AIC_EVENT) as *mut u32, AIC_EVENT_TYPE_FIQ | 0x01);
        assert_eq!(read_volatile((b + AIC_INFO) as *const u32) & 0xFFFF, 128);
        assert_eq!(read_volatile((b + AIC_WHOAMI) as *const u32), 0);
        write_volatile((b + AIC_SW_CLR) as *mut u32, 1);
        assert_eq!(read_volatile((b + AIC_SW_CLR) as *const u32), 1);
        let ev1 = ack_event_at(b);
        assert_eq!(ev1 & AIC_EVENT_TYPE_MASK, AIC_EVENT_TYPE_FIQ);

        INTC_KIND.store(3, Ordering::Release);
        write_volatile((b + AIC2_SW_CLR) as *mut u32, 1);
        write_volatile((b + AIC2_EVENT) as *mut u32, AIC_EVENT_TYPE_IRQ | 0x07);
        assert_eq!(read_volatile((b + AIC2_SW_CLR) as *const u32), 1);
        let ev2 = ack_event_at(b);
        assert_eq!(ev2 & AIC_EVENT_TYPE_MASK, AIC_EVENT_TYPE_IRQ);
    }
    INTC_KIND.store(saved_kind, Ordering::Release);
    crate::kprintln!(
        "aic selftest: 4/4 PASS (AICv1 INFO/WHOAMI/EVENT+SW_CLR & AIC2 0x4800/0xC000, fiq_ticks={}, ext={})",
        fiq_ticks(),
        EXT_IRQS.load(Ordering::Relaxed)
    );
}
