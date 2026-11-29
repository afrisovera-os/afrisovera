//! Stand-ins for the two ARM-kernel modules the shared `heap.rs` reaches into.
//!
//! The ARM `frame.rs` is board code (sized from `board::ACTIVE`, clamped by the ARM
//! identity map), so the PC gets its own small frame allocator with the SAME interface
//! `heap.rs` calls: a bitmap over one free region the UEFI memory map reported,
//! chosen above the kernel image so the heap's "arena below the first managed frame"
//! rule holds here as it does on ARM. With it the shared heap grows on the PC exactly
//! as it does on a phone.

pub mod frame {
    use core::sync::atomic::{AtomicUsize, Ordering};

    pub const FRAME_SIZE: usize = 4096;
    /// Up to 256 MiB managed after UEFI exits (`adopt_below4g`): bitmaps stay fixed at 16 KiB inside the image.
    const MAX_FRAMES: usize = 64 * 1024;

    static BASE: AtomicUsize = AtomicUsize::new(0);
    static TOTAL: AtomicUsize = AtomicUsize::new(0);
    static USED: AtomicUsize = AtomicUsize::new(0);
    /// No frame below this bitmap word is free (a hint: `free` lowers it, `alloc` raises it past full words), so an
    /// allocation does not walk the whole taken prefix again. Before it, mapping a 16 MiB ring-3 object took 764 ms
    /// for 4,096 frames (each scan from frame 0, bit by bit); Dira M3 S1, os2 43621136921.
    static LOW: AtomicUsize = AtomicUsize::new(0);
    static mut BITMAP: [u64; MAX_FRAMES / 64] = [0; MAX_FRAMES / 64];
    /// Frames lent to the heap (`to_heap`), cleared by `free`: memory the CPU alone uses (heap blocks, process
    /// kernel stacks), which `mem::phys_of` refuses to hand to a device (C2 step 1a, step 0's gap 2).
    static mut HEAP: [u64; MAX_FRAMES / 64] = [0; MAX_FRAMES / 64];

    /// Manage `frames` frames from `base` (page-aligned, free conventional RAM).
    pub fn init(base: usize, frames: usize) {
        BASE.store(base, Ordering::Relaxed);
        TOTAL.store(frames.min(MAX_FRAMES), Ordering::Relaxed);
    }

    /// Hand over from the small bootstrap `.bss` pool to a free `< 4 GiB` conventional RAM span
    /// once `mmu::init` has retired the firmware's page tables. Clears `BITMAP`, `HEAP`, `LOW`,
    /// and `USED` so the adopted pool begins empty and disjoint from the kernel heap arena.
    pub fn adopt_below4g(base: usize, frames: usize) -> bool {
        let count = frames.min(MAX_FRAMES);
        if count == 0 || base < 0x10_0000 || base % FRAME_SIZE != 0 {
            return false;
        }
        let Some(end_u64) = (base as u64).checked_add((count as u64) * (FRAME_SIZE as u64)) else {
            return false;
        };
        if end_u64 > 0x1_0000_0000 {
            return false;
        }
        let end = end_u64 as usize;
        if !(end <= crate::heap::base() || base >= crate::heap::end()) {
            return false;
        }
        // SAFETY: called once during single-core boot immediately after `mmu::init`, before any
        // `frame::free` or concurrent frame allocations.
        unsafe {
            (*core::ptr::addr_of_mut!(BITMAP)).fill(0);
            (*core::ptr::addr_of_mut!(HEAP)).fill(0);
        }
        LOW.store(0, Ordering::Relaxed);
        USED.store(0, Ordering::Relaxed);
        BASE.store(base, Ordering::Relaxed);
        TOTAL.store(count, Ordering::Relaxed);
        true
    }

    pub fn alloc() -> Option<usize> {
        let total = TOTAL.load(Ordering::Relaxed);
        // SAFETY: single core; the heap's own GROW_LOCK serialises its callers.
        unsafe {
            let bm = &mut *core::ptr::addr_of_mut!(BITMAP);
            // a word at a time from the lowest word that may hold a free frame; the same lowest-first choice as
            // before (the first clear bit of the first word with one), found without testing every taken bit
            let words = total.div_ceil(64);
            let mut w = LOW.load(Ordering::Relaxed).min(words);
            while w < words {
                if bm[w] != u64::MAX {
                    let i = w * 64 + bm[w].trailing_ones() as usize;
                    if i >= total {
                        break;
                    }
                    bm[w] |= 1 << (i % 64);
                    LOW.store(w, Ordering::Relaxed);
                    USED.fetch_add(1, Ordering::Relaxed);
                    let pa = BASE.load(Ordering::Relaxed) + i * FRAME_SIZE;
                    core::ptr::write_bytes(crate::mem::virt_of(pa as u64), 0, FRAME_SIZE);
                    return Some(pa);
                }
                w += 1;
            }
            LOW.store(words, Ordering::Relaxed);
        }
        None
    }

    /// `n` frames in a row whose first address is a multiple of `align` bytes (a power of two), zeroed: DMA
    /// memory for a device that needs one contiguous buffer (the Wi-Fi driver's rings and upload buffer, W5).
    /// None when no such run is free; the caller then fails cleanly. Given back with `free_run`.
    #[allow(dead_code)] // the first caller is the Wi-Fi driver (pc/iwm.rs)
    pub fn alloc_run(n: usize, align: usize) -> Option<usize> {
        let (total, base) = (TOTAL.load(Ordering::Relaxed), BASE.load(Ordering::Relaxed));
        if n == 0 || n > total || !align.is_power_of_two() {
            return None;
        }
        // SAFETY: single core; the heap's own GROW_LOCK serialises its callers, and the Wi-Fi driver runs from the
        // shell only.
        unsafe {
            let bm = &mut *core::ptr::addr_of_mut!(BITMAP);
            let mut i = LOW.load(Ordering::Relaxed) * 64;
            while i + n <= total {
                let pa = base + i * FRAME_SIZE;
                if pa % align != 0 {
                    i += 1;
                    continue;
                }
                match (i..i + n).find(|&j| bm[j / 64] & (1 << (j % 64)) != 0) {
                    Some(j) => i = j + 1,
                    None => {
                        for j in i..i + n {
                            bm[j / 64] |= 1 << (j % 64);
                        }
                        USED.fetch_add(n, Ordering::Relaxed);
                        core::ptr::write_bytes(crate::mem::virt_of(pa as u64), 0, n * FRAME_SIZE);
                        return Some(pa);
                    }
                }
            }
        }
        None
    }

    /// Give back a run from `alloc_run`.
    #[allow(dead_code)]
    pub fn free_run(pa: usize, n: usize) {
        for k in 0..n {
            free(pa + k * FRAME_SIZE);
        }
    }

    pub fn free(pa: usize) {
        let base = BASE.load(Ordering::Relaxed);
        if pa < base || pa >= end() || (pa - base) % FRAME_SIZE != 0 {
            return;
        }
        let i = (pa - base) / FRAME_SIZE;
        // SAFETY: single core; `i` is inside the managed range checked above.
        unsafe {
            let bm = &mut *core::ptr::addr_of_mut!(BITMAP);
            (*core::ptr::addr_of_mut!(HEAP))[i / 64] &= !(1 << (i % 64)); // back from the heap, if it was lent
            if bm[i / 64] & (1 << (i % 64)) != 0 {
                bm[i / 64] &= !(1 << (i % 64));
                USED.fetch_sub(1, Ordering::Relaxed);
                LOW.fetch_min(i / 64, Ordering::Relaxed);
            }
        }
    }

    /// A frame `alloc` just gave, lent to the heap (heap.rs `donate`): remembered as CPU-only memory, and the
    /// kernel address the heap uses for it (C2 step 1a: identity until step 2). ARM's frame.rs has the same call.
    pub fn to_heap(pa: usize) -> usize {
        let base = BASE.load(Ordering::Relaxed);
        if pa >= base && pa < end() {
            let i = (pa - base) / FRAME_SIZE;
            // SAFETY: single core; the heap's GROW_LOCK serialises its callers.
            unsafe { (*core::ptr::addr_of_mut!(HEAP))[i / 64] |= 1 << (i % 64) };
        }
        crate::mem::virt_of(pa as u64) as usize
    }

    /// Is the frame holding `pa` lent to the heap?
    pub fn is_heap(pa: usize) -> bool {
        let base = BASE.load(Ordering::Relaxed);
        if pa < base || pa >= end() {
            return false;
        }
        let i = (pa - base) / FRAME_SIZE;
        // SAFETY: a read of one word; written only under the heap's lock or by free.
        unsafe { (*core::ptr::addr_of!(HEAP))[i / 64] & (1 << (i % 64)) != 0 }
    }

    pub fn base() -> usize {
        BASE.load(Ordering::Relaxed)
    }
    pub fn end() -> usize {
        base() + TOTAL.load(Ordering::Relaxed) * FRAME_SIZE
    }
    #[inline(always)]
    pub fn total_frames() -> usize {
        TOTAL.load(Ordering::Relaxed)
    }
    #[inline(always)]
    pub fn used_frames() -> usize {
        USED.load(Ordering::Relaxed)
    }

    /// Hard frame reserve kept for kernel page tables, UI compositor, and HID paths (`ZL-1`).
    #[inline(always)]
    pub fn ui_reserve_frames() -> usize {
        let total = total_frames();
        if total >= 2048 {
            (total / 8).clamp(256, 1024)
        } else {
            total / 8
        }
    }

    /// True when `pages` workload frames can commit without breaching `ui_reserve_frames()`.
    pub fn workload_room(pages: usize) -> bool {
        let avail = total_frames().saturating_sub(used_frames());
        avail > ui_reserve_frames() && avail.saturating_sub(ui_reserve_frames()) >= pages
    }

    /// Allocate one zeroed frame for ring-3 workload memory (`vmo_map`, `fproc_map`), refusing
    /// cleanly once free frames reach `ui_reserve_frames()`.
    #[inline(always)]
    pub fn alloc_for_workload() -> Option<usize> {
        if total_frames().saturating_sub(used_frames()) <= ui_reserve_frames() {
            return None;
        }
        alloc()
    }

    /// The shell's `frames` view (the ARM `frame::describe` counterpart).
    pub fn describe() {
        crate::kprintln!(
            "frames: PC frame pool {:#x}..{:#x}: {} frames ({} MiB), {} used, {} free",
            base(),
            end(),
            total_frames(),
            total_frames() * FRAME_SIZE / (1024 * 1024),
            used_frames(),
            total_frames() - used_frames()
        );
    }

    /// The shell's `frames test`: allocate three frames, check each is distinct, aligned,
    /// inside the pool and zeroed, free them, and check the count returns.
    pub fn selftest() {
        let before = used_frames();
        let got = [alloc(), alloc(), alloc()];
        let mut ok = true;
        for (i, f) in got.iter().enumerate() {
            match *f {
                Some(pa) => {
                    let inside = pa >= base() && pa < end() && pa % FRAME_SIZE == 0;
                    // SAFETY: a frame just handed out by this pool, identity-mapped.
                    let zero = unsafe { core::ptr::read_volatile(crate::mem::virt_of(pa as u64).cast::<u64>()) } == 0;
                    let distinct = got.iter().enumerate().all(|(j, g)| j == i || *g != Some(pa));
                    ok &= inside && zero && distinct;
                }
                None => ok = false,
            }
        }
        for pa in got.iter().flatten() {
            free(*pa);
        }
        ok &= used_frames() == before;
        crate::kprintln!(
            "frames test: 3 frames allocated, aligned, zeroed, distinct, freed: {}",
            if ok { "PASS" } else { "FAIL" }
        );
    }
}

pub mod paging {
    /// UEFI hands over with every byte of RAM identity-mapped, so on the PC the
    /// identity map ends at the top of the address space the heap could ever ask about.
    pub const NORMAL_MAP_END: usize = usize::MAX;

    /// The shell's `paging` view: the PC kernel's own 4-level tables (see `mmu.rs`).
    pub fn describe() {
        crate::kprintln!("paging: x86-64 4-level page tables, root CR3 = {:#x} (the kernel's own)", crate::mmu::cr3());
        crate::kprintln!("paging: RAM mapped 1:1 with 2 MiB pages; demand window at {:#x} ({} MiB)",
            crate::mmu::DEMAND_BASE, crate::mmu::DEMAND_SIZE >> 20);
        crate::kprintln!("paging: {} demand faults served since boot",
            crate::mmu::DEMAND_FAULTS.load(core::sync::atomic::Ordering::Relaxed));
    }

    /// The shell's `paging test`: kernel addresses translate to themselves (the 1:1 map)
    /// and an address outside every mapping does not translate.
    pub fn selftest() {
        let probe = describe as fn() as usize as u64;
        let ident = crate::mmu::translate(probe) == Some(probe);
        let hole = crate::mmu::translate(crate::mmu::DEMAND_BASE + crate::mmu::DEMAND_SIZE - 4096).is_none();
        crate::kprintln!("paging test: kernel text maps 1:1 ({}), an unmapped page stays unmapped ({}): {}",
            if ident { "ok" } else { "WRONG" }, if hole { "ok" } else { "WRONG" },
            if ident && hole { "PASS" } else { "FAIL" });
    }
}
