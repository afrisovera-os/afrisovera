//! Minimal flattened device tree (FDT / DTB) parser.
//!
//! On real hardware — and on QEMU `virt` — the firmware hands the kernel a pointer
//! (in `x0` at entry) to a **device tree blob**: a big-endian, self-describing
//! description of the machine's memory and peripherals. Parsing it is how a kernel
//! discovers hardware instead of hard-coding it. This is a *minimal* reader: enough
//! to validate the blob, read the `model` string, pull RAM base/size from the
//! `/memory` node, and pick the UART / interrupt-controller / RTC nodes out of the
//! root's children — the first real step from a compile-time [`crate::board`] map
//! toward runtime hardware discovery. It does not build a general node/property API.
//!
//! For the UART the parser reports the *part* (`arm,pl011` vs `snps,dw-apb-uart` and
//! friends) alongside the base, because that is the fact a compile-time map is most
//! able to get silently wrong: a right address with a wrong driver is a dead console,
//! not a working one. `board check` (milestone 2.725) is the consumer — it diffs this
//! discovered view against the compiled-in map, peripheral by peripheral.
//!
//! The interrupt controller is read as **two** windows, not one: a GICv2 node's `reg`
//! lists the distributor and then the CPU interface, and a driver needs both. Reading
//! only the first (through milestone 2.726) is what kept `gic.rs` half on the
//! compile-time map; milestone 2.727 takes the second range too.
//!
//! FDT is spec'd by the Devicetree Specification; all header/struct words are
//! big-endian.

const FDT_MAGIC: u32 = 0xd00d_feed;
const FDT_BEGIN_NODE: u32 = 1;
const FDT_END_NODE: u32 = 2;
const FDT_PROP: u32 = 3;
const FDT_NOP: u32 = 4;
const FDT_END: u32 = 9;

/// Parsed facts from the device tree.
#[derive(Clone, Copy)]
pub struct Info {
    pub valid: bool,
    pub ram_base: u64,
    pub ram_size: u64,
    /// UART / GIC-distributor MMIO bases discovered from the tree (0 if not found).
    pub uart_base: u64,
    pub gic_base: u64,
    /// GICv2 **CPU-interface** base — the *second* `reg` range of the interrupt
    /// controller node (the first is the distributor), 0 if the node has only one.
    /// A GICv2 driver needs both windows, and they are two entries of one property:
    /// discovering the distributor alone would leave `gic.rs` half on the map.
    pub gic_cpu_base: u64,
    /// PL031-class RTC base discovered from the tree (0 if the tree has none).
    pub rtc_base: u64,
    /// Which UART *part* the tree says is at `uart_base`, in the same vocabulary as
    /// [`crate::board::Map::uart_kind`] ("PL011" / "8250dw"), or "" if no UART node
    /// was recognized. The base alone cannot catch a map that names the wrong part.
    pub uart_kind: &'static str,
    /// True when these facts came from the *bundled reference* DTB rather than a
    /// live pointer from firmware — used to keep the RAM size honest (a reference
    /// blob must never drive the real frame allocator).
    pub reference: bool,
}

// A real QEMU `virt` device tree (dumped with -M virt -m 384M), bundled so the
// parser can be exercised even though QEMU's ELF boot path passes x0=0 (no live
// DTB). On real hardware / a raw-image boot, firmware passes a live pointer.
static REFERENCE_DTB: &[u8] = include_bytes!("virt.dtb");

const MODEL_CAP: usize = 48;
static mut MODEL: [u8; MODEL_CAP] = [0; MODEL_CAP];
static mut MODEL_LEN: usize = 0;

/// The **root** node's `compatible` list — the machine naming itself, in the same
/// vocabulary `board.rs` uses (`linux,dummy-virt`, `brcm,bcm2711`, …). Kept apart
/// from the per-node `compatible` the peripheral walk reads at depth 2: that one
/// says *what a device is*, this one says *what machine we are on*.
const COMPAT_CAP: usize = 96;
static mut COMPAT: [u8; COMPAT_CAP] = [0; COMPAT_CAP];
static mut COMPAT_LEN: usize = 0;
static mut INFO: Info = Info {
    valid: false,
    ram_base: 0,
    ram_size: 0,
    uart_base: 0,
    gic_base: 0,
    gic_cpu_base: 0,
    rtc_base: 0,
    uart_kind: "",
    reference: false,
};
static mut FRAMEBUFFER: Option<crate::fdt_parse::FdtFramebuffer> = None;
static mut INTC_PART: crate::fdt_parse::IntcPart = crate::fdt_parse::IntcPart::None;
static mut UART_SHIFT: u8 = 0;

/// Parse the live DTB pointer `dtb` (from firmware in x0), caching the result.
pub fn parse(dtb: u64) {
    if dtb == 0 {
        return;
    }
    parse_ptr(dtb as usize, false);
}

/// Parse the bundled reference DTB — proves the parser works when firmware passed
/// no live pointer. Its RAM figure is a fixture and never drives the allocator.
pub fn parse_reference() {
    parse_ptr(REFERENCE_DTB.as_ptr() as usize, true);
}

/// Core walker over an FDT at absolute address `base` using clean-room `#![forbid(unsafe_code)]` [`crate::fdt_parse`].
fn parse_ptr(base: usize, reference: bool) {
    // SAFETY: caller ensures `base` points at a mapped FDT blob; bounds validated via header before slicing.
    unsafe {
        if base == 0 || !crate::paging::translates(base) {
            return;
        }
        let hdr = core::slice::from_raw_parts(base as *const u8, 40);
        let magic = u32::from_be_bytes([hdr[0], hdr[1], hdr[2], hdr[3]]);
        let totalsize = u32::from_be_bytes([hdr[4], hdr[5], hdr[6], hdr[7]]) as usize;
        if magic != crate::fdt_parse::FDT_MAGIC || !(40..=4 * 1024 * 1024).contains(&totalsize) {
            return;
        }
        let start_page = base & !0xFFF;
        let end_page = base.saturating_add(totalsize).saturating_add(0xFFF) & !0xFFF;
        let mut p = start_page;
        while p < end_page {
            if !crate::paging::translates(p) {
                return;
            }
            p += 0x1000;
        }
        let blob = core::slice::from_raw_parts(base as *const u8, totalsize);
        let parsed = crate::fdt_parse::parse_blob(blob);
        if !parsed.valid {
            return;
        }

        let mlen = parsed.model_len.min(MODEL_CAP);
        MODEL[..mlen].copy_from_slice(&parsed.model[..mlen]);
        MODEL_LEN = mlen;

        let clen = parsed.compat_len.min(COMPAT_CAP);
        COMPAT[..clen].copy_from_slice(&parsed.compat[..clen]);
        COMPAT_LEN = clen;

        FRAMEBUFFER = parsed.fb;
        INTC_PART = parsed.intc_part;
        UART_SHIFT = parsed.uart_shift;
        INFO = Info {
            valid: true,
            ram_base: parsed.ram_base,
            ram_size: parsed.ram_size,
            uart_base: parsed.uart_base,
            gic_base: parsed.intc_base,
            gic_cpu_base: parsed.intc_cpu_base,
            rtc_base: parsed.rtc_base,
            uart_kind: parsed.uart_part.as_str(),
            reference,
        };
    }
}

/// The parsed device-tree facts (valid=false if no/invalid DTB).
pub fn info() -> Info {
    // SAFETY: scalar read of Copy data set once at boot.
    unsafe { INFO }
}

/// The device tree `model` string, or "" if none.
pub fn model() -> &'static str {
    // SAFETY: MODEL/MODEL_LEN are written once at boot; read via raw pointer to
    // avoid forming a reference to a mutable static.
    unsafe {
        let s = core::slice::from_raw_parts(core::ptr::addr_of!(MODEL) as *const u8, MODEL_LEN);
        core::str::from_utf8(s).unwrap_or("")
    }
}

/// The **root** `compatible` list as one comma-separated string, or "" if the tree
/// states none. This is the machine's own name for itself — the only field in the
/// blob that says which board the *rest* of the tree describes, which is what
/// `board machine` (milestone 2.728) checks the compiled-in map against.
pub fn root_compat() -> &'static str {
    // SAFETY: COMPAT/COMPAT_LEN are written once at boot; read via raw pointer to
    // avoid forming a reference to a mutable static.
    unsafe {
        let s = core::slice::from_raw_parts(core::ptr::addr_of!(COMPAT) as *const u8, COMPAT_LEN);
        core::str::from_utf8(s).unwrap_or("")
    }
}

pub fn framebuffer() -> Option<crate::fdt_parse::FdtFramebuffer> {
    // SAFETY: scalar read of Copy Option written once during parse_ptr.
    unsafe { FRAMEBUFFER }
}

pub fn intc_part() -> crate::fdt_parse::IntcPart {
    // SAFETY: scalar read written once during parse_ptr.
    unsafe { INTC_PART }
}

pub fn uart_shift() -> u8 {
    // SAFETY: scalar read written once during parse_ptr.
    unsafe { UART_SHIFT }
}

// `ram_end_or()` lived here until 2.731: a raw "tree's RAM end, else this fallback"
// read, and the last route by which a consumer could size itself from the tree
// without passing the rules of `board::resolve_from` (fixture trees, foreign
// machines, impossible claims). Its one caller — the frame allocator — now reads
// `board::resolved().ram_end()`, so the function is gone rather than left standing
// as a shortcut around them. The raw figures are still here in [`info`] for anyone
// reporting what the *tree* said, which is a different question from what we trust.
