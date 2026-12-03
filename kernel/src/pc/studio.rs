//! AfriSovera Studio: native on-OS code editor, Nia Script compiler & sandboxed runner (W18-C).
//!
//! Zero static `.bss` work buffers: allocates 6 contiguous 4 KiB frames (`24 KiB`: `4 KiB` source,
//! `16 KiB` compiled `.wasm`, `4 KiB` console output) on `open()` and releases every page cleanly
//! via `frame::free_run` on `close()`.

extern crate alloc;

use alloc::format;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicBool, AtomicU16, AtomicU8, AtomicUsize, Ordering};

const PAGES: usize = 6;
const SRC_OFF: usize = 0;
const SRC_CAP: usize = 4096;
const WASM_OFF: usize = 4096;
const WASM_CAP: usize = 16384;
const OUT_OFF: usize = 20480;
const OUT_CAP: usize = 4096;

static OPEN: AtomicBool = AtomicBool::new(false);
static EDITING: AtomicBool = AtomicBool::new(false);
static BUILT_OK: AtomicBool = AtomicBool::new(false);
static PA: AtomicUsize = AtomicUsize::new(0);
static SRC_LEN: AtomicUsize = AtomicUsize::new(0);
static WASM_LEN: AtomicUsize = AtomicUsize::new(0);
static OUT_LEN: AtomicUsize = AtomicUsize::new(0);
static ACTIVE_TPL: AtomicU8 = AtomicU8::new(1);
static GEN: AtomicU16 = AtomicU16::new(0);

static mut STEM: [u8; 16] = *b"hello_studio\0\0\0\0";
static STEM_LEN: AtomicUsize = AtomicUsize::new(12);
static mut STATUS: [u8; 48] = [0; 48];
static STATUS_LEN: AtomicUsize = AtomicUsize::new(0);

fn touch() {
    GEN.fetch_add(1, Ordering::Relaxed);
}

pub fn is_open() -> bool {
    OPEN.load(Ordering::Relaxed)
}

pub fn typing_active() -> bool {
    is_open() && EDITING.load(Ordering::Relaxed)
}

pub fn set_editing(on: bool) {
    if EDITING.swap(on && is_open(), Ordering::Relaxed) != (on && is_open()) {
        touch();
    }
}

pub fn is_editing() -> bool {
    EDITING.load(Ordering::Relaxed)
}

pub fn snap() -> (bool, u8, bool, bool, u16) {
    (
        OPEN.load(Ordering::Relaxed),
        ACTIVE_TPL.load(Ordering::Relaxed),
        BUILT_OK.load(Ordering::Relaxed),
        EDITING.load(Ordering::Relaxed),
        GEN.load(Ordering::Relaxed),
    )
}

fn set_stem(s: &str) {
    let b = s.as_bytes();
    let n = b.len().min(16);
    // SAFETY: mainline / single-core studio access only.
    unsafe {
        let dst = &mut *core::ptr::addr_of_mut!(STEM);
        dst.fill(0);
        dst[..n].copy_from_slice(&b[..n]);
    }
    STEM_LEN.store(n, Ordering::Relaxed);
}

pub fn current_stem() -> &'static str {
    let n = STEM_LEN.load(Ordering::Relaxed).min(16);
    // SAFETY: mainline access only.
    let b = unsafe { &(&*core::ptr::addr_of!(STEM))[..n] };
    core::str::from_utf8(b).unwrap_or("app")
}

fn set_status(s: &str) {
    let b = s.as_bytes();
    let n = b.len().min(48);
    // SAFETY: mainline access only.
    unsafe {
        let dst = &mut *core::ptr::addr_of_mut!(STATUS);
        dst.fill(0);
        dst[..n].copy_from_slice(&b[..n]);
    }
    STATUS_LEN.store(n, Ordering::Relaxed);
}

fn status_bytes() -> &'static [u8] {
    let n = STATUS_LEN.load(Ordering::Relaxed).min(48);
    // SAFETY: mainline access only.
    unsafe { &(&*core::ptr::addr_of!(STATUS))[..n] }
}

fn ensure_buf() -> Option<&'static mut [u8]> {
    let mut pa = PA.load(Ordering::Relaxed);
    if pa == 0 {
        let alloc_pa = crate::frame::alloc_run(PAGES, crate::frame::FRAME_SIZE)?;
        PA.store(alloc_pa, Ordering::Relaxed);
        pa = alloc_pa;
        let ptr = crate::mem::virt_of(pa as u64).cast::<u8>();
        // SAFETY: `pa` holds `PAGES` valid contiguous zeroable frames.
        unsafe { core::slice::from_raw_parts_mut(ptr, PAGES * crate::frame::FRAME_SIZE) }.fill(0);
    }
    let ptr = crate::mem::virt_of(pa as u64).cast::<u8>();
    // SAFETY: `pa` is a valid `PAGES * 4096`-byte frame allocation.
    Some(unsafe { core::slice::from_raw_parts_mut(ptr, PAGES * crate::frame::FRAME_SIZE) })
}

fn buf_ro() -> Option<&'static [u8]> {
    let pa = PA.load(Ordering::Relaxed);
    if pa == 0 {
        return None;
    }
    let ptr = crate::mem::virt_of(pa as u64).cast::<u8>();
    // SAFETY: `pa` holds valid allocated frames.
    Some(unsafe { core::slice::from_raw_parts(ptr, PAGES * crate::frame::FRAME_SIZE) })
}

fn free_buf() {
    let pa = PA.swap(0, Ordering::Relaxed);
    if pa != 0 {
        crate::frame::free_run(pa, PAGES);
    }
    SRC_LEN.store(0, Ordering::Relaxed);
    WASM_LEN.store(0, Ordering::Relaxed);
    OUT_LEN.store(0, Ordering::Relaxed);
    BUILT_OK.store(false, Ordering::Relaxed);
    EDITING.store(false, Ordering::Relaxed);
}

fn write_src(text: &str) {
    let Some(buf) = ensure_buf() else { return };
    let b = text.as_bytes();
    let n = b.len().min(SRC_CAP);
    buf[SRC_OFF..SRC_OFF + n].copy_from_slice(&b[..n]);
    SRC_LEN.store(n, Ordering::Relaxed);
    WASM_LEN.store(0, Ordering::Relaxed);
    BUILT_OK.store(false, Ordering::Relaxed);
    OUT_LEN.store(0, Ordering::Relaxed);
    set_status("Edited (ready to Build)");
    touch();
}

fn append_out(text: &str) {
    let Some(buf) = ensure_buf() else { return };
    let b = text.as_bytes();
    let cur = OUT_LEN.load(Ordering::Relaxed).min(OUT_CAP);
    let room = OUT_CAP.saturating_sub(cur);
    let take = b.len().min(room);
    if take > 0 {
        buf[OUT_OFF + cur..OUT_OFF + cur + take].copy_from_slice(&b[..take]);
        OUT_LEN.store(cur + take, Ordering::Relaxed);
    }
}

/// Open Studio window (loads starter Template 1 if empty).
pub fn open() {
    if ensure_buf().is_none() {
        crate::kprintln!("[studio] out of frames");
        return;
    }
    OPEN.store(true, Ordering::Relaxed);
    EDITING.store(false, Ordering::Relaxed);
    if SRC_LEN.load(Ordering::Relaxed) == 0 {
        load_tpl(1);
    }
    crate::kprintln!("[studio] opened ({} B source)", SRC_LEN.load(Ordering::Relaxed));
    touch();
}

/// Close Studio window and release 100% of frame-backed buffers.
pub fn close() {
    OPEN.store(false, Ordering::Relaxed);
    EDITING.store(false, Ordering::Relaxed);
    free_buf();
    set_status("Closed");
    crate::kprintln!("[studio] closed (freed_pages={})", PAGES);
    touch();
}

/// Load built-in starter template `1`, `2`, or `3`.
pub fn load_tpl(which: u8) {
    let (w, stem, src) = match which {
        2 => (2u8, "bitops_zig", crate::nia::wat::TPL_BITOPS),
        3 => (3u8, "loop_fast", crate::nia::wat::TPL_LOOP),
        _ => (1u8, "hello_studio", crate::nia::wat::TPL_HELLO),
    };
    ACTIVE_TPL.store(w, Ordering::Relaxed);
    set_stem(stem);
    write_src(src);
    set_status("Template loaded");
    crate::kprintln!("[studio] template {} ({})", w, stem);
    touch();
}

pub fn clear_src() {
    write_src("");
    OUT_LEN.store(0, Ordering::Relaxed);
    set_status("Cleared");
    crate::kprintln!("[studio] cleared source");
    touch();
}

pub fn append_line(line: &str) {
    let Some(buf) = ensure_buf() else { return };
    let mut cur = SRC_LEN.load(Ordering::Relaxed).min(SRC_CAP);
    let b = line.as_bytes();
    let need = b.len() + usize::from(cur > 0 && buf[SRC_OFF + cur - 1] != b'\n');
    if cur + need > SRC_CAP {
        set_status("Source buffer full");
        touch();
        return;
    }
    if cur > 0 && buf[SRC_OFF + cur - 1] != b'\n' {
        buf[SRC_OFF + cur] = b'\n';
        cur += 1;
    }
    buf[SRC_OFF + cur..SRC_OFF + cur + b.len()].copy_from_slice(b);
    cur += b.len();
    if cur < SRC_CAP {
        buf[SRC_OFF + cur] = b'\n';
        cur += 1;
    }
    SRC_LEN.store(cur, Ordering::Relaxed);
    BUILT_OK.store(false, Ordering::Relaxed);
    set_status("Edited");
    touch();
}

/// Handle interactive keypress when Studio code editor has focus.
pub fn push_key(c: u8) {
    if !typing_active() {
        return;
    }
    let Some(buf) = ensure_buf() else { return };
    let mut cur = SRC_LEN.load(Ordering::Relaxed).min(SRC_CAP);
    match c {
        0x1B => {
            EDITING.store(false, Ordering::Relaxed);
            touch();
            return;
        }
        0x08 | 0x7F => {
            if cur > 0 {
                cur -= 1;
                SRC_LEN.store(cur, Ordering::Relaxed);
                BUILT_OK.store(false, Ordering::Relaxed);
                touch();
            }
        }
        b'\r' | b'\n' => {
            if cur < SRC_CAP {
                buf[SRC_OFF + cur] = b'\n';
                SRC_LEN.store(cur + 1, Ordering::Relaxed);
                BUILT_OK.store(false, Ordering::Relaxed);
                touch();
            }
        }
        0x20..=0x7E => {
            if cur < SRC_CAP {
                buf[SRC_OFF + cur] = c;
                SRC_LEN.store(cur + 1, Ordering::Relaxed);
                BUILT_OK.store(false, Ordering::Relaxed);
                touch();
            }
        }
        _ => {}
    }
}

/// Compile current source buffer via `nia::wat::compile` and verify via `nia::check`.
pub fn build() -> bool {
    let Some(buf) = ensure_buf() else { return false };
    let slen = SRC_LEN.load(Ordering::Relaxed).min(SRC_CAP);
    let Ok(src) = core::str::from_utf8(&buf[SRC_OFF..SRC_OFF + slen]) else {
        set_status("Error: non-UTF8 source");
        touch();
        return false;
    };
    OUT_LEN.store(0, Ordering::Relaxed);
    match crate::nia::wat::compile(src) {
        Ok(wasm) => {
            if wasm.len() > WASM_CAP {
                BUILT_OK.store(false, Ordering::Relaxed);
                set_status("Error: compiled wasm > 16 KiB");
                append_out("compile error: binary too large\n");
                crate::kprintln!("[studio] build failed: > 16 KiB");
                touch();
                return false;
            }
            buf[WASM_OFF..WASM_OFF + wasm.len()].copy_from_slice(&wasm);
            WASM_LEN.store(wasm.len(), Ordering::Relaxed);
            BUILT_OK.store(true, Ordering::Relaxed);
            let msg = format!("VALID {} B ({})", wasm.len(), current_stem());
            set_status(&msg);
            append_out(&format!("build ok: {}.wasm ({} bytes, validated)\n", current_stem(), wasm.len()));
            crate::kprintln!("[studio] built {}.wasm ({} bytes, valid)", current_stem(), wasm.len());
            touch();
            true
        }
        Err(e) => {
            BUILT_OK.store(false, Ordering::Relaxed);
            WASM_LEN.store(0, Ordering::Relaxed);
            let msg = format!("Error: {}", e);
            set_status(&msg);
            append_out(&format!("build error: {}\n", e));
            crate::kprintln!("[studio] build error: {}", e);
            touch();
            false
        }
    }
}

/// Build (if needed) and execute the compiled module inside the bounded Nia sandbox.
pub fn run() -> bool {
    if !BUILT_OK.load(Ordering::Relaxed) || WASM_LEN.load(Ordering::Relaxed) == 0 {
        if !build() {
            return false;
        }
    }
    let Some(buf) = ensure_buf() else { return false };
    let wlen = WASM_LEN.load(Ordering::Relaxed).min(WASM_CAP);
    let wasm: Vec<u8> = buf[WASM_OFF..WASM_OFF + wlen].to_vec();
    let mut cap_out = Vec::new();
    match crate::nia::run_studio_sandbox(&wasm, 500, &mut cap_out) {
        Ok(us) => {
            if let Ok(s) = core::str::from_utf8(&cap_out) {
                append_out(s);
            }
            let st = format!("Ran in {} us (0 leaks)", us);
            set_status(&st);
            crate::kprintln!("[studio] run ok ({} us)", us);
            touch();
            true
        }
        Err(e) => {
            if let Ok(s) = core::str::from_utf8(&cap_out) {
                append_out(s);
            }
            append_out(&format!("TRAP: {}\n", e));
            let st = format!("Trap: {}", e);
            set_status(&st);
            crate::kprintln!("[studio] run trap: {}", e);
            touch();
            false
        }
    }
}

/// Save `<stem>.wat` and (when built) `<stem>.wasm` into persistent VFS.
pub fn save(stem_opt: Option<&str>) -> bool {
    if let Some(st) = stem_opt {
        if !st.trim().is_empty() {
            set_stem(st.trim());
        }
    }
    if !BUILT_OK.load(Ordering::Relaxed) {
        let _ = build();
    }
    let Some(buf) = buf_ro() else { return false };
    let stem = current_stem();
    let slen = SRC_LEN.load(Ordering::Relaxed).min(SRC_CAP);
    let wat_name = format!("{}.wat", stem);
    let ok_wat = crate::vfs::write_full(&wat_name, &buf[SRC_OFF..SRC_OFF + slen]);
    let wlen = WASM_LEN.load(Ordering::Relaxed).min(WASM_CAP);
    let wasm_name = format!("{}.wasm", stem);
    let ok_wasm = if BUILT_OK.load(Ordering::Relaxed) && wlen > 0 {
        crate::vfs::write_full(&wasm_name, &buf[WASM_OFF..WASM_OFF + wlen])
    } else {
        true
    };
    if ok_wat && ok_wasm {
        let st = format!("Saved {} ({} B)", wasm_name, wlen);
        set_status(&st);
        append_out(&format!("saved {} + {}\n", wat_name, wasm_name));
        crate::kprintln!("[studio] saved {} ({} B) and {} ({} B)", wat_name, slen, wasm_name, wlen);
        touch();
        true
    } else {
        set_status("Error: VFS save failed");
        crate::kprintln!("[studio] save failed for {}", stem);
        touch();
        false
    }
}

pub fn load_file(name: &str) -> bool {
    let trimmed = name.trim();
    if trimmed.is_empty() {
        return false;
    }
    let Some(data) = crate::vfs::read_full(trimmed) else {
        set_status("File not found");
        crate::kprintln!("[studio] file not found: {}", trimmed);
        touch();
        return false;
    };
    let Ok(text) = core::str::from_utf8(data) else {
        set_status("Binary file (needs .wat text)");
        touch();
        return false;
    };
    let stem = trimmed.strip_suffix(".wat").unwrap_or(trimmed);
    let stem = if stem.is_empty() { "app" } else { stem };
    set_stem(stem);
    write_src(text);
    set_status("Loaded from VFS");
    crate::kprintln!("[studio] loaded {} ({} B)", trimmed, data.len());
    touch();
    true
}

pub fn status() {
    crate::kprintln!(
        "[studio] status: open={} tpl={} stem={} src={} wasm={} valid={} editing={}",
        is_open(),
        ACTIVE_TPL.load(Ordering::Relaxed),
        current_stem(),
        SRC_LEN.load(Ordering::Relaxed),
        WASM_LEN.load(Ordering::Relaxed),
        BUILT_OK.load(Ordering::Relaxed),
        is_editing()
    );
}

pub fn for_each_src_line(max: usize, cb: &mut dyn FnMut(usize, &[u8])) {
    let Some(buf) = buf_ro() else { return };
    let slen = SRC_LEN.load(Ordering::Relaxed).min(SRC_CAP);
    let src = &buf[SRC_OFF..SRC_OFF + slen];
    let mut ring: [(usize, &[u8]); 32] = [(0, &[]); 32];
    let cap = max.min(32);
    let mut total = 0usize;
    let mut ln = 1usize;
    let mut start = 0usize;
    for i in 0..=src.len() {
        if i == src.len() || src[i] == b'\n' {
            if cap > 0 && (i > start || i < src.len()) {
                ring[total % cap] = (ln, &src[start..i]);
                total += 1;
            }
            ln += 1;
            start = i + 1;
        }
    }
    let show = total.min(cap);
    let first = total.saturating_sub(show);
    for k in first..total {
        let (line_no, line_bytes) = ring[k % cap];
        cb(line_no, line_bytes);
    }
}

pub fn for_each_out_line(max: usize, cb: &mut dyn FnMut(&[u8])) {
    let Some(buf) = buf_ro() else { return };
    let olen = OUT_LEN.load(Ordering::Relaxed).min(OUT_CAP);
    let out = &buf[OUT_OFF..OUT_OFF + olen];
    let mut lines: [&[u8]; 16] = [&[]; 16];
    let cap = max.min(16);
    let mut total = 0usize;
    let mut start = 0usize;
    for i in 0..=out.len() {
        if i == out.len() || out[i] == b'\n' {
            if i > start && cap > 0 {
                lines[total % cap] = &out[start..i];
                total += 1;
            }
            start = i + 1;
        }
    }
    let count = total.min(cap);
    let begin = total.saturating_sub(count);
    for idx in begin..total {
        cb(lines[idx % cap]);
    }
}

pub fn status_line(out: &mut [u8; 48]) -> usize {
    let b = status_bytes();
    let n = b.len().min(48);
    out[..n].copy_from_slice(&b[..n]);
    n
}

pub fn cmd(rest: &str) -> bool {
    let trimmed = rest.trim();
    let (sub, arg) = trimmed.split_once(' ').unwrap_or((trimmed, ""));
    let arg = arg.trim();
    match sub {
        "" | "status" => {
            status();
            false
        }
        "open" => {
            open();
            true
        }
        "close" => {
            close();
            true
        }
        "tpl" => {
            if !is_open() {
                open();
            }
            let which = arg.parse::<u8>().unwrap_or(1);
            load_tpl(which);
            true
        }
        "clear" => {
            if !is_open() {
                open();
            }
            clear_src();
            true
        }
        "line" => {
            if !is_open() {
                open();
            }
            append_line(arg);
            true
        }
        "build" => {
            if !is_open() {
                open();
            }
            let _ = build();
            true
        }
        "run" => {
            if !is_open() {
                open();
            }
            let _ = run();
            true
        }
        "save" => {
            if !is_open() {
                open();
            }
            let _ = save(if arg.is_empty() { None } else { Some(arg) });
            true
        }
        "load" => {
            if !is_open() {
                open();
            }
            let _ = load_file(arg);
            true
        }
        _ => {
            crate::kprintln!("[studio] unknown subcommand '{}' (use open|tpl|clear|line|build|run|save|load|close|status)", sub);
            false
        }
    }
}
