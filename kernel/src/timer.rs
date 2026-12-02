//! ARM generic timer — the scheduler's heartbeat.
//!
//! Uses the EL1 physical timer (CNTP). On QEMU `virt` its interrupt is private
//! peripheral interrupt PPI 14 → GIC INTID 30. We arm it to fire at a fixed
//! tick rate; each fire drives one round of the scheduler.

use crate::gic;
use core::arch::asm;

/// GIC INTID of the EL1 physical timer on QEMU virt (PPI 14 = INTID 16+14).
pub const TIMER_INTID: u32 = 30;

/// Scheduler tick rate.
const TICK_HZ: u64 = 100; // 10 ms slices

/// The counter's value when the boot core set up its timer: call 79 counts from here.
static T0: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(0);
/// Call 79's floor: the largest value any process has been given, so the clock never goes backwards (CLOCK_PLAN 1).
static LAST_NS: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(0);

#[inline]
fn read_cntfrq() -> u64 {
    let f: u64;
    // SAFETY: reading the timer frequency register is side-effect-free.
    unsafe { asm!("mrs {}, cntfrq_el0", out(reg) f, options(nomem, nostack)) };
    f
}

#[inline]
fn read_cntpct() -> u64 {
    let c: u64;
    // SAFETY: reading the physical count register is side-effect-free. It counts
    // continuously at `cntfrq` Hz regardless of interrupt state.
    unsafe { asm!("mrs {}, cntpct_el0", out(reg) c, options(nomem, nostack)) };
    c
}

/// Program the countdown for the next tick and (re)enable the timer.
/// Core 0's tick gap: the counter at its last tick and the longest gap between two of its ticks since
/// `tick_gap_reset`. A long gap is a stretch with IRQs masked (the drivers' masked-time rule; suite sleep-masked).
/// Every tick passes `rearm`, from EL1 (exceptions.rs) and from EL0 (process.rs), so it is measured there.
static TICK_LAST: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(0);
static TICK_GAP_MAX: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(0);

#[inline]
fn mask_irq() -> (u64, bool) {
    let daif: u64;
    // SAFETY: reads DAIF and masks IRQ (plus FIQ on board-m1) if clear.
    unsafe { asm!("mrs {}, daif", out(reg) daif, options(nomem, nostack)) };
    #[cfg(feature = "board-m1")]
    let irq_was_on = (daif & (0b11 << 6)) != (0b11 << 6);
    #[cfg(not(feature = "board-m1"))]
    let irq_was_on = (daif & (1 << 7)) == 0;
    if irq_was_on {
        // SAFETY: masks IRQs (and FIQs on board-m1) around two-atomic tick_gap snapshot.
        #[cfg(feature = "board-m1")]
        unsafe { asm!("msr daifset, #3", options(nomem, nostack)) };
        #[cfg(not(feature = "board-m1"))]
        unsafe { asm!("msr daifset, #2", options(nomem, nostack)) };
    }
    (daif, irq_was_on)
}

#[inline]
fn restore_irq(daif: u64, irq_was_on: bool) {
    if irq_was_on {
        // SAFETY: restores previous DAIF register when I was clear on entry.
        unsafe { asm!("msr daif, {}", in(reg) daif, options(nomem, nostack)) };
    }
}

/// Start measuring the longest gap between core 0's ticks from now.
pub fn tick_gap_reset() {
    use core::sync::atomic::Ordering;
    let (daif, irq_was_on) = mask_irq();
    TICK_LAST.store(read_cntpct(), Ordering::Release);
    TICK_GAP_MAX.store(0, Ordering::Release);
    restore_irq(daif, irq_was_on);
}

/// The longest gap between two of core 0's ticks since `tick_gap_reset`, counting up to now, in microseconds.
pub fn tick_gap_max_us() -> u64 {
    use core::sync::atomic::Ordering;
    let (daif, irq_was_on) = mask_irq();
    let last = TICK_LAST.load(Ordering::Acquire);
    let max_ticks = TICK_GAP_MAX.load(Ordering::Acquire);
    let now = read_cntpct();
    restore_irq(daif, irq_was_on);
    let open = now.saturating_sub(last);
    let max = max_ticks.max(open);
    ((max as u128).saturating_mul(1_000_000) / read_cntfrq().max(1) as u128).min(u64::MAX as u128) as u64
}

pub fn rearm() {
    if crate::cpu::core_id() == 0 {
        use core::sync::atomic::Ordering;
        let now = read_cntpct();
        let prev = TICK_LAST.swap(now, Ordering::AcqRel);
        TICK_GAP_MAX.fetch_max(now.saturating_sub(prev), Ordering::Relaxed);
    }
    let interval = read_cntfrq() / TICK_HZ;
    // SAFETY: writing the EL1 physical timer registers at EL1.
    unsafe {
        // TVAL counts down; when it reaches 0 the interrupt is raised.
        asm!("msr cntp_tval_el0, {}", in(reg) interval, options(nomem, nostack));
        // CTL: bit0 ENABLE = 1, bit1 IMASK = 0 (unmasked).
        asm!("msr cntp_ctl_el0, {}", in(reg) 1u64, options(nomem, nostack));
    }
}

/// Configure the interrupt controller (when GICv2) to deliver the timer interrupt and arm the first tick.
pub fn init() {
    #[cfg(feature = "board-m1")]
    let use_gic = crate::fdt::intc_part() == crate::fdt_parse::IntcPart::GicV2;
    #[cfg(not(feature = "board-m1"))]
    let use_gic = true;
    if use_gic {
        gic::enable(TIMER_INTID);
    }
    // the first core here sets call 79's zero; the others keep it
    let _ = T0.compare_exchange(0, cycles(), core::sync::atomic::Ordering::Relaxed, core::sync::atomic::Ordering::Relaxed);
    rearm();
}

/// Raw value of the always-running physical counter (CNTPCT_EL0) -- a monotonic,
/// high-resolution tick source for micro-benchmarks and precise timing.
pub fn cycles() -> u64 {
    read_cntpct()
}

/// Frequency of the physical counter (CNTFRQ_EL0), in Hz.
pub fn hz() -> u64 {
    read_cntfrq()
}

/// Call 79 `clock_monotonic` (AFR-0001 7.6; CLOCK_PLAN): nanoseconds since the boot core set up its timer, rounded
/// down to a whole microsecond for every process (the coarse-timer rule), never below a value already given out. The
/// kernel reads the counter here; what EL0 may read itself (CNTKCTL_EL1) is unchanged.
pub fn monotonic_ns() -> u64 {
    use core::sync::atomic::Ordering;
    let ticks = cycles().saturating_sub(T0.load(Ordering::Relaxed));
    let ns = (ticks as u128 * 1_000_000_000 / hz().max(1) as u128).min(u64::MAX as u128) as u64;
    let us_ns = ns - ns % 1_000;
    let last = LAST_NS.fetch_max(us_ns, Ordering::Relaxed);
    last.max(us_ns)
}

/// A deadline `us` microseconds from now in `cycles()` units, or None while the counter's rate is not known yet
/// (the time-waits rule, the architect's sweep of 15 Nov 2026: a wait that stands for a time is bound by the
/// counter, and its spin count is only the fallback for when there is no rate).
pub fn deadline_us(us: u64) -> Option<u64> {
    let hz = hz();
    (hz != 0).then(|| cycles().wrapping_add(hz.saturating_mul(us) / 1_000_000))
}

/// True once `deadline` (from `deadline_us`) has passed; never true without one.
pub fn past(deadline: Option<u64>) -> bool {
    deadline.is_some_and(|d| cycles().wrapping_sub(d) < 1 << 62)
}

/// Block for approximately `ms` milliseconds using the interrupt-driven timer
/// tick (100 Hz = 10 ms/tick). Sleeps on `wfi` so the CPU idles between ticks,
/// and returns the number of ticks actually elapsed. Bounded so it can never
/// hang even if ticks somehow stop advancing (a fallback spin cap trips first).
pub fn sleep_ms(ms: u64) -> u64 {
    let start = crate::sched::ticks();
    let want = (ms + 9) / 10; // ticks, rounded up
    let mut guard = 0u64;
    loop {
        let elapsed = crate::sched::ticks().wrapping_sub(start);
        if elapsed >= want {
            return elapsed;
        }
        crate::cpu::wfi();
        // Fallback: bound the loop so a stalled timer can't wedge the caller.
        guard += 1;
        if guard > 200_000_000 {
            return crate::sched::ticks().wrapping_sub(start);
        }
    }
}

/// Block for approximately `ms` milliseconds by polling the always-running
/// physical counter (`CNTPCT_EL0`), independent of interrupts. Unlike
/// [`sleep_ms`] (which sleeps on `wfi` and needs the timer IRQ to advance the
/// scheduler tick), this is safe to call at EL1 with IRQs masked -- e.g. inside
/// an SVC syscall handler, where a tick-driven wait could never progress.
/// Returns the measured elapsed milliseconds. Bounded two ways: the counter
/// always advances (so the wait terminates), and a guard cap trips as a
/// belt-and-braces backstop.
pub fn busywait_ms(ms: u64) -> u64 {
    let freq = read_cntfrq();
    if freq == 0 {
        return 0;
    }
    let start = read_cntpct();
    let want = freq.saturating_mul(ms) / 1000; // counter ticks to wait
    let mut guard: u64 = 0;
    loop {
        let elapsed = read_cntpct().wrapping_sub(start);
        if elapsed >= want {
            return elapsed.saturating_mul(1000) / freq;
        }
        core::hint::spin_loop();
        guard += 1;
        if guard > 5_000_000_000 {
            let e = read_cntpct().wrapping_sub(start);
            return e.saturating_mul(1000) / freq;
        }
    }
}
