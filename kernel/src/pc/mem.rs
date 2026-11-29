//! C2 step 0 (C2_UPPER_HALF_PLAN section 3; the architect's verdict of 22 Nov 2026): the two helpers every place that
//! assumes "virtual equals physical" will go through, so the kernel can later move to the upper half.
//!
//! - `virt_of(pa)`: a physical address to a kernel pointer (to read a page table, a fresh frame, a firmware table).
//! - `phys_of(va)`: a kernel address to the address a device is given for DMA.
//!
//! Today both are identity: the kernel still runs 1:1 in PML4 slot 0. `phys_of` also checks, in every build (the
//! architect's condition 1: it fails closed, release included): only the kernel image and the frame pool may be handed
//! to a device, and never the heap arena or the kernel stack inside the image. Anything else stops the kernel with a
//! line naming the address, why, and the caller's file and line. Step 0 converts no site; steps 1a to 1h do, each
//! proven by its own suites, and scripts/c2-ratchet.sh counts the sites still raw.
//!
//! Written from the Intel SDM volume 3A (4-level paging) and the PE/COFF specification (the optional header's
//! SizeOfImage, for the image's extent from `__ImageBase`).

/// The PE image's first byte, defined by the linker (lld-link) for every PE image.
extern "C" {
    static __ImageBase: u8;
}

/// [start, end) of the kernel image as loaded: `__ImageBase` and the PE optional header's SizeOfImage (PE/COFF: the
/// signature's offset at 0x3C; SizeOfImage 80 bytes past the signature in a PE32+ header).
pub fn image() -> (u64, u64) {
    let base = core::ptr::addr_of!(__ImageBase) as u64;
    // SAFETY: the headers are part of the loaded image (UEFI loads SizeOfHeaders bytes at ImageBase), read-only.
    let size = unsafe {
        let pe = (base as *const u8).add(0x3C).cast::<u32>().read_unaligned() as u64; // uaccess: the kernel's own PE header
        (base as *const u8).add(pe as usize + 0x50).cast::<u32>().read_unaligned() as u64 // uaccess: the kernel's own PE header
    };
    (base, base + size)
}

/// Why an address may not be handed to a device, or None when it may.
pub fn refusal(va: u64, len: u64) -> Option<&'static str> {
    // a range past u64::MAX wraps: refused (a bare `?` here would return None, "no refusal": the architect, 22 Nov)
    let Some(end) = va.checked_add(len.max(1)) else { return Some("the range wraps") };
    let inside = |(s, e): (u64, u64)| va >= s && end <= e;
    let touches = |(s, e): (u64, u64)| va < e && end > s;
    let (heap, kstack) = ((crate::heap::base() as u64, crate::heap::end() as u64), crate::stackinfo::kstack());
    let df = core::ptr::addr_of!(crate::stackinfo::DF_STACK) as u64;
    if touches(heap) {
        return Some("the heap arena");
    }
    let df_end = df + core::mem::size_of::<crate::stackinfo::DfStack>() as u64;
    if touches((crate::stackinfo::guard().0, kstack.1)) || touches((df, df_end)) {
        return Some("a kernel stack");
    }
    if crate::cpu::cpu_stacks().iter().any(|&r| touches(r)) {
        return Some("a kernel stack");
    }
    if touches(crate::proc::desk_stack_range()) || touches(crate::proc::net_stack_range()) {
        return Some("a kernel stack");
    }
    let pool = (crate::frame::base() as u64, crate::frame::end() as u64);
    // a frame lent to the heap holds heap blocks or a process's kernel stack: CPU-only (step 1a)
    let (lo, hi) = (va.max(pool.0) & !0xFFF, end.min(pool.1));
    if (lo..hi).step_by(4096).any(|p| crate::frame::is_heap(p as usize)) {
        return Some("a frame lent to the heap");
    }
    if inside(image()) || inside(pool) {
        None
    } else {
        Some("outside the kernel image and the frame pool")
    }
}

/// Wrapped for the panic line: the address checked, and the reason.
pub fn phys_check(va: u64, len: u64) -> Result<u64, &'static str> {
    match refusal(va, len) {
        None => Ok(va), // identity until step 2
        Some(why) => Err(why),
    }
}

/// The address a device is given for the kernel memory at `va`, `len` bytes. Fails closed in every build: an address
/// that is not the image or the frame pool, or that is the heap arena or a kernel stack, stops the kernel by name.
#[track_caller]
pub fn phys_of(va: u64, len: u64) -> u64 {
    match phys_check(va, len) {
        Ok(pa) => pa,
        Err(why) => {
            let at = core::panic::Location::caller();
            panic!("[mem] phys_of refused {:#x} (+{} bytes): {}; asked from {}:{}", va, len, why, at.file(), at.line());
        }
    }
}

/// The device address of `len` bytes at the kernel pointer `p`: phys_of, typed, so a driver names the object it
/// hands to a device instead of casting its address to a number (C2 step 1, the drivers). Fails closed as phys_of.
#[track_caller]
pub fn dma_of<T>(p: *const T, len: usize) -> u64 {
    phys_of(p as u64, len as u64)
}

/// `dma_of`'s answer without the stop, for a listing such as lse1000's DMA check: the device address, or why it
/// would be refused (the driver engineer's review B).
pub fn dma_check_of<T>(p: *const T, len: usize) -> Result<u64, &'static str> {
    phys_check(p as u64, len as u64)
}

/// `dma_of` for one whole object: its size from its type (the driver engineer's suggestion, before HDA).
#[track_caller]
pub fn dma_of_val<T>(p: *const T) -> u64 {
    dma_of(p, core::mem::size_of::<T>())
}

/// A kernel pointer to the physical address `pa`. Identity until step 2 moves the direct map to slot 256.
#[inline(always)]
pub fn virt_of(pa: u64) -> *mut u8 {
    pa as *mut u8 // c2: the helper itself
}

/// `c2check` (suite pc-c2): each helper on the addresses it must take and the ones phys_of must refuse, then
/// mmio::map's refusal of RAM. Prints one line per case and a summary; changes nothing it does not give back.
pub fn check() {
    let mut pass = 0u32;
    let mut total = 0u32;
    let mut t = |ok: bool, what: core::fmt::Arguments| {
        crate::kprintln!("  {} {}", if ok { "PASS" } else { "FAIL" }, what);
        total += 1;
        pass += ok as u32;
    };
    crate::kprintln!("c2check: the C2 step 0 helpers (identity, with phys_of's check and mmio::map's RAM refusal)");
    let (ib, ie) = image();
    t(ib != 0 && ie > ib && ie - ib < 1 << 30, format_args!("image {:#x}..{:#x} ({} KiB)", ib, ie, (ie - ib) / 1024));
    let fr = crate::frame::alloc().map(|f| f as u64);
    if let Some(f) = fr {
        t(phys_check(f, 4096) == Ok(f) && virt_of(f) as u64 == f, format_args!("a pool frame {:#x}: phys_of and virt_of are identity", f));
        crate::frame::free(f as usize);
    } else {
        t(false, format_args!("a pool frame: none free"));
    }
    static RING: [u8; 64] = [0; 64];
    let r = RING.as_ptr() as u64;
    t(phys_check(r, 64) == Ok(r), format_args!("a static in the image {:#x}: taken", r));
    let local = 0u64;
    let s = core::ptr::addr_of!(local) as u64;
    t(phys_check(s, 8) == Err("a kernel stack"), format_args!("a local on the kernel stack {:#x}: {:?}", s, phys_check(s, 8)));
    let h = crate::heap::base() as u64 + 64;
    t(phys_check(h, 16) == Err("the heap arena"), format_args!("the heap arena {:#x}: {:?}", h, phys_check(h, 16)));
    t(phys_check(0x1000, 16).is_err(), format_args!("low memory 0x1000: {:?}", phys_check(0x1000, 16)));
    t(phys_check(ie - 8, 64).is_err(), format_args!("a range running past the image's end: {:?}", phys_check(ie - 8, 64)));
    let trap = crate::cpu::cpu_stacks()[0].0 + 256;
    t(phys_check(trap, 64) == Err("a kernel stack"), format_args!("the trap stack {:#x}: {:?}", trap, phys_check(trap, 64)));
    let desk_sp = crate::proc::desk_stack_range().0 + 256;
    t(phys_check(desk_sp, 64) == Err("a kernel stack"), format_args!("the desk stack {:#x}: {:?}", desk_sp, phys_check(desk_sp, 64)));
    let net_sp = crate::proc::net_stack_range().0 + 256;
    t(phys_check(net_sp, 64) == Err("a kernel stack"), format_args!("the net stack {:#x}: {:?}", net_sp, phys_check(net_sp, 64)));
    if let Some(f) = crate::frame::alloc() {
        let _ = crate::frame::to_heap(f);
        let lent = phys_check(f as u64 + 64, 64);
        crate::frame::free(f);
        let back = phys_check(f as u64 + 64, 64);
        t(lent == Err("a frame lent to the heap") && back.is_ok(), format_args!("a frame lent to the heap {:#x}: {:?}, after free {:?}", f, lent, back));
    } else {
        t(false, format_args!("a frame lent to the heap: none free"));
    }
    let w = u64::MAX - 8;
    t(phys_check(w, 64) == Err("the range wraps"), format_args!("a range that wraps past the top {:#x}: {:?}", w, phys_check(w, 64)));
    let ram = fr.unwrap_or(ib);
    t(crate::mmio::map(ram, 4096, crate::mmio::Kind::Uncached, "c2check").is_none(), format_args!("mmio::map of RAM at {:#x}: refused", ram));
    crate::kprintln!("c2check: {} of {} PASS", pass, total);
}

/// `c2probe` (suite pc-c2, the test rig only): hand phys_of a kernel-stack address, as a driver bug would. The
/// kernel must stop with the named line; it never returns.
pub fn probe() {
    if !crate::qemu::fw_cfg_file(b"opt/afrisovera/test-grants") {
        crate::kprintln!("[mem] c2probe refused: only the test rig (fw_cfg opt/afrisovera/test-grants) may stop the kernel");
        return;
    }
    let local = [0u8; 32];
    let a = phys_of(local.as_ptr() as u64, 32);
    crate::kprintln!("[mem] c2probe: phys_of gave {:#x} for a stack address: NOT STOPPED", a);
}
