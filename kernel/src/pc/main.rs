//! Mansa on a PC: the x86-64 kernel (PC track, step 1; owner's decision, 3 Nov 2026).
//!
//! A UEFI application: the firmware of every modern PC (and QEMU's `q35` with OVMF)
//! loads `EFI/BOOT/BOOTX64.EFI` from a FAT partition (a USB stick on real hardware)
//! and jumps here. This is the PC counterpart of `main.rs`'s ARM boot path:
//!
//!   1. take the console (COM1) and the screen (UEFI GOP framebuffer);
//!   2. read the firmware's memory map, then EXIT boot services; from that line on
//!      the firmware is gone and the kernel owns the machine;
//!   3. install the kernel's own GDT and IDT, and prove the trap path with a breakpoint;
//!   4. bring up the local APIC and take timer interrupts;
//!   5. run SHARED kernel code: `heap.rs` (as the global allocator, plus its own
//!      self-test), `sha256.rs`, `sha512.rs`, `ed25519.rs`, `font.rs`, the very same
//!      files the ARM kernel builds, included by path, not copied.
//!
//! Not yet (later PC-track steps, docs/05): the kernel's own page tables, ring-3
//! processes + syscalls, capabilities + IPC, the scheduler, PCI virtio, real drivers.
//!
//! Build: cargo build -p mansa-kernel --bin mansa-pc --features pc --target x86_64-unknown-uefi
//! Test:  scripts/pc-boot-test.sh
#![no_std]
#![no_main]

#[cfg(not(target_arch = "x86_64"))]
compile_error!("mansa-pc is the x86-64 PC kernel: build it with --target x86_64-unknown-uefi");

extern crate alloc;

#[macro_use]
mod uart;
mod cpu;
mod mmu;
mod uaccess; // G2 part 3: the one door for ring-3 memory, and SMAP
mod proc;
mod foreign; // Daraja: foreign processes and their bridges (AFR-0001 7.7)
mod uefi;
mod user;
mod qemu;
mod shims;
mod smp;
mod stackinfo;
#[path = "../watchdog.rs"]
pub mod watchdog;
// C2 step 0: virt_of, phys_of and the one MMIO door; their callers come in steps 1a to 1h
#[allow(dead_code)]
mod mem;
#[allow(dead_code)]
mod mmio;
use shims::{frame, paging};

// Shared with the ARM kernel, unchanged.
#[allow(dead_code)]
#[path = "../heap.rs"]
mod heap;
#[allow(dead_code)]
#[path = "../sha256.rs"]
mod sha256;
#[allow(dead_code)]
#[path = "../drbg.rs"]
mod drbg;
#[path = "../drbg_apt.rs"]
mod drbg_apt;
#[allow(dead_code)]
#[path = "../drbg_kat.rs"]
mod drbg_kat;
#[allow(dead_code)]
#[path = "../sha512.rs"]
mod sha512;
#[allow(dead_code)]
#[path = "../ed25519.rs"]
mod ed25519;
#[allow(dead_code)]
#[path = "../font.rs"]
mod font;

// PC track step 2 (docs/05): the ARM kernel's interactive shell, AfriSh, and the
// arch-neutral modules behind it: the SAME source files, included by path.
#[allow(dead_code)]
#[path = "../shell.rs"]
mod shell;
#[allow(dead_code)]
#[path = "../asili.rs"]
mod asili;
#[allow(dead_code)]
#[path = "../config.rs"]
mod config;
#[allow(dead_code)]
#[path = "../daraja.rs"]
mod daraja;
#[allow(dead_code)]
#[path = "../fmtbuf.rs"]
mod fmtbuf;
#[allow(dead_code)]
#[path = "../framebuffer.rs"]
mod framebuffer;
#[allow(dead_code)]
#[path = "../integrity.rs"]
mod integrity;
#[allow(dead_code)]
#[path = "../mesh/mod.rs"]
mod mesh;
#[allow(dead_code)]
#[path = "../nia.rs"]
mod nia;
mod nia_exec;
#[path = "../keyseq.rs"]
mod keyseq;
#[path = "../appget.rs"]
mod appget;
#[path = "dnscheck.rs"] // DNS answers believed only from the name server, with our id, port and question (Dira M1b)
mod dnscheck;
#[path = "dira_proc.rs"] // the web browser: on the PC a ring-3 process (Dira M3 S4); kernel/src/dira is ARM-only
mod dira;
#[allow(dead_code)]
#[path = "../store.rs"]
mod store;
#[allow(dead_code)]
#[path = "../tonga.rs"]
mod tonga;
#[path = "../zvault.rs"]
mod zvault;

#[path = "../afriui/desk.rs"] // the Sovereign UI (docs/design/afriui.md); the phone builds it too
mod desk;
#[allow(dead_code)]
#[path = "../uart_ns16550.rs"]
mod uart_ns16550;
#[allow(dead_code)]
#[path = "../vfs.rs"]
mod vfs;
#[allow(dead_code)]
#[path = "../voice.rs"]
mod voice;
#[allow(dead_code)]
#[path = "../web.rs"]
mod web;

// PC stand-ins for the ARM kernel's hardware modules, under the names the shared code
// uses (crate::board, crate::virtio, ...): the PC's real device where one is cheap (TSC +
// PIT timer, CMOS clock, RDRAND, UEFI reset), an honest "absent" otherwise. See compat/.
#[path = "compat/board.rs"]
mod board;
#[path = "compat/cmos.rs"]
mod cmos;
#[path = "compat/fdt.rs"]
mod fdt;
#[path = "compat/fwcfg.rs"]
mod fwcfg;
#[path = "compat/gic.rs"]
mod gic;
#[path = "compat/gpio.rs"]
mod gpio;
#[path = "compat/process.rs"]
mod process;
#[path = "compat/psci.rs"]
mod psci;
#[path = "compat/rng.rs"]
mod rng;
#[path = "compat/sched.rs"]
mod sched;
#[path = "compat/shell_pc.rs"]
mod shell_pc;
#[path = "compat/timer.rs"]
mod timer;
// the ARM driver itself; its transport underneath is PCI (virtio.rs -> pc/virtio_pci.rs)
#[path = "../netparse.rs"] mod netparse; // received-frame readers on slices (gap G1)
#[path = "../virtio.rs"]
mod virtio_core;
// `crate::virtio` = virtio_core, its disk calls widened to the PC's SATA disks (disk.rs)
#[path = "disk.rs"]
mod virtio;
mod pci;
mod ahci;
mod ide;
mod nvme;
mod e1000;
mod rtl8169;
mod nic;
mod xhci;
mod ps2;
mod screen;
mod edid; // the panel's EDID and the desk's scale from it (docs/design/afriui.md section 29, slice 2)
mod canvas; // the desktop at the screen's own resolution (docs/design/afriui.md section 13)
mod conback;
mod helpview;
mod font_lower;
mod acpi;
mod tpm; // F3 step 3: the TPM's RNG as a counted source (TIS, and CRB for start method 7)
mod tpm_wire;
// G13: which CPU side channels this CPU is open to (pure; fuzz-host tests the parse)
mod cpu_sidech;
mod tpm_tis; // the TIS protocol, generic over the bus (host-tested: drbg-host/tests/tpm_tis.rs)
mod tpm_rules; // the TPM rules over a Link (Startup once, the 1.2 flags, the start-up ceiling)
mod tpm_crb; // TPM 2.0 over CRB (start method 7, firmware TPMs)
mod gpt;
mod bootent;
mod update;
// the update file's read-only half: the stick reader and header check (fuzzed as update_stick)
mod update_read;
mod trial;
mod esp;
mod fwinfo;
mod wifi;
mod backlight; // the laptop screen's backlight PWM on Intel graphics (14 Nov 2026; Stage G1 bounded set)
mod intel_gfx_proto; // pure Skylake Gen9 display & PWM codecs
mod intel_gfx; // Skylake GT2 (8086:1916) Stage G1 read-only display probe
mod nmea; // sensors S1: NMEA 0183 sentences from a GPS receiver (pure; fuzz target nmea)
mod gps; // sensors S1: a GPS on a USB serial cable, and the shell's `sensors` (the position on the screen only)
// Our own Wi-Fi stack (WIFI_PLAN.md, architect 14 Nov 2026); PC only, so the ARM image does not change.
#[path = "../wlan/mod.rs"]
mod wlan;
// Wi-Fi as the network card, and the `wifi scan|connect|status|disconnect` commands (W4b)
mod wifinet;
// the Intel Wireless 7265 / 3165: its firmware file, its words, its registers, and the driver to ALIVE (W5)
mod iwm_fw;
mod iwm_rx;
mod iwm_cmd;
mod iwm_reg;
mod iwm;
// The radio under it: the real one (W5: the Intel 7265), or the test image's pretend radio and access point.
// Release builds refuse `wifi-sim` in pc/update.rs alongside `test-apps`, `bench-apps`, `compat0`, and `win0`;
// suite pc-wifi-sim checks the normal image holds none of the test radio.
#[cfg(not(feature = "wifi-sim"))]
#[path = "wifiradio.rs"]
mod air;
#[cfg(feature = "wifi-sim")]
#[path = "wifisim.rs"]
mod air;
mod cdcncm;
mod uvc;
mod btparse;
mod bt_l2cap;
mod bt_gatt;
mod hidparse;
mod usb_serial_proto;
mod bt;
mod fwdb;
mod drvidx;
mod hwdb;
mod hwscan;
mod hda;
mod sdhci;
mod rtsx_proto;
mod rtsx;
mod report;
mod aml; // the pure part of the read-only AML subset (fuzz-host target aml_eval)
mod battery; // battery: the battery, AC adapter, lid and EC the firmware describes (structural AML read, read only)
mod lpss_i2c; // Intel Serial IO (LPSS) DesignWare I2C master
mod i2c_hid_proto; // pure HID-over-I2C v1.0 & PTP contact codecs
mod i2c_hid; // PNP0C50 HID-over-I2C Precision Touchpad driver
mod afriwall; // AfriWall SC-10a stateful firewall, SYN-cookie, and AfriRoute NAT engine
#[allow(dead_code)]
mod afri_sqm; // Afri-SQM SC-10b-net RFC 8290 FlowQueue-CoDel queue scheduler
#[allow(dead_code)]
mod mbim_proto; // AfriLink SC-11a USB CDC-MBIM 1.0 IPS\0 and Basic Connect codec
#[allow(dead_code)]
mod pppoe_proto; // AfriLink SC-11a PPPoE Discovery/Session, TCP MSS clamp, and DHCPv6 IA_PD codec
#[allow(dead_code)]
mod afrilink; // AfriLink SC-11a multi-WAN failover & Starlink satellite profile engine
#[allow(dead_code)]
mod afriadmin; // SC-9 Deterministic Preview-and-Confirm server admin engine
mod afrirec; // W17-D bounded tile-RLE screen recorder
mod picha; // W17-D image viewer & pixel editor
mod studio; // W18-C AfriSovera Studio code editor & sandboxed IDE
mod vpn_proto; // W17-E frozen Wire/SOCKS5/HTTP-CONNECT/Mask parser & policy
mod afrivpn; // W17-E pluggable VPN, leak kill-switch & AfriMask privacy shield
mod afrifind; // W17-E opt-in Ed25519 lock & secret wipe

use alloc::vec::Vec;
use core::panic::PanicInfo;
use core::sync::atomic::{AtomicUsize, Ordering};

/// UEFI's runtime-services table, kept from boot: `psci::poweroff`/`reboot` reset through it.
static RUNTIME_SERVICES: AtomicUsize = AtomicUsize::new(0);
/// The RAM the firmware's memory map reported as usable, in MiB (field item F11): the
/// machine's real memory, not the kernel's fixed frame pool. Shown by the desktop and `mem`.
static RAM_MIB: AtomicUsize = AtomicUsize::new(0);

/// Boot steps and the kernel time each took (performance plan, 13 Nov 2026): one boot line, read by the perf
/// suites (scripts/perf-bench.py), so the slowest step of a PC boot is a measured number, not a guess. Shell-less
/// mainline only (one core, before the shell), hence the plain statics.
const NSTEP: usize = 32;
static mut STEPS: [(&str, u64); NSTEP] = [("", 0); NSTEP];
static mut NSTEPS: usize = 0;
static mut STEP_AT: u64 = 0;

/// Close the step that ran since the last mark (or since the clock started) under `name`.
fn boot_step(name: &'static str) {
    let now = timer::cycles();
    // SAFETY: boot mainline on the boot core, before the shell and before any second core runs kernel code.
    unsafe {
        if *core::ptr::addr_of!(NSTEPS) < NSTEP {
            let d = now.wrapping_sub(STEP_AT);
            (*core::ptr::addr_of_mut!(STEPS))[NSTEPS] = (name, d);
            NSTEPS += 1;
        }
        STEP_AT = now;
    }
}

/// `[pc] boot steps (ms): total T; name ms, ...` (steps of 1 ms or more, slowest first).
fn boot_steps_report() {
    let hz = timer::hz().max(1);
    // SAFETY: as boot_step.
    let (steps, n) = unsafe { (*core::ptr::addr_of!(STEPS), NSTEPS) };
    let mut v = steps;
    let v = &mut v[..n];
    v.sort_unstable_by(|a, b| b.1.cmp(&a.1));
    let total: u64 = v.iter().map(|s| s.1).sum();
    kprint!("[pc] boot steps (ms): total {}", total * 1000 / hz);
    for (name, c) in v.iter() {
        let ms = *c * 1000 / hz;
        if ms > 0 {
            kprint!("; {} {}", name, ms);
        }
    }
    kprintln!();
}

/// The machine's RAM in MiB (the `crate::ram_mib` the shared desktop and `mem` print). On a
/// PC this is what the firmware reported; 0 until the memory map has been read.
pub fn ram_mib() -> u64 {
    RAM_MIB.load(Ordering::Relaxed) as u64
}

pub fn runtime_services() -> *const uefi::RuntimeServices {
    RUNTIME_SERVICES.load(Ordering::Relaxed) as *const uefi::RuntimeServices
}

/// Cores running kernel code (the ARM `cores_online` the shell prints): the PC kernel does
/// not start the application processors yet.
/// Cores the machine has, as its firmware lists them (ACPI's MADT), at least the one running (14 Nov: the owner's
/// HP showed "1 core(s)" for its two).
pub fn cores_found() -> u32 {
    (crate::acpi::cores() as u32).max(cores_online())
}

pub fn cores_online() -> u32 {
    1
}

/// The ARM second core's affinity id; the PC starts no second core.
pub fn secondary_aff0() -> Option<u32> {
    None
}

/// The firmware's memory map is copied here: a buffer inside the kernel image, so
/// reading the map never asks the firmware for memory (which would change the map).
static mut MAP_BUF: [u8; 64 * 1024] = [0; 64 * 1024];

/// The frames the shared heap grows into, until the PC has its own page tables and can
/// hand out the free RAM the memory map reports (that RAM still holds the firmware's page
/// tables, which CR3 points at).
///
/// Declared in assembler, not as a Rust static, for two reasons measured on 3 Nov 2026:
/// a Rust static with an explicit `#[link_section]` is emitted as INITIALISED data (the
/// .efi grew by 16 MiB), and without one the linker placed it BELOW the heap's arena,
/// which the shared heap self-test rejects ("the REAL arena ... lies below the first
/// managed frame"). The `"bw"` flags make `.bss$zz` uninitialised (reserved by the
/// loader, absent from the file), and the PE linker places it after the image's data.
/// Still CHECKED at boot (the frame-pool line and the heap self-test), never assumed.
const POOL_FRAMES: usize = 512; // 2 MiB bootstrap pool inside .bss$zz for mmu::init; real RAM is adopted right after
core::arch::global_asm!(
    ".section .bss$zz,\"bw\"",
    ".balign 4096",
    ".global mansa_pc_frame_pool",
    "mansa_pc_frame_pool:",
    ".space 2097152", // POOL_FRAMES * 4096
    ".text",
);
extern "C" {
    static mansa_pc_frame_pool: u8;
}

/// Subtract one closed-half-open exclusion `[ex.0, ex.1)` from all spans in `spans[..*n]`.
fn subtract_span(spans: &mut [(u64, u64); 8], n: &mut usize, ex: (u64, u64)) {
    if ex.1 <= ex.0 {
        return;
    }
    let mut out = [(0u64, 0u64); 8];
    let mut m = 0usize;
    for &(sa, sb) in &spans[..*n] {
        if ex.1 <= sa || ex.0 >= sb {
            if m < out.len() {
                out[m] = (sa, sb);
                m += 1;
            }
        } else {
            if sa < ex.0 && m < out.len() {
                out[m] = (sa, ex.0);
                m += 1;
            }
            if ex.1 < sb && m < out.len() {
                out[m] = (ex.1, sb);
                m += 1;
            }
        }
    }
    *spans = out;
    *n = m;
}

/// Find the largest contiguous `d.ty == 7` conventional RAM sub-span strictly inside
/// `[0x10_0000, 0x1_0000_0000)` after excluding the loaded image, the UEFI stack region,
/// and the kernel heap arena. Returns `(page_aligned_start, frame_count)`.
fn largest_below4g_conv_span(map: &uefi::MemoryMap) -> (u64, usize) {
    let page_out = |(a, b): (u64, u64)| -> (u64, u64) {
        if b <= a {
            (0, 0)
        } else {
            (a & !0xFFF, b.saturating_add(0xFFF) & !0xFFF)
        }
    };
    let img = page_out(mem::image());
    let stk = page_out(stackinfo::region());
    let heap_span = page_out((heap::base() as u64, heap::end() as u64));
    let mut best_at = 0u64;
    let mut best_frames = 0usize;
    for d in map.entries() {
        if d.ty != 7 {
            continue;
        }
        let a = d.phys_start.max(0x10_0000);
        let b = d.phys_start.saturating_add(d.pages.saturating_mul(4096)).min(0x1_0000_0000);
        if b <= a {
            continue;
        }
        let mut spans = [(a, b), (0, 0), (0, 0), (0, 0), (0, 0), (0, 0), (0, 0), (0, 0)];
        let mut n = 1usize;
        subtract_span(&mut spans, &mut n, img);
        subtract_span(&mut spans, &mut n, stk);
        subtract_span(&mut spans, &mut n, heap_span);
        for &(sa, sb) in &spans[..n] {
            let pa = (sa + 0xFFF) & !0xFFF;
            let pb = sb & !0xFFF;
            if pb > pa {
                let frames = ((pb - pa) / 4096) as usize;
                if frames > best_frames {
                    best_frames = frames;
                    best_at = pa;
                }
            }
        }
    }
    (best_at, best_frames)
}

struct Screen {
    base: *mut u32,
    w: usize,
    h: usize,
    stride: usize,
    bgr: bool,
}

impl Screen {
    fn px(&self, x: usize, y: usize, rgb: u32) {
        if x >= self.w || y >= self.h {
            return;
        }
        let v = if self.bgr {
            rgb // BGR-reserved in memory = 0x00RRGGBB as a little-endian u32
        } else {
            ((rgb & 0xFF) << 16) | (rgb & 0xFF00) | ((rgb >> 16) & 0xFF)
        };
        // SAFETY: (x, y) is inside the mode the firmware reported.
        unsafe { core::ptr::write_volatile(self.base.add(y * self.stride + x), v) };
    }
    fn fill(&self, x0: usize, y0: usize, w: usize, h: usize, rgb: u32) {
        for y in y0..(y0 + h).min(self.h) {
            for x in x0..(x0 + w).min(self.w) {
                self.px(x, y, rgb);
            }
        }
    }
    fn text(&self, x0: usize, y0: usize, s: &str, rgb: u32, scale: usize) {
        for (i, &c) in s.as_bytes().iter().enumerate() {
            let g = font::glyph(c);
            for (row, bits) in g.iter().enumerate() {
                for col in 0..8 {
                    if (bits >> (7 - col)) & 1 == 1 {
                        let x = x0 + (i * 8 + col) * scale;
                        self.fill(x, y0 + row * scale, scale, scale, rgb);
                    }
                }
            }
        }
    }
}

// ---- The boot trail (8 Nov 2026) ------------------------------------------------------
// The owner's first real-PC try (an HP ENVY laptop, i5-6200U) showed a blank screen and
// nothing else: a laptop has no COM1, and the screen showed nothing until the shell. So
// every boot line is also drawn straight onto the firmware's framebuffer from the first
// moment, below the title, until the shell takes the screen: if a real machine stops
// part-way, a photo of the screen says where.
static mut EARLY: Option<Screen> = None;
static mut EARLY_ROW: usize = 0;
static mut EARLY_COL: usize = 0;
static EARLY_BUSY: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);
static EARLY_SPLASH_ONLY: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);
const EARLY_TOP: usize = 160;
const EARLY_BG: u32 = 0x10_2018;
const SPLASH_BG: u32 = 0x0E_0B_09;
const SPLASH_GOLD: u32 = 0xF2_C1_4E;

fn early_scale(s: &Screen) -> usize {
    if s.w >= 1600 { 2 } else { 1 }
}

fn fill_diamond(s: &Screen, cx: usize, cy: usize, r: usize, rgb: u32) {
    if r == 0 {
        return;
    }
    for dy in 0..=r {
        let span = r - dy;
        let x0 = cx.saturating_sub(span);
        let w = (cx + span + 1).min(s.w).saturating_sub(x0);
        if cy >= dy {
            s.fill(x0, cy - dy, w, 1, rgb);
        }
        if dy > 0 && cy + dy < s.h {
            s.fill(x0, cy + dy, w, 1, rgb);
        }
    }
}

fn draw_splash_bar(s: &Screen, pct: usize) {
    let sc = early_scale(s);
    let cy = s.h / 2;
    let ty = cy + 8 * sc;
    let t_sc = sc + 1;
    let sy = ty + 14 * t_sc;
    let bw = (s.w / 3).clamp(220, 420 * sc).min(s.w.saturating_sub(48));
    let bh = (8 * sc).max(6);
    let bx = (s.w.saturating_sub(bw)) / 2;
    let by = sy + 24 * sc;
    s.fill(bx, by, bw, bh, 0x4A_3B_2E);
    if bw > 2 && bh > 2 {
        s.fill(bx + 1, by + 1, bw - 2, bh - 2, 0x1D_17_14);
        let fill_w = ((bw - 2) * pct.min(100)) / 100;
        if fill_w > 0 {
            s.fill(bx + 1, by + 1, fill_w, bh - 2, SPLASH_GOLD);
        }
    }
}

fn draw_boot_splash(s: &Screen, pct: usize) {
    let sc = early_scale(s);
    s.fill(0, 0, s.w, s.h, SPLASH_BG);
    s.fill(0, 0, s.w, (4 * sc).min(6), SPLASH_GOLD);
    let cx = s.w / 2;
    let cy = s.h / 2;
    let eco_y = cy.saturating_sub(40 * sc);
    fill_diamond(s, cx, eco_y, 40 * sc, 0xC8_96_3A);
    fill_diamond(s, cx, eco_y, 38 * sc, 0x17_12_0F);
    fill_diamond(s, cx, eco_y, 24 * sc, SPLASH_GOLD);
    fill_diamond(s, cx, eco_y, 6 * sc, SPLASH_BG);

    let t_sc = sc + 1;
    let title = "AfriSovera OS";
    let tw = title.len() * 8 * t_sc;
    let tx = (s.w.saturating_sub(tw)) / 2;
    let ty = cy + 8 * sc;
    s.text(tx, ty, title, 0xF2_EA_DC, t_sc);

    let sub = "Sovereign Capability OS";
    let sw = sub.len() * 8 * sc;
    let sx = (s.w.saturating_sub(sw)) / 2;
    let sy = ty + 14 * t_sc;
    s.text(sx, sy, sub, 0xB8_A9_9A, sc);
    draw_splash_bar(s, pct);
}

fn splash_progress(pct: usize) {
    if !EARLY_SPLASH_ONLY.load(Ordering::Relaxed) {
        return;
    }
    if EARLY_BUSY.swap(true, Ordering::Acquire) {
        return;
    }
    // SAFETY: boot runs single-core while EARLY holds the GOP framebuffer handle.
    unsafe {
        if let Some(s) = (*core::ptr::addr_of!(EARLY)).as_ref() {
            draw_splash_bar(s, pct);
        }
    }
    mmu::wc_fence();
    EARLY_BUSY.store(false, Ordering::Release);
}

/// Called from every print (uart.rs Tee) while the boot trail is on.
pub fn early_write(text: &str) {
    if EARLY_SPLASH_ONLY.load(Ordering::Relaxed) {
        return;
    }
    if EARLY_BUSY.swap(true, Ordering::Acquire) {
        return; // a fault inside the trail itself: never recurse
    }
    // SAFETY: boot runs on one core; prints hold PRINT_LOCK; EARLY is only changed by boot.
    unsafe {
        if let Some(s) = (*core::ptr::addr_of!(EARLY)).as_ref() {
            let sc = early_scale(s);
            let (cw, ch) = (8 * sc, 10 * sc);
            let cols = (s.w.saturating_sub(48)) / cw;
            let rows = (s.h.saturating_sub(EARLY_TOP + 8)) / ch;
            for b in text.bytes() {
                if b == b'\n' || EARLY_COL >= cols {
                    EARLY_COL = 0;
                    EARLY_ROW += 1;
                    if EARLY_ROW >= rows {
                        // full: start again at the top (the newest lines are the ones that matter)
                        EARLY_ROW = 0;
                    }
                    let y = EARLY_TOP + EARLY_ROW * ch;
                    s.fill(0, y, s.w, ch * 2, EARLY_BG);
                    if b == b'\n' {
                        continue;
                    }
                }
                if b == b'\r' {
                    continue;
                }
                let c = if (0x20..0x7F).contains(&b) { b } else { b'?' };
                let mut one = [0u8; 4];
                let st = (c as char).encode_utf8(&mut one);
                s.text(24 + EARLY_COL * cw, EARLY_TOP + EARLY_ROW * ch, st, 0xD0_D8D0, sc);
                EARLY_COL += 1;
            }
        }
    }
    mmu::wc_fence(); // the screen may be write-combining by now (D1): drain this core's buffers
    EARLY_BUSY.store(false, Ordering::Release);
}

/// Begin the boot trail on this screen.
fn early_on(s: &Screen) {
    // SAFETY: boot, single core, before anything prints through it.
    unsafe {
        EARLY = Some(Screen { base: s.base, w: s.w, h: s.h, stride: s.stride, bgr: s.bgr });
        EARLY_ROW = 0;
        EARLY_COL = 0;
    }
}

/// Carry the boot trail on where it was (after the kernel's own page tables are in).
fn early_resume(s: &Screen) {
    // SAFETY: boot, single core.
    unsafe { EARLY = Some(Screen { base: s.base, w: s.w, h: s.h, stride: s.stride, bgr: s.bgr }) };
}

/// End the boot trail (the shell takes the screen); `clear` wipes what it drew.
fn early_off(clear: bool) {
    while EARLY_BUSY.swap(true, Ordering::Acquire) {
        core::hint::spin_loop(); // a print (another core's) is drawing: let it finish
    }
    // SAFETY: EARLY_BUSY is held, so no print is drawing through EARLY.
    let s = unsafe { (*core::ptr::addr_of_mut!(EARLY)).take() };
    if clear {
        if let Some(s) = s {
            s.fill(0, EARLY_TOP, s.w, s.h - EARLY_TOP.min(s.h), EARLY_BG);
        }
    }
    mmu::wc_fence();
    EARLY_BUSY.store(false, Ordering::Release);
}

fn screen(u: &uefi::Uefi) -> Option<Screen> {
    let gop = u.graphics()?;
    // SAFETY: the firmware's GOP mode and mode-info structures.
    let (mode, info) = unsafe { (&*gop.mode, &*(*gop.mode).info) };
    if info.pixel_format > 1 {
        crate::kprintln!("[pc] GOP: pixel format {} not drawn (bitmask/blt-only)", info.pixel_format);
        return None;
    }
    Some(Screen {
        base: mode.fb_base as *mut u32,
        w: info.hres as usize,
        h: info.vres as usize,
        stride: info.stride as usize,
        bgr: info.pixel_format == 1,
    })
}

#[no_mangle]
extern "efiapi" fn efi_main(image: uefi::Handle, st: *mut uefi::SystemTable) -> uefi::Status {
    // F8 measure-first: the PC runs on the firmware's stack; remember where it started.
    stackinfo::note_entry();
    uart::init();
    let u = uefi::Uefi { image, st };
    // The screen FIRST, before anything that could stop on a real machine: bare-metal PCs show the
    // flagship centered Monument boot splash instead of raw diagnostic text lines; QEMU test rigs with
    // COM1 keep the diagnostic text trail unless `-fw_cfg opt/afrisovera/boot-splash` is passed.
    let flagship_boot = !qemu::is_qemu() || !uart::present() || qemu::fw_cfg_file(b"opt/afrisovera/boot-splash");
    let headless = uefi::cloud_mode() == uefi::CloudBootMode::Headless;
    let scr = screen(&u);
    // the panel's EDID, while the firmware is still here (afriui.md section 29, slice 2)
    if scr.is_some() {
        let mut b = [0u8; 128];
        let src = u.edid(&mut b);
        screen::set_edid(&b, src);
    }
    if let Some(s) = &scr {
        if flagship_boot && !headless {
            EARLY_SPLASH_ONLY.store(true, Ordering::Relaxed);
            draw_boot_splash(s, 15);
            early_on(s);
        } else {
            s.fill(0, 0, s.w, s.h, 0x10_2018);
            s.fill(0, 0, s.w, 6, 0xE0_A030);
            s.text(24, 32, "AfriSovera OS", 0xFF_FFFF, 3);
            s.text(24, 70, "Mansa kernel on a PC (x86-64)", 0xE0_A030, 2);
            early_on(s);
        }
    }
    kprintln!();
    kprintln!("[pc] Mansa x86-64 (PC), started by UEFI firmware");
    if !uart::present() {
        kprintln!("[pc] no COM1 serial port (a laptop): the screen is the console");
    }
    // SAFETY: the system table the firmware passed in; the vendor is a NUL-ended UTF-16 string.
    unsafe {
        let mut p = (*st).firmware_vendor;
        kprint!("[pc] firmware: ");
        while !p.is_null() && *p != 0 {
            let c = *p;
            kprint!("{}", if c < 0x80 { c as u8 as char } else { '?' });
            p = p.add(1);
        }
        kprintln!(" (revision {:#x})", (*st).firmware_revision);
    }
    u.disable_watchdog();
    // SAFETY: the system table is valid; runtime services survive exit_boot_services.
    let rt = unsafe { (*st).runtime_services } as *const uefi::RuntimeServices;
    RUNTIME_SERVICES.store(rt as usize, Ordering::Relaxed);

    // The screen, while the firmware can still tell us where it is.
    // ACPI: the cores and I/O APICs of the machine (read while firmware tables are certain)
    // SAFETY: the system table is valid until exit_boot_services.
    unsafe { acpi::init((*st).n_config, (*st).config_table as u64) };
    // the boot file itself, for installdisk (it cannot be read once the firmware is gone)
    u.keep_own_image();
    if uefi::cloud_mode() == uefi::CloudBootMode::Normal {
        if qemu::fw_cfg_file(b"opt/afrisovera/cloud-headless") {
            uefi::set_cloud_mode(uefi::CloudBootMode::Headless);
        } else if qemu::fw_cfg_file(b"opt/afrisovera/cloud-semigui") {
            uefi::set_cloud_mode(uefi::CloudBootMode::SemiGui);
        }
    }
    match uefi::cloud_mode() {
        uefi::CloudBootMode::Headless => kprintln!("[pc] cloud mode: headless (SC-6)"),
        uefi::CloudBootMode::SemiGui => kprintln!("[pc] cloud mode: semi-gui (SC-7b)"),
        uefi::CloudBootMode::Normal => {}
    }
    // the firmware's boot entries, for bootentries (read only; the firmware is not asked again)
    u.keep_boot_entries();
    // the firmware's Secure Boot state and version, for fwinfo (read only)
    // SAFETY: the system table the firmware passed in, before exit_boot_services.
    unsafe { fwinfo::keep(st) };
    // which release this is, and whether it trusts a demo update key (AFR-0010)
    update::boot_line();
    trial::early();
    match &scr {
        Some(s) => {
            kprintln!(
                "[pc] GOP framebuffer {}x{} (stride {}) at {:#x}, {}",
                s.w, s.h, s.stride, s.base as usize, if s.bgr { "BGR" } else { "RGB" }
            );
        }
        None => kprintln!("[pc] GOP: no drawable framebuffer, so serial console only"),
    }

    // The memory map, read last: nothing may ask the firmware for memory after this
    // and before exit_boot_services, or the key goes stale.
    // SAFETY: MAP_BUF is only touched here, before any other code runs.
    let buf = unsafe { &mut *core::ptr::addr_of_mut!(MAP_BUF) };
    let mut map = match u.memory_map(buf) {
        Ok(m) => m,
        Err(e) => {
            kprintln!("[pc] UEFI GetMemoryMap failed (status {:#x}); halted", e);
            cpu::halt_forever();
        }
    };
    let (mut n, mut usable, mut big, mut big_at) = (0usize, 0u64, 0u64, 0u64);
    for d in map.entries() {
        n += 1;
        stackinfo::note_region(d.phys_start, d.pages, d.ty);
        mmio::note_region(d.phys_start, d.pages, d.ty);
        hwscan::note_region(d.phys_start, d.pages, d.ty);
        if uefi::usable_after_exit(d.ty) {
            usable += d.pages * 4096;
            // the highest free page below 1 MiB: where a second core's start-up code goes.
            // Conventional memory first; boot-services code/data (types 3, 4: free once the
            // firmware has exited) as the fallback; real firmware often marks low memory so.
            // Below the 640 KiB video hole, never page 0, never the page we are standing on.
            // (QEMU reports all of low memory as one block from address 0: it counts.)
            // The page below it is taken too: core 1 starts on a copy of the kernel's top-level
            // page table there (smp.rs), since its start-up code loads CR3 in 32-bit mode.
            if matches!(d.ty, 3 | 4 | 7) && d.phys_start < 0xA_0000 {
                let end = (d.phys_start + d.pages * 4096).min(0xA_0000);
                let mut page = end - 4096;
                let sp: u64;
                // SAFETY: reads the stack pointer.
                unsafe { core::arch::asm!("mov {}, rsp", out(reg) sp) };
                let sp = sp & !0xFFF;
                while page >= d.phys_start + 4096 && (page == sp || page - 4096 == sp) {
                    page -= 4096;
                }
                if page >= d.phys_start + 4096 && page >= 0x2000 && page != sp && page - 4096 != sp {
                    let slot = if d.ty == 7 { &smp::LOW_PAGE } else { &smp::LOW_PAGE_BS };
                    slot.fetch_max(page, core::sync::atomic::Ordering::Relaxed);
                }
            }
            if d.ty == 7 && d.pages * 4096 > big {
                big = d.pages * 4096;
                big_at = d.phys_start;
            }
        }
    }
    kprintln!(
        "[pc] UEFI memory map: {} entries, {} MiB usable after exit, largest free region {} MiB at {:#x}",
        n, usable >> 20, big >> 20, big_at
    );
    RAM_MIB.store((usable >> 20) as usize, Ordering::Relaxed);

    let mut st_exit = u.exit_boot_services(map.key);
    if st_exit != uefi::SUCCESS {
        // The spec allows one retry with a fresh key (the map changed under us).
        match u.memory_map(buf) {
            Ok(m) => {
                map = m;
                st_exit = u.exit_boot_services(map.key);
            }
            Err(e) => st_exit = e,
        }
    }
    if st_exit != uefi::SUCCESS {
        kprintln!("[pc] ExitBootServices failed (status {:#x}); halted", st_exit);
        cpu::halt_forever();
    }
    kprintln!("[pc] boot services exited; the firmware is gone, the kernel owns the machine");
    // The TSC's frequency, measured against the PIT now that the firmware no longer uses it;
    // the shell's clock (`uptime`, `sleep`, `bench`) counts from here.
    timer::init();
    timer::report(); // the rate's source and the invariant-TSC line (call 79, CLOCK_PLAN 2)
    mmio::report(); // C2 step 0: the RAM runs mmio::map refuses
    // SAFETY: boot mainline, one core (boot_step).
    unsafe { STEP_AT = timer::cycles() };
    // The frame pool lives inside the image (see mansa_pc_frame_pool), not in RAM the firmware
    // used: that RAM still holds the page tables CR3 points at until the PC has its own.
    let pool_at = core::ptr::addr_of!(mansa_pc_frame_pool) as usize;
    frame::init(pool_at, POOL_FRAMES);
    kprintln!(
        "[pc] frame pool: {} frames ({} MiB) at {:#x}, {} the kernel heap arena ending {:#x}",
        frame::total_frames(),
        frame::total_frames() * 4 / 1024,
        frame::base(),
        if heap::end() <= frame::base() { "above" } else { "NOT above" },
        heap::end()
    );

    cpu::cli();
    cpu::load_gdt();
    kprintln!("[pc] GDT loaded (kernel code selector {:#x})", cpu::cs());

    cpu::load_idt();
    // SAFETY: a deliberate breakpoint trap; the IDT's vector 3 returns past it.
    unsafe { core::arch::asm!("int3") };
    kprintln!(
        "[pc] IDT loaded; breakpoint exception taken and returned ({})",
        cpu::BREAKPOINTS.load(Ordering::Relaxed)
    );
    // Daraja (AFR-0001 7.7): the `syscall` instruction for foreign processes. Native programs still enter by int 0x80.
    cpu::syscall_init();

    // The kernel's own page tables, replacing the firmware's (see mmu.rs). Everything up to
    // the end of the highest memory region in the map is mapped 1:1. Device windows (MMIO,
    // types 11/12) are left out: firmware places 64-bit PCI windows far above RAM (q35: past
    // 512 GiB), and the devices this kernel uses so far sit below 4 GiB, which is always mapped.
    let top = map
        .entries()
        .filter(|d| matches!(d.ty, 1..=10 | 14))
        .map(|d| d.phys_start + d.pages * 4096)
        .max()
        .unwrap_or(0);
    let fw_cr3 = mmu::cr3();
    // the boot trail draws through the kernel's own tables from here: a framebuffer above
    // the memory they map 1:1 is mapped first, or the trail stops (never a fault)
    let early_fb = scr.as_ref().map(|s| (s.base as u64, (s.stride * s.h * 4) as u64));
    early_off(false);
    match mmu::init(top) {
        Some((bytes, tables)) => kprintln!(
            "[pc] own page tables: CR3 {:#x} (firmware's was {:#x}), {} GiB mapped 1:1 with 2 MiB pages in {} table frames",
            mmu::cr3(), fw_cr3, bytes >> 30, tables
        ),
        None => {
            kprintln!("[pc] own page tables: could not be built (frame pool exhausted or RAM too high); halted");
            cpu::halt_forever();
        }
    }
    let (low_big_at, avail_frames) = largest_below4g_conv_span(&map);
    let target_frames = if avail_frames >= 16 * 1024 {
        (avail_frames / 4).clamp(16 * 1024, 64 * 1024)
    } else {
        avail_frames
    };
    if !frame::adopt_below4g(low_big_at as usize, target_frames) {
        kprintln!(
            "[pc] adopted <4 GiB frame pool: FAILED at {:#x} ({} frames); halted",
            low_big_at, target_frames
        );
        cpu::halt_forever();
    }
    kprintln!(
        "[pc] adopted <4 GiB frame pool: {} frames ({} MiB) at {:#x}..{:#x}, {} the kernel heap arena ({:#x}..{:#x})",
        frame::total_frames(),
        frame::total_frames() * 4 / 1024,
        frame::base(),
        frame::end(),
        if frame::end() <= heap::base() || frame::base() >= heap::end() {
            "disjoint from"
        } else {
            "OVERLAPPING"
        },
        heap::base(),
        heap::end()
    );
    // F8: the firmware region under the stack is ours to scribble on only now (its page tables are retired).
    stackinfo::paint();
    if uefi::cloud_mode() != uefi::CloudBootMode::Headless {
        if let (Some((b, len)), Some(s)) = (early_fb, &scr) {
            if mmu::map_mmio(b, len, "screen") {
                early_resume(s);
                splash_progress(35);
            }
        }
    }
    if mmu::nx() {
        kprintln!("[pc] no-execute: on (EFER.NXE): ring-3 stack and data pages cannot be run as code");
    } else {
        kprintln!("[pc] no-execute: this CPU does not offer it (CPUID 8000_0001h EDX bit 20), ring-3 pages stay executable");
    }
    uaccess::init();
    cpu::side_channel_line("[pc] ");
    // Proof the tables are the kernel's: touch pages nobody mapped. Each touch faults, the
    // #PF handler maps a fresh frame, the write runs again; then read every page back both
    // through its virtual address and through the frame's own 1:1 address.
    const PAGES: u64 = 3;
    let mut alias_ok = true;
    for i in 0..PAGES {
        let va = mmu::DEMAND_BASE + i * 4096 + 8;
        let pattern = 0xAF51_0000_0000_0000 | i;
        // SAFETY: inside the demand window, which the #PF handler backs with a fresh frame.
        unsafe { core::ptr::write_volatile(va as *mut u64, pattern) };
        let pa = mmu::translate(va);
        // SAFETY: `pa` is the frame just mapped, reachable through the 1:1 map too.
        let back = pa.map(|p| unsafe { core::ptr::read_volatile(p as *const u64) });
        // SAFETY: as above, now mapped.
        let again = unsafe { core::ptr::read_volatile(va as *const u64) };
        alias_ok &= back == Some(pattern) && again == pattern && pa.map_or(false, |p| p != va);
    }
    kprintln!(
        "[pc] demand paging: {} page faults served at {:#x}, {} of {} pages read back through both addresses ({})",
        mmu::DEMAND_FAULTS.load(Ordering::Relaxed),
        mmu::DEMAND_BASE,
        if alias_ok { PAGES } else { 0 },
        PAGES,
        if alias_ok { "ok" } else { "MISMATCH" }
    );

    let (x2, base) = cpu::lapic_init(0x2_0000);
    cpu::sti();
    while cpu::TICKS.load(Ordering::Relaxed) < 10 {
        cpu::hlt();
    }
    cpu::cli();
    cpu::lapic_timer_stop();
    if x2 {
        kprintln!("[pc] local APIC (x2APIC) timer: {} interrupts taken", cpu::TICKS.load(Ordering::Relaxed));
    } else {
        kprintln!(
            "[pc] local APIC (xAPIC at {:#x}) timer: {} interrupts taken",
            base,
            cpu::TICKS.load(Ordering::Relaxed)
        );
    }

    // Shared kernel code, the same source files as the ARM kernel.
    boot_step("cpu-memory-timer");
    let a = sha256::self_test();
    boot_step("sha256-test");
    let b = sha512::self_test();
    boot_step("sha512-test");
    let c = ed25519::self_test();
    boot_step("ed25519-test");
    let ok = |v: bool| if v { "ok" } else { "FAILED" };
    kprintln!(
        "[pc] shared code: SHA-256 {}, SHA-512 {}, Ed25519 {} (the same files as the ARM kernel)",
        ok(a), ok(b), ok(c)
    );
    let v: Vec<u64> = (1..=1000).collect();
    let sum: u64 = v.iter().sum();
    kprintln!(
        "[pc] heap: a Vec of {} allocated through the shared allocator, sum {} ({}), {} B used",
        v.len(), sum, ok(sum == 500_500), heap::used()
    );
    drop(v);
    // The shared heap self-test grows the REAL arena (its growth checks). The ARM kernel runs
    // it only when asked (`heap test`), so a booted shell starts with the arena as reserved;
    // the PC does the same, and runs it at boot only for the rig's boot check (pc-boot).
    if qemu::fw_cfg_file(b"opt/afrisovera/poweroff") {
        heap::selftest();
    }

    // Ring 3: three tiny programs at the CPU's lowest privilege (see user.rs). One uses the
    // system calls and exits; one tries to read kernel memory; one tries a privileged
    // instruction. The last two must be stopped by the kernel, which carries on.
    boot_step("heap-test");
    let ring3_ok = if user::init() {
        let calls0 = user::SYSCALLS.load(Ordering::Relaxed);
        let rc = user::run(user::Prog::Hello, 0);
        let calls = user::SYSCALLS.load(Ordering::Relaxed) - calls0;
        let hello = rc == 7;
        kprintln!(
            "[pc] ring 3: program 1 made {} system calls and exited with code {} ({})",
            calls, rc, if hello { "ok" } else { "WRONG" }
        );
        let secret = core::ptr::addr_of!(MAP_BUF) as u64; // any kernel address will do
        let rc = user::run(user::Prog::Snoop, secret);
        let err = user::LAST_FAULT_ERROR.load(Ordering::Relaxed);
        let at = user::LAST_FAULT_ADDR.load(Ordering::Relaxed);
        // the fault must be the read of exactly that address, from ring 3, of a present page
        let snoop = rc == user::KILLED | 14 && at == secret && err & 0x5 == 0x5;
        kprintln!(
            "[pc] ring 3: program 2 read kernel memory at {:#x} -> page fault (error {:#x}) at {:#x}, program stopped, kernel continues ({})",
            secret, err, at, if snoop { "ok" } else { "NOT STOPPED" }
        );
        let rc = user::run(user::Prog::Cli, 0);
        let cli = rc == user::KILLED | 13;
        kprintln!(
            "[pc] ring 3: program 3 ran a privileged instruction (cli) -> general protection fault, program stopped ({})",
            if cli { "ok" } else { "NOT STOPPED" }
        );
        hello && snoop && cli
    } else {
        kprintln!("[pc] ring 3: could not map the program's pages");
        false
    };

    // Processes (see proc.rs): two programs in separate address spaces that may talk only
    // through capabilities: one may SEND on endpoint 0, the other may RECV. Each also tries
    // what its capabilities do not allow, and must be refused.
    boot_step("ring3-test");
    let ipc_ok = match (
        proc::spawn(proc::code(proc::Prog::Recv), &[(0, proc::RIGHT_RECV)], false),
        proc::spawn(proc::code(proc::Prog::Send), &[(0, proc::RIGHT_SEND)], false),
    ) {
        (Some(_), Some(_)) => {
            let (r0, f0) = (proc::REFUSALS.load(Ordering::Relaxed), proc::FAULTS.load(Ordering::Relaxed));
            let exited = proc::run_all();
            let refused = proc::REFUSALS.load(Ordering::Relaxed) - r0;
            let faults = proc::FAULTS.load(Ordering::Relaxed) - f0;
            let ok = exited == 2 && refused == 3 && faults == 0;
            kprintln!(
                "[pc] IPC: 2 processes in separate address spaces, {} exited, {} requests refused for lack of a capability, {} faults ({})",
                exited, refused, faults, if ok { "ok" } else { "WRONG" }
            );
            ok
        }
        _ => {
            kprintln!("[pc] IPC: could not create the processes");
            false
        }
    };

    // The scheduler: two workers that never give the CPU up; only the timer can switch them.
    boot_step("ipc-test");
    let sched_ok = match (
        proc::spawn(proc::code(proc::Prog::Worker), &[], true),
        proc::spawn(proc::code(proc::Prog::Worker), &[], true),
    ) {
        (Some(_), Some(_)) => {
            let s0 = proc::TIMER_SWITCHES.load(Ordering::Relaxed);
            cpu::lapic_init(0x2_0000);
            let exited = proc::run_all();
            cpu::lapic_timer_stop();
            let switches = proc::TIMER_SWITCHES.load(Ordering::Relaxed) - s0;
            let ok = exited == 2 && switches >= 2;
            kprintln!(
                "[pc] scheduler: 2 workers time-sliced by the APIC timer, {} switches between them, {} exited ({})",
                switches, exited, if ok { "ok" } else { "WRONG" }
            );
            ok
        }
        _ => {
            kprintln!("[pc] scheduler: could not create the workers");
            false
        }
    };

    // Endpoints are separate (review R1-10): P0 waits on endpoint 1, P1 on endpoint 2; P2
    // sends 0xB2 on endpoint 2 and P3 0xA1 on endpoint 1, so a SEND that woke any waiting
    // receiver would hand P0 the wrong value. P4's only capability names an endpoint past
    // the last one: it is left empty, so its RECV is refused. Graded by pc-ipc from the
    // values each prints: P0 0xa1, P1 0xb2.
    boot_step("sched-test");
    let ep_ok = {
        let spawned = [
            proc::spawn(proc::code(proc::Prog::EpRecv), &[(1, proc::RIGHT_RECV)], false),
            proc::spawn(proc::code(proc::Prog::EpRecv), &[(2, proc::RIGHT_RECV)], false),
            proc::spawn(proc::code(proc::Prog::EpSendB), &[(2, proc::RIGHT_SEND)], false),
            proc::spawn(proc::code(proc::Prog::EpSendA), &[(1, proc::RIGHT_SEND)], false),
            proc::spawn(proc::code(proc::Prog::EpRecv), &[(proc::N_EP + 5, proc::RIGHT_RECV)], false),
        ];
        if spawned.iter().all(|p| p.is_some()) {
            let (r0, f0) = (proc::REFUSALS.load(Ordering::Relaxed), proc::FAULTS.load(Ordering::Relaxed));
            let exited = proc::run_all();
            let refused = proc::REFUSALS.load(Ordering::Relaxed) - r0;
            let faults = proc::FAULTS.load(Ordering::Relaxed) - f0;
            let ok = exited == 5 && refused == 1 && faults == 0;
            kprintln!(
                "[pc] IPC endpoints: {} endpoints, 2 messages on 2 of them, {} exited, {} refused (a capability past the last endpoint), {} faults ({})",
                proc::N_EP, exited, refused, faults, if ok { "ok" } else { "WRONG" }
            );
            ok
        } else {
            let _ = proc::run_all(); // frees whatever was spawned
            kprintln!("[pc] IPC endpoints: could not create the processes");
            false
        }
    };

    trial::verdict(a && b && c && alias_ok && ring3_ok && ipc_ok && sched_ok && ep_ok);
    if a && b && c && alias_ok && ring3_ok && ipc_ok && sched_ok && ep_ok {
        kprintln!("[pc] MANSA-PC BOOT OK");
        if let Some(s) = &scr {
            s.text(24, 110, "Boot OK: firmware exited, interrupts and timer live,", 0xC0_FFC0, 2);
            s.text(24, 134, "shared kernel code verified.", 0xC0_FFC0, 2);
        }
    } else {
        kprintln!("[pc] MANSA-PC BOOT FAILED: a shared self-test failed");
    }
    // Under the test rig only (see qemu.rs): end the run. A real PC keeps its screen up.
    if qemu::fw_cfg_file(b"opt/afrisovera/poweroff") {
        kprintln!("[pc] powering off (requested by the test rig through fw_cfg)");
        uefi::shutdown(rt);
    }
    // the shell's console and windows on the real screen (screen.rs)
    if uefi::cloud_mode() != uefi::CloudBootMode::Headless {
        if let Some(sc) = &scr {
            screen::attach(sc.base as u64, sc.w, sc.h, sc.stride, sc.bgr);
        }
    }
    boot_step("endpoints-test");
    start_shell();
}

/// PC track step 2: after the boot proof, the same interactive shell as the ARM kernel,
/// on COM1. The set-up mirrors the ARM boot's last steps before `shell::run` (the device
/// registry, the in-RAM filesystem and its seeded apps, the config, the app hashes).
fn start_shell() -> ! {
    // F8 (docs/design-f8-pc-kernel-stack.md): everything from here on runs on the kernel's own 1 MiB stack with an
    // unmapped guard below it, not on the firmware's 128 KiB (the shell ran 486 KB below that region).
    stackinfo::run_on_kernel_stack(shell_on_kernel_stack)
}

extern "sysv64" fn shell_on_kernel_stack() -> ! {
    // F3 step 3: is there a TPM to count? One `[tpm]` line; no TPM table means no MMIO access at all.
    tpm::init();
    boot_step("tpm");
    asili::register("16550-uart", asili::Class::Console, board::UART_BASE as u64, true);
    asili::register("fw-cfg", asili::Class::Firmware, board::FWCFG_BASE as u64, qemu::fw_cfg_read(0, &mut [0u8; 4]));
    asili::register("local-apic", asili::Class::Interrupt, 0, true);
    asili::register("tsc-timer", asili::Class::Timer, 0, true);
    asili::register("cmos-rtc", asili::Class::Timer, board::RTC_BASE as u64, cmos::present());
    asili::register("rdrand", asili::Class::Entropy, 0, rng::has_rdrand());
    // the shared framebuffer console (the ARM kernel's ramfb console), shown by screen.rs.
    // On flagship graphical boots, keep the boot splash visible instead of blitting a blank CMD screen.
    framebuffer::console_reset();
    if EARLY_SPLASH_ONLY.load(Ordering::Relaxed) {
        framebuffer::set_console(false);
    } else {
        screen::present();
    }
    // USB first: a USB Ethernet adapter can be the network (nic.rs)
    xhci::init();
    boot_step("xhci");
    // virtio devices (PCI on a PC), then DHCP when there is a network, as the ARM boot does
    virtio::init();
    boot_step("virtio");
    nvme::init();
    boot_step("nvme");
    ahci::init();
    boot_step("ahci");
    // a SATA disk whose firmware is set to IDE (compatibility) mode, or an old IDE disk
    ide::init();
    boot_step("ide");
    // an SD card in the PC's card reader (SDHCI, or Realtek RTS522A PCIe)
    sdhci::init();
    boot_step("sdhci");
    rtsx::init();
    boot_step("rtsx");
    ps2::init();
    boot_step("ps2");
    lpss_i2c::init();
    i2c_hid::init();
    boot_step("i2c-hid");
    if uefi::cloud_mode() != uefi::CloudBootMode::Headless {
        intel_gfx::init();
        // Intel HD Audio: the PC's own sound chip (used when there is no virtio-sound device)
        hda::init();
    }
    boot_step("hda");
    // the PC's power button: a press saves the files and switches off (ACPI fixed feature)
    acpi::power_button_init();
    boot_step("acpi");
    // the PC's own drivers in the shared device registry (the Tonga device manager, `devices`)
    if nvme::present() {
        asili::register("nvme", asili::Class::Storage, 0, true);
    }
    if ahci::present() {
        asili::register("ahci-sata", asili::Class::Storage, 0, true);
    }
    if ide::present() {
        asili::register("ide-disk", asili::Class::Storage, 0, true);
    }
    if e1000::present() {
        asili::register("intel-e1000", asili::Class::Net, 0, e1000::link_up());
    }
    if rtl8169::present() {
        asili::register("realtek-nic", asili::Class::Net, 0, rtl8169::link_up());
    }
    if iwm::present() {
        asili::register("intel-wifi", asili::Class::Net, 0, true);
    }
    if sdhci::present() {
        asili::register("sd-card", asili::Class::Storage, 0, true);
    }
    if rtsx::present() {
        asili::register("rtsx-sd", asili::Class::Storage, 0, true);
    }
    if xhci::msc_present() {
        asili::register("usb-storage", asili::Class::Storage, 0, true);
    }
    if xhci::net_present() {
        asili::register("usb-ethernet", asili::Class::Net, 0, true);
    }
    if xhci::keyboard_present() {
        asili::register("usb-keyboard", asili::Class::Input, 0, true);
    }
    if xhci::mouse_present() {
        asili::register("usb-mouse", asili::Class::Input, 0, true);
    }
    if xhci::tablet_present() {
        asili::register("usb-tablet", asili::Class::Input, 0, true);
    }
    if ps2::present() {
        asili::register("ps2-keyboard", asili::Class::Input, 0, true);
    }
    if ps2::mouse_present() {
        asili::register("ps2-mouse", asili::Class::Input, 0, true);
    }
    if lpss_i2c::present() {
        asili::register("lpss-i2c", asili::Class::Firmware, lpss_i2c::mmio_base(), true);
    }
    if i2c_hid::present() {
        asili::register("i2c-hid", asili::Class::Input, 0, true);
    }
    if hda::present() {
        asili::register("intel-hda", asili::Class::Audio, 0, true);
    }
    if xhci::audio_present() {
        asili::register("usb-audio", asili::Class::Audio, 0, true);
    }
    if xhci::serial_present() {
        asili::register("usb-serial", asili::Class::Console, 0, true);
    }
    if intel_gfx::present() {
        asili::register("intel-gfx", asili::Class::Display, intel_gfx::bar0(), true);
    }
    asili::register("gop-display", asili::Class::Display, 0, screen::on());
    if virtio::net_present() && !nic::link_up() {
        // Wi-Fi with no network joined yet: nothing to ask DHCP of until `wifi connect`
        kprintln!("[net] Wi-Fi: no network joined yet; `wifi connect <name>` joins one and then gets an address");
    } else if virtio::net_present() {
        // an Intel NIC's frames reach the driver from the timer interrupt (virtio_pci.rs
        // emu_poll), so DHCP runs with the local-APIC timer on
        let was_on = cpu::interrupts_on();
        cpu::lapic_init(0x2_0000);
        cpu::sti();
        virtio::net_dhcp();
        if !was_on {
            cpu::cli();
        }
    }
    // a second core, when the machine has one (the ARM boot's bring_up_secondary)
    boot_step("devices-dhcp");
    splash_progress(60);
    smp::bring_up();
    boot_step("smp");
    screen::pat_check(); // D1c: WC only when every running core's PAT has it
    vfs::seed();
    nia::seed_bundled(); // the bundled apps the VFS can hold, as files (A7: bigger ones stay built in)
    vfs::write("sample.webapp", web::sample());
    vfs::write("sample.apkmeta", daraja::sample());
    asili::register("ramfs", asili::Class::Storage, 0, true);
    if virtio::blk_present() {
        vfs::load_from_disk();
    }
    nia::restore_bundled(); // a differing or missing bundled app gets its built-in copy back
    trial::at_boot(); // safe updates U4: a trial boot is read only from here on
    config::boot_apply();
    screen::apply_saved_ui(); // the person's own `screen ui` choice, kept in afrisovera.conf, wins over auto
    // The manifest: each bundled app's hash from its COMPILED-IN bytes, never from the disk copy (a
    // tampered disk copy must not become "integrity OK"; claude/appget, architect's manifest decision).
    for (name, bytes) in nia::BUNDLED {
        integrity::record(name, bytes());
    }
    dira::record(); // Dira's program (S4): its hash beside the bundled apps', and a line if it is not the built one
    nia::check_bundled(); // every bundled app is in the manifest (A7)
    boot_step("files-apps");
    splash_progress(85);
    boot_steps_report();
    kprintln!(
        "[pc] starting the AfriSh shell on COM1 (TSC {} MHz, clock {})",
        timer::hz() / 1_000_000,
        if cmos::present() { "CMOS RTC" } else { "none" }
    );
    // The local APIC timer keeps running under the shell: it is what wakes the console's
    // idle `hlt` (cpu::wfi) to poll COM1 again.
    cpu::lapic_init(0x2_0000);
    // On bare-metal PCs or explicit boot-splash runs, keep the graphical splash visible while `iwm::up()`
    // brings up wireless hardware, then transition smoothly straight into the Retina desktop (`desk::show()`),
    // even if a COM1 UART header exists on the motherboard.
    let headless = uefi::cloud_mode() == uefi::CloudBootMode::Headless;
    let semi_gui = uefi::cloud_mode() == uefi::CloudBootMode::SemiGui;
    let auto_gui = !qemu::is_qemu() || !uart::present() || qemu::fw_cfg_file(b"opt/afrisovera/boot-splash");
    if !headless && screen::on() && auto_gui {
        framebuffer::set_console(false);
        splash_progress(95);
    } else {
        early_off(false);
        if !headless && !semi_gui {
            screen::clear(0x0A_0E14);
            screen::mark();
            screen::present();
        }
    }
    // typed input arrives by COM1's interrupt, as on the ARM kernel (PL011 RX IRQ)
    uart::enable_rx_irq();
    // the touchpad's bytes by IRQ 12 too: a real i8042 holds one byte at a time (F6)
    ps2::enable_aux_irq();
    cpu::sti();
    if !headless && iwm::present() {
        iwm::up();
        if !wifinet::radio_ready() {
            timer::busywait_ms(100);
            iwm::up();
        }
    }
    if !headless && screen::on() && (auto_gui || semi_gui) {
        splash_progress(100);
        early_off(false);
        EARLY_SPLASH_ONLY.store(false, Ordering::Relaxed);
        crate::framebuffer::set_console(false);
        crate::desk::show();
        if semi_gui {
            crate::kprintln!("[gui] Tonga desktop rendered; type 'clear' to return to console");
        }
    } else {
        early_off(false);
        EARLY_SPLASH_ONLY.store(false, Ordering::Relaxed);
    }
    shell::run();
}

#[panic_handler]
fn panic(info: &PanicInfo) -> ! {
    EARLY_SPLASH_ONLY.store(false, Ordering::Relaxed);
    framebuffer::set_console(true);
    kprintln!("[pc] PANIC: {} (panic_fn={:#x})", info, panic as *const () as usize); // c2: kernel fn pointer anchor during fatal panic
    let mut rbp: u64;
    // SAFETY: read frame pointer only during fatal panic diagnostics.
    unsafe { core::arch::asm!("mov {}, rbp", out(reg) rbp, options(nostack, nomem)) };
    for _ in 0..8 {
        if rbp < 0x10000 || rbp >= 0x8000_0000_0000 || rbp % 8 != 0 {
            break;
        }
        // SAFETY: identity-mapped kernel stack frame pointer checked aligned & canonical.
        let next = unsafe { *(rbp as *const u64) }; // c2: kernel stack frame pointer during fatal panic
        // SAFETY: return address sits at rbp + 8 on x86_64 SysV frames.
        let ret = unsafe { *((rbp + 8) as *const u64) }; // c2: return address on kernel stack during fatal panic
        kprintln!("[pc]   bt: {:#x}", ret);
        if next <= rbp || next - rbp > 0x10000 {
            break;
        }
        rbp = next;
    }
    cpu::halt_forever();
}
