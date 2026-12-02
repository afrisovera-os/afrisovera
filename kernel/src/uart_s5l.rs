//! Clean-room Apple S5L UART driver (`apple,s5l-uart`) for Apple Silicon (`board-m1`).
//!
//! Written strictly from published `apple,s5l-uart` register specifications and `AsahiLinux/m1n1`
//! MIT hardware documentation. Supports live FDT base override, bounded `2_000 us` TX wait, and a
//! deterministic RAM fake-register selftest (`s5l selftest`).

use core::ptr::{read_volatile, write_volatile};
use core::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

const ULCON: usize = 0x00;
const UCON: usize = 0x04;
const UFCON: usize = 0x08;
const UTRSTAT: usize = 0x10;
const UFSTAT: usize = 0x18;
const UTXH: usize = 0x20;
const URXH: usize = 0x24;

const UTRSTAT_RX_READY: u32 = 1 << 0;
const UTRSTAT_TX_EMPTY: u32 = 1 << 2;
const UFSTAT_TX_FULL: u32 = 1 << 9;
const UFSTAT_RX_COUNT_MASK: u32 = 0x0F;

/// Bounded wait before dropping a TX byte when no UART MMIO hardware is backing reads.
pub const TX_WAIT_US: u64 = 2_000;

static BASE: AtomicUsize = AtomicUsize::new(crate::board::UART_BASE);
/// When running `board-m1` inside QEMU `-M virt` (which exposes `arm,pl011` at `0x0900_0000`),
/// live FDT tells `uart_s5l` to delegate serial output cleanly to `pl011` so QEMU tests see console logs.
static USE_PL011_FALLBACK: AtomicBool = AtomicBool::new(false);

pub fn init_from_fdt(uart_base: u64, is_pl011: bool) {
    USE_PL011_FALLBACK.store(is_pl011, Ordering::Release);
    if uart_base != 0 {
        BASE.store(uart_base as usize, Ordering::Release);
    }
    if !is_pl011 {
        let base = BASE.load(Ordering::Acquire);
        init_hw(base);
    }
}

pub fn init_hw(base: usize) {
    if base == 0 {
        return;
    }
    // SAFETY: caller ensures `base` points at valid 32-bit MMIO registers or RAM test storage.
    unsafe {
        write_volatile((base + ULCON) as *mut u32, 0x03); // 8N1
        write_volatile((base + UFCON) as *mut u32, 0x07); // enable + reset FIFOs
        write_volatile((base + UCON) as *mut u32, 0x05);  // polling TX/RX enabled
    }
}

#[inline]
pub fn use_pl011() -> bool {
    USE_PL011_FALLBACK.load(Ordering::Acquire)
}

#[inline]
pub fn base() -> usize {
    BASE.load(Ordering::Acquire)
}

fn ticks_for_us(us: u64) -> u64 {
    let mut freq: u64;
    // SAFETY: CNTFRQ_EL0 is always readable at EL1.
    unsafe { core::arch::asm!("mrs {}, cntfrq_el0", out(reg) freq, options(nomem, nostack)) };
    if freq == 0 { freq = 24_000_000; }
    (freq / 1_000_000).max(1).saturating_mul(us)
}

fn now_cnt() -> u64 {
    let cnt: u64;
    // SAFETY: CNTPCT_EL0 is readable at EL1.
    unsafe { core::arch::asm!("mrs {}, cntpct_el0", out(reg) cnt, options(nomem, nostack)) };
    cnt
}

/// Write one byte to an S5L UART register block with a hard `TX_WAIT_US` timeout.
pub fn write_byte_at(base: usize, byte: u8, max_us: u64) -> bool {
    if base == 0 {
        return false;
    }
    let start = now_cnt();
    let deadline = ticks_for_us(max_us);
    loop {
        // SAFETY: `base` points at valid S5L MMIO or aligned RAM register scratchpad.
        let uf = unsafe { read_volatile((base + UFSTAT) as *const u32) };
        let ut = unsafe { read_volatile((base + UTRSTAT) as *const u32) };
        if (uf & UFSTAT_TX_FULL) == 0 && (ut & UTRSTAT_TX_EMPTY) != 0 {
            unsafe { write_volatile((base + UTXH) as *mut u32, byte as u32) };
            return true;
        }
        if now_cnt().wrapping_sub(start) >= deadline {
            return false;
        }
        core::hint::spin_loop();
    }
}

pub fn write_byte(byte: u8) {
    let base = BASE.load(Ordering::Acquire);
    let _ = write_byte_at(base, byte, TX_WAIT_US);
}

pub fn read_byte_at(base: usize) -> Option<u8> {
    if base == 0 {
        return None;
    }
    // SAFETY: `base` points at valid S5L MMIO or aligned RAM register scratchpad.
    unsafe {
        let ut = read_volatile((base + UTRSTAT) as *const u32);
        let uf = read_volatile((base + UFSTAT) as *const u32);
        if (ut & UTRSTAT_RX_READY) != 0 || (uf & UFSTAT_RX_COUNT_MASK) != 0 {
            Some((read_volatile((base + URXH) as *const u32) & 0xFF) as u8)
        } else {
            None
        }
    }
}

pub fn read_byte() -> Option<u8> {
    if use_pl011() {
        return None;
    }
    read_byte_at(BASE.load(Ordering::Acquire))
}

/// RAM fake-register self-test (`s5l selftest`).
pub fn selftest() {
    let mut regs = [0u32; 16];
    let base = regs.as_mut_ptr() as usize;
    init_hw(base);
    assert_eq!(regs[ULCON / 4], 0x03, "ULCON 8N1");
    assert_eq!(regs[UFCON / 4], 0x07, "UFCON reset/enable");
    assert_eq!(regs[UCON / 4], 0x05, "UCON polling");

    // Ready TX writes into UTXH.
    // SAFETY: `base` points at valid RAM register scratchpad.
    unsafe {
        write_volatile((base + UTRSTAT) as *mut u32, UTRSTAT_TX_EMPTY);
        write_volatile((base + UFSTAT) as *mut u32, 0);
    }
    assert!(write_byte_at(base, b'A', TX_WAIT_US), "TX ready must succeed");
    assert_eq!(unsafe { read_volatile((base + UTXH) as *const u32) }, b'A' as u32, "UTXH holds byte");

    // RX ready pops URXH.
    unsafe {
        write_volatile((base + URXH) as *mut u32, b'Z' as u32);
        write_volatile((base + UTRSTAT) as *mut u32, UTRSTAT_RX_READY);
    }
    assert_eq!(read_byte_at(base), Some(b'Z'), "RX ready must return byte");

    // Busy TX times out cleanly instead of spinning forever.
    unsafe {
        write_volatile((base + UTRSTAT) as *mut u32, 0);
        write_volatile((base + UFSTAT) as *mut u32, UFSTAT_TX_FULL);
    }
    assert!(!write_byte_at(base, b'X', 50), "busy TX must time out cleanly");
    crate::kprintln!("s5l selftest: 4/4 PASS (8N1 init, TX, RX, bounded timeout)");
}
