//! C2 step 0: the one door for device registers (C2_UPPER_HALF_PLAN section 3; the architect's verdict of 22 Nov 2026,
//! the performance engineer's memory-type rule, the driver engineer's `who`, the security engineer's RAM refusal).
//!
//! `map(pa, len, kind, who)` maps [pa, pa + len) for a driver and gives back its kernel pointer. Today that is
//! `mmu::map_mmio` (uncached, 1:1, with its 1 TiB line) or `mmu::map_screen` (write-combining when every core's PAT
//! allows it), and the pointer is the physical address. Step 2 moves it to PML4 slot 384; no caller changes then.
//! A range that overlaps RAM, by the UEFI memory map noted at boot, is refused by name: device registers never alias
//! memory the kernel uses. The drivers' own map_mmio calls move here in steps 1e and 1f.
//!
//! Written from the UEFI specification 2.10 (the memory map's types) and the Intel SDM volume 3A (PAT, PCD and PWT).

use core::sync::atomic::{AtomicU64, AtomicUsize, Ordering};

/// The memory type a mapping asks for.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Kind {
    /// device registers: uncached (PCD|PWT)
    Uncached,
    /// the framebuffer: write-combining (PAT entry 4) when every core's PAT is set, else uncached
    WriteCombining,
}

const MAX_RAM: usize = 256;
static RAM_START: [AtomicU64; MAX_RAM] = [const { AtomicU64::new(0) }; MAX_RAM];
static RAM_END: [AtomicU64; MAX_RAM] = [const { AtomicU64::new(0) }; MAX_RAM];
static RAM_N: AtomicUsize = AtomicUsize::new(0);
static RAM_OVER: AtomicUsize = AtomicUsize::new(0);

/// One UEFI memory map descriptor (main.rs, before ExitBootServices): keep it if it is RAM. The RAM types are loader
/// code and data (1, 2), boot-services code and data (3, 4), runtime code and data (5, 6), conventional (7), ACPI
/// reclaim and NVS (9, 10) and persistent memory (14). Reserved (0), unusable (8) and the MMIO types (11, 12) are not.
pub fn note_region(start: u64, pages: u64, ty: u32) {
    if !matches!(ty, 1..=7 | 9 | 10 | 14) || pages == 0 {
        return;
    }
    let Some(end) = pages.checked_mul(4096).and_then(|b| start.checked_add(b)) else { return };
    let n = RAM_N.load(Ordering::Relaxed);
    if n > 0 && RAM_END[n - 1].load(Ordering::Relaxed) == start {
        RAM_END[n - 1].store(end, Ordering::Relaxed); // the map is sorted on most firmware: runs join
        return;
    }
    if n == MAX_RAM {
        RAM_OVER.fetch_add(1, Ordering::Relaxed);
        return;
    }
    RAM_START[n].store(start, Ordering::Relaxed);
    RAM_END[n].store(end, Ordering::Relaxed);
    RAM_N.store(n + 1, Ordering::Relaxed);
}

/// The first noted RAM run that [pa, pa + len) overlaps.
fn overlaps_ram(pa: u64, len: u64) -> Option<(u64, u64)> {
    let end = pa.saturating_add(len.max(1));
    (0..RAM_N.load(Ordering::Relaxed).min(MAX_RAM))
        .map(|i| (RAM_START[i].load(Ordering::Relaxed), RAM_END[i].load(Ordering::Relaxed)))
        .find(|&(s, e)| pa < e && end > s)
}

/// The boot's one line about the RAM list (how many runs; a named line if the map had more than it holds).
pub fn report() {
    let over = RAM_OVER.load(Ordering::Relaxed);
    crate::kprintln!("[mmio] RAM runs noted for the register-mapping check: {}", RAM_N.load(Ordering::Relaxed));
    if over > 0 {
        crate::kprintln!("[mmio] {} more RAM runs than the list holds: those are not checked (raise MAX_RAM)", over);
    }
}

/// Map a device's registers [pa, pa + len) for `who` and give back the kernel's pointer to `pa`, or None: refused
/// (it overlaps RAM: a named line) or out of page-table frames.
pub fn map(pa: u64, len: u64, kind: Kind, who: &'static str) -> Option<*mut u8> {
    if let Some((s, e)) = overlaps_ram(pa, len) {
        crate::kprintln!("[mmio] {}: refused {:#x} (+{:#x}): it overlaps RAM {:#x}..{:#x}", who, pa, len, s, e);
        return None;
    }
    let ok = match kind {
        Kind::Uncached => crate::mmu::map_mmio(pa, len, who),
        Kind::WriteCombining => crate::mmu::map_screen(pa, len, true).is_some(),
    };
    ok.then(|| crate::mem::virt_of(pa)) // identity until step 2 (the MMIO slot)
}
