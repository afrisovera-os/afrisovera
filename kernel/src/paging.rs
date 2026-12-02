//! Virtual memory: the first address space.
//!
//! Phase 0.2 uses a single, statically-allocated level-1 translation table with
//! **1 GiB block** entries and a flat identity map — the simplest layout that is
//! still a real MMU configuration. Per-page tables and multiple address spaces
//! (one per process) arrive with userspace in Phase 0.3.
//!
//! **Where the Normal window comes from** (milestone 2.733). Until now this file
//! mapped exactly *one* hard-coded 1 GiB Normal block on every layout — a constant as
//! board-blind as the bitmap's was before 2.732, and after it the tightest limit left:
//! on `board-pine64` the board declares 2 GiB and the allocator managed 1 GiB of it,
//! clamped by a gibibyte that happens to suit QEMU virt. The window is now built from
//! [`crate::board::ACTIVE`]'s own `ram_base`/`ram_size` — as many 1 GiB blocks as the
//! declared range spans — so the map covers the DRAM its board map declares and 2.732's
//! clamp goes slack on every board in the table.
//!
//! QEMU `virt`, the machine we boot, therefore comes out exactly as before:
//!   - `0x0000_0000 .. 0x3FFF_FFFF` → **Device** memory (GIC @ 0x0800_0000,
//!     PL011 UART @ 0x0900_0000, etc.)
//!   - `0x4000_0000 .. 0x7FFF_FFFF` → **Normal** cacheable memory (DRAM: the
//!     kernel image, stacks, heap).
//!
//! Blocks past the last one any board field declares stay **invalid**: a stray access
//! to an address no board map claims must fault, not quietly reach a peripheral.

use crate::cpu;
use core::arch::asm;
#[cfg(feature = "board-m1")]
use core::arch::global_asm;
use core::ptr::addr_of;

/// A 4 KiB-aligned translation table: 512 × 64-bit descriptors.
#[repr(C, align(4096))]
struct Table {
    entries: [u64; 512],
}

#[cfg(feature = "board-m1")]
#[export_name = "m1_tbl_l0"]
static mut L0: Table = Table { entries: [0; 512] };
#[cfg_attr(feature = "board-m1", export_name = "m1_tbl_l1")]
static mut L1: Table = Table { entries: [0; 512] };
#[cfg(feature = "board-m1")]
#[export_name = "m1_tbl_l1_mid"]
static mut L1_MID: Table = Table { entries: [0; 512] };
#[cfg(feature = "board-m1")]
#[export_name = "m1_tbl_l1_high"]
static mut L1_HIGH: Table = Table { entries: [0; 512] };
#[cfg(feature = "board-m1")]
#[export_name = "m1_tbl_l1_hi2"]
static mut L1_HI2: Table = Table { entries: [0; 512] };
#[cfg(feature = "board-m1")]
#[export_name = "m1_tbl_l1_dyn"]
static mut L1_DYN: Table = Table { entries: [0; 512] };
#[cfg(feature = "board-m1")]
#[export_name = "m1_tbl_l1_dyn1"]
static mut L1_DYN1: Table = Table { entries: [0; 512] };
#[cfg(feature = "board-m1")]
#[export_name = "m1_dyn_slot0"]
static mut M1_DYN_SLOT0: usize = 0;
#[cfg(feature = "board-m1")]
#[export_name = "m1_dyn_slot1"]
static mut M1_DYN_SLOT1: usize = 0;
#[cfg(feature = "board-m1")]
#[repr(C, align(4096))]
struct M1DtbBuf([u8; 65536]);
#[cfg(feature = "board-m1")]
#[export_name = "m1_dtb_stage"]
static mut M1_DTB_STAGE: M1DtbBuf = M1DtbBuf([0; 65536]);
#[cfg(feature = "board-m1")]
#[export_name = "m1_boot_load_pa"]
static mut M1_BOOT_LOAD_PA: u64 = 0x4020_0000;
// Raspberry Pi (BCM2837) needs 2 MiB granularity for the first GiB (RAM is Normal,
// but the peripherals at 0x3F00_0000 must be Device), so it uses a level-2 table.
#[cfg(feature = "board-raspi")]
static mut L2: Table = Table { entries: [0; 512] };

// F7 (docs/design-f7-stack-guard.md): the 1 GiB block holding the kernel's stack area is split into 2 MiB
// blocks (L2K), and the 2 MiB region holding the stack area into 4 KiB pages (L3S), so the two 64 KiB guard
// ranges below the boot and secondary stacks can be left UNMAPPED. Every other address keeps the attributes
// the 1 GiB block gave it.
#[cfg(not(feature = "board-raspi"))]
#[cfg_attr(feature = "board-m1", export_name = "m1_tbl_l2k")]
static mut L2K: Table = Table { entries: [0; 512] };
#[cfg(not(feature = "board-raspi"))]
#[cfg_attr(feature = "board-m1", export_name = "m1_tbl_l3s")]
static mut L3S: Table = Table { entries: [0; 512] };

extern "C" {
    static __stack_area: u8;
    static __boot_guard_lo: u8;
    static __boot_guard_hi: u8;
    static __sec_guard_lo: u8;
    static __sec_guard_hi: u8;
}

const TWO_MIB: u64 = 0x20_0000;
const FOUR_KIB: u64 = 0x1000;
/// Level-3 **page** descriptor low bits (`0b11`; at level 3 `0b01` is reserved/invalid).
const PAGE_DESC: u64 = 0b11;

/// The two guard ranges `[lo, hi)`: (name, lo, hi). Read from the linker script's symbols.
pub fn guards() -> [(&'static str, usize, usize); 2] {
    [
        ("boot", addr_of!(__boot_guard_lo) as usize, addr_of!(__boot_guard_hi) as usize),
        ("secondary", addr_of!(__sec_guard_lo) as usize, addr_of!(__sec_guard_hi) as usize),
    ]
}

/// Which guard `addr` falls in, if any.
pub fn guard_of(addr: usize) -> Option<&'static str> {
    guards().iter().find(|g| addr >= g.1 && addr < g.2).map(|g| g.0)
}

/// True when the MMU translates `va` for an EL1 read (AT S1E1R; PAR_EL1.F clear). With the MMU off every
/// address "translates", so call this only after `init`.
pub fn translates(va: usize) -> bool {
    let par: u64;
    // SAFETY: address translation probe; changes only PAR_EL1.
    unsafe {
        asm!("at s1e1r, {va}", "isb", "mrs {par}, par_el1", va = in(reg) va, par = out(reg) par, options(nostack));
    }
    par & 1 == 0
}

/// The descriptor the kernel's own L1 holds at `i`. EL0 address spaces copy it for the kernel's DRAM block
/// (process.rs), so they share the guards instead of re-mapping the whole gibibyte as one block.
pub fn kernel_l1_entry(i: usize) -> u64 {
    // SAFETY: L1 is written once in `init` before any process is built; this only reads it.
    unsafe { (*addr_of!(L1)).entries[i] }
}

// --- Descriptor / register bit fields -------------------------------------
const DESC_VALID: u64 = 0b01; // level-1/2 *block* descriptor (bits[1:0]=0b01)
const DESC_AF: u64 = 1 << 10; // Access Flag (fault if 0)
const DESC_SH_INNER: u64 = 0b11 << 8; // Inner shareable
const ATTR_IDX_DEVICE: u64 = 0 << 2; // MAIR index 0
const ATTR_IDX_NORMAL: u64 = 1 << 2; // MAIR index 1

// MAIR_EL1: attr0 = Device-nGnRnE (0x00), attr1 = Normal WB RW-alloc (0xFF).
const MAIR_VALUE: u64 = 0xFF << 8;

// TCR_EL1:
// - `board-m1`: 48-bit VA (T0SZ=16 -> walk starts at level 0), 4 KiB granule, 48-bit PA (IPS=0b101)
//   so Apple Silicon physical RAM >= 0x100_0000_0000 and QEMU test RAM both translate cleanly.
// - default: 39-bit VA (T0SZ=25 -> walk starts at level 1), 40-bit PA (IPS=0b010).
#[cfg(feature = "board-m1")]
const TCR_VALUE: u64 = 16              // T0SZ = 48-bit VA
    | (0b01 << 8)                      // IRGN0 = WB-WA
    | (0b01 << 10)                     // ORGN0 = WB-WA
    | (0b11 << 12)                     // SH0   = inner shareable
    | (0b00 << 14)                     // TG0   = 4 KiB
    | (1 << 23)                        // EPD1  = disable TTBR1 walks
    | (0b101 << 32);                   // IPS   = 48-bit PA

#[cfg(not(feature = "board-m1"))]
const TCR_VALUE: u64 = 25              // T0SZ
    | (0b01 << 8)                      // IRGN0 = WB-WA
    | (0b01 << 10)                     // ORGN0 = WB-WA
    | (0b11 << 12)                     // SH0   = inner shareable
    | (0b00 << 14)                     // TG0   = 4 KiB
    | (1 << 23)                        // EPD1  = disable TTBR1 walks
    | (0b010 << 32); // IPS   = 40-bit PA

const ONE_GIB: u64 = 1 << 30;

/// Descriptors/gibibytes covered by the kernel's identity window (`512 GiB` on 39-bit boards,
/// `2048 GiB` / `2 TiB` on 48-bit `board-m1` so M1 Pro RAM at `1 TiB` fits).
#[cfg(feature = "board-m1")]
pub const ENTRIES: usize = 2048;
#[cfg(not(feature = "board-m1"))]
pub const ENTRIES: usize = 512;

/// The run of 1 GiB level-1 blocks that carry a board's DRAM.
pub struct Window {
    /// Index of the first block holding DRAM (`ram_base / 1 GiB`).
    pub first: usize,
    /// How many consecutive blocks the declared range spans. Zero when the map
    /// declares no DRAM at all.
    pub blocks: usize,
}

impl Window {
    /// First address the window covers — the base of the block holding `ram_base`.
    pub const fn start(&self) -> usize {
        self.first * (ONE_GIB as usize)
    }

    /// First address past the window — the value the allocator takes as its ceiling.
    pub const fn end(&self) -> usize {
        (self.first + self.blocks) * (ONE_GIB as usize)
    }

    /// Whether level-1 block `i` is inside the Normal window.
    pub const fn contains(&self, i: usize) -> bool {
        i >= self.first && i < self.first + self.blocks
    }
}

/// Which 1 GiB blocks cover `[ram_base, ram_base + ram_size)`.
///
/// A **pure function** of the two figures, for the reason `frame::plan` and
/// `board::resolve_from` are: this machine boots with one board, so every other board's
/// window would otherwise be arithmetic nobody ever runs. `pmap test` puts the whole
/// `board::KNOWN` table through it. Blocks are counted inclusively from the block
/// holding the base to the block holding the last byte, so a range straddling a
/// gibibyte boundary gets both — and the result is clamped to [`ENTRIES`], because a
/// map claiming DRAM past the address space is a bug in the map, not licence to write
/// off the end of the table.
pub const fn window(ram_base: u64, ram_size: u64) -> Window {
    let first = (ram_base / ONE_GIB) as usize;
    if ram_size == 0 || first >= ENTRIES {
        return Window { first: if first < ENTRIES { first } else { ENTRIES }, blocks: 0 };
    }
    let last = (ram_base.saturating_add(ram_size - 1) / ONE_GIB) as usize;
    let last = if last < ENTRIES { last } else { ENTRIES - 1 };
    Window { first, blocks: last - first + 1 }
}

/// The Normal window of the board compiled in — the one the MMU is actually programmed
/// with below, and the one the allocator is bounded by.
pub const NORMAL: Window = window(crate::board::ACTIVE.ram_base, crate::board::ACTIVE.ram_size);

/// First address past the DRAM this identity map covers as **Normal**, cacheable
/// memory — the hard ceiling on any physical allocator, stated by the code that
/// enforces it rather than copied into the code that must respect it (2.731), and
/// since 2.733 derived from the board's declared DRAM rather than from a fixed
/// gibibyte: `[1 GiB, 2 GiB)` on QEMU virt (256 MiB inside block 1), `[0, 1 GiB)` on
/// the Pi, `[1 GiB, 3 GiB)` on PINE64's declared 2 GiB. A frame handed out past this
/// line is not slow or uncached — it is a translation fault, which is why the
/// allocator treats it as a bound and not as a preference.
pub const NORMAL_MAP_END: usize = NORMAL.end();

/// How many level-1 blocks `init` writes at all: the Normal window, extended to reach
/// every MMIO window this board's map declares (the Pi 4's peripherals sit at
/// `0xFE00_0000`, three blocks above its DRAM). Everything below the top that is not
/// DRAM is Device; everything above stays an invalid descriptor.
const fn mapped_blocks() -> usize {
    let m = crate::board::ACTIVE;
    let mmio = [
        m.uart as u64,
        m.gic_dist as u64,
        m.gic_cpu as u64,
        m.rtc as u64,
        m.gpio as u64,
        m.fwcfg as u64,
        m.virtio,
    ];
    // Block 0 is always mapped: every board we know puts something in the low
    // gibibyte, and a map with neither DRAM nor MMIO there is not a board.
    let mut n = if NORMAL.first + NORMAL.blocks > 1 { NORMAL.first + NORMAL.blocks } else { 1 };
    let mut i = 0;
    while i < mmio.len() {
        // 0 means "this board has no such device" (see `board::Map`), not address 0.
        if mmio[i] != 0 {
            let top = (mmio[i] / ONE_GIB) as usize + 1;
            if top > n {
                n = top;
            }
        }
        i += 1;
    }
    if n > ENTRIES {
        ENTRIES
    } else {
        n
    }
}

/// Level-1 blocks `init` writes. Public so `pmap` can state where mapping stops.
pub const MAPPED_BLOCKS: usize = mapped_blocks();

// The Pi's fine-grained path below splits the FIRST block with a level-2 table, so it
// is only correct while the Pi's declared DRAM is that one block. If a future map says
// otherwise, this build must not silently map the rest of it as Device.
#[cfg(feature = "board-raspi")]
const _: () = assert!(
    NORMAL.first == 0 && NORMAL.blocks == 1,
    "board-raspi declares DRAM outside level-1 block 0; the L2 split covers only that block"
);

/// Build the identity map and turn the MMU on.
/// On `board-m1`, [`m1_mmu_boot`] already programmed the 48-bit page tables and enabled the MMU
/// inside `_start` before branching to virtual `kernel_main`, so `init()` is a safe no-op.
#[cfg(feature = "board-m1")]
pub fn init() {}

#[cfg(feature = "board-m1")]
global_asm!(
    r#"
.global m1_collect_addrs
m1_collect_addrs:
    // Collect runtime physical addresses via PC-relative adrp/add (valid before MMU)
    // and canonical link VAs via literal pool (=sym).
    adrp x9,  m1_tbl_l0
    add  x9,  x9,  :lo12:m1_tbl_l0
    str  x9,  [x0, #0]
    adrp x9,  m1_tbl_l1
    add  x9,  x9,  :lo12:m1_tbl_l1
    str  x9,  [x0, #8]
    adrp x9,  m1_tbl_l1_mid
    add  x9,  x9,  :lo12:m1_tbl_l1_mid
    str  x9,  [x0, #16]
    adrp x9,  m1_tbl_l1_high
    add  x9,  x9,  :lo12:m1_tbl_l1_high
    str  x9,  [x0, #24]
    adrp x9,  m1_tbl_l2k
    add  x9,  x9,  :lo12:m1_tbl_l2k
    str  x9,  [x0, #32]
    adrp x9,  m1_tbl_l3s
    add  x9,  x9,  :lo12:m1_tbl_l3s
    str  x9,  [x0, #40]
    adrp x9,  __stack_area
    add  x9,  x9,  :lo12:__stack_area
    str  x9,  [x0, #48]
    adrp x9,  __kernel_end
    add  x9,  x9,  :lo12:__kernel_end
    str  x9,  [x0, #56]
    adrp x9,  m1_boot_load_pa
    add  x9,  x9,  :lo12:m1_boot_load_pa
    str  x9,  [x0, #64]
    ldr  x9,  =__stack_area
    str  x9,  [x0, #72]
    ldr  x9,  =__boot_guard_lo
    str  x9,  [x0, #80]
    ldr  x9,  =__boot_guard_hi
    str  x9,  [x0, #88]
    ldr  x9,  =__sec_guard_lo
    str  x9,  [x0, #96]
    ldr  x9,  =__sec_guard_hi
    str  x9,  [x0, #104]
    ldr  x9,  =__kernel_end
    str  x9,  [x0, #112]
    adrp x9,  m1_tbl_l1_hi2
    add  x9,  x9,  :lo12:m1_tbl_l1_hi2
    str  x9,  [x0, #120]
    adrp x9,  m1_tbl_l1_dyn
    add  x9,  x9,  :lo12:m1_tbl_l1_dyn
    str  x9,  [x0, #128]
    adrp x9,  m1_dtb_stage
    add  x9,  x9,  :lo12:m1_dtb_stage
    str  x9,  [x0, #136]
    ldr  x9,  =m1_dtb_stage
    str  x9,  [x0, #144]
    ldr  x9,  =__stack_top
    str  x9,  [x0, #152]
    ldr  x9,  =kernel_main
    str  x9,  [x0, #160]
    adrp x9,  m1_tramp_stub
    add  x9,  x9,  :lo12:m1_tramp_stub
    str  x9,  [x0, #168]
    adrp x9,  m1_dyn_slot0
    add  x9,  x9,  :lo12:m1_dyn_slot0
    str  x9,  [x0, #176]
    adrp x9,  m1_tbl_l1_dyn1
    add  x9,  x9,  :lo12:m1_tbl_l1_dyn1
    str  x9,  [x0, #184]
    adrp x9,  m1_dyn_slot1
    add  x9,  x9,  :lo12:m1_dyn_slot1
    str  x9,  [x0, #192]
    ret

.balign 4
.global m1_tramp_stub
m1_tramp_stub:
    msr  sctlr_el1, x0
    isb
    mov  sp, x1
    mov  x0, x2
    br   x3
"#
);

#[cfg(feature = "board-m1")]
extern "C" {
    fn m1_collect_addrs(out: *mut u64);
    static __kernel_end: u8;
}

/// Early MMU bootstrap called from `_start` on `board-m1` before jumping to virtual `kernel_main`.
/// Stages `dtb_pa` (up to 64 KiB) into `M1_DTB_STAGE`, maps virtual `0x4020_0000..` to `load_pa`,
/// preserves F7 unmapped stack guards, covers QEMU 0..8 GiB + M1 AIC/S5L + 1 TiB+64 GiB DRAM
/// (+ dynamic >2 TiB slots), handles overlapping `load_pa` via a 5-insn physical stub at
/// `0x4000_1000`, and returns the virtual DTB pointer to pass to `kernel_main`.
#[cfg(feature = "board-m1")]
#[no_mangle]
pub extern "C" fn m1_mmu_boot(load_pa: u64, dtb_pa: u64) -> u64 {
    // SAFETY: runs single-threaded on CPU 0 before MMU is enabled; `a` lives on physical SP.
    unsafe {
        let mut a = [0u64; 25];
        m1_collect_addrs(a.as_mut_ptr());
        let (pa_l0, pa_l1, pa_l1_mid, pa_l1_high, pa_l2k, pa_l3s) =
            (a[0], a[1], a[2], a[3], a[4], a[5]);
        let (pa_stack_area, pa_boot_load_ptr) = (a[6], a[8]);
        let (va_stack_area, va_boot_lo, va_boot_hi, va_sec_lo, va_sec_hi, va_kend) =
            (a[9], a[10], a[11], a[12], a[13], a[14]);
        let (pa_l1_hi2, pa_l1_dyn, pa_dtb_stage, va_dtb_stage) = (a[15], a[16], a[17], a[18]);
        let (va_stack_top, va_kernel_main, pa_tramp_stub, pa_dyn_slot0) = (a[19], a[20], a[21], a[22]);
        let (pa_l1_dyn1, pa_dyn_slot1) = (a[23], a[24]);

        // Stage DTB while MMU is OFF using aligned/byte-safe loads so real M1 hardware
        // (Device-nGnRnE while SCTLR_EL1.M=0) never faults and large/overlapping DTBs survive.
        let mut va_dtb = dtb_pa;
        if dtb_pa != 0 {
            let mut hdr = [0u8; 40];
            for (i, slot) in hdr.iter_mut().enumerate() {
                *slot = core::ptr::read_volatile((dtb_pa as usize + i) as *const u8);
            }
            let magic = u32::from_be_bytes([hdr[0], hdr[1], hdr[2], hdr[3]]);
            let totalsize = u32::from_be_bytes([hdr[4], hdr[5], hdr[6], hdr[7]]) as usize;
            if magic == 0xD00D_FEED && (40..=65536).contains(&totalsize) {
                for i in 0..totalsize {
                    let b = core::ptr::read_volatile((dtb_pa as usize + i) as *const u8);
                    core::ptr::write_volatile((pa_dtb_stage as usize + i) as *mut u8, b);
                }
                va_dtb = va_dtb_stage;
            }
        }

        core::ptr::write_volatile(pa_boot_load_ptr as *mut u64, load_pa);
        core::ptr::write_volatile(pa_dyn_slot0 as *mut usize, 0);
        core::ptr::write_volatile(pa_dyn_slot1 as *mut usize, 0);

        let l0 = &mut *(pa_l0 as *mut Table);
        let l1 = &mut *(pa_l1 as *mut Table);
        let l1_mid = &mut *(pa_l1_mid as *mut Table);
        let l1_high = &mut *(pa_l1_high as *mut Table);
        let l1_hi2 = &mut *(pa_l1_hi2 as *mut Table);
        let l1_dyn = &mut *(pa_l1_dyn as *mut Table);
        let l1_dyn1 = &mut *(pa_l1_dyn1 as *mut Table);
        let l2k = &mut *(pa_l2k as *mut Table);
        let l3s = &mut *(pa_l3s as *mut Table);

        for i in 0..512 {
            l0.entries[i] = 0;
            l1.entries[i] = 0;
            l1_mid.entries[i] = 0;
            l1_high.entries[i] = 0;
            l1_hi2.entries[i] = 0;
            l1_dyn.entries[i] = 0;
            l1_dyn1.entries[i] = 0;
            l2k.entries[i] = 0;
            l3s.entries[i] = 0;
        }

        let normal = DESC_AF | DESC_SH_INNER | ATTR_IDX_NORMAL | DESC_VALID;
        let device = DESC_AF | ATTR_IDX_DEVICE | DESC_VALID;

        l0.entries[0] = pa_l1 | TABLE_DESC;
        l0.entries[1] = pa_l1_mid | TABLE_DESC;
        l0.entries[2] = pa_l1_high | TABLE_DESC;
        l0.entries[3] = pa_l1_hi2 | TABLE_DESC;

        // L1[0]: QEMU PL011/GIC/VirtIO/RTC; L1[8]: Apple AIC/AIC2; L1[14]: Apple S5L UART.
        // L1[2..8]: Normal cacheable DRAM for QEMU -m 2G..8G configurations.
        l1.entries[0] = device;
        for i in 2..8 {
            l1.entries[i] = ((i as u64) * ONE_GIB) | normal;
        }
        l1.entries[8] = (8 * ONE_GIB) | device;
        l1.entries[14] = (14 * ONE_GIB) | device;

        // L2K splits L1[1] (VA 0x4000_0000..0x7FFF_FFFF) into 2 MiB identity Normal blocks.
        for i in 0..512 {
            l2k.entries[i] = (ONE_GIB + (i as u64) * TWO_MIB) | normal;
        }

        // Overwrite kernel virtual span [0x4020_0000, align_up(va_kend, 2MiB)) to point at load_pa.
        let va_base = 0x4020_0000u64;
        let k_bytes = va_kend.saturating_sub(va_base);
        let k_blocks = (((k_bytes + TWO_MIB - 1) / TWO_MIB) as usize).max(1);
        let phys_aligned = load_pa & !(TWO_MIB - 1);
        for k in 0..k_blocks {
            if 1 + k < 512 {
                l2k.entries[1 + k] = (phys_aligned + (k as u64) * TWO_MIB) | normal;
            }
        }

        // F7 stack guards: split L2K slot covering virtual `__stack_area`.
        let stack_idx = ((va_stack_area - ONE_GIB) / TWO_MIB) as usize;
        for p in 0..512 {
            let va_p = va_stack_area + (p as u64) * FOUR_KIB;
            let pa_p = pa_stack_area + (p as u64) * FOUR_KIB;
            let is_guard =
                (va_p >= va_boot_lo && va_p < va_boot_hi) || (va_p >= va_sec_lo && va_p < va_sec_hi);
            l3s.entries[p] = if is_guard { 0 } else { pa_p | normal | PAGE_DESC };
        }
        l2k.entries[stack_idx] = pa_l3s | TABLE_DESC;
        l1.entries[1] = pa_l2k | TABLE_DESC;

        // Apple Silicon RAM window: 64 GiB starting at 1 TiB (`0x100_0000_0000`) covers M1/Pro/Max/Ultra.
        for i in 0..64 {
            l1_high.entries[i] = (0x100_0000_0000u64 + (i as u64) * ONE_GIB) | normal;
        }
        let uncopied_dtb = if va_dtb == dtb_pa { dtb_pa } else { 0 };
        for pa in [load_pa, uncopied_dtb] {
            if pa != 0 {
                let slot0 = ((pa >> 39) & 511) as usize;
                let slot1 = ((pa >> 30) & 511) as usize;
                let gib_pa = (pa & !(ONE_GIB - 1)) | normal;
                if slot0 == 0 && slot1 > 1 && slot1 != 8 && slot1 != 14 {
                    l1.entries[slot1] = gib_pa;
                } else if slot0 == 1 {
                    l1_mid.entries[slot1] = gib_pa;
                } else if slot0 == 2 {
                    l1_high.entries[slot1] = gib_pa;
                } else if slot0 == 3 {
                    l1_hi2.entries[slot1] = gib_pa;
                } else if slot0 >= 4 {
                    let cur0 = core::ptr::read_volatile(pa_dyn_slot0 as *const usize);
                    let cur1 = core::ptr::read_volatile(pa_dyn_slot1 as *const usize);
                    if cur0 == 0 || cur0 == slot0 {
                        l0.entries[slot0] = pa_l1_dyn | TABLE_DESC;
                        core::ptr::write_volatile(pa_dyn_slot0 as *mut usize, slot0);
                        l1_dyn.entries[slot1] = gib_pa;
                    } else if cur1 == 0 || cur1 == slot0 {
                        l0.entries[slot0] = pa_l1_dyn1 | TABLE_DESC;
                        core::ptr::write_volatile(pa_dyn_slot1 as *mut usize, slot0);
                        l1_dyn1.entries[slot1] = gib_pa;
                    }
                }
            }
        }

        asm!(
            "msr mair_el1, {mair}",
            "msr tcr_el1,  {tcr}",
            "msr ttbr0_el1,{ttbr0}",
            "isb",
            "tlbi vmalle1",
            "dsb sy",
            "isb",
            mair = in(reg) MAIR_VALUE,
            tcr = in(reg) TCR_VALUE,
            ttbr0 = in(reg) pa_l0,
            options(nostack),
        );

        let mut sctlr: u64;
        asm!("mrs {}, sctlr_el1", out(reg) sctlr, options(nomem, nostack));
        sctlr |= (1 << 0) | (1 << 2) | (1 << 12);

        let k_span = (k_blocks as u64) * TWO_MIB;
        let va_span_end = va_base.saturating_add(k_span);
        let load_end = load_pa.saturating_add(k_span);
        let overlaps = load_pa != va_base && load_pa < va_span_end && load_end > va_base;

        if overlaps {
            let candidate_low = 0x4000_1000u64;
            let in_load = candidate_low >= load_pa && candidate_low < load_end;
            let in_va = candidate_low >= va_base && candidate_low < va_span_end;
            let stub_pa = if !in_load && !in_va {
                candidate_low
            } else {
                (va_span_end.max(load_end) + 0xFFF) & !0xFFF
            };
            for w in 0..5usize {
                let insn = core::ptr::read_volatile((pa_tramp_stub as *const u32).add(w));
                core::ptr::write_volatile((stub_pa as *mut u32).add(w), insn);
            }
            for off in [0u64, 16u64] {
                let p = stub_pa + off;
                asm!(
                    "dc cvau, {p}",
                    "dsb ish",
                    "ic ivau, {p}",
                    "dsb ish",
                    "isb",
                    p = in(reg) p,
                    options(nostack),
                );
            }
            asm!(
                "br {stub}",
                stub = in(reg) stub_pa,
                in("x0") sctlr,
                in("x1") va_stack_top,
                in("x2") va_dtb,
                in("x3") va_kernel_main,
                options(noreturn),
            );
        }

        cpu::dsb();
        asm!("msr sctlr_el1, {}", in(reg) sctlr, options(nostack));
        cpu::isb();
        va_dtb
    }
}

#[cfg(feature = "board-m1")]
unsafe fn map_gib_if_absent(gib: u64, attr: u64) -> bool {
    let slot0 = ((gib / 512) & 511) as usize;
    let slot1 = (gib % 512) as usize;
    if slot0 == 0 && slot1 == 1 {
        // L1[1] is split by L2K (0x4000_0000..0x7FFF_FFFF) with F7 stack guards; keep intact.
        return false;
    }
    let desc = (gib * ONE_GIB) | attr;
    let tbl: Option<&mut Table> = match slot0 {
        0 => Some(&mut *core::ptr::addr_of_mut!(L1)),
        1 => Some(&mut *core::ptr::addr_of_mut!(L1_MID)),
        2 => Some(&mut *core::ptr::addr_of_mut!(L1_HIGH)),
        3 => Some(&mut *core::ptr::addr_of_mut!(L1_HI2)),
        _ => {
            if M1_DYN_SLOT0 == 0 {
                M1_DYN_SLOT0 = slot0;
                let pa_dyn = kernel_virt_to_phys(core::ptr::addr_of!(L1_DYN) as u64);
                (*core::ptr::addr_of_mut!(L0)).entries[slot0] = pa_dyn | TABLE_DESC;
            }
            if M1_DYN_SLOT0 == slot0 {
                Some(&mut *core::ptr::addr_of_mut!(L1_DYN))
            } else {
                if M1_DYN_SLOT1 == 0 {
                    M1_DYN_SLOT1 = slot0;
                    let pa_dyn1 = kernel_virt_to_phys(core::ptr::addr_of!(L1_DYN1) as u64);
                    (*core::ptr::addr_of_mut!(L0)).entries[slot0] = pa_dyn1 | TABLE_DESC;
                }
                if M1_DYN_SLOT1 == slot0 {
                    Some(&mut *core::ptr::addr_of_mut!(L1_DYN1))
                } else {
                    None
                }
            }
        }
    };
    if let Some(t) = tbl {
        if (t.entries[slot1] & 1) == 0 {
            t.entries[slot1] = desc;
            return true;
        }
    }
    false
}

/// Ensure physical display framebuffer `[base, base + size)` is mapped for EL1 access (`board-m1`).
#[cfg(feature = "board-m1")]
pub fn ensure_fb_mapped(base: u64, size: u64) {
    if base == 0 || size == 0 {
        return;
    }
    let start_gib = base / ONE_GIB;
    let end_gib = base.saturating_add(size - 1) / ONE_GIB;
    let mut changed = false;
    // SAFETY: runs single-threaded at boot after L0..L1_DYN are initialized.
    unsafe {
        for gib in start_gib..=end_gib {
            if map_gib_if_absent(gib, DESC_AF | ATTR_IDX_DEVICE | DESC_VALID) {
                changed = true;
            }
        }
        if changed {
            asm!("dsb ishst", "tlbi vmalle1", "dsb sy", "isb", options(nostack));
        }
    }
}

/// Ensure runtime FDT-discovered UART and interrupt-controller 1 GiB regions are mapped EL1 Device (`board-m1`).
#[cfg(feature = "board-m1")]
pub fn init_m1_peripherals(uart_pa: u64, intc_pa: u64) {
    let mut changed = false;
    // SAFETY: runs single-threaded during `kernel_main` boot init.
    unsafe {
        for pa in [uart_pa, intc_pa] {
            if pa != 0 && map_gib_if_absent(pa / ONE_GIB, DESC_AF | ATTR_IDX_DEVICE | DESC_VALID) {
                changed = true;
            }
        }
        if changed {
            asm!("dsb ishst", "tlbi vmalle1", "dsb sy", "isb", options(nostack));
        }
    }
}

/// Copy all valid EL1 kernel mappings (`L1[0..512]` excluding `L1[1]` kernel-L2K, `L1[2]` user-L2,
/// and `L1[256]` `MAP_SLOT`, plus `L0[1..512]`) into a user process translation hierarchy (`board-m1`).
#[cfg(feature = "board-m1")]
pub unsafe fn copy_kernel_el1_mappings(l0: *mut u64, l1: *mut u64) {
    let kl1 = &*addr_of!(L1);
    for i in 0..512 {
        if i == 1 || i == 2 || i == 256 {
            continue;
        }
        let e = kl1.entries[i];
        if (e & 1) != 0 {
            core::ptr::write_volatile(l1.add(i), e);
        }
    }
    let kl0 = &*addr_of!(L0);
    for s in 1..512 {
        let e = kl0.entries[s];
        if (e & 1) != 0 {
            core::ptr::write_volatile(l0.add(s), e);
        }
    }
}

/// Actual physical end address of the kernel image (accounting for M1 relocation and overlap).
pub fn phys_kernel_end() -> usize {
    #[cfg(feature = "board-m1")]
    unsafe {
        let va_base = 0x4020_0000u64;
        let va_end = addr_of!(__kernel_end) as u64;
        let k_bytes = va_end.saturating_sub(va_base);
        let k_blocks = (((k_bytes + TWO_MIB - 1) / TWO_MIB) as u64).max(1);
        let k_span = k_blocks * TWO_MIB;
        let va_span_end = va_base.saturating_add(k_span);
        let load_pa = M1_BOOT_LOAD_PA;
        let load_end = load_pa.saturating_add(k_bytes);
        if load_pa != va_base && load_pa < va_span_end && load_pa.saturating_add(k_span) > va_base {
            return load_end.max(va_span_end) as usize;
        }
        load_end as usize
    }
    #[cfg(not(feature = "board-m1"))]
    {
        extern "C" {
            static __kernel_end: u8;
        }
        addr_of!(__kernel_end) as usize
    }
}

/// Map a physical page-table address back to the relocated kernel VA when it lies inside the
/// loaded kernel image `[M1_BOOT_LOAD_PA, load_end)`. Dynamically allocated frames pass through unchanged.
#[inline]
pub fn phys_to_kernel_va(pa: u64) -> u64 {
    #[cfg(feature = "board-m1")]
    unsafe {
        let va_base = 0x4020_0000u64;
        let va_end = addr_of!(__kernel_end) as u64;
        let k_bytes = va_end.saturating_sub(va_base);
        let load_pa = M1_BOOT_LOAD_PA;
        let load_end = load_pa.saturating_add(k_bytes);
        if pa >= load_pa && pa < load_end {
            return (pa - load_pa).saturating_add(va_base);
        }
    }
    pa
}

#[cfg(feature = "board-m1")]
pub fn kernel_l0_entry(i: usize) -> u64 {
    // SAFETY: L0 is written once in `m1_mmu_boot`.
    unsafe { (*addr_of!(L0)).entries[i] }
}

/// Build the identity map and turn the MMU on.
#[cfg(not(feature = "board-m1"))]
pub fn init() {
    // SAFETY: single-threaded, runs once at boot before any other core/IRQ.
    unsafe {
        let l1 = &mut *core::ptr::addr_of_mut!(L1);

        // --- QEMU virt (default): 1 GiB blocks, Normal across the board's declared
        //     DRAM and Device over everything else it declares (2.733). On virt that
        //     is the same two entries as before — block 0 Device (GIC, PL011, virtio),
        //     block 1 Normal (DRAM at 0x4000_0000) — because the board map says so and
        //     no longer because the block index is written here. ---
        #[cfg(not(feature = "board-raspi"))]
        {
            for i in 0..MAPPED_BLOCKS {
                let pa = (i as u64) * ONE_GIB;
                l1.entries[i] = if NORMAL.contains(i) {
                    pa | DESC_AF | DESC_SH_INNER | ATTR_IDX_NORMAL | DESC_VALID
                } else {
                    pa | DESC_AF | ATTR_IDX_DEVICE | DESC_VALID
                };
            }

            // F7: punch the two stack guards out of the Normal window. The stack area is 2 MiB aligned and
            // fits one 2 MiB region (linker ASSERT), so one L2 + one L3 table cover it.
            let area = addr_of!(__stack_area) as u64;
            let blk = (area / ONE_GIB) as usize;
            if NORMAL.contains(blk) && blk < MAPPED_BLOCKS {
                // Every new entry keeps EXACTLY the attributes the 1 GiB block gave (architect condition 1):
                // they are taken from that block's own descriptor, not restated here. Only the output address
                // and the descriptor type change.
                const ADDR_MASK: u64 = 0x0000_FFFF_FFFF_F000;
                let normal = l1.entries[blk] & !ADDR_MASK & !0b11;
                let l2 = &mut *core::ptr::addr_of_mut!(L2K);
                let l3 = &mut *core::ptr::addr_of_mut!(L3S);
                let gib = (blk as u64) * ONE_GIB;
                for i in 0..512 {
                    l2.entries[i] = (gib + (i as u64) * TWO_MIB) | normal | DESC_VALID; // 2 MiB block
                }
                for p in 0..512 {
                    let pa = area + (p as u64) * FOUR_KIB;
                    l3.entries[p] = if guard_of(pa as usize).is_some() {
                        0 // invalid: any access faults
                    } else {
                        pa | normal | PAGE_DESC
                    };
                }
                l2.entries[((area - gib) / TWO_MIB) as usize] = (addr_of!(L3S) as u64) | TABLE_DESC;
                l1.entries[blk] = (addr_of!(L2K) as u64) | TABLE_DESC;
            }
        }

        // --- Raspberry Pi (BCM2837): first GiB is RAM (Normal) except the
        //     peripheral window at 0x3F00_0000..0x3FFF_FFFF (Device). This is the one
        //     board whose DRAM block needs 2 MiB granularity, so it keeps its own path
        //     rather than the block loop above; the const assert on `NORMAL` holds it
        //     to the single block that path actually covers. ---
        #[cfg(feature = "board-raspi")]
        {
            const TWO_MIB: u64 = 0x20_0000;
            const PERIPH_BLOCK: usize = (0x3F00_0000 / 0x20_0000) as usize; // = 504
            let l2 = &mut *core::ptr::addr_of_mut!(L2);
            for i in 0..512 {
                let pa = (i as u64) * TWO_MIB;
                l2.entries[i] = if i >= PERIPH_BLOCK {
                    pa | DESC_AF | ATTR_IDX_DEVICE | DESC_VALID // peripherals
                } else {
                    pa | DESC_AF | DESC_SH_INNER | ATTR_IDX_NORMAL | DESC_VALID // RAM
                };
            }
            // L1[0] points at the L2 table (fine-grained RAM/peripheral split).
            l1.entries[0] = (core::ptr::addr_of!(L2) as u64) | TABLE_DESC;
            // L1[1]: the BCM2836/2837 LOCAL peripherals (per-core timer + local
            // interrupt controller) live at 0x4000_0000. Map [1 GiB, 2 GiB) as a
            // Device block so the local timer-IRQ registers are reachable.
            l1.entries[1] = (1 * ONE_GIB) | DESC_AF | ATTR_IDX_DEVICE | DESC_VALID;
        }

        let ttbr0 = addr_of!(L1) as u64;
        let tcr: u64 = TCR_VALUE;

        asm!(
            "msr mair_el1, {mair}",
            "msr tcr_el1,  {tcr}",
            "msr ttbr0_el1,{ttbr0}",
            "isb",
            // Invalidate all EL1 TLB entries before switching on translation.
            "tlbi vmalle1",
            "dsb sy",
            "isb",
            mair = in(reg) MAIR_VALUE,
            tcr = in(reg) tcr,
            ttbr0 = in(reg) ttbr0,
            options(nostack),
        );

        // Enable MMU (M) + data cache (C) + instruction cache (I) in SCTLR_EL1.
        let mut sctlr: u64;
        asm!("mrs {}, sctlr_el1", out(reg) sctlr, options(nomem, nostack));
        sctlr |= 1 << 0; // M — MMU enable
        sctlr |= 1 << 2; // C — data cache
        sctlr |= 1 << 12; // I — instruction cache
        cpu::dsb();
        asm!("msr sctlr_el1, {}", in(reg) sctlr, options(nostack));
        cpu::isb();
    }
}

/// Enable the MMU on a **secondary** core using the identity map the primary
/// already built (same TTBR0 = the shared L1 table). This does NOT rebuild the
/// table — it only programs this core's MAIR/TCR/TTBR0 to match the primary and
/// turns translation on, so the core stays running (the identity map means
/// VA==PA, so its PC, SP, and stack remain valid across the switch). It must run
/// before the core touches shared memory with exclusives (spinlocks) or
/// cacheable atomics, which are only well-defined with the MMU on. QEMU virt
/// only; the Pi build never brings up a secondary.
#[cfg(all(not(feature = "board-raspi"), not(feature = "board-m1")))]
pub fn enable_mmu_secondary() {
    // SAFETY: the primary finished building L1 (with a dsb) before powering this
    // core on; page-table walks are inner-shareable cacheable, so the table is
    // coherent across cores. We program the identical translation config.
    unsafe {
        let ttbr0 = addr_of!(L1) as u64;
        asm!(
            "msr mair_el1, {mair}",
            "msr tcr_el1,  {tcr}",
            "msr ttbr0_el1,{ttbr0}",
            "isb",
            "tlbi vmalle1",
            "dsb sy",
            "isb",
            mair = in(reg) MAIR_VALUE,
            tcr = in(reg) TCR_VALUE,
            ttbr0 = in(reg) ttbr0,
            options(nostack),
        );
        let mut sctlr: u64;
        asm!("mrs {}, sctlr_el1", out(reg) sctlr, options(nomem, nostack));
        sctlr |= 1 << 0; // M — MMU enable
        sctlr |= 1 << 2; // C — data cache
        sctlr |= 1 << 12; // I — instruction cache
        cpu::dsb();
        asm!("msr sctlr_el1, {}", in(reg) sctlr, options(nostack));
        cpu::isb();
    }
}

// --- Primitives reused when building per-process (userspace) address spaces ---

/// Descriptor low bits selecting a level-1/2 **block** (`0b01`).
pub const BLOCK_DESC: u64 = DESC_VALID;
/// Descriptor low bits selecting a **table** pointer (`0b11`).
pub const TABLE_DESC: u64 = 0b11;
/// Access Flag bit.
pub const AF: u64 = DESC_AF;
/// Inner-shareable bits.
pub const SH_INNER: u64 = DESC_SH_INNER;
/// MAIR index for Normal cacheable memory.
pub const ATTR_NORMAL: u64 = ATTR_IDX_NORMAL;

/// Translate a static kernel symbol virtual address (`0x4020_0000..__kernel_end`) into its physical address.
#[inline]
pub fn kernel_virt_to_phys(va: u64) -> u64 {
    #[cfg(feature = "board-m1")]
    unsafe {
        let va_end = addr_of!(__kernel_end) as u64;
        if va >= 0x4020_0000 && va < va_end {
            return (va - 0x4020_0000).saturating_add(M1_BOOT_LOAD_PA);
        }
    }
    va
}

/// Physical base of the kernel's own translation table (L0 on 48-bit `board-m1`, L1 on 39-bit boards).
pub fn kernel_ttbr0() -> u64 {
    #[cfg(feature = "board-m1")]
    {
        kernel_virt_to_phys(addr_of!(L0) as u64)
    }
    #[cfg(not(feature = "board-m1"))]
    {
        addr_of!(L1) as u64
    }
}

/// EL1-only Device block descriptor for physical address `pa`.
pub fn device_block(pa: u64) -> u64 {
    pa | DESC_AF | ATTR_IDX_DEVICE | DESC_VALID
}

/// EL1-only Normal-memory block descriptor for physical address `pa`.
pub fn normal_block_el1(pa: u64) -> u64 {
    pa | DESC_AF | DESC_SH_INNER | ATTR_IDX_NORMAL | DESC_VALID
}

// --- What the map is, and why (`pmap`, `pmap test`) ------------------------

/// The identity map as built for this board — printed by `pmap`, so the ceiling the
/// allocator reports has a visible cause rather than being a number from another file.
pub fn describe() {
    let m = crate::board::ACTIVE;
    crate::kprintln!(
        "  identity map   Normal {:#010x}..{:#010x} ({} x 1GiB block{}, from board DRAM {} MiB @ {:#010x})",
        NORMAL.start(),
        NORMAL_MAP_END,
        NORMAL.blocks,
        if NORMAL.blocks == 1 { "" } else { "s" },
        m.ram_size / (1024 * 1024),
        m.ram_base
    );
    crate::kprintln!(
        "                 Device elsewhere below {:#010x}; above that: unmapped (faults)",
        MAPPED_BLOCKS * (ONE_GIB as usize)
    );
    #[cfg(not(feature = "board-raspi"))]
    for (name, lo, hi) in guards() {
        crate::kprintln!(
            "  stack guard    {} {:#010x}..{:#010x} ({} KiB, unmapped 4 KiB pages)",
            name,
            lo,
            hi,
            (hi - lo) / 1024
        );
    }
}

fn case_ok(pass: &mut u32, total: &mut u32, ok: bool, what: &str) {
    *total += 1;
    if ok {
        *pass += 1;
        crate::kprintln!("  [ok]   {}", what);
    } else {
        crate::kprintln!("  [FAIL] {}", what);
    }
}

/// Put every board in `board::KNOWN` through [`window`] (`pmap test`).
///
/// The point of 2.733 is a claim about boards this machine is not: that the Normal
/// window follows each map's declared DRAM, and therefore that 2.732's clamp — the
/// bitmap held to `NORMAL_MAP_END` — no longer binds on any of them. [`window`] is
/// pure, so that claim is checkable here instead of on four machines.
pub fn selftest() {
    const GIB: u64 = ONE_GIB;
    let (mut pass, mut total) = (0u32, 0u32);
    crate::kprintln!("identity map: Normal-window self-test over every known board");

    // The claim itself, board by board: the window covers the DRAM the map declares,
    // so `min(declared, window)` — the bitmap's size since 2.732 — is `declared`.
    for (name, _, m) in crate::board::KNOWN.iter() {
        #[cfg(not(feature = "board-m1"))]
        if m.ram_base >= (ENTRIES as u64) * GIB {
            crate::kprintln!(
                "  [skip] board {}: 48-bit DRAM @ {:#x} outside 39-bit table",
                name, m.ram_base
            );
            continue;
        }
        let w = window(m.ram_base, m.ram_size);
        let covered = (w.end() as u64).saturating_sub(m.ram_base) >= m.ram_size;
        let starts_at_ram = w.first == (m.ram_base / GIB) as usize;
        total += 1;
        if covered && starts_at_ram {
            pass += 1;
            crate::kprintln!(
                "  [ok]   board {}: {} MiB declared, window {:#x}..{:#x} ({} x 1GiB) — clamp slack",
                name, m.ram_size / (1024 * 1024), w.start(), w.end(), w.blocks
            );
        } else {
            crate::kprintln!(
                "  [FAIL] board {}: {} MiB declared, window {:#x}..{:#x} does not cover it",
                name, m.ram_size / (1024 * 1024), w.start(), w.end()
            );
        }
    }

    // The window is a run of blocks, not a byte range: it starts at a block boundary at
    // or below the DRAM base and ends at one at or above the top.
    let w = window(0x4000_0000, 256 * 1024 * 1024);
    case_ok(&mut pass, &mut total,
        w.first == 1 && w.blocks == 1 && w.end() == 0x8000_0000,
        "256 MiB at 1 GiB is one block: the whole gibibyte that holds it");

    // PINE64's case, the one 2.732's clamp was binding on.
    let w = window(0x4000_0000, 2 * GIB);
    case_ok(&mut pass, &mut total,
        w.first == 1 && w.blocks == 2 && w.end() == 0xC000_0000,
        "2 GiB at 1 GiB spans TWO blocks, so a declared gibibyte is not clamped away");

    // A range straddling a boundary needs both blocks — the off-by-one that would
    // unmap the last page of DRAM on a board whose memory is not gibibyte-aligned.
    let w = window(GIB - 4096, 8192);
    case_ok(&mut pass, &mut total, w.first == 0 && w.blocks == 2,
        "a range straddling a 1 GiB boundary gets both blocks, not just the first");

    let w = window(0, GIB);
    case_ok(&mut pass, &mut total, w.first == 0 && w.blocks == 1 && w.end() == GIB as usize,
        "exactly one gibibyte from zero is one block, not two");

    // A map with no DRAM to declare (`ram_size == 0`) maps no Normal memory at all,
    // rather than a block of whatever sits at address 0.
    let w = window(0x4000_0000, 0);
    case_ok(&mut pass, &mut total, w.blocks == 0 && w.end() <= 0x8000_0000,
        "a map declaring no DRAM gets no Normal blocks");

    // The table covers `ENTRIES` GiB blocks; a map claiming DRAM past the address space
    // must not write off the end of it.
    let w = window((ENTRIES as u64 - 1) * GIB, 8 * GIB);
    case_ok(&mut pass, &mut total, w.first + w.blocks <= ENTRIES,
        "a map claiming DRAM past the address space is clamped to the table");
    let w = window((ENTRIES as u64 + 88) * GIB, GIB);
    case_ok(&mut pass, &mut total, w.first + w.blocks <= ENTRIES && w.blocks == 0,
        "a DRAM base past the address space maps nothing at all");

    // And the live map is that same arithmetic, not a constant beside it.
    case_ok(&mut pass, &mut total,
        NORMAL_MAP_END == NORMAL.end()
            && NORMAL.end() == window(crate::board::ACTIVE.ram_base,
                                      crate::board::ACTIVE.ram_size).end(),
        "this board's ceiling IS window(board::ACTIVE), not a constant beside it");
    case_ok(&mut pass, &mut total,
        MAPPED_BLOCKS >= NORMAL.first + NORMAL.blocks
            && (crate::board::ACTIVE.uart as u64) / GIB < MAPPED_BLOCKS as u64,
        "mapping reaches past the Normal window far enough to include this board's UART");

    crate::kprintln!(
        "identity map: {}/{} window checks held (Normal ends at {:#010x}, {} block(s))",
        pass, total, NORMAL_MAP_END, NORMAL.blocks
    );
}
