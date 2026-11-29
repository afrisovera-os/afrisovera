//! daraja-linux's program, the bridge itself (step 3, COMPAT_STAGE0_PLAN sections 6, 16 and 16a): the Linux bridge as a native
//! AfriSovera ring-3 program, spawned by spawn_pair with FPROC (0), CHAN (1) and the bundle (2, mapped read-only at
//! the start of its map area). It checks the bundle, loads the program with afri-elf, builds its stack, starts it,
//! and answers its calls with `calls::handle` until it ends. No writable statics: all state is on this stack.
//!
//! Arguments: stage 0 reads them from the bundle file `daraja/argv` (NUL-separated, argv[0] first), which the cloud
//! job writes when it packs the bundle; the program itself is `daraja/argv`'s argv[0], looked up in the bundle. An
//! argument path from the shell's `linux <name> [args]` is its own small 7.7 addition, planned with the test build.

use crate::sys;
use core::arch::global_asm;
use core::ops::Range;
use daraja_linux::{bundle, calls, cpio, fs, limit, mem, stack};

const USER_BASE: u64 = 0x0000_0100_0000_0000;
/// Where the kernel maps the bundle (proc.rs MAP_LO: USER_BASE + 1 GiB).
const BUNDLE_AT: u64 = USER_BASE + 0x4000_0000;
/// Where the program may lie: the first GiB of the user slot, below the map area (the library's FOREIGN_AREA, which
/// fuzz-host's afri_elf target parses under too).
const AREA: Range<u64> = daraja_linux::FOREIGN_AREA;
const _: () = assert!(AREA.start == USER_BASE && AREA.end == BUNDLE_AT);
/// The program's stack: 1 MiB ending just below the map area, with an unmapped page above it.
const STACK_TOP: u64 = USER_BASE + 0x3FFF_F000;
const STACK_LEN: u64 = 1 << 20;
const PAGE: u64 = 4096;
/// Canonical non-overlapping load biases for `ET_DYN` main programs, `PT_INTERP`, and pre-loaded `.so` libraries.
const MAIN_BIAS: u64 = USER_BASE + 0x0040_0000;
const INTERP_BIAS: u64 = USER_BASE + 0x2000_0000;
const SO_BIAS_BASE: u64 = USER_BASE + 0x2200_0000;
const MAX_SHARED_LIBS: usize = mem::MAX_PRELOADED_LIBS;
const MAX_SO_DEPTH: u8 = 4;

// ------------------------------------------------------------------------------------------------- console --
fn puts(s: &[u8]) {
    for &c in s {
        sys::putc(c);
    }
}
fn hex(v: u64) {
    puts(b"0x");
    let mut started = false;
    for i in (0..16).rev() {
        let d = ((v >> (i * 4)) & 0xF) as u8;
        if d != 0 || started || i == 0 {
            started = true;
            sys::putc(if d < 10 { b'0' + d } else { b'a' + d - 10 });
        }
    }
}
fn dec(v: u64) {
    let mut b = [0u8; 20];
    let mut n = 0;
    let mut x = v;
    loop {
        b[n] = b'0' + (x % 10) as u8;
        n += 1;
        x /= 10;
        if x == 0 {
            break;
        }
    }
    for i in (0..n).rev() {
        sys::putc(b[i]);
    }
}
fn fail(why: &[u8]) -> ! {
    puts(b"[daraja] bridge stopped: ");
    puts(why);
    sys::putc(b'\n');
    let _ = sys::fproc_kill(127);
    sys::exit(1)
}

// ----------------------------------------------------------------------------------------------------- host --
/// The kernel as `calls::Host`: the program's memory through fproc_read and fproc_write, its output as console
/// lines `[daraja] out1 <hex bytes>` (exact bytes for the cloud job), its FS base through fproc_set_tls.
/// `real0_ns` and `mono0_ns`: call 78 (`time_now`, handle 3) and call 79 (`clock_monotonic`), both read once at start;
/// realtime is `real0_ns` plus the monotonic time since, so it moves smoothly and never steps back within a run.
struct Kernel {
    real0_ns: u64,
    mono0_ns: u64,
    app_work: bool,
}
impl Kernel {
    fn new() -> Kernel {
        let mono0_ns = sys::clock_monotonic();
        let real0_ns = match sys::time_now() {
            Ok((sec, ns, _flags)) => sec.saturating_mul(1_000_000_000).saturating_add(ns as u64),
            Err(_) => 0,
        };
        let mut probe = [0u8; 64];
        let app_work = sys::vfs_list(b"", &mut probe).is_ok();
        Kernel { real0_ns, mono0_ns, app_work }
    }
}

#[inline(never)]
fn map_sys_vfs_err(e: sys::Errno) -> calls::VfsErr {
    match e {
        sys::E_BADHANDLE => calls::VfsErr::NoHandle,
        sys::E_PERM => calls::VfsErr::Perm,
        sys::E_INVAL | sys::E_TOOBIG => calls::VfsErr::Inval,
        sys::E_NOENT => calls::VfsErr::NoEnt,
        sys::E_NOTFILE => calls::VfsErr::NotFile,
        sys::E_NOTEMPTY => calls::VfsErr::NotEmpty,
        sys::E_ROFS => calls::VfsErr::RoFs,
        sys::E_NOSPC => calls::VfsErr::NoSpc,
        _ => calls::VfsErr::Io,
    }
}
#[inline(never)]
fn work_res(r: sys::R) -> Result<usize, calls::VfsErr> {
    r.map(|n| n as usize).map_err(map_sys_vfs_err)
}
impl calls::Host for Kernel {
    fn read_mem(&mut self, addr: u64, buf: &mut [u8]) -> Result<(), ()> {
        if buf.is_empty() {
            return Ok(());
        }
        sys::fproc_read(addr, buf).map(|_| ()).map_err(|_| ())
    }
    fn write_mem(&mut self, addr: u64, buf: &[u8]) -> Result<(), ()> {
        if buf.is_empty() {
            return Ok(());
        }
        sys::fproc_write(addr, buf).map(|_| ()).map_err(|_| ())
    }
    fn out(&mut self, fd: u8, bytes: &[u8]) {
        puts(if fd == 1 { b"[daraja] out1 " } else { b"[daraja] out2 " });
        for &b in bytes {
            let d = |x: u8| if x < 10 { b'0' + x } else { b'a' + x - 10 };
            sys::putc(d(b >> 4));
            sys::putc(d(b & 0xF));
        }
        sys::putc(b'\n');
    }
    fn set_fs(&mut self, value: u64) -> Result<(), ()> {
        sys::fproc_set_tls(0, value).map(|_| ()).map_err(|_| ())
    }
    fn mono_ns(&mut self) -> u64 {
        sys::clock_monotonic()
    }
    fn real_ns(&mut self) -> u64 {
        self.real0_ns.saturating_add(sys::clock_monotonic().saturating_sub(self.mono0_ns))
    }
    fn sleep_ms(&mut self, ms: u64) {
        sys::sleep_ms(ms)
    }
    fn note(&mut self, line: &[u8]) {
        puts(line);
        sys::putc(b'\n');
    }
    fn random_fill(&mut self, buf: &mut [u8]) -> Result<(), calls::RandomErr> {
        match sys::random_fill(buf) {
            Ok(_) => Ok(()),
            Err(sys::E_NOSOURCE) => Err(calls::RandomErr::NoSource),
            Err(_) => Err(calls::RandomErr::Fault),
        }
    }
    fn wipe_secret(&mut self, buf: &mut [u8]) {
        for b in buf.iter_mut() {
            // SAFETY: `b` is a valid exclusive reference in `buf`; volatile write wipes the stack buffer.
            unsafe { core::ptr::write_volatile(b, 0) };
        }
        core::sync::atomic::compiler_fence(core::sync::atomic::Ordering::SeqCst);
    }
    fn has_app_work(&mut self) -> bool {
        self.app_work
    }
    fn work_stat(&mut self, rel: &[u8]) -> Result<u64, calls::VfsErr> {
        sys::vfs_stat(rel).map_err(map_sys_vfs_err)
    }
    fn work_read(&mut self, rel: &[u8], off: u64, buf: &mut [u8]) -> Result<usize, calls::VfsErr> {
        work_res(sys::vfs_read(rel, off, buf))
    }
    fn work_write_at(&mut self, rel: &[u8], off: u64, buf: &[u8]) -> Result<usize, calls::VfsErr> {
        work_res(sys::vfs_write_at(rel, off, buf))
    }
    fn work_delete(&mut self, rel: &[u8]) -> Result<(), calls::VfsErr> {
        work_res(sys::vfs_delete(rel)).map(|_| ())
    }
    fn work_list(&mut self, rel: &[u8], buf: &mut [u8]) -> Result<usize, calls::VfsErr> {
        work_res(sys::vfs_list(rel, buf))
    }
    fn work_mkdir(&mut self, rel: &[u8]) -> Result<(), calls::VfsErr> {
        work_res(sys::vfs_mkdir(rel)).map(|_| ())
    }
    fn work_rename(&mut self, old_rel: &[u8], new_rel: &[u8]) -> Result<(), calls::VfsErr> {
        work_res(sys::vfs_rename(old_rel, new_rel)).map(|_| ())
    }
}

/// The program's pages through the kernel (AFR-0001 7.7 as amended for L1.1): fresh RW pages, then protect.
impl mem::Mapper for Kernel {
    fn map(&mut self, addr: u64, len: u64) -> Result<(), ()> {
        sys::fproc_map(addr, len, sys::PROT_RW).map(|_| ()).map_err(|_| ())
    }
    fn unmap(&mut self, addr: u64, len: u64) -> Result<(), ()> {
        sys::fproc_unmap(addr, len).map(|_| ()).map_err(|_| ())
    }
    fn protect(&mut self, addr: u64, len: u64, prot: u64) -> Result<(), ()> {
        sys::fproc_protect(addr, len, prot).map(|_| ()).map_err(|_| ())
    }
    fn write(&mut self, addr: u64, data: &[u8]) -> Result<(), ()> {
        let mut off = 0usize;
        while off < data.len() {
            let chunk = (data.len() - off).min(64 * 1024);
            sys::fproc_write(addr + off as u64, &data[off..off + chunk]).map_err(|_| ())?;
            off += chunk;
        }
        Ok(())
    }
}

/// Lazy VMO-backed writable arena for `/tmp` and `/work` (one VMO handle, created on first write).
struct VmoArena(Option<&'static mut [u8]>);

impl fs::Arena for VmoArena {
    fn get(&mut self) -> Option<&mut [u8]> {
        self.0.as_deref_mut()
    }
    fn ensure(&mut self, min_bytes: usize) -> Option<&mut [u8]> {
        if self.0.is_none() {
            let page = PAGE as usize;
            let sz = ((min_bytes + page - 1) & !(page - 1)) as u64;
            let h = sys::vmo_create(sz).ok()?;
            let at = sys::vmo_map(h, sz).ok()?;
            // SAFETY: vmo_map(h, sz) mapped `sz` writable zeroed bytes at `at` for this bridge's lifetime.
            let slice = unsafe { core::slice::from_raw_parts_mut(at as *mut u8, sz as usize) };
            self.0 = Some(slice);
        }
        self.0.as_deref_mut()
    }
}

// ----------------------------------------------------------------------------------------------- the bundle --
fn the_bundle() -> &'static [u8] {
    let mut h = [0u8; bundle::HEADER];
    // SAFETY: the kernel maps at least one page of the bundle at BUNDLE_AT before this program starts (spawn_pair's
    // Bundle grant), read-only; 48 bytes are inside that page.
    unsafe { core::ptr::copy_nonoverlapping(BUNDLE_AT as *const u8, h.as_mut_ptr(), bundle::HEADER) };
    let hdr = match bundle::check(&h) {
        Ok(hdr) => hdr,
        Err(bundle::Refused::BadMagic) => fail(b"bundle refused: not DARAJA02"),
        Err(bundle::Refused::ReservedNotZero) => fail(b"bundle refused: reserved header bytes not 0"),
        Err(bundle::Refused::LengthPastMapping) => fail(b"bundle refused: the archive is longer than its mapping"),
    };
    // SAFETY: bundle::check proved 48 + archive_len fits in the pages the kernel mapped from BUNDLE_AT, and the
    // mapping is read-only and lives as long as this process.
    let ar = unsafe {
        core::slice::from_raw_parts((BUNDLE_AT + bundle::HEADER as u64) as *const u8, hdr.archive_len)
    };
    if cpio::check(ar).is_err() {
        fail(b"bundle refused: the cpio archive is damaged");
    }
    ar
}

// ---------------------------------------------------------------------------------------------- loading --
fn parse_elf_with(file: &[u8], bias: u64, is_interp: bool, shared: bool) -> afri_elf::Image {
    let res = if shared {
        daraja_linux::afri_elf::parse_rebased_shared(file, AREA, bias)
    } else {
        afri_elf::parse_rebased(file, AREA, bias)
    };
    match res {
        Ok(img) => img,
        // a PT_LOAD segment below the foreign area, usually a program linked at Linux's 0x400000 (ET_EXEC as such is
        // fine: our own builds are ET_EXEC linked high). The low range needs the upper-half kernel first
        // (COMPAT_LOW_TIB_PLAN 6; the architect's wording)
        Err(afri_elf::Error::OutsideArea) => fail(b"this program needs fixed addresses below 1 TiB; not supported yet"),
        // a segment ending above the foreign area (the architect, 21 Nov: "below 1 TiB" would be wrong there)
        Err(afri_elf::Error::AboveArea) => {
            fail(b"this program needs addresses outside the area AfriSovera gives programs; not supported")
        }
        Err(afri_elf::Error::BadInterp) => fail(b"invalid or unsafe PT_INTERP header (afri-elf refused it)"),
        Err(afri_elf::Error::BadBias) if is_interp => fail(b"interpreter must be ET_DYN (afri-elf refused it)"),
        Err(_) => fail(if is_interp {
            b"the interpreter is not a valid x86-64 ET_DYN ELF inside the foreign area"
        } else {
            b"the program is not a valid x86-64 executable inside the foreign area (afri-elf refused it)"
        }),
    }
}

fn parse_elf(file: &[u8], bias: u64, is_interp: bool) -> afri_elf::Image {
    parse_elf_with(file, bias, is_interp, false)
}

fn parse_shared_elf(file: &[u8], bias: u64) -> afri_elf::Image {
    parse_elf_with(file, bias, false, true)
}

fn map_image(file: &[u8], img: &afri_elf::Image) {
    for s in img.segments() {
        let pages = s.pages();
        let len = pages.end - pages.start;
        if sys::fproc_map(pages.start, len, sys::PROT_RW).is_err() {
            fail(b"fproc_map refused a segment");
        }
        // the file bytes; the rest of the segment is already zero (fproc_map gives zeroed frames)
        let bytes = &file[s.offset as usize..(s.offset + s.filesz) as usize];
        let mut done = 0usize;
        while done < bytes.len() {
            let k = (bytes.len() - done).min(64 * 1024);
            if sys::fproc_write(s.vaddr + done as u64, &bytes[done..done + k]).is_err() {
                fail(b"fproc_write refused a segment's bytes");
            }
            done += k;
        }
        // the seal: write dropped from every segment that is not writable; execute only where the file says
        let prot = if s.flags & afri_elf::PF_X != 0 {
            Some(sys::PROT_RX)
        } else if s.flags & afri_elf::PF_W == 0 {
            Some(sys::PROT_R)
        } else {
            None
        };
        if let Some(p) = prot {
            if sys::fproc_protect(pages.start, len, p).is_err() {
                fail(b"fproc_protect refused a segment's seal");
            }
        }
    }
}

fn register_segments(memory: &mut mem::Memory, img: &afri_elf::Image) {
    for s in img.segments() {
        let p = s.pages();
        let prot = if s.flags & afri_elf::PF_X != 0 {
            mem::PROT_READ | mem::PROT_EXEC
        } else if s.flags & afri_elf::PF_W != 0 {
            mem::PROT_READ | mem::PROT_WRITE
        } else {
            mem::PROT_READ
        };
        if !memory.known(p.start, p.end - p.start, prot) {
            fail(b"memory map table full");
        }
    }
}

fn is_interp_alias(soname: &[u8]) -> bool {
    soname == b"ld-musl-x86_64.so.1" || soname == b"libc.musl-x86_64.so.1" || soname == b"libc.so"
}

fn align_up_2m(addr: u64) -> Option<u64> {
    addr.checked_add(0x1F_FFFF).map(|v| v & !0x1F_FFFFu64)
}

fn record_preloaded(preloaded: &mut mem::PreloadedLibs, path: &[u8], ino: u64, img: &afri_elf::Image) {
    let segs = img.segments();
    let (Some(first), Some(last)) = (segs.first(), segs.last()) else {
        fail(b"shared library has no segments");
    };
    let base = first.pages().start;
    let span = last.pages().end.saturating_sub(base);
    let mut lib = mem::PreloadedLib {
        ino,
        path_hash: mem::hash_path(path),
        base,
        span,
        segs: [mem::PreloadedSeg::default(); mem::MAX_PRELOADED_SEGS],
        seg_count: 0,
    };
    for s in segs {
        if lib.seg_count >= mem::MAX_PRELOADED_SEGS {
            fail(b"shared library exceeds segment limit");
        }
        let p = s.pages();
        let prot = if s.flags & afri_elf::PF_X != 0 {
            mem::PROT_READ | mem::PROT_EXEC
        } else if s.flags & afri_elf::PF_W != 0 {
            mem::PROT_READ | mem::PROT_WRITE
        } else {
            mem::PROT_READ
        };
        lib.segs[lib.seg_count] = mem::PreloadedSeg {
            pages_start: p.start,
            pages_end: p.end,
            file_page_off: s.offset & !(PAGE - 1),
            prot,
        };
        lib.seg_count += 1;
    }
    if !preloaded.add(lib) {
        fail(b"too many preloaded shared libraries");
    }
}

#[derive(Clone, Copy)]
struct SoPlan {
    path: [u8; 128],
    path_len: usize,
    depth: u8,
    bias: u64,
    ino: u64,
    file: &'static [u8],
}

impl SoPlan {
    const fn empty() -> Self {
        Self { path: [0u8; 128], path_len: 0, depth: 0, bias: 0, ino: 0, file: &[] }
    }
}

// ---------------------------------------------------------------------------------------------- main --
// The entry: the kernel starts a native program with rsp at its stack top (16-byte aligned). `call` pushes the
// return address, so rust_main starts with rsp 8 off a 16-byte boundary, as the System V ABI expects of any function
// (rustapp's `jmp` does not; COMPAT_STAGE0_PLAN 16a).
global_asm!(
    r#"
.section .text.entry
.global _start
_start:
    and rsp, -16
    call rust_main
    ud2
"#
);

#[inline(never)]
fn start_guest(ar: &'static [u8]) -> (bool, mem::Memory, mem::PreloadedLibs) {
    // argv from daraja/argv: NUL-separated, argv[0] is the program's path in the bundle
    let Some(cpio::Entry::File(argv_raw)) = cpio::find(ar, b"daraja/argv") else { fail(b"no daraja/argv in the bundle") };
    let mut args: [&[u8]; 16] = [&[]; 16];
    let mut argc = 0usize;
    for a in argv_raw.split(|&c| c == 0).filter(|a| !a.is_empty()) {
        if argc == args.len() {
            fail(b"more than 16 arguments");
        }
        args[argc] = a;
        argc += 1;
    }
    if argc == 0 {
        fail(b"daraja/argv is empty");
    }
    let mut norm = [0u8; 4096];
    let Some(path) = cpio::normalise(args[0], &mut norm) else { fail(b"argv[0] leaves the bundle") };
    let Some(cpio::Entry::File(file)) = cpio::find(ar, path) else { fail(b"argv[0] is not a file in the bundle") };

    let main_bias = if afri_elf::is_dyn(file) { MAIN_BIAS } else { 0 };
    let img = parse_elf(file, main_bias, false);

    let interp_pair = if let Some(interp_raw) = img.interp() {
        let Some(interp_path) = cpio::normalise(interp_raw, &mut norm) else {
            fail(b"PT_INTERP leaves the bundle");
        };
        let Some(cpio::Entry::File(interp_file)) = cpio::find(ar, interp_path) else {
            fail(b"PT_INTERP interpreter is not a file in the bundle");
        };
        let interp_img = parse_elf(interp_file, INTERP_BIAS, true);
        if interp_img.etype != afri_elf::ElfType::Dyn || interp_img.interp().is_some() {
            fail(b"interpreter must be ET_DYN without PT_INTERP");
        }
        Some((interp_file, interp_img))
    } else {
        None
    };

    // Enforce address-space non-overlap before mapping any segments (Condition 2.2).
    let mmap_floor = STACK_TOP - STACK_LEN - PAGE;
    let main_end_page = img.segments().iter().map(|s| s.pages().end).max().unwrap_or(AREA.start);
    if main_end_page > mmap_floor {
        fail(b"main image reaches the stack guard");
    }
    let mut seg_total = img.segments().len() + 1;
    if let Some((_, ref interp_img)) = interp_pair {
        if main_end_page.saturating_add(mem::BRK_MAX) > INTERP_BIAS {
            fail(b"main image plus brk cap overlaps INTERP_BIAS");
        }
        let interp_end_page = interp_img.segments().iter().map(|s| s.pages().end).max().unwrap_or(INTERP_BIAS);
        if interp_end_page > mmap_floor {
            fail(b"interpreter reaches the stack guard");
        }
        if interp_end_page >= SO_BIAS_BASE {
            fail(b"interpreter overlaps SO_BIAS_BASE");
        }
        seg_total += interp_img.segments().len();
    } else if img.etype == afri_elf::ElfType::Dyn && main_end_page.saturating_add(mem::BRK_MAX) > mmap_floor {
        fail(b"static-PIE image plus brk cap reaches the stack guard");
    }

    // Stage L2b: Breadth-first DT_NEEDED resolution strictly inside bundle `lib/<soname>`.
    let mut plans = [SoPlan::empty(); MAX_SHARED_LIBS];
    let mut plan_count = 0usize;
    let mut next_so_bias = SO_BIAS_BASE;
    let has_interp = interp_pair.is_some();

    let enqueue_needed = |needed_list: &[&[u8]],
                          depth: u8,
                          plans: &mut [SoPlan; MAX_SHARED_LIBS],
                          plan_count: &mut usize,
                          next_so_bias: &mut u64,
                          seg_total: &mut usize| {
        for &soname in needed_list {
            if is_interp_alias(soname) {
                if !has_interp {
                    fail(b"DT_NEEDED libc requires PT_INTERP");
                }
                continue;
            }
            if 4 + soname.len() > 128 {
                fail(b"DT_NEEDED soname too long");
            }
            let mut so_path = [0u8; 128];
            so_path[..4].copy_from_slice(b"lib/");
            so_path[4..4 + soname.len()].copy_from_slice(soname);
            let so_len = 4 + soname.len();
            if plans[..*plan_count].iter().any(|p| p.path[..p.path_len] == so_path[..so_len]) {
                continue;
            }
            if depth > MAX_SO_DEPTH {
                fail(b"DT_NEEDED depth exceeds MAX_SO_DEPTH");
            }
            if *plan_count >= MAX_SHARED_LIBS {
                fail(b"DT_NEEDED exceeds MAX_SHARED_LIBS");
            }
            let Some(cpio::Entry::File(so_file)) = cpio::find(ar, &so_path[..so_len]) else {
                fail(b"DT_NEEDED shared library missing in bundle /lib");
            };
            let Some(so_stat) = cpio::find_stat(ar, &so_path[..so_len]) else {
                fail(b"DT_NEEDED shared library stat missing");
            };
            if *next_so_bias >= mmap_floor {
                fail(b"shared library bias reaches the stack guard");
            }
            let so_img = parse_shared_elf(so_file, *next_so_bias);
            if so_img.etype != afri_elf::ElfType::Dyn || so_img.interp().is_some() {
                fail(b"shared library must be ET_DYN without PT_INTERP");
            }
            let so_end_page = so_img.segments().iter().map(|s| s.pages().end).max().unwrap_or(*next_so_bias);
            if so_end_page > mmap_floor {
                fail(b"shared library reaches the stack guard");
            }
            *seg_total += so_img.segments().len();
            if *seg_total > mem::MAX_MAPS {
                fail(b"too many initial segments for memory map table");
            }
            plans[*plan_count] = SoPlan {
                path: so_path,
                path_len: so_len,
                depth,
                bias: *next_so_bias,
                ino: so_stat.ino,
                file: so_file,
            };
            *plan_count += 1;
            let Some(step) = so_end_page.checked_add(PAGE).and_then(align_up_2m) else {
                fail(b"shared library bias overflow");
            };
            *next_so_bias = step;
        }
    };

    let mut needed_buf = [&[][..]; afri_elf::MAX_NEEDED];
    let n_main = match daraja_linux::afri_elf::dynamic_needed(file, &img, &mut needed_buf) {
        Ok(n) => n,
        Err(_) => fail(b"invalid PT_DYNAMIC / DT_NEEDED table (afri-elf refused it)"),
    };
    enqueue_needed(&needed_buf[..n_main], 1, &mut plans, &mut plan_count, &mut next_so_bias, &mut seg_total);

    if let Some((interp_file, ref interp_img)) = interp_pair {
        let mut interp_needed = [&[][..]; afri_elf::MAX_NEEDED];
        let n_interp = match daraja_linux::afri_elf::dynamic_needed(interp_file, interp_img, &mut interp_needed) {
            Ok(n) => n,
            Err(_) => fail(b"invalid interpreter PT_DYNAMIC / DT_NEEDED table"),
        };
        enqueue_needed(&interp_needed[..n_interp], 1, &mut plans, &mut plan_count, &mut next_so_bias, &mut seg_total);
    }

    let mut head = 0usize;
    while head < plan_count {
        let cur = plans[head];
        let cur_img = parse_shared_elf(cur.file, cur.bias);
        let mut child_needed = [&[][..]; afri_elf::MAX_NEEDED];
        let n_child = match daraja_linux::afri_elf::dynamic_needed(cur.file, &cur_img, &mut child_needed) {
            Ok(n) => n,
            Err(_) => fail(b"invalid shared library PT_DYNAMIC / DT_NEEDED table"),
        };
        enqueue_needed(
            &child_needed[..n_child],
            cur.depth + 1,
            &mut plans,
            &mut plan_count,
            &mut next_so_bias,
            &mut seg_total,
        );
        head += 1;
    }

    if seg_total > mem::MAX_MAPS {
        fail(b"too many initial segments for memory map table");
    }

    map_image(file, &img);
    if let Some((interp_file, ref interp_img)) = interp_pair {
        map_image(interp_file, interp_img);
    }

    // the program's memory (L1.1 / L2a / L2b): brk from the end of the main image, mmap regions below stack guard
    let mut memory = mem::Memory::new(AREA.start, main_end_page, mmap_floor);
    register_segments(&mut memory, &img);
    if let Some((_, ref interp_img)) = interp_pair {
        register_segments(&mut memory, interp_img);
    }

    let mut preloaded = mem::PreloadedLibs::new();
    for p in &plans[..plan_count] {
        let so_img = parse_shared_elf(p.file, p.bias);
        map_image(p.file, &so_img);
        register_segments(&mut memory, &so_img);
        record_preloaded(&mut preloaded, &p.path[..p.path_len], p.ino, &so_img);
    }

    // the stack: 1 MiB, RW, never executable; its top page built here and written in
    if sys::fproc_map(STACK_TOP - STACK_LEN, STACK_LEN, sys::PROT_RW).is_err() {
        fail(b"fproc_map refused the stack");
    }
    let mut top = [0u8; PAGE as usize];
    let random: [u8; 16] = {
        let mut h = [0u8; bundle::HEADER];
        // SAFETY: as in the_bundle (the header was checked there).
        unsafe { core::ptr::copy_nonoverlapping(BUNDLE_AT as *const u8, h.as_mut_ptr(), bundle::HEADER) };
        let mut r = [0u8; 16];
        r.copy_from_slice(&h[16..32]);
        r
    };
    let (at_base, start_rip) = match interp_pair {
        Some((_, ref interp_img)) => (INTERP_BIAS, interp_img.entry),
        None => (0, img.entry),
    };
    let mut envs: [&[u8]; 16] = [&[]; 16];
    let mut envc = 0usize;
    let mut has_ld_path = false;
    if let Some(cpio::Entry::File(env_raw)) = cpio::find(ar, b"daraja/env") {
        for e in env_raw.split(|&c| c == 0).filter(|e| !e.is_empty()) {
            if envc == envs.len() {
                break;
            }
            if e.starts_with(b"LD_LIBRARY_PATH=") {
                has_ld_path = true;
            }
            envs[envc] = e;
            envc += 1;
        }
    }
    if !has_ld_path && has_interp && envc < envs.len() {
        envs[envc] = b"LD_LIBRARY_PATH=/lib";
        envc += 1;
    }
    let aux = stack::Aux { phdr: img.phdr_vaddr, phent: img.phent, phnum: img.phnum, entry: img.entry, base: at_base };
    let sp = match stack::build(&mut top, STACK_TOP, &args[..argc], &envs[..envc], &aux, &random) {
        Ok(sp) => sp,
        Err(_) => fail(b"the arguments do not fit in the stack's top page"),
    };
    if sys::fproc_write(STACK_TOP - PAGE, &top).is_err() {
        fail(b"fproc_write refused the stack");
    }
    if sys::fproc_start(start_rip, sp).is_err() {
        fail(b"fproc_start refused");
    }

    let trace = cpio::find(ar, b"daraja/trace").is_some();
    if !memory.known(STACK_TOP - STACK_LEN, STACK_LEN, mem::PROT_READ | mem::PROT_WRITE) {
        fail(b"memory map table full");
    }
    (trace, memory, preloaded)
}

#[no_mangle]
pub extern "C" fn rust_main() -> ! {
    let ar = the_bundle();
    let (trace, mut memory, preloaded) = start_guest(ar);
    let mut arena = VmoArena(None);
    let mut files = calls::Files::new(ar, &mut arena);
    files.set_preloaded(preloaded);
    let mut host = Kernel::new();
    let mut msg = [0u8; 96];
    // `[daraja] unknown call <n>`: the first few per number, then one summary line per number at the end
    let mut unknown = limit::Limit::new();
    loop {
        match sys::wait_one() {
            Ok(s) if s & sys::SIG_READABLE != 0 => {}
            _ => {
                // PEER_CLOSED: the program has ended and its last message was read
                not_shown(&mut unknown);
                sys::exit(0)
            }
        }
        if sys::channel_read(&mut msg).is_err() {
            continue;
        }
        let kind = u16::from_le_bytes([msg[2], msg[3]]);
        let word = |at: usize| u64::from_le_bytes(msg[at..at + 8].try_into().unwrap_or([0; 8]));
        let (seq, nr) = (word(8), word(16));
        match kind {
            1 => {
                let a = [word(24), word(32), word(40), word(48), word(56), word(64)];
                if trace {
                    puts(b"[daraja] call ");
                    dec(nr);
                    sys::putc(b'\n');
                }
                let (rk, value) = match calls::handle(&mut host, &mut files, &mut memory, nr, a) {
                    calls::Action::Ret(v) => {
                        if v == -calls::ENOSYS && unknown.note(nr) == limit::Say::Show {
                            puts(b"[daraja] unknown call ");
                            dec(nr);
                            sys::putc(b'\n');
                        }
                        (1u16, v as u64)
                    }
                    calls::Action::Exit(code) => {
                        not_shown(&mut unknown);
                        puts(b"[daraja] exit ");
                        dec(code);
                        sys::putc(b'\n');
                        (2u16, code)
                    }
                };
                let mut r = [0u8; 24];
                r[0..2].copy_from_slice(&1u16.to_le_bytes());
                r[2..4].copy_from_slice(&rk.to_le_bytes());
                r[8..16].copy_from_slice(&seq.to_le_bytes());
                r[16..24].copy_from_slice(&value.to_le_bytes());
                let _ = sys::channel_write(&r);
            }
            2 => {
                // FAULT: Linux's shell reports 128 + the signal (section 16a)
                let sig = match nr {
                    13 | 14 => 11, // general protection, page fault: SIGSEGV
                    6 => 4,        // invalid opcode: SIGILL
                    0 => 8,        // divide error: SIGFPE
                    3 => 5,        // breakpoint: SIGTRAP
                    _ => 11,
                };
                not_shown(&mut unknown);
                puts(b"[daraja] exit ");
                dec(128 + sig);
                puts(b" (fault, vector ");
                dec(nr);
                puts(b")\n");
            }
            // EXITED: the exit line went out with the EXIT reply; a program killed instead (fproc_kill, the kernel's
            // clean-up) still gets its summary here. take() gives each count once, so nothing prints twice.
            _ => not_shown(&mut unknown),
        }
    }
}

/// The summary lines of the unknown-call limit: one per number whose lines were cut, then one for the rest. Each
/// count is given once, so a later call prints only what came after.
fn not_shown(l: &mut limit::Limit) {
    while let Some((nr, n)) = l.take() {
        match nr {
            Some(nr) => {
                puts(b"[daraja] unknown call ");
                dec(nr);
                puts(b": ");
            }
            None => puts(b"[daraja] unknown calls of other numbers: "),
        }
        dec(n as u64);
        puts(b" more not shown\n");
    }
}

#[panic_handler]
fn panic(_: &core::panic::PanicInfo) -> ! {
    fail(b"panic")
}

// keep `hex` for the debug lines a later step adds
#[allow(dead_code)]
fn _keep() {
    hex(0);
}
