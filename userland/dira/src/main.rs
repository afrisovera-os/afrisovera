//! Dira, AfriSovera's own web browser, as a ring-3 process on the PC (Dira M3 S4; AFR-0001 7.6, the Dira subset).
//!
//! The parsers are the kernel's files compiled unchanged (url.rs, http.rs, html.rs, through `#[path]`, as dira-host
//! does), so the code that runs is the code that is fuzzed. This file is M1's kernel side (kernel/src/dira/mod.rs)
//! moved out of the kernel: every kernel call is now one of the v0.5 calls, and nothing else.
//!   - the window: cell_open, cell_put, cell_cursor, cell_size, cell_event (64 to 68), on the CELL handle;
//!   - the network: tcp_dial, tcp_send, tcp_recv, tcp_close, dns_a (72 to 76), on the NET handle;
//!   - memory: one memory object of 1 MiB (vmo_create, vmo_map), which holds every buffer and the stack;
//!   - the console: putc (11), for `dira text` and the lines the suites read.
//! The kernel starts Dira with a block at the start of its data page (pc/dira_proc.rs): the mode, which handle is
//! which, the address as typed, the TSC frequency, and, for `dira file`, a store file mapped read-only. A crash here
//! ends Dira, not the system.
#![no_std]
#![no_main]
#![allow(clippy::needless_range_loop)]

#[path = "../../../kernel/src/dira/html.rs"]
mod html;
#[path = "../../../kernel/src/dira/http.rs"]
mod http;
#[path = "../../../kernel/src/dira/url.rs"]
mod url;
#[path = "../../../kernel/src/dira/style.rs"]
mod style;
#[path = "../../../kernel/src/dira/layout.rs"]
mod layout;
#[path = "../../../kernel/src/dira/img.rs"]
mod img;
// M2 (HTTPS): Dira's heap and its TLS 1.3 crypto provider (DIRA_M2_BUILD_PLAN.md)
extern crate alloc;
mod heap;
mod tls;

use core::arch::{asm, global_asm};
use core::panic::PanicInfo;
use html::{Html, Page};
use http::{Kind, Resp};
use url::{Buf, Shown, Url};

// ------------------------------------------------------------------------------------------- the kernel calls --

const SYS_EXIT: u64 = 0;
const SYS_PUTC: u64 = 11;
const SYS_VMO_CREATE: u64 = 32;
const SYS_VMO_MAP: u64 = 33;
const SYS_CELL_OPEN: u64 = 64;
const SYS_CELL_PUT: u64 = 65;
const SYS_CELL_CURSOR: u64 = 66;
const SYS_CELL_SIZE: u64 = 67;
const SYS_CELL_EVENT: u64 = 68;
const SYS_TCP_DIAL: u64 = 72;
const SYS_TCP_SEND: u64 = 73;
const SYS_TCP_RECV: u64 = 74;
const SYS_TCP_CLOSE: u64 = 75;
const SYS_DNS_A: u64 = 76;
const SYS_CELL_DRAW: u64 = 98;
const SYS_CELL_IMAGE: u64 = 99;

const E_PERM: i64 = -1;
const E_WOULDBLOCK: i64 = -7;
const E_PEERCLOSED: i64 = -8;
const E_TOOBIG: i64 = -9;
const E_CANCELED: i64 = -10;
const E_NOROUTE: i64 = -11;

/// The cell window's events (desk cell_abi): the kind in bits 28 to 30, the payload below.
const EV_KEY: u32 = 1;
const EV_RESIZE: u32 = 2;
const EV_CLOSE_REQUEST: u32 = 3;
const EV_CLOSED: u32 = 4;
const EV_POINTER: u32 = 5;
const EV_SCROLL: u32 = 6;
const PAYLOAD: u32 = (1 << 28) - 1;
const RAW_HTML_MAX: usize = 64 * 1024;
const EXT_CSS_MAX: usize = 64 * 1024;
const MAX_READY_IMGS: usize = 16;

/// One request is at most one segment (virtio TCP_MAX_PAYLOAD).
const REQ_MAX: usize = 1024;
/// One receive is at most one segment (MSS 1460).
const SEG: usize = 1460;

#[inline(always)]
fn sys(n: u64, a: u64, b: u64, c: u64, d: u64, e: u64) -> i64 {
    let r: u64;
    // SAFETY: `int 0x80` is the PC kernel's call gate (pc/proc.rs): it reads rax and rdi, rsi, rdx, rcx, r8, and
    // writes rax only; every other register comes back as it was.
    unsafe {
        asm!("int 0x80", inlateout("rax") n => r, in("rdi") a, in("rsi") b, in("rdx") c, in("rcx") d, in("r8") e,
             options(nostack));
    }
    r as i64
}

fn exit(code: u64) -> ! {
    sys(SYS_EXIT, code, 0, 0, 0, 0);
    loop {
        core::hint::spin_loop();
    }
}

fn putc(c: u8) {
    sys(SYS_PUTC, c as u64, 0, 0, 0, 0);
}

/// One console line made of `parts` (the kernel's `kprintln!` for a process).
fn out(parts: &[&[u8]]) {
    for p in parts {
        for &c in *p {
            putc(c);
        }
    }
    putc(b'\n');
}

/// A number as decimal text.
struct Num {
    d: [u8; 20],
    n: usize,
}

impl Num {
    fn new(mut v: u64) -> Num {
        let mut d = [0u8; 20];
        let mut n = 0;
        loop {
            d[19 - n] = b'0' + (v % 10) as u8;
            n += 1;
            v /= 10;
            if v == 0 {
                break;
            }
        }
        Num { d, n }
    }
    fn get(&self) -> &[u8] {
        &self.d[20 - self.n..]
    }
}

// --------------------------------------------------------------------------------------- the kernel's block --

const USER_BASE: u64 = 0x100_0000_0000;
const DATA_VA: u64 = USER_BASE + 0x10_0000;
const FILE_VA: u64 = USER_BASE + 0x10_4000;
const BLOCK_MAGIC: u32 = 0x4E50_5344; // "DSPN"
const MODE_TEXT: u8 = 1;
/// The kernel was started by the test rig (fw_cfg opt/afrisovera/test-grants): the two test addresses below work.
const MODE_RIG: u8 = 2;
const NONE_H: u8 = 0xFF;
const NO_FILE: u32 = u32::MAX;
const STOP_CTRLC: u32 = 2;

/// What the kernel wrote at the start of the data page before Dira's first instruction (pc/dira_proc.rs, `Block`).
#[repr(C)]
struct Block {
    magic: u32,
    mode: u8,
    cell_h: u8,
    net_h: u8,
    rand_h: u8,
    arg_len: u32,
    file_len: u32,
    tsc_hz: u64,
    /// written by the kernel when it ends a wait with E_CANCELED: the TSC when it saw the stop, and which stop
    stop_tsc: u64,
    stop_kind: u32,
    time_h: u8,
    _r1: [u8; 27],
    arg: [u8; 512],
}

fn block() -> &'static Block {
    // SAFETY: the kernel maps the data page at DATA_VA before the first instruction and writes the block there; it
    // only ever changes stop_tsc and stop_kind, inside a call of ours.
    unsafe { &*(DATA_VA as *const Block) }
}

fn stop_seen() -> (u64, u32) {
    // SAFETY: as block(); read volatile because the kernel writes them during our calls.
    unsafe {
        let b = DATA_VA as *const Block;
        (
            core::ptr::read_volatile(core::ptr::addr_of!((*b).stop_tsc)),
            core::ptr::read_volatile(core::ptr::addr_of!((*b).stop_kind)),
        )
    }
}

fn tsc() -> u64 {
    // SAFETY: rdtsc is allowed in ring 3 (CR4.TSD clear); it reads the counter only.
    unsafe { core::arch::x86_64::_rdtsc() }
}

fn ms_of(t: u64) -> u64 {
    (t as u128 * 1000 / block().tsc_hz.max(1) as u128) as u64
}

fn ms_now() -> u64 {
    ms_of(tsc())
}

// ------------------------------------------------------------------------------------------------ the memory --

/// The one memory object: the state at its start, the stack at its end.
const MEM: u64 = 2 << 20;
/// The map area's first address: the first object mapped lands there (first fit, AFR-0001 7.6).
const MAP_LO: u64 = USER_BASE + 0x4000_0000;
const STATE_MAX: usize = 1024 * 1024;

/// Rows of the wrapped page Dira can show; a longer page shows a line saying so.
const ROWS_MAX: usize = 4096;
const HIST: usize = 8;
const WAIT_MS: u64 = 30_000;
const NAME_MAX: usize = 24;
const COLS_MAX: usize = 120;

#[derive(Clone, Copy)]
enum Loc {
    Net(Url),
    File(Buf<NAME_MAX>),
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Stop {
    No,
    Close,
    Quit,
    Esc,
    CtrlC,
}

struct State {
    page: Page,
    html: Html,
    resp: Resp,
    starts: [u32; ROWS_MAX],
    nrows: usize,
    width: usize,
    status: Buf<100>,
    typed: Buf<{ url::PATH_MAX }>,
    loc: Option<Loc>,
    sub_resp: Resp,
    hist: [Option<Loc>; HIST],
    nhist: usize,
    fwd: [Option<Loc>; HIST],
    nfwd: usize,
    stop: Stop,
    stop_at: u64,
    window: bool,
    raw_html: [u8; RAW_HTML_MAX],
    raw_len: usize,
    ext_css: [u8; EXT_CSS_MAX],
    ext_css_len: usize,
    gfx_ready_imgs: [(u16, u16, u16); MAX_READY_IMGS],
    gfx_n_ready: usize,
    gfx_uploaded_mask: u32,
    doc: layout::Document,
    gfx_scroll: u32,
    gfx_vw: u16,
    gfx_vh: u16,
    gfx_dirty: bool,
}

const _: () = assert!(core::mem::size_of::<State>() <= STATE_MAX);

/// The state, at the start of the memory object (checked at start). Dira is one thread; nothing else touches it.
fn b() -> &'static mut State {
    // SAFETY: `dira_start` maps the object at MAP_LO and writes every field before anything calls this.
    unsafe { &mut *(MAP_LO as *mut State) }
}

global_asm!(
    r#"
.section .text.entry
.global _start
_start:
    jmp dira_start
"#
);

#[no_mangle]
extern "C" fn dira_start() -> ! {
    if block().magic != BLOCK_MAGIC {
        out(&[b"dira: started without the kernel's block"]);
        exit(2);
    }
    let h = sys(SYS_VMO_CREATE, MEM, 0, 0, 0, 0);
    let at = if h >= 0 { sys(SYS_VMO_MAP, h as u64, 0, MEM, 3, 0) } else { h };
    if at != MAP_LO as i64 {
        out(&[b"dira: no memory for Dira's buffers"]);
        exit(1);
    }
    // SAFETY: the object is mapped read-write at MAP_LO for MEM bytes and is ours alone; the stack moves to its end
    // (16-byte aligned) and never comes back, as dira_main does not return.
    unsafe {
        asm!("mov rsp, {top}", "call {f}", "ud2", top = in(reg) MAP_LO + MEM, f = in(reg) dira_main as extern "C" fn() -> !,
             options(noreturn));
    }
}

extern "C" fn dira_main() -> ! {
    // SAFETY: every field written in place, so no 150 KiB value is built on the stack or kept in the binary.
    unsafe {
        let s = MAP_LO as *mut State;
        core::ptr::addr_of_mut!((*s).page).write(Page::new());
        core::ptr::addr_of_mut!((*s).html).write(Html::new());
        core::ptr::addr_of_mut!((*s).resp).write(Resp::new());
        core::ptr::addr_of_mut!((*s).starts).write([0; ROWS_MAX]);
        core::ptr::addr_of_mut!((*s).nrows).write(0);
        core::ptr::addr_of_mut!((*s).width).write(0);
        core::ptr::addr_of_mut!((*s).status).write(Buf::new());
        core::ptr::addr_of_mut!((*s).typed).write(Buf::new());
        core::ptr::addr_of_mut!((*s).loc).write(None);
        core::ptr::write_bytes(core::ptr::addr_of_mut!((*s).sub_resp), 0, 1);
        (*s).sub_resp.reset();
        core::ptr::addr_of_mut!((*s).hist).write([None; HIST]);
        core::ptr::addr_of_mut!((*s).nhist).write(0);
        core::ptr::addr_of_mut!((*s).fwd).write([None; HIST]);
        core::ptr::addr_of_mut!((*s).nfwd).write(0);
        core::ptr::addr_of_mut!((*s).stop).write(Stop::No);
        core::ptr::addr_of_mut!((*s).stop_at).write(0);
        core::ptr::addr_of_mut!((*s).window).write(false);
        core::ptr::write_bytes(core::ptr::addr_of_mut!((*s).raw_html), 0, 1);
        core::ptr::addr_of_mut!((*s).raw_len).write(0);
        core::ptr::write_bytes(core::ptr::addr_of_mut!((*s).ext_css), 0, 1);
        core::ptr::addr_of_mut!((*s).ext_css_len).write(0);
        core::ptr::addr_of_mut!((*s).gfx_ready_imgs).write([(0, 0, 0); MAX_READY_IMGS]);
        core::ptr::addr_of_mut!((*s).gfx_n_ready).write(0);
        core::ptr::addr_of_mut!((*s).gfx_uploaded_mask).write(0);
        core::ptr::write_bytes(core::ptr::addr_of_mut!((*s).doc), 0, 1);
        (*s).doc.clear();
        core::ptr::addr_of_mut!((*s).gfx_scroll).write(0);
        core::ptr::addr_of_mut!((*s).gfx_vw).write(0);
        core::ptr::addr_of_mut!((*s).gfx_vh).write(0);
        core::ptr::addr_of_mut!((*s).gfx_dirty).write(true);
    }
    run();
    exit(0);
}

#[panic_handler]
fn panic(_: &PanicInfo) -> ! {
    // SAFETY: Dira is one thread; the allocator sets the flag before it returns null, and nothing clears it.
    if unsafe { (*heap_slot()).out_of_memory } {
        // the architect's condition 1c (b): the line, then one exit; nothing restarts Dira by itself
        out(&[b"dira: Dira ran out of memory loading this page; it has closed"]);
        exit(71);
    }
    out(&[b"dira: Dira stopped on an internal error (a check in its code failed)"]);
    exit(70);
}

// ---------------------------------------------------------------------------------------------- the heap --

/// The heap's arena: one memory object, mapped at the first allocation (M2; the measured high-water mark is printed in
/// Dira's diag line, and the free-heap check before an https load keeps this from running out).
const HEAP_BYTES: u64 = 12 * 1024 * 1024;
const HEAP_TIERS: [u64; 4] = [HEAP_BYTES, 8 * 1024 * 1024, 4 * 1024 * 1024, 512 * 1024];
const HEAP_SLOT_VA: u64 = DATA_VA + 4032;

#[repr(C)]
struct HeapSlot {
    heap: Option<heap::Heap<'static>>,
    base: usize,
    failed: bool,
    out_of_memory: bool,
}

unsafe fn heap_slot() -> *mut HeapSlot {
    HEAP_SLOT_VA as *mut HeapSlot
}

/// The demand-paged heap (up to 12 MiB with fallback tiers), mapped on first use.
fn heap() -> Option<&'static mut heap::Heap<'static>> {
    // SAFETY: Dira is one thread and never allocates from an interrupt; HEAP_SLOT_VA is at the top of the zeroed
    // read-write data page, and the arena is mapped read-write for the selected tier.
    unsafe {
        let hs = &mut *heap_slot();
        if hs.heap.is_none() && !hs.failed {
            for &bytes in &HEAP_TIERS {
                let h = sys(SYS_VMO_CREATE, bytes, 0, 0, 0, 0);
                if h < 0 {
                    continue;
                }
                let at = sys(SYS_VMO_MAP, h as u64, 0, bytes, 3, 0);
                if at > 0 {
                    hs.base = at as usize;
                    let mem = core::slice::from_raw_parts_mut(at as *mut u8, bytes as usize);
                    hs.heap = Some(heap::Heap::new(mem));
                    return hs.heap.as_mut();
                }
            }
            hs.failed = true;
            return None;
        }
        hs.heap.as_mut()
    }
}

/// Free heap an https load needs before it starts (condition 1c (a)): rustls joins handshake messages up to its own
/// fixed 64 KiB limit, plus tls.rs's two buffers and the connection's own state. A floor from rustls's limits, until
/// the high-water mark measured on real sites (+25%) replaces it where that is larger.
const HTTPS_HEAP_NEED: usize = 64 * 1024 + tls::IN_MAX + tls::OUT_MAX + 64 * 1024;

fn heap_room_for_https() -> bool {
    heap().map_or(false, |h| h.largest_free() >= HTTPS_HEAP_NEED)
}

struct DiraAlloc;

// SAFETY: every pointer handed out is hs.base plus an offset heap.rs gave for at least `size` bytes at `align`
// (up to a page), in the arena, never overlapping another live one (heap.rs's model test); dealloc and realloc only
// take pointers this allocator gave.
unsafe impl core::alloc::GlobalAlloc for DiraAlloc {
    unsafe fn alloc(&self, l: core::alloc::Layout) -> *mut u8 {
        let hs = &mut *heap_slot();
        match heap().and_then(|h| h.alloc(l.size(), l.align())) {
            Some(off) => (hs.base + off) as *mut u8,
            None => {
                hs.out_of_memory = true;
                core::ptr::null_mut()
            }
        }
    }
    unsafe fn dealloc(&self, p: *mut u8, _l: core::alloc::Layout) {
        let base = (*heap_slot()).base;
        if let Some(h) = heap() {
            h.free(p as usize - base);
        }
    }
    unsafe fn realloc(&self, p: *mut u8, l: core::alloc::Layout, new: usize) -> *mut u8 {
        let hs = &mut *heap_slot();
        match heap().and_then(|h| h.realloc(p as usize - hs.base, new, l.align())) {
            Some(off) => (hs.base + off) as *mut u8,
            None => {
                hs.out_of_memory = true;
                core::ptr::null_mut()
            }
        }
    }
}

#[global_allocator]
static ALLOC: DiraAlloc = DiraAlloc;

// ------------------------------------------------------------------------------------------------- the pages --

fn ip_text<const N: usize>(ip: [u8; 4], o: &mut Buf<N>) {
    for (k, part) in ip.iter().enumerate() {
        o.push(Num::new(*part as u64).get());
        if k < 3 {
            o.push_byte(b'.');
        }
    }
}

fn loc_text(l: &Loc, o: &mut Shown) {
    match l {
        Loc::Net(u) => url::show(u, o),
        Loc::File(n) => {
            o.clear();
            o.push(b"file:");
            o.push(n.get());
        }
    }
}

fn message_page(lines: &[&[u8]]) {
    let s = b();
    s.page.reset();
    s.page.title.push(b"Dira");
    for (k, l) in lines.iter().enumerate() {
        s.page.note(l, if k == 0 { html::R_ERROR } else { html::R_TEXT });
    }
}

fn set_status(parts: &[&[u8]]) {
    let st = &mut b().status;
    st.clear();
    for p in parts {
        let room = 100 - st.len();
        st.push(&p[..p.len().min(room)]);
    }
}

fn phrase(code: u16) -> &'static [u8] {
    match code {
        200..=299 => b"OK",
        400 => b"Bad Request",
        401 => b"Unauthorized",
        403 => b"Forbidden",
        404 => b"Not Found",
        410 => b"Gone",
        429 => b"Too Many Requests",
        500 => b"Internal Server Error",
        502 => b"Bad Gateway",
        503 => b"Service Unavailable",
        400..=499 => b"refused by the server",
        500..=599 => b"server error",
        _ => b"",
    }
}

fn page_notes() {
    let p = &mut b().page;
    if p.cut {
        p.note(b"[Dira: the page was cut here; M1 keeps the first 48,000 letters]", html::R_DIM);
    }
    if p.links_full {
        p.note(b"[Dira: this page has more links than M1 can number; the rest are plain text]", html::R_DIM);
    }
}

/// The person stopped the load: say so, with how long the stop took. For a stop the kernel saw (a close request, or
/// Ctrl+C on the console) the time runs from when the kernel saw it; for Esc and q, from when Dira read the key.
fn stopped_page(t0: u64) {
    let s = b();
    let now = ms_now();
    let what: &[u8] = match s.stop {
        Stop::Close => b"the close box",
        Stop::Quit => b"q",
        Stop::Esc => b"Esc",
        Stop::CtrlC => b"Ctrl+C",
        Stop::No => b"?",
    };
    out(&[
        b"[dira] stopped loading (",
        what,
        b"): ",
        Num::new(now.saturating_sub(s.stop_at)).get(),
        b" ms after it was asked, ",
        Num::new(now.saturating_sub(t0)).get(),
        b" ms after the load began",
    ]);
    message_page(&[b"Stopped. The page was not loaded."]);
    set_status(&[b"stopped"]);
}

/// A wait ended with E_CANCELED: the kernel saw a close request (or Ctrl+C on the console) and says when.
fn canceled() {
    let s = b();
    let (t, kind) = stop_seen();
    s.stop = if kind == STOP_CTRLC { Stop::CtrlC } else { Stop::Close };
    s.stop_at = if t != 0 { ms_of(t) } else { ms_now() };
}

/// Between two waits of a load in the window: read what the person typed. A close ends Dira, q too, Esc stops the
/// load; other keys wait for the page (they are dropped, as in M1). True when the load must stop.
fn keys_say_stop() -> bool {
    let s = b();
    if !s.window || s.stop != Stop::No {
        return s.stop != Stop::No;
    }
    let cell = block().cell_h as u64;
    for _ in 0..64 {
        let ev = sys(SYS_CELL_EVENT, cell, 0, 0, 0, 0);
        if ev == 0 {
            break;
        }
        let why = if ev < 0 {
            Stop::Close
        } else {
            let ev = ev as u32;
            match ((ev >> 28) & 7, ev & PAYLOAD) {
                (EV_CLOSE_REQUEST, _) | (EV_CLOSED, _) => Stop::Close,
                (EV_KEY, 0x71) => Stop::Quit,
                (EV_KEY, 27) => Stop::Esc,
                _ => Stop::No,
            }
        };
        if why != Stop::No {
            s.stop = why;
            s.stop_at = ms_now();
            return true;
        }
    }
    false
}

/// The network's answer to one of Dira's waits that failed: a page that says what is missing.
fn net_failed(e: i64, t0: u64, what: &[u8]) {
    if e == E_CANCELED {
        canceled();
        return stopped_page(t0);
    }
    if b().stop != Stop::No {
        return stopped_page(t0);
    }
    match e {
        E_NOROUTE => {
            message_page(&[
                b"The network did not answer: the router gave this computer no address (no answer to DHCP),",
                b"or the router, or the computer at this address on the local network, did not answer.",
            ]);
            set_status(&[b"no route on the local network"]);
        }
        E_PERM => {
            message_page(&[b"Dira does not open this address: it is not one a web page may reach.", what]);
            set_status(&[b"address refused"]);
        }
        E_WOULDBLOCK => {
            message_page(&[b"Another part of the system is using the network right now. Try again."]);
            set_status(&[b"network busy"]);
        }
        _ => {
            message_page(&[
                b"No answer from the server.",
                b"Nothing may be listening at this address, or the network did not answer in 30 seconds.",
            ]);
            set_status(&[b"no answer"]);
        }
    }
}

/// A store file the kernel mapped for `dira file`: its bytes, if the kernel found it under this name.
fn mapped_file(name: &[u8]) -> Option<&'static [u8]> {
    let blk = block();
    if blk.file_len == NO_FILE {
        return None;
    }
    let arg = &blk.arg[..(blk.arg_len as usize).min(512)];
    let named = arg.strip_prefix(b"file:").map(|n| n.trim_ascii());
    if named != Some(name) {
        return None;
    }
    // SAFETY: the kernel mapped file_len bytes (at most 16 KiB) read-only at FILE_VA before Dira started.
    Some(unsafe { core::slice::from_raw_parts(FILE_VA as *const u8, blk.file_len as usize) })
}

/// Fetch and read a page into the buffers, following up to 5 redirects. The location shown becomes `loc`.
fn load(start: Loc) {
    let s = b();
    let t0 = ms_now();
    s.status.clear();
    s.stop = Stop::No;
    let mut u = match start {
        Loc::File(name) => {
            s.loc = Some(start);
            let n = name.get();
            match mapped_file(n) {
                None => message_page(&[
                    b"There is no file by that name in the store.",
                    b"The Files window lists the files there; dira file <name> opens one of them.",
                ]),
                Some(bytes) => {
                    s.page.reset();
                    let is_txt = n.ends_with(b".txt");
                    s.raw_len = 0;
                    if n == b"home.html" {
                        let take = layout::START_PAGE_HTML.len().min(RAW_HTML_MAX);
                        s.raw_html[..take].copy_from_slice(&layout::START_PAGE_HTML[..take]);
                        s.raw_len = take;
                    } else if is_txt {
                        push_raw_pre(&mut s.raw_html, &mut s.raw_len, bytes);
                        finish_raw_pre(&mut s.raw_html, &mut s.raw_len);
                    } else {
                        let take = bytes.len().min(RAW_HTML_MAX);
                        s.raw_html[..take].copy_from_slice(&bytes[..take]);
                        s.raw_len = take;
                    }
                    s.html.start(is_txt, false);
                    s.html.feed(&mut s.page, bytes);
                    s.html.finish(&mut s.page);
                    page_notes();
                    let mut st: Buf<100> = Buf::new();
                    st.push(b"read from the store, ");
                    st.push(Num::new(bytes.len() as u64).get());
                    st.push(b" bytes");
                    s.status = st;
                }
            }
            return;
        }
        Loc::Net(u) => u,
    };
    let net = block().net_h as u64;
    let mut from: Option<[u8; 4]> = None;
    let mut hops: Buf<72> = Buf::new();
    for hop in 0..=5 {
        s.raw_len = 0;
        s.loc = Some(Loc::Net(u));
        // condition 1c (a): a secure page starts only with room for all of it, never to run out half way
        if u.https && !heap_room_for_https() {
            message_page(&[
                b"There is not enough free memory to open a secure page now.",
                b"Close Dira and start it again, then open the page.",
            ]);
            return set_status(&[b"not enough memory for a secure page"]);
        }
        if block().net_h == NONE_H {
            message_page(&[b"This device has no network card Dira can use."]);
            return set_status(&[b"no network"]);
        }
        let host = u.host.get();
        let ip = match url::ipv4(&u) {
            Some(ip) => ip,
            None => {
                let r = sys(SYS_DNS_A, net, host.as_ptr() as u64, host.len() as u64, 10_000, 0);
                if r >= 0 {
                    (r as u32).to_be_bytes()
                } else if r == E_PEERCLOSED {
                    message_page(&[b"The name was not found (no answer from the name server).", host]);
                    return set_status(&[b"name not found"]);
                } else {
                    return net_failed(r, t0, host);
                }
            }
        };
        // condition 4: a redirect never takes Dira to a more private place than the server that sent it
        if let Some(f) = from {
            if !url::redirect_ok(f, ip) {
                let mut shown = Shown::new();
                url::show(&u, &mut shown);
                message_page(&[
                    b"The site sent Dira to a private address, and Dira did not go there by itself:",
                    shown.get(),
                    b"If you trust it, follow it as link 1 (type 1, then Enter).",
                ]);
                s.page.add_link(shown.get());
                return set_status(&[b"redirect to a private address not followed"]);
            }
        }
        let blk = block();
        let mask_id = blk._r1[0];
        let mask_seed = u32::from_le_bytes([blk._r1[1], blk._r1[2], blk._r1[3], blk._r1[4]]);
        let mut req = [0u8; REQ_MAX];
        let Some(n) = http::request_masked(&u, mask_id, mask_seed, &mut req) else {
            message_page(&[b"This address is too long for Dira M1 (one request is at most 1024 bytes)."]);
            return set_status(&[b"address too long"]);
        };
        if hops.len() > 0 {
            hops.push(b" -> ");
        }
        ip_text(ip, &mut hops);
        let ipn = u32::from_be_bytes(ip) as u64;
        let c = sys(SYS_TCP_DIAL, net, ipn, u.port as u64, 10_000, 0); // a real router's DHCP can take seconds
        if c < 0 {
            let mut where_: Buf<16> = Buf::new();
            ip_text(ip, &mut where_);
            return net_failed(c, t0, where_.get());
        }
        let conn = c as u64;
        s.resp.reset();
        s.page.reset();
        let mut started = false;
        let mut err: i64;
        let mut tls_fail: Option<tls::TlsFail> = None;
        if u.https {
            // M2: the same dial, the same request and the same page sink, through TLS 1.3 (tls.rs)
            let until = t0 + WAIT_MS;
            let net_err = core::cell::Cell::new(0i64);
            let host_s = core::str::from_utf8(host).unwrap_or("");
            let send = |b: &[u8]| -> bool {
                for ch in b.chunks(REQ_MAX) {
                    let r = sys(SYS_TCP_SEND, conn, ch.as_ptr() as u64, ch.len() as u64, 0, 0);
                    if r != ch.len() as i64 {
                        if r < 0 {
                            net_err.set(r);
                        }
                        return false;
                    }
                }
                true
            };
            let recv = |b: &mut [u8]| -> Option<usize> {
                loop {
                    let want = b.len().min(SEG);
                    let r = sys(SYS_TCP_RECV, conn, b.as_mut_ptr() as u64, want as u64, 50, 0);
                    if r == E_WOULDBLOCK {
                        if keys_say_stop() || ms_now() >= until {
                            return None;
                        }
                        continue;
                    }
                    if r < 0 {
                        net_err.set(r);
                        return None;
                    }
                    return Some(r as usize);
                }
            };
            let began = core::cell::Cell::new(false);
            let (resp, html, page, raw_html, raw_len) = (&mut s.resp, &mut s.html, &mut s.page, &mut s.raw_html, &mut s.raw_len);
            let sink = |bytes: &[u8]| -> bool {
                let mut full = false;
                let mut each = |rr: &Resp, b2: &[u8]| {
                    if !began.get() {
                        html.start(rr.kind == Kind::Text, rr.latin1);
                        began.set(true);
                    }
                    if rr.kind == Kind::Html {
                        let take = b2.len().min(RAW_HTML_MAX - *raw_len);
                        raw_html[*raw_len..*raw_len + take].copy_from_slice(&b2[..take]);
                        *raw_len += take;
                    } else if rr.kind == Kind::Text {
                        push_raw_pre(raw_html, raw_len, b2);
                    }
                    html.feed(page, b2);
                    if page.cut {
                        full = true;
                    }
                };
                let more = resp.feed(bytes, &mut each);
                more && !full
            };
            if let Err(f) = tls::https_get(host_s, &req[..n], send, recv, sink) {
                // a connection that broke mid-page goes the plain way below (what arrived stays, with the reason)
                if f != tls::TlsFail::Network {
                    tls_fail = Some(f);
                }
            }
            started = began.get();
            err = net_err.get();
        } else {
            let sent = sys(SYS_TCP_SEND, conn, req.as_ptr() as u64, n as u64, 0, 0);
            err = if sent < 0 { sent } else { 0 };
            let mut seg = [0u8; SEG];
            let until = t0 + WAIT_MS;
            while err == 0 {
                let r = sys(SYS_TCP_RECV, conn, seg.as_mut_ptr() as u64, SEG as u64, 50, 0);
                if r == 0 {
                    break; // the server closed: the page is all here
                }
                if r == E_WOULDBLOCK {
                    if keys_say_stop() {
                        break;
                    }
                    if ms_now() >= until {
                        break;
                    }
                    continue;
                }
                if r < 0 {
                    err = r;
                    break;
                }
                let (resp, html, page, raw_html, raw_len) = (&mut s.resp, &mut s.html, &mut s.page, &mut s.raw_html, &mut s.raw_len);
                let mut full = false;
                let mut sink = |rr: &Resp, bytes: &[u8]| {
                    if !started {
                        html.start(rr.kind == Kind::Text, rr.latin1);
                        started = true;
                    }
                    if rr.kind == Kind::Html && *raw_len < RAW_HTML_MAX {
                        let take = bytes.len().min(RAW_HTML_MAX - *raw_len);
                        raw_html[*raw_len..*raw_len + take].copy_from_slice(&bytes[..take]);
                        *raw_len += take;
                    } else if rr.kind == Kind::Text {
                        push_raw_pre(raw_html, raw_len, bytes);
                    }
                    html.feed(page, bytes);
                    if page.cut {
                        full = true;
                    }
                };
                let more = resp.feed(&seg[..r as usize], &mut sink);
                if !more || full {
                    break; // the answer is complete, or the page holds all it can: read no more
                }
            }
        }
        // close it at once: a page Dira stopped reading must not hold the shell (DIRA_OPEN_SLOW_CLOSE.md); a load the
        // person stopped is reset at once (how = 1), not left waiting 200 ms on a server that says nothing
        let how = if s.stop != Stop::No { 1 } else { 0 };
        sys(SYS_TCP_CLOSE, conn, how, 0, 0, 0);
        s.resp.closed();
        if let Some(f) = tls_fail {
            message_page(&[f.text()]);
            return set_status(&[b"secure page refused"]);
        }
        if err == E_CANCELED {
            canceled();
        }
        if s.stop != Stop::No {
            return stopped_page(t0);
        }
        if let Some(e) = s.resp.error {
            if started && s.page.n > 0 {
                s.html.finish(&mut s.page);
                s.page.note(b"[Dira: the page stops here: the rest could not be read]", html::R_DIM);
                s.page.note(e.as_bytes(), html::R_DIM);
            } else {
                message_page(&[b"The server's answer could not be read:", e.as_bytes()]);
            }
            return set_status(&[b"bad answer"]);
        }
        if !s.resp.have_headers() {
            message_page(&[
                b"No answer from the server.",
                b"Nothing may be listening at this address, or the network did not answer in 30 seconds.",
            ]);
            return set_status(&[b"no answer"]);
        }
        if s.resp.redirect() {
            if hop == 5 {
                message_page(&[b"The site sent Dira round more than 5 redirects; Dira stopped."]);
                return set_status(&[b"too many redirects"]);
            }
            match url::resolve(&u, s.resp.location.get()) {
                // a secure page never takes Dira to a page that is not secure by itself (M2: no silent downgrade)
                Ok(Some(next)) if u.https && !next.https => {
                    let mut shown = Shown::new();
                    url::show(&next, &mut shown);
                    message_page(&[
                        b"The secure page sent Dira to a page that is not secure (http://), and Dira did not go there by itself:",
                        shown.get(),
                        b"If you trust it, follow it as link 1 (type 1, then Enter).",
                    ]);
                    s.page.add_link(shown.get());
                    return set_status(&[b"redirect to a page that is not secure not followed"]);
                }
                Ok(Some(next)) => {
                    from = Some(ip);
                    u = next;
                    continue;
                }
                _ => {
                    message_page(&[b"The site redirected to an address Dira cannot open:", s.resp.location.get()]);
                    return set_status(&[b"bad redirect"]);
                }
            }
        }
        if s.resp.kind == Kind::Other {
            message_page(&[b"This address is a file, not a page:", s.resp.ctype.get(), b"Dira M1 shows web pages and plain text."]);
            return set_status(&[b"not a page"]);
        }
        if started {
            s.html.finish(&mut s.page);
            if s.resp.kind == Kind::Text {
                finish_raw_pre(&mut s.raw_html, &mut s.raw_len);
            }
        }
        page_notes();
        if !s.page.cut && (s.resp.cut || err == E_TOOBIG) {
            s.page.note(b"[Dira: the page was cut here; M1 reads at most 4 MiB]", html::R_DIM);
        } else if !s.page.cut && !s.resp.complete() {
            s.page.note(b"[Dira: the page did not arrive in full]", html::R_DIM);
        }
        let mut st: Buf<100> = Buf::new();
        st.push(Num::new(s.resp.status as u64).get());
        st.push(b" ");
        st.push(phrase(s.resp.status));
        st.push(b", ");
        st.push(Num::new(s.resp.body_bytes).get());
        st.push(b" bytes in ");
        st.push(Num::new(ms_now().saturating_sub(t0)).get());
        st.push(b" ms, at ");
        let room = 100 - st.len();
        st.push(&hops.get()[..hops.len().min(room)]);
        s.status = st;
        return;
    }
}

// ------------------------------------------------------------------------------------------- the text mode --

fn console_byte(c: u8) -> u8 {
    if (0x20..0x7f).contains(&c) {
        c
    } else {
        b'?'
    }
}

fn print_page() {
    let s = b();
    let mut shown = Shown::new();
    if let Some(l) = &s.loc {
        loc_text(l, &mut shown);
    }
    out(&[b"dira: ", shown.get(), b": ", s.status.get()]);
    if s.page.title.len() > 0 {
        out(&[b"dira: title: ", s.page.title.get()]);
    }
    const W: usize = 80;
    let rows = html::wrap(&s.page, W, &mut s.starts);
    let mut line = [0u8; W];
    for r in 0..rows {
        let (a, e) = html::row(&s.page, &s.starts, rows, r, W);
        let n = (e - a).min(W);
        for k in 0..n {
            line[k] = console_byte(s.page.at(a + k).0);
        }
        out(&[b"| ", &line[..n]]);
    }
    if rows == ROWS_MAX {
        out(&[b"dira: (only the first ", Num::new(ROWS_MAX as u64).get(), b" rows are shown)"]);
    }
    for k in 1..=s.page.nlinks {
        let href = s.page.link(k).unwrap_or(b"");
        let mut o = Shown::new();
        let what: &[u8] = match &s.loc {
            Some(Loc::Net(base)) => match url::resolve(base, href) {
                Ok(Some(u)) => {
                    url::show(&u, &mut o);
                    o.get()
                }
                Ok(None) => b"(a place in this page)",
                Err(e) => e.as_bytes(),
            },
            _ => href,
        };
        out(&[b"dira: link [", Num::new(k as u64).get(), b"] ", what]);
    }
    out(&[
        b"dira: done: ",
        Num::new(s.page.n as u64).get(),
        b" letters, ",
        Num::new(rows as u64).get(),
        b" rows, ",
        Num::new(s.page.nlinks as u64).get(),
        b" links",
    ]);
}

fn parse_loc(arg: &[u8]) -> Result<Loc, &'static str> {
    let a = arg.trim_ascii();
    if let Some(name) = a.strip_prefix(b"file:") {
        let name = name.trim_ascii();
        let mut n: Buf<NAME_MAX> = Buf::new();
        if name.is_empty() || !n.push(name) {
            return Err("a file name is 1 to 24 letters");
        }
        return Ok(Loc::File(n));
    }
    url::parse(a).map(Loc::Net)
}

fn parse_bar_input(arg: &[u8]) -> Result<Loc, &'static str> {
    let a = arg.trim_ascii();
    if a.is_empty() {
        return parse_loc(a);
    }
    let has_scheme = (a.len() >= 7 && a[..7].eq_ignore_ascii_case(b"http://"))
        || (a.len() >= 8 && a[..8].eq_ignore_ascii_case(b"https://"))
        || a.starts_with(b"file:")
        || a.starts_with(b"dira:")
        || a.contains(&b':');
    if has_scheme {
        return parse_loc(a);
    }
    let mut full: Buf<{ url::PATH_MAX }> = Buf::new();
    let is_search = a.contains(&b' ') || !a.contains(&b'.');
    if is_search {
        const HEX: &[u8; 16] = b"0123456789ABCDEF";
        if !full.push(b"https://lite.duckduckgo.com/lite/?q=") {
            return Err("the search query is too long");
        }
        for &ch in a {
            let ok = if ch == b' ' {
                full.push_byte(b'+')
            } else if ch.is_ascii_alphanumeric() || ch == b'-' || ch == b'_' || ch == b'.' {
                full.push_byte(ch)
            } else {
                full.push(&[b'%', HEX[(ch >> 4) as usize], HEX[(ch & 15) as usize]])
            };
            if !ok {
                return Err("the search query is too long");
            }
        }
        return parse_loc(full.get());
    }
    if a.iter().all(|c| c.is_ascii_digit() || *c == b'.') {
        return parse_loc(a);
    }
    if !full.push(b"https://") || !full.push(a) {
        return Err("the address is too long");
    }
    parse_loc(full.get())
}

/// The test rig's two addresses (suite pc-dira-proc), refused as addresses anywhere else: `dira:crash` runs an invalid
/// instruction (a crash in Dira ends Dira, not the system), `dira:spin` loops with no calls (Close anyway stops it).
/// In the window mode the window opens first.
fn rig_test(arg: &[u8]) {
    let t = arg.trim_ascii();
    if block().mode & MODE_RIG == 0 || (t != b"dira:crash" && t != b"dira:spin") {
        return;
    }
    if block().mode & MODE_TEXT == 0 && block().cell_h != NONE_H {
        sys(SYS_CELL_OPEN, cell(), 84, 30, 0, 0);
        out(&[b"[dira] test: the window is open"]);
    }
    if t == b"dira:crash" {
        out(&[b"[dira] test: an invalid instruction now"]);
        // SAFETY: ud2 raises #UD in ring 3 on purpose; the kernel ends this process.
        unsafe { asm!("ud2", options(noreturn)) };
    }
    out(&[b"[dira] test: spinning with no calls"]);
    loop {
        core::hint::spin_loop();
    }
}

fn run() {
    let blk = block();
    let arg = &blk.arg[..(blk.arg_len as usize).min(512)];
    rig_test(arg);
    let target = match parse_loc(arg) {
        Ok(t) => t,
        Err(e) => return out(&[b"dira: ", e.as_bytes()]),
    };
    if blk.mode & MODE_TEXT != 0 || blk.cell_h == NONE_H {
        b().window = false;
        load(target);
        print_page();
    } else {
        b().window = true;
        window(target);
    }
}

// ----------------------------------------------------------------------------------------------- the window --

const A_BAR: u8 = 0x90 | 10;
const A_BAR_DIM: u8 = 0x90 | 11;
const A_FOOT: u8 = 0xC0 | 11;
const A_FOOT_HOT: u8 = 0xC0 | 2;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Mode {
    Browse,
    Address,
    Number,
}

struct Win {
    cols: usize,
    rows: usize,
    top: usize,
    mode: Mode,
    esc: u8,
}

fn cell() -> u64 {
    block().cell_h as u64
}

fn grid() -> (usize, usize) {
    let g = sys(SYS_CELL_SIZE, cell(), 0, 0, 0, 0);
    if g < 0 {
        return (0, 0);
    }
    let g = g as u32;
    (((g >> 14) & 0x3FFF) as usize, (g & 0x3FFF) as usize)
}

fn cursor(col: usize, row: usize, shape: u64) {
    sys(SYS_CELL_CURSOR, cell(), col as u64, row as u64, shape, 0);
}

struct Row {
    c: [u8; COLS_MAX * 2],
    n: usize,
    cols: usize,
}

impl Row {
    fn new(cols: usize, attr: u8) -> Row {
        let cols = cols.min(COLS_MAX);
        let mut r = Row { c: [0; COLS_MAX * 2], n: 0, cols };
        for k in 0..cols {
            r.c[2 * k] = b' ';
            r.c[2 * k + 1] = attr;
        }
        r
    }
    fn put(&mut self, t: &[u8], attr: u8) {
        for &ch in t {
            if self.n >= self.cols {
                return;
            }
            self.c[2 * self.n] = if (0x20..0x7f).contains(&ch) || ch == 0x80 { ch } else { 0x80 };
            self.c[2 * self.n + 1] = attr;
            self.n += 1;
        }
    }
    fn show(&self, r: usize) {
        let bytes = &self.c[..2 * self.cols];
        sys(SYS_CELL_PUT, cell(), 0, r as u64, bytes.as_ptr() as u64, bytes.len() as u64);
    }
}

fn rewrap(w: &mut Win) {
    let s = b();
    let width = w.cols.saturating_sub(2).max(8);
    s.width = width;
    s.nrows = html::wrap(&s.page, width, &mut s.starts);
    let body = w.rows.saturating_sub(2).max(1);
    w.top = w.top.min(s.nrows.saturating_sub(body));
}

fn draw_bar(w: &Win) {
    let s = b();
    let mut r = Row::new(w.cols, A_BAR);
    if w.mode == Mode::Address {
        r.put(b" Go to: ", A_BAR_DIM);
        r.put(s.typed.get(), A_BAR);
        let at = r.n;
        r.show(0);
        cursor(at.min(w.cols.saturating_sub(1)), 0, 1);
        return;
    }
    let mut shown = Shown::new();
    if let Some(l) = &s.loc {
        loc_text(l, &mut shown);
    }
    r.put(b" ", A_BAR);
    r.put(shown.get(), A_BAR); // the address Dira built and checked; nothing from the page reaches row 0
    let (hint, alt_hint): (&[u8], &[u8]) = match &s.loc {
        Some(Loc::Net(u)) => {
            if u.https {
                (b"TLS 1.3 | Click or g: Go ", b"secure (TLS 1.3) ")
            } else {
                (b"HTTP | Click or g: Go ", b"plain HTTP, not private ")
            }
        }
        Some(Loc::File(_)) | None => (b"Click bar or press g: Go ", b"g: Go "),
    };
    if r.n + hint.len() + 2 <= w.cols {
        r.n = w.cols - hint.len();
        r.put(hint, A_BAR_DIM);
    } else if r.n + alt_hint.len() + 2 <= w.cols {
        r.n = w.cols - alt_hint.len();
        r.put(alt_hint, A_BAR_DIM);
    }
    r.show(0);
    cursor(0, 0, 0);
}

fn draw_foot(w: &Win) {
    let s = b();
    let mut r = Row::new(w.cols, A_FOOT);
    match w.mode {
        Mode::Number => {
            r.put(b" Follow link: ", A_FOOT_HOT);
            r.put(s.typed.get(), A_FOOT_HOT);
            r.put(b"   Enter goes, Esc cancels", A_FOOT);
        }
        Mode::Address => r.put(b" Type site (bbc.co.uk) or search words. Enter goes, Esc cancels", A_FOOT),
        Mode::Browse => {
            r.put(b" g:Go/Search  1-9+Enter:link  j/k:scroll  h:back  q:quit | ", A_FOOT);
            r.put(s.status.get(), A_FOOT_HOT);
        }
    }
    r.show(w.rows.saturating_sub(1));
}

fn draw_body(w: &Win) {
    let s = b();
    let body = w.rows.saturating_sub(2);
    for k in 0..body {
        let mut r = Row::new(w.cols, 0);
        let i = w.top + k;
        if i < s.nrows {
            let (a, e) = html::row(&s.page, &s.starts, s.nrows, i, s.width);
            r.n = 1;
            for j in a..e {
                let (c, role) = s.page.at(j);
                r.put(&[c], role & 15);
            }
        } else if i == s.nrows && s.nrows == ROWS_MAX {
            r.n = 1;
            r.put(b"[Dira: only the first 4,096 rows of this page are shown]", html::R_DIM);
        }
        r.show(1 + k);
    }
}

fn push_raw_pre(dst: &mut [u8; RAW_HTML_MAX], len: &mut usize, bytes: &[u8]) {
    if *len == 0 && RAW_HTML_MAX >= 16 {
        dst[..5].copy_from_slice(b"<pre>");
        *len = 5;
    }
    let lim = RAW_HTML_MAX.saturating_sub(6);
    for &c in bytes {
        let esc: &[u8] = match c {
            b'&' => b"&amp;",
            b'<' => b"&lt;",
            b'>' => b"&gt;",
            _ => {
                if *len >= lim {
                    break;
                }
                dst[*len] = c;
                *len += 1;
                continue;
            }
        };
        if *len + esc.len() > lim {
            break;
        }
        dst[*len..*len + esc.len()].copy_from_slice(esc);
        *len += esc.len();
    }
}

fn finish_raw_pre(dst: &mut [u8; RAW_HTML_MAX], len: &mut usize) {
    if *len >= 5 && *len + 6 <= RAW_HTML_MAX && !dst[..*len].ends_with(b"</pre>") {
        dst[*len..*len + 6].copy_from_slice(b"</pre>");
        *len += 6;
    }
}

fn clear_kernel_images() {
    let s = b();
    if s.gfx_uploaded_mask != 0 {
        for idx in 0..32u16 {
            if (s.gfx_uploaded_mask & (1u32 << idx)) != 0 {
                let _ = sys(SYS_CELL_IMAGE, cell(), (idx + 1) as u64, 0, 0, 0);
            }
        }
        s.gfx_uploaded_mask = 0;
    }
    s.ext_css_len = 0;
    s.gfx_n_ready = 0;
}

fn draw_gfx(w: &Win) {
    let s = b();
    if !s.window {
        return;
    }
    let sz = sys(SYS_CELL_DRAW, cell(), 0, 0, 0, 0);
    if sz <= 0 {
        return;
    }
    let vw = (sz & 0xFFFF) as u16;
    let vh = ((sz >> 16) & 0xFFFF) as u16;
    if vw < 120 || vh < 60 {
        return;
    }
    if s.gfx_dirty || s.gfx_vw != vw {
        s.gfx_vw = vw;
        s.gfx_vh = vh;
        let html_bytes: &[u8] = if s.raw_len > 0 { &s.raw_html[..s.raw_len] } else { layout::START_PAGE_HTML };
        let css_slice = &s.ext_css[..s.ext_css_len];
        let ready = &s.gfx_ready_imgs[..s.gfx_n_ready];
        s.doc.parse_css_and_html(html_bytes, &[css_slice], ready, vw);
        s.gfx_dirty = false;
    } else {
        s.gfx_vh = vh;
    }
    let mut shown = Shown::new();
    let is_https = match &s.loc {
        Some(Loc::Net(u)) => {
            url::show(u, &mut shown);
            u.https
        }
        Some(Loc::File(f)) => {
            if f.get() == b"home.html" {
                shown.push(b"dira://start");
            } else {
                shown.push(b"file://");
                shown.push(f.get());
            }
            false
        }
        None => false,
    };
    let bar_bytes: &[u8] = if matches!(w.mode, Mode::Address) { s.typed.get() } else { shown.get() };
    let mut stream = alloc::vec![0u8; layout::MAX_STREAM_BYTES];
    let n = s.doc.encode_frame(bar_bytes, is_https, matches!(w.mode, Mode::Address), vw, vh, s.gfx_scroll, &mut stream);
    if n > 0 {
        let _ = sys(SYS_CELL_DRAW, cell(), stream.as_ptr() as u64, n as u64, 0, 0);
    }
}

fn fetch_subresource(base: Option<&Url>, raw_href: &[u8], accept: &[u8], max_bytes: usize) -> Option<alloc::vec::Vec<u8>> {
    if block().net_h == NONE_H || raw_href.is_empty() || raw_href.starts_with(b"#") {
        return None;
    }
    if raw_href.len() >= 5 && (raw_href[..5].eq_ignore_ascii_case(b"data:") || raw_href[..5].eq_ignore_ascii_case(b"javas")) {
        return None;
    }
    let mut u = match base {
        Some(b0) => match url::resolve(b0, raw_href) {
            Ok(Some(res)) => res,
            _ => return None,
        },
        None => match url::parse(raw_href) {
            Ok(res) => res,
            Err(_) => return None,
        },
    };
    if base.is_some_and(|b0| b0.https) && !u.https {
        return None;
    }
    let net = block().net_h as u64;
    let s = b();
    let mut from: Option<[u8; 4]> = None;
    for _hop in 0..=3 {
        if keys_say_stop() {
            return None;
        }
        let ip = match url::ipv4(&u) {
            Some(ip) => ip,
            None => {
                let host = u.host.get();
                let r = sys(SYS_DNS_A, net, host.as_ptr() as u64, host.len() as u64, 5_000, 0);
                if r < 0 {
                    return None;
                }
                (r as u32).to_be_bytes()
            }
        };
        if let Some(f) = from {
            if !url::redirect_ok(f, ip) {
                return None;
            }
        }
        let blk = block();
        let mask_id = blk._r1[0];
        let mask_seed = u32::from_le_bytes([blk._r1[1], blk._r1[2], blk._r1[3], blk._r1[4]]);
        let mut req = [0u8; REQ_MAX];
        let req_len = http::request_accept_masked(&u, accept, mask_id, mask_seed, &mut req)?;
        let c = sys(SYS_TCP_DIAL, net, u32::from_be_bytes(ip) as u64, u.port as u64, 5_000, 0);
        if c < 0 {
            return None;
        }
        let conn = c as u64;
        s.sub_resp.reset();
        let mut out = alloc::vec::Vec::new();
        let mut overflow = false;
        let until = ms_now() + 8_000;

        if u.https {
            if !heap_room_for_https() {
                sys(SYS_TCP_CLOSE, conn, 1, 0, 0, 0);
                return None;
            }
            let host_s = core::str::from_utf8(u.host.get()).unwrap_or("");
            let send = |buf: &[u8]| -> bool {
                for ch in buf.chunks(REQ_MAX) {
                    if sys(SYS_TCP_SEND, conn, ch.as_ptr() as u64, ch.len() as u64, 0, 0) != ch.len() as i64 {
                        return false;
                    }
                }
                true
            };
            let recv = |buf: &mut [u8]| -> Option<usize> {
                loop {
                    let want = buf.len().min(SEG);
                    let r = sys(SYS_TCP_RECV, conn, buf.as_mut_ptr() as u64, want as u64, 50, 0);
                    if r == E_WOULDBLOCK {
                        if keys_say_stop() || ms_now() >= until {
                            return None;
                        }
                        continue;
                    }
                    if r < 0 {
                        return None;
                    }
                    return Some(r as usize);
                }
            };
            let resp_ref = &mut s.sub_resp;
            let sink = |bytes: &[u8]| -> bool {
                let mut each = |_rr: &Resp, chunk: &[u8]| {
                    let rem = max_bytes.saturating_sub(out.len());
                    if rem == 0 {
                        overflow = true;
                        return;
                    }
                    let take = chunk.len().min(rem);
                    out.extend_from_slice(&chunk[..take]);
                    if chunk.len() > take {
                        overflow = true;
                    }
                };
                resp_ref.feed_raw(bytes, &mut each) && !overflow
            };
            let _ = tls::https_get(host_s, &req[..req_len], send, recv, sink);
        } else {
            let sent = sys(SYS_TCP_SEND, conn, req.as_ptr() as u64, req_len as u64, 0, 0);
            if sent == req_len as i64 {
                let mut seg = [0u8; SEG];
                loop {
                    let r = sys(SYS_TCP_RECV, conn, seg.as_mut_ptr() as u64, SEG as u64, 50, 0);
                    if r == 0 {
                        break;
                    }
                    if r == E_WOULDBLOCK {
                        if keys_say_stop() || ms_now() >= until {
                            break;
                        }
                        continue;
                    }
                    if r < 0 {
                        break;
                    }
                    let mut each = |_rr: &Resp, chunk: &[u8]| {
                        let rem = max_bytes.saturating_sub(out.len());
                        if rem == 0 {
                            overflow = true;
                            return;
                        }
                        let take = chunk.len().min(rem);
                        out.extend_from_slice(&chunk[..take]);
                        if chunk.len() > take {
                            overflow = true;
                        }
                    };
                    if !s.sub_resp.feed_raw(&seg[..r as usize], &mut each) || overflow {
                        break;
                    }
                }
            }
        }
        sys(SYS_TCP_CLOSE, conn, if overflow { 1 } else { 0 }, 0, 0, 0);
        s.sub_resp.closed();

        if s.sub_resp.redirect() {
            let Ok(Some(next)) = url::resolve(&u, s.sub_resp.location.get()) else {
                return None;
            };
            if u.https && !next.https {
                return None;
            }
            from = Some(ip);
            u = next;
            continue;
        }
        if (200..300).contains(&s.sub_resp.status) && !out.is_empty() {
            return Some(out);
        }
        return None;
    }
    None
}

fn load_graphical_assets() {
    let s = b();
    if !s.window || s.stop != Stop::No {
        return;
    }
    let sz = sys(SYS_CELL_DRAW, cell(), 0, 0, 0, 0);
    let vw = if sz > 0 { ((sz & 0xFFFF) as u16).max(120) } else { 640 };

    let base_url = match s.loc {
        Some(Loc::Net(u)) => Some(u),
        _ => None,
    };

    let raw_len = s.raw_len;
    if let Some(ref base) = base_url {
        if raw_len > 0 {
            let mut link_offs = [(0usize, 0usize); 4];
            let nlinks = {
                let html = &s.raw_html[..raw_len];
                let mut ptrs = [&b""[..]; 4];
                let n = layout::Document::collect_stylesheets(html, &mut ptrs);
                let base_ptr = html.as_ptr() as usize;
                for k in 0..n {
                    let off = (ptrs[k].as_ptr() as usize).saturating_sub(base_ptr);
                    link_offs[k] = (off, ptrs[k].len());
                }
                n
            };
            s.ext_css_len = 0;
            for k in 0..nlinks {
                if keys_say_stop() {
                    return;
                }
                let (off, len) = link_offs[k];
                let mut href_copy = alloc::vec::Vec::new();
                href_copy.extend_from_slice(&s.raw_html[off..off + len]);
                if let Some(css_bytes) = fetch_subresource(Some(base), &href_copy, b"text/css, */*;q=0.1", EXT_CSS_MAX) {
                    let room = EXT_CSS_MAX.saturating_sub(s.ext_css_len);
                    let take = css_bytes.len().min(room);
                    s.ext_css[s.ext_css_len..s.ext_css_len + take].copy_from_slice(&css_bytes[..take]);
                    s.ext_css_len += take;
                    if s.ext_css_len < EXT_CSS_MAX {
                        s.ext_css[s.ext_css_len] = b'\n';
                        s.ext_css_len += 1;
                    }
                }
            }
        }
    }

    let html_bytes: &[u8] = if raw_len > 0 { &s.raw_html[..raw_len] } else { layout::START_PAGE_HTML };
    s.doc.parse_css_and_html(html_bytes, &[&s.ext_css[..s.ext_css_len]], &[], vw);

    let n_imgs = s.doc.nimages.min(MAX_READY_IMGS);
    let mut live_rgbx = 0usize;
    s.gfx_n_ready = 0;
    for i in 0..n_imgs {
        if keys_say_stop() {
            break;
        }
        let im_id = s.doc.images[i].id;
        let Some(src_slice) = s.doc.image_src(i) else { continue };
        let mut src_buf = alloc::vec::Vec::new();
        src_buf.extend_from_slice(src_slice);

        let raw_img = if src_buf.len() >= 5 && src_buf[..5].eq_ignore_ascii_case(b"data:") {
            img::decode_data_uri(&src_buf, 512 * 1024)
        } else if let Some(ref base) = base_url {
            fetch_subresource(Some(base), &src_buf, b"image/png, image/jpeg", 512 * 1024)
        } else {
            None
        };
        drop(src_buf);

        let Some(compressed) = raw_img else { continue };
        let decoded = img::decode(&compressed);
        drop(compressed);
        let Ok(dec) = decoded else { continue };
        let px_bytes = (dec.width as usize).saturating_mul(dec.height as usize).saturating_mul(4);
        if live_rgbx.saturating_add(px_bytes) > 8 * 1024 * 1024 {
            continue;
        }
        if upload_image_strips(im_id, &dec) {
            live_rgbx = live_rgbx.saturating_add(px_bytes);
            if im_id >= 1 && im_id <= 32 {
                s.gfx_uploaded_mask |= 1u32 << (im_id - 1);
            }
            if s.gfx_n_ready < MAX_READY_IMGS {
                s.gfx_ready_imgs[s.gfx_n_ready] = (im_id, dec.width, dec.height);
                s.gfx_n_ready += 1;
            }
        }
    }
    s.gfx_dirty = true;
}

/// Upload a decoded RGBX image to kernel slot `id` in <= 64 KiB strips (AFR-0001 7.10).
fn upload_image_strips(id: u16, decoded: &img::DecodedImage) -> bool {
    let w = decoded.width as usize;
    let h = decoded.height as usize;
    if w == 0 || h == 0 || w > 1024 || h > 1024 {
        return false;
    }
    let row_bytes = w * 4;
    let rows_per_strip = (65_536 / row_bytes).max(1).min(h);
    let mut strip = alloc::vec![0u8; rows_per_strip * row_bytes];
    let wh = (decoded.width as u64) | ((decoded.height as u64) << 16);
    let mut row = 0usize;
    while row < h {
        let take = (h - row).min(rows_per_strip);
        for r in 0..take {
            let src = (row + r) * w;
            let dst = r * row_bytes;
            for c in 0..w {
                let le = decoded.rgbx[src + c].to_le_bytes();
                strip[dst + c * 4..dst + c * 4 + 4].copy_from_slice(&le);
            }
        }
        let id_row = (id as u64) | ((row as u64) << 16);
        let rc = sys(SYS_CELL_IMAGE, cell(), id_row, wh, strip.as_ptr() as u64, (take * row_bytes) as u64);
        if rc < 0 {
            return false;
        }
        row += take;
    }
    true
}

fn draw_all(w: &Win) {
    if w.cols < 10 || w.rows < 3 {
        return;
    }
    draw_bar(w);
    draw_body(w);
    draw_foot(w);
    draw_gfx(w);
}

fn push_hist(stack: &mut [Option<Loc>; HIST], n: &mut usize, l: Loc) {
    if *n == HIST {
        stack.copy_within(1.., 0);
        *n -= 1;
    }
    stack[*n] = Some(l);
    *n += 1;
}

fn nav_back(w: &mut Win) -> bool {
    let s = b();
    if s.nhist == 0 {
        set_status(&[b"nothing to go back to"]);
        draw_foot(w);
        return true;
    }
    if let Some(cur) = s.loc {
        push_hist(&mut s.fwd, &mut s.nfwd, cur);
    }
    s.nhist -= 1;
    if let Some(l) = s.hist[s.nhist].take() {
        out(&[b"[dira] back"]);
        return go(w, l, false);
    }
    true
}

fn nav_forward(w: &mut Win) -> bool {
    let s = b();
    if s.nfwd == 0 {
        set_status(&[b"nothing to go forward to"]);
        draw_foot(w);
        return true;
    }
    if let Some(cur) = s.loc {
        push_hist(&mut s.hist, &mut s.nhist, cur);
    }
    s.nfwd -= 1;
    if let Some(l) = s.fwd[s.nfwd].take() {
        out(&[b"[dira] forward"]);
        return go(w, l, false);
    }
    true
}

fn nav_home(w: &mut Win) -> bool {
    let mut name: Buf<NAME_MAX> = Buf::new();
    name.push(b"home.html");
    go(w, Loc::File(name), true)
}

fn go(w: &mut Win, to: Loc, remember: bool) -> bool {
    let s = b();
    if remember {
        if let Some(cur) = s.loc {
            push_hist(&mut s.hist, &mut s.nhist, cur);
        }
        s.fwd = [None; HIST];
        s.nfwd = 0;
    }
    if s.window {
        clear_kernel_images();
    }
    w.mode = Mode::Browse;
    s.loc = Some(to);
    s.page.reset();
    s.raw_len = 0;
    s.gfx_scroll = 0;
    s.gfx_dirty = true;
    s.nrows = 0;
    w.top = 0;
    let mut shown = Shown::new();
    loc_text(&to, &mut shown);
    set_status(&[b"Loading ", shown.get()]);
    draw_all(w);
    load(to);
    if s.resp.status == 200 && s.resp.kind == Kind::Html && s.page.n < 40 && s.page.nlinks == 0 {
        s.page.note(
            b"[Dira M3: this page is mainly a script or input form. Click the top bar or press g to type any site or search words, or press h to go back.]",
            html::R_DIM,
        );
    }
    rewrap(w);
    let mut shown = Shown::new();
    if let Some(l) = &s.loc {
        loc_text(l, &mut shown);
    }
    out(&[
        b"[dira] ",
        shown.get(),
        b": ",
        s.status.get(),
        b"; ",
        Num::new(s.page.n as u64).get(),
        b" letters, ",
        Num::new(s.nrows as u64).get(),
        b" rows, ",
        Num::new(s.page.nlinks as u64).get(),
        b" links",
    ]);
    if matches!(s.stop, Stop::Close | Stop::Quit) {
        return false;
    }
    if s.window && s.stop == Stop::No {
        load_graphical_assets();
    }
    if matches!(s.stop, Stop::Close | Stop::Quit) {
        return false;
    }
    draw_all(w);
    true
}

fn follow(w: &mut Win, k: usize) -> bool {
    let s = b();
    let Some(href) = s.page.link(k) else {
        set_status(&[b"there is no link with that number"]);
        draw_foot(w);
        return true;
    };
    let mut h: Buf<{ html::LINK_MAX }> = Buf::new();
    h.push(href);
    let target = match &s.loc {
        Some(Loc::Net(base)) => url::resolve(base, h.get()),
        _ => url::parse(h.get()).map(Some).map_err(|_| "a link in a file page needs a full http:// address"),
    };
    match target {
        Ok(Some(u)) => {
            out(&[b"[dira] follow link [", Num::new(k as u64).get(), b"]"]);
            go(w, Loc::Net(u), true)
        }
        Ok(None) => {
            set_status(&[b"that link points to a place in this page"]);
            draw_foot(w);
            true
        }
        Err(e) => {
            set_status(&[e.as_bytes()]);
            draw_foot(w);
            true
        }
    }
}

fn scroll(w: &mut Win, d: isize) -> bool {
    let s = b();
    let body = w.rows.saturating_sub(2).max(1);
    let max = s.nrows.saturating_sub(body);
    let top = if d < 0 { w.top.saturating_sub(d.unsigned_abs()) } else { w.top.saturating_add(d as usize).min(max) };
    if top != w.top {
        w.top = top;
        draw_body(w);
    }
    true
}

fn key(w: &mut Win, k: u32) -> bool {
    let s = b();
    match (w.esc, k) {
        (1, 0x5B) => {
            w.esc = 2;
            return true;
        }
        (2, 0x41) => {
            w.esc = 0;
            return scroll(w, -1);
        }
        (2, 0x42) => {
            w.esc = 0;
            return scroll(w, 1);
        }
        (2, 0x35) | (2, 0x36) => {
            w.esc = if k == 0x35 { 3 } else { 4 };
            return true;
        }
        (3, 0x7E) | (4, 0x7E) => {
            let page = w.rows.saturating_sub(3).max(1) as isize;
            let d = if w.esc == 3 { -page } else { page };
            w.esc = 0;
            return scroll(w, d);
        }
        (1, _) => {
            w.esc = 0;
            if w.mode != Mode::Browse {
                w.mode = Mode::Browse;
                s.typed.clear();
                draw_bar(w);
                draw_foot(w);
            }
        }
        (2.., _) => {
            w.esc = 0;
            return true;
        }
        _ => {}
    }
    if k == 27 {
        w.esc = 1;
        return true;
    }
    let c = k as u8;
    let enter = k == 13 || k == 10;
    let back = k == 8 || k == 127;
    match w.mode {
        Mode::Address => {
            if enter {
                let mut t: Buf<{ url::PATH_MAX }> = Buf::new();
                t.push(s.typed.get());
                s.typed.clear();
                w.mode = Mode::Browse;
                match parse_bar_input(t.get()) {
                    Ok(l) => return go(w, l, true),
                    Err(e) => {
                        set_status(&[e.as_bytes()]);
                        draw_bar(w);
                        draw_foot(w);
                    }
                }
            } else if back {
                s.typed.pop();
                draw_bar(w);
            } else if k < 0x80 && (0x20..0x7f).contains(&c) {
                s.typed.push_byte(c);
                draw_bar(w);
            }
        }
        Mode::Number => {
            if k == 0x0C {
                w.mode = Mode::Address;
                s.typed.clear();
                draw_bar(w);
                draw_foot(w);
            } else if enter {
                let n = s.typed.get().iter().fold(0usize, |a, &d| a.saturating_mul(10).saturating_add((d - b'0') as usize));
                s.typed.clear();
                w.mode = Mode::Browse;
                return follow(w, n);
            } else if back {
                s.typed.pop();
                if s.typed.len() == 0 {
                    w.mode = Mode::Browse;
                }
                draw_foot(w);
            } else if c.is_ascii_digit() && k < 0x80 {
                if s.typed.len() < 3 {
                    s.typed.push_byte(c);
                }
                draw_foot(w);
            }
        }
        Mode::Browse => {
            let page = w.rows.saturating_sub(3).max(1) as isize;
            match k {
                0x20 | 0x66 => return scroll(w, page),
                0x62 => return scroll(w, -page),
                0x6A => return scroll(w, 1),
                0x6B => return scroll(w, -1),
                0x47 => return scroll(w, isize::MAX / 2),
                0x74 => return scroll(w, -(isize::MAX / 2)),
                0x71 => {
                    s.stop = Stop::Quit;
                    return false;
                }
                0x67 | 0x2F | 0x0C => {
                    w.mode = Mode::Address;
                    s.typed.clear();
                    draw_bar(w);
                    draw_foot(w);
                }
                0x72 => {
                    if let Some(l) = s.loc {
                        return go(w, l, false);
                    }
                }
                0x68 | 8 | 127 => {
                    return nav_back(w);
                }
                0x30..=0x39 => {
                    w.mode = Mode::Number;
                    s.typed.clear();
                    s.typed.push_byte(c);
                    draw_foot(w);
                }
                _ => {}
            }
        }
    }
    true
}

fn window(target: Loc) {
    let r = sys(SYS_CELL_OPEN, cell(), 84, 30, 0, 0);
    if r < 0 {
        let why: &[u8] = if r == E_WOULDBLOCK { b"another app has the cell window open" } else { b"the desk refused the window" };
        return out(&[b"dira: cannot open a window: ", why]);
    }
    let (cols, rows) = grid();
    let mut w = Win { cols: cols.min(COLS_MAX), rows, top: 0, mode: Mode::Browse, esc: 0 };
    out(&[b"[dira] window ", Num::new(w.cols as u64).get(), b"x", Num::new(w.rows as u64).get()]);
    let mut open = go(&mut w, target, false);
    while open {
        let ev = sys(SYS_CELL_EVENT, cell(), u64::MAX, 0, 0, 0); // no limit
        if ev < 0 {
            b().stop = Stop::Close;
            break;
        }
        let ev = ev as u32;
        let (kind, payload) = ((ev >> 28) & 7, ev & PAYLOAD);
        match kind {
            EV_KEY => open = key(&mut w, payload),
            EV_POINTER => {
                let px = (payload & 0x7FF) as u16;
                let py = ((payload >> 11) & 0x7FF) as u16;
                let btn = ((payload >> 22) & 3) as u8;
                let act = ((payload >> 24) & 7) as u8;
                if act == 1 && btn == 1 {
                    let s = b();
                    match s.doc.hit_test(px, py, s.gfx_vw, s.gfx_vh, s.gfx_scroll) {
                        layout::HitTarget::BackBtn => {
                            open = nav_back(&mut w);
                        }
                        layout::HitTarget::ForwardBtn => {
                            open = nav_forward(&mut w);
                        }
                        layout::HitTarget::ReloadBtn => {
                            if let Some(l) = s.loc {
                                open = go(&mut w, l, false);
                            }
                        }
                        layout::HitTarget::HomeBtn => {
                            open = nav_home(&mut w);
                        }
                        layout::HitTarget::UrlBar => {
                            w.mode = Mode::Address;
                            s.typed.clear();
                            draw_all(&w);
                        }
                        layout::HitTarget::ScrollTrack(ratio) => {
                            let body_h = s.gfx_vh.saturating_sub(layout::CHROME_H) as u32;
                            let max_s = s.doc.doc_h.saturating_sub(body_h);
                            s.gfx_scroll = (max_s.saturating_mul(ratio as u32)) / 1000;
                            draw_gfx(&w);
                        }
                        layout::HitTarget::Link(idx) => {
                            if let Some(href) = s.doc.href_of(idx) {
                                let mut h: Buf<{ html::LINK_MAX }> = Buf::new();
                                h.push(href);
                                let resolved = match &s.loc {
                                    Some(Loc::Net(base)) => url::resolve(base, h.get()).map(|o| o.map(Loc::Net)),
                                    _ => parse_loc(h.get()).map(Some),
                                };
                                if let Ok(Some(loc)) = resolved {
                                    open = go(&mut w, loc, true);
                                }
                            }
                        }
                        layout::HitTarget::None => {}
                    }
                }
            }
            EV_SCROLL => {
                let notches = (payload & 0xFFFF) as u16 as i16;
                let s = b();
                let body_h = s.gfx_vh.saturating_sub(layout::CHROME_H) as u32;
                let max_s = s.doc.doc_h.saturating_sub(body_h);
                let delta = (notches as i64) * 36;
                let next = (s.gfx_scroll as i64 + delta).clamp(0, max_s as i64) as u32;
                if next != s.gfx_scroll {
                    s.gfx_scroll = next;
                    draw_gfx(&w);
                }
            }
            EV_RESIZE => {
                let (c, r) = (((payload >> 14) & 0x3FFF) as usize, (payload & 0x3FFF) as usize);
                w.cols = c.min(COLS_MAX);
                w.rows = r;
                rewrap(&mut w);
                draw_all(&w);
            }
            EV_CLOSE_REQUEST | EV_CLOSED => {
                b().stop = Stop::Close;
                open = false;
            }
            _ => {}
        }
    }
    out(&[b"[dira] closed (", if b().stop == Stop::Close { &b"the close box"[..] } else { &b"q"[..] }, b")"]);
}
