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
#[path = "../../../kernel/src/dira/cookie.rs"]
mod cookie;
#[path = "../../../kernel/src/dira/svg.rs"]
mod svg;
#[path = "../../../kernel/src/dira/js.rs"]
mod js;
// M2 (HTTPS): Dira's heap and its TLS 1.3 crypto provider (DIRA_M2_BUILD_PLAN.md)
extern crate alloc;
mod heap;
mod tls;

use core::arch::{asm, global_asm};
use core::panic::PanicInfo;
use html::{Html, Page};
use http::{ContentEncoding, Kind, Method, ReqOpts, Resp};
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
const RAW_HTML_MAX: usize = 256 * 1024;
const EXT_CSS_MAX: usize = 128 * 1024;
const MAX_READY_IMGS: usize = 16;

const MAX_TABS: usize = 4;

/// One HTTP/1.1 request buffer (fits cookies + short POST body, sent in <= 1024 B TCP segments).
const REQ_MAX: usize = 2048;
/// One wire chunk when calling SYS_TCP_SEND.
const SEND_CHUNK: usize = 1024;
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

fn tcp_send_all(conn: u64, buf: &[u8]) -> i64 {
    for ch in buf.chunks(SEND_CHUNK) {
        let mut sent = 0usize;
        while sent < ch.len() {
            let sub = &ch[sent..];
            let r = sys(SYS_TCP_SEND, conn, sub.as_ptr() as u64, sub.len() as u64, 0, 0);
            if r < 0 {
                return r;
            }
            if r == 0 {
                return -1;
            }
            sent = sent.saturating_add(r as usize);
        }
    }
    0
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
const COLS_MAX: usize = 160;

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

struct TabSlot {
    used: bool,
    loc: Option<Loc>,
    top_host: Buf<128>,
    title: Buf<36>,
    status: Buf<100>,
    scroll: u32,
    hist: [Option<Loc>; HIST],
    nhist: usize,
    fwd: [Option<Loc>; HIST],
    nfwd: usize,
    cached_html: Option<alloc::vec::Vec<u8>>,
    cached_css: Option<alloc::vec::Vec<u8>>,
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
    top_host: Buf<128>,
    sub_resp: Resp,
    hist: [Option<Loc>; HIST],
    nhist: usize,
    fwd: [Option<Loc>; HIST],
    nfwd: usize,
    stop: Stop,
    stop_at: u64,
    window: bool,
    web2_mode: bool,
    cookies: cookie::CookieJar,
    raw_html: alloc::vec::Vec<u8>,
    ext_css: alloc::vec::Vec<u8>,
    gfx_ready_imgs: [(u16, u16, u16); MAX_READY_IMGS],
    gfx_n_ready: usize,
    gfx_uploaded_mask: u32,
    doc: layout::Document,
    gfx_scroll: u32,
    gfx_vw: u16,
    gfx_vh: u16,
    gfx_dirty: bool,
    hover_pt: Option<(u16, u16)>,
    focused_input: Option<u8>,
    form_vals: [Buf<128>; layout::MAX_INPUTS],
    form_touched: u16,
    tabs: [TabSlot; MAX_TABS],
    active_tab: usize,
    ntabs: usize,
    js_rt: js::JsRuntime,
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
        core::ptr::write_bytes(core::ptr::addr_of_mut!((*s).resp), 0, 1);
        (*s).resp.reset();
        core::ptr::addr_of_mut!((*s).starts).write([0; ROWS_MAX]);
        core::ptr::addr_of_mut!((*s).nrows).write(0);
        core::ptr::addr_of_mut!((*s).width).write(0);
        core::ptr::addr_of_mut!((*s).status).write(Buf::new());
        core::ptr::addr_of_mut!((*s).typed).write(Buf::new());
        core::ptr::addr_of_mut!((*s).loc).write(None);
        core::ptr::addr_of_mut!((*s).top_host).write(Buf::new());
        core::ptr::write_bytes(core::ptr::addr_of_mut!((*s).sub_resp), 0, 1);
        (*s).sub_resp.reset();
        core::ptr::addr_of_mut!((*s).hist).write([None; HIST]);
        core::ptr::addr_of_mut!((*s).nhist).write(0);
        core::ptr::addr_of_mut!((*s).fwd).write([None; HIST]);
        core::ptr::addr_of_mut!((*s).nfwd).write(0);
        core::ptr::addr_of_mut!((*s).stop).write(Stop::No);
        core::ptr::addr_of_mut!((*s).stop_at).write(0);
        core::ptr::addr_of_mut!((*s).window).write(false);
        core::ptr::addr_of_mut!((*s).web2_mode).write(false);
        core::ptr::write_bytes(core::ptr::addr_of_mut!((*s).cookies), 0, 1);
        (*s).cookies = cookie::CookieJar::new();
        core::ptr::addr_of_mut!((*s).raw_html).write(alloc::vec::Vec::new());
        core::ptr::addr_of_mut!((*s).ext_css).write(alloc::vec::Vec::new());
        core::ptr::addr_of_mut!((*s).gfx_ready_imgs).write([(0, 0, 0); MAX_READY_IMGS]);
        core::ptr::addr_of_mut!((*s).gfx_n_ready).write(0);
        core::ptr::addr_of_mut!((*s).gfx_uploaded_mask).write(0);
        core::ptr::write_bytes(core::ptr::addr_of_mut!((*s).doc), 0, 1);
        (*s).doc.clear();
        core::ptr::addr_of_mut!((*s).gfx_scroll).write(0);
        core::ptr::addr_of_mut!((*s).gfx_vw).write(0);
        core::ptr::addr_of_mut!((*s).gfx_vh).write(0);
        core::ptr::addr_of_mut!((*s).gfx_dirty).write(true);
        core::ptr::addr_of_mut!((*s).hover_pt).write(None);
        core::ptr::addr_of_mut!((*s).focused_input).write(None);
        core::ptr::addr_of_mut!((*s).form_vals).write([Buf::new(); layout::MAX_INPUTS]);
        core::ptr::addr_of_mut!((*s).form_touched).write(0);
        for t in 0..MAX_TABS {
            core::ptr::addr_of_mut!((*s).tabs[t]).write(TabSlot {
                used: t == 0,
                loc: None,
                top_host: Buf::new(),
                title: Buf::new(),
                status: Buf::new(),
                scroll: 0,
                hist: [None; HIST],
                nhist: 0,
                fwd: [None; HIST],
                nfwd: 0,
                cached_html: None,
                cached_css: None,
            });
        }
        core::ptr::addr_of_mut!((*s).active_tab).write(0);
        core::ptr::addr_of_mut!((*s).ntabs).write(1);
        core::ptr::addr_of_mut!((*s).js_rt).write(js::JsRuntime::new());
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

fn is_image_ctype(c: &[u8]) -> bool {
    c.eq_ignore_ascii_case(b"image/svg+xml")
        || c.eq_ignore_ascii_case(b"image/png")
        || c.eq_ignore_ascii_case(b"image/jpeg")
        || c.eq_ignore_ascii_case(b"image/gif")
        || c.eq_ignore_ascii_case(b"image/webp")
}

fn apply_js_result(res: js::JsResult, tag: &[u8]) -> bool {
    let s = b();
    if !res.logs.is_empty() || res.fuel_exhausted {
        out(&[
            b"[dira30] ",
            tag,
            b" logs=",
            Num::new(res.logs.len() as u64).get(),
            b" steps=",
            Num::new(res.steps_used as u64).get(),
            if res.fuel_exhausted { b" fuel=0".as_slice() } else { b" ok".as_slice() },
        ]);
    }
    let mut changed = false;
    if res.changed && !res.html.is_empty() {
        let take = res.html.len().min(RAW_HTML_MAX);
        s.raw_html.clear();
        s.raw_html.extend_from_slice(&res.html[..take]);
        s.page.reset();
        s.html.start(false, s.resp.latin1);
        s.html.feed(&mut s.page, &s.raw_html);
        s.html.finish(&mut s.page);
        s.gfx_dirty = true;
        changed = true;
    }
    if let Some(t) = res.title {
        if !t.is_empty() {
            s.page.title.clear();
            s.page.title.push(&t[..t.len().min(html::TITLE_MAX)]);
            changed = true;
        }
    }
    changed
}

fn sync_js_location() {
    let s = b();
    if let Some(ref l) = s.loc {
        let mut sh = Shown::new();
        loc_text(l, &mut sh);
        s.js_rt.set_location(sh.get());
    } else {
        s.js_rt.set_location(b"");
    }
}

fn run_loaded_scripts() {
    let s = b();
    s.js_rt.reset();
    sync_js_location();
    if !s.web2_mode || s.raw_html.is_empty() || !js::has_script_tag(&s.raw_html) {
        return;
    }
    let ext_srcs = if let Some(Loc::Net(base)) = s.loc {
        let srcs = js::collect_script_srcs(&s.raw_html);
        let mut fetched = alloc::vec::Vec::new();
        for href in srcs {
            if keys_say_stop() {
                break;
            }
            if let Some(body) = fetch_subresource(Some(&base), &href, b"application/javascript, text/javascript, */*;q=0.1", 32 * 1024) {
                fetched.push(body);
            }
        }
        fetched
    } else {
        alloc::vec::Vec::new()
    };
    let ext_refs: alloc::vec::Vec<&[u8]> = ext_srcs.iter().map(|v| v.as_slice()).collect();
    let src = s.raw_html.clone();
    let res = js::run_page_scripts_with_external(&src, &ext_refs, &mut s.js_rt);
    let _ = apply_js_result(res, b"js");
}

fn run_onclick_handler(w: &mut Win, code: &[u8]) {
    let s = b();
    if s.raw_html.is_empty() || code.is_empty() {
        return;
    }
    sync_js_location();
    let src = s.raw_html.clone();
    let res = js::run_onclick(&src, code, &mut s.js_rt);
    if apply_js_result(res, b"onclick") {
        rewrap(w);
        if s.window {
            clear_kernel_images();
            load_graphical_assets();
        }
        save_active_tab();
        draw_all(w);
    }
}

fn enc_name(enc: ContentEncoding) -> &'static [u8] {
    match enc {
        ContentEncoding::Identity => b"identity",
        ContentEncoding::Gzip => b"gzip",
        ContentEncoding::Deflate => b"deflate",
    }
}

/// Fetch and read a page into the buffers, following up to 5 redirects. The location shown becomes `loc`.
fn load(start: Loc) {
    load_req(start, Method::Get, b"");
}

fn load_req(start: Loc, start_method: Method, start_body: &[u8]) {
    let s = b();
    let t0 = ms_now();
    s.status.clear();
    s.stop = Stop::No;
    let mut u = match start {
        Loc::File(name) => {
            s.loc = Some(start);
            s.top_host.clear();
            let n = name.get();
            match mapped_file(n) {
                None => message_page(&[
                    b"There is no file by that name in the store.",
                    b"The Files window lists the files there; dira file <name> opens one of them.",
                ]),
                Some(bytes) => {
                    s.page.reset();
                    let is_txt = n.ends_with(b".txt");
                    s.raw_html.clear();
                    if n == b"home.html" {
                        let take = layout::START_PAGE_HTML.len().min(RAW_HTML_MAX);
                        s.raw_html.extend_from_slice(&layout::START_PAGE_HTML[..take]);
                        s.page.title.clear();
                        s.page.title.push(b"Dira 3.5");
                    } else if is_txt {
                        push_raw_pre(&mut s.raw_html, bytes);
                        finish_raw_pre(&mut s.raw_html);
                    } else {
                        let take = bytes.len().min(RAW_HTML_MAX);
                        s.raw_html.extend_from_slice(&bytes[..take]);
                    }
                    s.html.start(is_txt, false);
                    s.html.feed(&mut s.page, if n == b"home.html" { b"<h1>Dira 3.5</h1><p>Start page</p>" } else { bytes });
                    s.html.finish(&mut s.page);
                    if n != b"home.html" && !is_txt {
                        run_loaded_scripts();
                    }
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
    let web2 = s.web2_mode;
    if web2 {
        s.top_host.clear();
        let h = u.host.get();
        let _ = s.top_host.push(&h[..h.len().min(128)]);
    }
    let net = block().net_h as u64;
    let mut from: Option<[u8; 4]> = None;
    let mut hops: Buf<72> = Buf::new();
    let mut cur_method = start_method;
    let mut owned_body = alloc::vec::Vec::new();
    if start_method == Method::Post && !start_body.is_empty() {
        owned_body.extend_from_slice(start_body);
    }

    for hop in 0..=5 {
        if web2 {
            s.top_host.clear();
            let hh = u.host.get();
            let _ = s.top_host.push(&hh[..hh.len().min(128)]);
        }
        s.raw_html.clear();
        s.loc = Some(Loc::Net(u));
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
        if web2 && s.cookies.sync_persona(mask_id, mask_seed) {
            out(&[b"[dira25] cookies wiped persona=", Num::new(mask_id as u64).get()]);
        }

        let mut req = [0u8; REQ_MAX];
        let n = if web2 {
            let mut ck = [0u8; 512];
            let ck_len = s.cookies.write_cookie_header(s.top_host.get(), &u, true, &mut ck);
            let opts = ReqOpts {
                method: cur_method,
                accept: b"text/html, text/plain;q=0.9, image/svg+xml;q=0.8",
                allow_gzip: true,
                cookie: &ck[..ck_len],
                form_body: if cur_method == Method::Post { &owned_body } else { b"" },
                mask: mask_id,
                seed: mask_seed,
            };
            let Some(rn) = http::request_with(&u, &opts, &mut req) else {
                message_page(&[b"This address or form request is too long for Dira (at most 2048 bytes)."]);
                return set_status(&[b"address too long"]);
            };
            rn
        } else {
            let Some(rn) = http::request_masked(&u, mask_id, mask_seed, &mut req[..1024]) else {
                message_page(&[b"This address is too long for Dira M1 (one request is at most 1024 bytes)."]);
                return set_status(&[b"address too long"]);
            };
            rn
        };

        if hops.len() > 0 {
            hops.push(b" -> ");
        }
        ip_text(ip, &mut hops);
        let ipn = u32::from_be_bytes(ip) as u64;
        let c = sys(SYS_TCP_DIAL, net, ipn, u.port as u64, 10_000, 0);
        if c < 0 {
            let mut where_: Buf<16> = Buf::new();
            ip_text(ip, &mut where_);
            return net_failed(c, t0, where_.get());
        }
        let conn = c as u64;
        s.resp.reset();
        s.resp.set_allow_compressed(web2);
        s.page.reset();
        let mut started = false;
        let mut err: i64 = 0;
        let mut tls_fail: Option<tls::TlsFail> = None;
        let mut raw_body = alloc::vec::Vec::new();

        if u.https {
            let until = t0 + WAIT_MS;
            let net_err = core::cell::Cell::new(0i64);
            let host_s = core::str::from_utf8(host).unwrap_or("");
            let send = |b: &[u8]| -> bool {
                let rc = tcp_send_all(conn, b);
                if rc < 0 {
                    net_err.set(rc);
                    return false;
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
            let full_flag = core::cell::Cell::new(false);
            let (resp, html, page, raw_html) = (&mut s.resp, &mut s.html, &mut s.page, &mut s.raw_html);
            let sink = |bytes: &[u8]| -> bool {
                let mut full = false;
                let mut each = |rr: &Resp, b2: &[u8]| {
                    if web2 && (rr.content_encoding != ContentEncoding::Identity || rr.kind == Kind::Other) {
                        let cap = img::MAX_INPUT_BYTES;
                        let rem = cap.saturating_sub(raw_body.len());
                        let take = b2.len().min(rem);
                        raw_body.extend_from_slice(&b2[..take]);
                        if b2.len() > take {
                            full = true;
                        }
                        return;
                    }
                    if !began.get() {
                        html.start(rr.kind == Kind::Text, rr.latin1);
                        began.set(true);
                    }
                    if rr.kind == Kind::Html && raw_html.len() < RAW_HTML_MAX {
                        let take = b2.len().min(RAW_HTML_MAX - raw_html.len());
                        raw_html.extend_from_slice(&b2[..take]);
                    } else if rr.kind == Kind::Text {
                        push_raw_pre(raw_html, b2);
                    }
                    html.feed(page, b2);
                    if page.cut {
                        full = true;
                    }
                };
                let more = resp.feed(bytes, &mut each);
                if full {
                    full_flag.set(true);
                }
                more && !full_flag.get()
            };
            if let Err(f) = tls::https_get(host_s, &req[..n], send, recv, sink) {
                if f != tls::TlsFail::Network {
                    tls_fail = Some(f);
                }
            }
            started = began.get();
            err = net_err.get();
        } else {
            let sr = tcp_send_all(conn, &req[..n]);
            if sr < 0 {
                err = sr;
            }
            let mut seg = [0u8; SEG];
            let until = t0 + WAIT_MS;
            while err == 0 {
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
                    err = r;
                    break;
                }
                let (resp, html, page, raw_html) = (&mut s.resp, &mut s.html, &mut s.page, &mut s.raw_html);
                let mut full = false;
                let mut sink = |rr: &Resp, bytes: &[u8]| {
                    if web2 && (rr.content_encoding != ContentEncoding::Identity || rr.kind == Kind::Other) {
                        let cap = img::MAX_INPUT_BYTES;
                        let rem = cap.saturating_sub(raw_body.len());
                        let take = bytes.len().min(rem);
                        raw_body.extend_from_slice(&bytes[..take]);
                        if bytes.len() > take {
                            full = true;
                        }
                        return;
                    }
                    if !started {
                        html.start(rr.kind == Kind::Text, rr.latin1);
                        started = true;
                    }
                    if rr.kind == Kind::Html && raw_html.len() < RAW_HTML_MAX {
                        let take = bytes.len().min(RAW_HTML_MAX - raw_html.len());
                        raw_html.extend_from_slice(&bytes[..take]);
                    } else if rr.kind == Kind::Text {
                        push_raw_pre(raw_html, bytes);
                    }
                    html.feed(page, bytes);
                    if page.cut {
                        full = true;
                    }
                };
                let more = resp.feed(&seg[..r as usize], &mut sink);
                if !more || full {
                    break;
                }
            }
        }

        let how = if s.stop != Stop::No { 1 } else { 0 };
        sys(SYS_TCP_CLOSE, conn, how, 0, 0, 0);
        s.resp.closed();

        if web2 && s.resp.have_headers() {
            for ci in 0..s.resp.n_set_cookies {
                let sc = s.resp.set_cookies[ci].get();
                let ok = s.cookies.store_set_cookie(s.top_host.get(), &u, sc);
                if !ok {
                    out(&[b"[dira25] cookie rejected on ", u.host.get()]);
                }
            }
        }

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
                    if matches!(s.resp.status, 301 | 302 | 303) && cur_method == Method::Post {
                        cur_method = Method::Get;
                        owned_body.clear();
                    }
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
        if web2 && s.resp.kind == Kind::Other && is_image_ctype(s.resp.ctype.get()) {
            let enc = s.resp.content_encoding;
            let unpacked_res = match enc {
                ContentEncoding::Gzip => img::gunzip_bounded(&raw_body, 4 * 1024 * 1024),
                ContentEncoding::Deflate => img::zlib_or_raw_inflate(&raw_body, 4 * 1024 * 1024),
                ContentEncoding::Identity => Ok(core::mem::take(&mut raw_body)),
            };
            drop(raw_body);
            let unpacked = match unpacked_res {
                Ok(v) => v,
                Err(_) => {
                    let msg = if enc == ContentEncoding::Deflate {
                        b"bad deflate".as_slice()
                    } else {
                        b"bad gzip".as_slice()
                    };
                    message_page(&[b"The compressed image could not be read."]);
                    return set_status(&[msg]);
                }
            };
            if svg::looks_like_svg(&unpacked) {
                let take = unpacked.len().min(RAW_HTML_MAX);
                s.raw_html.clear();
                s.raw_html.extend_from_slice(&unpacked[..take]);
            }
            s.page.title.clear();
            s.page.title.push(b"Image");
            let mut st: Buf<100> = Buf::new();
            st.push(Num::new(s.resp.status as u64).get());
            st.push(b" ");
            st.push(phrase(s.resp.status));
            s.status = st;
            return;
        }
        if s.resp.kind == Kind::Other {
            message_page(&[b"This address is a file, not a page:", s.resp.ctype.get(), b"Dira M1 shows web pages and plain text."]);
            return set_status(&[b"not a page"]);
        }

        let final_body_bytes: u64 = if web2 && s.resp.content_encoding != ContentEncoding::Identity {
            let enc = s.resp.content_encoding;
            let unpacked_res = match enc {
                ContentEncoding::Gzip => img::gunzip_bounded(&raw_body, 4 * 1024 * 1024),
                ContentEncoding::Deflate => img::zlib_or_raw_inflate(&raw_body, 4 * 1024 * 1024),
                ContentEncoding::Identity => Ok(core::mem::take(&mut raw_body)),
            };
            drop(raw_body);
            let unpacked = match unpacked_res {
                Ok(v) => v,
                Err(_) => {
                    if enc == ContentEncoding::Deflate {
                        message_page(&[b"The compressed page could not be unpacked (bad deflate stream)."]);
                        return set_status(&[b"bad deflate"]);
                    }
                    message_page(&[b"The compressed page could not be unpacked (bad gzip stream)."]);
                    return set_status(&[b"bad gzip"]);
                }
            };
            s.html.start(s.resp.kind == Kind::Text, s.resp.latin1);
            if s.resp.kind == Kind::Html {
                let take = unpacked.len().min(RAW_HTML_MAX);
                s.raw_html.clear();
                s.raw_html.extend_from_slice(&unpacked[..take]);
            } else if s.resp.kind == Kind::Text {
                push_raw_pre(&mut s.raw_html, &unpacked);
                finish_raw_pre(&mut s.raw_html);
            }
            s.html.feed(&mut s.page, &unpacked);
            s.html.finish(&mut s.page);
            let bl = unpacked.len() as u64;
            out(&[
                b"[dira25] load enc=",
                enc_name(s.resp.content_encoding),
                b" cookies=",
                Num::new(s.cookies.count() as u64).get(),
                b" bytes=",
                Num::new(bl).get(),
            ]);
            bl
        } else {
            drop(raw_body);
            if started {
                s.html.finish(&mut s.page);
                if s.resp.kind == Kind::Text {
                    finish_raw_pre(&mut s.raw_html);
                }
            }
            if web2 {
                out(&[
                    b"[dira25] load enc=",
                    enc_name(s.resp.content_encoding),
                    b" cookies=",
                    Num::new(s.cookies.count() as u64).get(),
                    b" bytes=",
                    Num::new(s.resp.body_bytes).get(),
                ]);
            }
            s.resp.body_bytes
        };

        if s.resp.kind == Kind::Html {
            run_loaded_scripts();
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
        st.push(Num::new(final_body_bytes).get());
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
    let raw_arg = &blk.arg[..(blk.arg_len as usize).min(512)];
    rig_test(raw_arg);
    let trimmed = raw_arg.trim_ascii();
    let (headless_web2, arg) = if blk.mode & MODE_TEXT != 0 && trimmed.starts_with(b"web2 ") {
        (true, trimmed[5..].trim_ascii())
    } else {
        (false, raw_arg)
    };
    let target = match parse_loc(arg) {
        Ok(t) => t,
        Err(e) => return out(&[b"dira: ", e.as_bytes()]),
    };
    if blk.mode & MODE_TEXT != 0 || blk.cell_h == NONE_H {
        b().window = false;
        b().web2_mode = headless_web2;
        load(target);
        print_page();
    } else {
        b().window = true;
        b().web2_mode = true;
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
    FormInput(u8),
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
        Mode::FormInput(_) => r.put(b" Type form input. Enter submits, Esc cancels", A_FOOT),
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

fn push_raw_pre(dst: &mut alloc::vec::Vec<u8>, bytes: &[u8]) {
    if dst.is_empty() && RAW_HTML_MAX >= 16 {
        dst.extend_from_slice(b"<pre>");
    }
    let lim = RAW_HTML_MAX.saturating_sub(6);
    for &c in bytes {
        let esc: &[u8] = match c {
            b'&' => b"&amp;",
            b'<' => b"&lt;",
            b'>' => b"&gt;",
            _ => {
                if dst.len() >= lim {
                    break;
                }
                dst.push(c);
                continue;
            }
        };
        if dst.len() + esc.len() > lim {
            break;
        }
        dst.extend_from_slice(esc);
    }
}

fn finish_raw_pre(dst: &mut alloc::vec::Vec<u8>) {
    if dst.len() >= 5 && dst.len() + 6 <= RAW_HTML_MAX && !dst.ends_with(b"</pre>") {
        dst.extend_from_slice(b"</pre>");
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
    s.ext_css.clear();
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
    if vw < 120 || vh < layout::CHROME_H + 16 {
        return;
    }
    if s.gfx_dirty || s.gfx_vw != vw {
        s.gfx_vw = vw;
        s.gfx_vh = vh;
        let html_bytes: &[u8] = if !s.raw_html.is_empty() { &s.raw_html } else { layout::START_PAGE_HTML };
        let css_slice = s.ext_css.as_slice();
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
    let mut tab_titles: [&[u8]; MAX_TABS] = [b"Tab"; MAX_TABS];
    let ntabs = s.ntabs.clamp(1, MAX_TABS);
    for t in 0..ntabs {
        if t == s.active_tab {
            tab_titles[t] = if s.page.title.len() > 0 {
                s.page.title.get()
            } else {
                shown.get()
            };
        } else if s.tabs[t].title.len() > 0 {
            tab_titles[t] = s.tabs[t].title.get();
        }
    }
    let mut fvals: [&[u8]; layout::MAX_INPUTS] = [b""; layout::MAX_INPUTS];
    for idx in 0..s.doc.ninputs.min(layout::MAX_INPUTS) {
        if (s.form_touched & (1u16 << idx)) != 0 {
            fvals[idx] = s.form_vals[idx].get();
        } else {
            fvals[idx] = s.doc.input_val(idx);
        }
    }
    let mut stream = alloc::vec![0u8; layout::MAX_STREAM_BYTES];
    let n = s.doc.encode_frame_full(
        bar_bytes,
        is_https,
        matches!(w.mode, Mode::Address),
        vw,
        vh,
        s.gfx_scroll,
        &tab_titles[..ntabs],
        s.active_tab,
        s.focused_input,
        &fvals[..s.doc.ninputs],
        s.hover_pt,
        &mut stream,
    );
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
        let mut ck = [0u8; 512];
        let ck_len = s.cookies.write_cookie_header(s.top_host.get(), &u, false, &mut ck);
        let mut req = [0u8; REQ_MAX];
        let req_len = http::request_with(
            &u,
            &ReqOpts {
                method: Method::Get,
                accept,
                allow_gzip: true,
                cookie: &ck[..ck_len],
                form_body: b"",
                mask: mask_id,
                seed: mask_seed,
            },
            &mut req,
        )?;
        let c = sys(SYS_TCP_DIAL, net, u32::from_be_bytes(ip) as u64, u.port as u64, 5_000, 0);
        if c < 0 {
            return None;
        }
        let conn = c as u64;
        s.sub_resp.reset();
        s.sub_resp.set_allow_compressed(true);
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
                tcp_send_all(conn, buf) == 0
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
            if tcp_send_all(conn, &req[..req_len]) < 0 {
                overflow = true;
            }
            if !overflow {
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

        for ci in 0..s.sub_resp.n_set_cookies {
            let _ = s.cookies.store_set_cookie(s.top_host.get(), &u, s.sub_resp.set_cookies[ci].get());
        }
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
            return match s.sub_resp.content_encoding {
                ContentEncoding::Gzip => img::gunzip_bounded(&out, max_bytes).ok(),
                ContentEncoding::Deflate => img::zlib_or_raw_inflate(&out, max_bytes).ok(),
                ContentEncoding::Identity => Some(out),
            };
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

    if let Some(ref base) = base_url {
        if !s.raw_html.is_empty() && s.ext_css.is_empty() {
            let mut link_offs = [(0usize, 0usize); 4];
            let nlinks = {
                let html = s.raw_html.as_slice();
                let mut ptrs = [&b""[..]; 4];
                let n = layout::Document::collect_stylesheets(html, &mut ptrs);
                let base_ptr = html.as_ptr() as usize;
                for k in 0..n {
                    let off = (ptrs[k].as_ptr() as usize).saturating_sub(base_ptr);
                    link_offs[k] = (off, ptrs[k].len());
                }
                n
            };
            for k in 0..nlinks {
                if keys_say_stop() {
                    return;
                }
                let (off, len) = link_offs[k];
                let mut href_copy = alloc::vec::Vec::new();
                href_copy.extend_from_slice(&s.raw_html[off..off + len]);
                if let Some(css_bytes) = fetch_subresource(Some(base), &href_copy, b"text/css, */*;q=0.1", EXT_CSS_MAX) {
                    let room = EXT_CSS_MAX.saturating_sub(s.ext_css.len());
                    let take = css_bytes.len().min(room);
                    s.ext_css.extend_from_slice(&css_bytes[..take]);
                    if s.ext_css.len() < EXT_CSS_MAX {
                        s.ext_css.push(b'\n');
                    }
                }
            }
        }
    }

    let html_bytes: &[u8] = if !s.raw_html.is_empty() { &s.raw_html } else { layout::START_PAGE_HTML };
    s.doc.parse_css_and_html(html_bytes, &[&s.ext_css], &[], vw);

    let n_imgs = s.doc.nimages.min(MAX_READY_IMGS);
    let mut live_rgbx = 0usize;
    s.gfx_n_ready = 0;
    for i in 0..n_imgs {
        let im_id = s.doc.images[i].id;
        let def_w = s.doc.images[i].w.max(16);
        let def_h = s.doc.images[i].h.max(16);
        let Some(src_slice) = s.doc.image_src(i) else { continue };
        let mut src_buf = alloc::vec::Vec::new();
        src_buf.extend_from_slice(src_slice);

        let raw_img = if svg::looks_like_svg(&src_buf) {
            Some(src_buf)
        } else if src_buf.len() >= 5 && src_buf[..5].eq_ignore_ascii_case(b"data:") {
            img::decode_data_uri(&src_buf, 512 * 1024)
        } else if let Some(ref base) = base_url {
            if keys_say_stop() {
                break;
            }
            fetch_subresource(Some(base), &src_buf, b"image/webp, image/png, image/jpeg, image/gif, image/svg+xml, */*;q=0.1", 512 * 1024)
        } else {
            None
        };

        let Some(payload) = raw_img else { continue };
        let svg_bg = s.doc.images[i].bg;
        let decoded = if svg::looks_like_svg(&payload) {
            svg::decode_svg_with_bg(&payload, def_w, def_h, svg_bg)
        } else {
            img::decode(&payload)
        };
        drop(payload);
        let Ok(dec) = decoded else { continue };
        let max_img_w = vw.saturating_sub(layout::SCROLLBAR_W + 16).clamp(64, 1024);
        let dec = img::fit_within(dec, max_img_w, 768);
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
    out(&[
        b"[dira25] assets boxes=",
        Num::new(s.doc.nboxes as u64).get(),
        b" imgs=",
        Num::new(s.gfx_n_ready as u64).get(),
        b"/",
        Num::new(n_imgs as u64).get(),
        b" forms=",
        Num::new(s.doc.nforms as u64).get(),
        b" inputs=",
        Num::new(s.doc.ninputs as u64).get(),
    ]);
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

fn home_loc() -> Loc {
    let mut name: Buf<NAME_MAX> = Buf::new();
    name.push(b"home.html");
    Loc::File(name)
}

fn nav_home(w: &mut Win) -> bool {
    go(w, home_loc(), true)
}

fn save_active_tab() {
    let s = b();
    let t = s.active_tab;
    if t >= MAX_TABS || !s.tabs[t].used {
        return;
    }
    let mut ttl: Buf<36> = Buf::new();
    if s.page.title.len() > 0 {
        let _ = ttl.push(&s.page.title.get()[..s.page.title.len().min(36)]);
    } else if let Some(l) = &s.loc {
        let mut sh = Shown::new();
        loc_text(l, &mut sh);
        let _ = ttl.push(&sh.get()[..sh.get().len().min(36)]);
    }
    let mut html_vec = alloc::vec::Vec::new();
    if !s.raw_html.is_empty() {
        html_vec.extend_from_slice(&s.raw_html);
    }
    let mut css_vec = alloc::vec::Vec::new();
    if !s.ext_css.is_empty() {
        css_vec.extend_from_slice(&s.ext_css);
    }
    s.tabs[t].loc = s.loc;
    s.tabs[t].top_host = s.top_host;
    s.tabs[t].title = ttl;
    s.tabs[t].status = s.status;
    s.tabs[t].scroll = s.gfx_scroll;
    s.tabs[t].hist = s.hist;
    s.tabs[t].nhist = s.nhist;
    s.tabs[t].fwd = s.fwd;
    s.tabs[t].nfwd = s.nfwd;
    s.tabs[t].cached_html = if html_vec.is_empty() { None } else { Some(html_vec) };
    s.tabs[t].cached_css = if css_vec.is_empty() { None } else { Some(css_vec) };
}

fn restore_active_tab(w: &mut Win) {
    let s = b();
    if s.window {
        clear_kernel_images();
    }
    let t = s.active_tab;
    s.loc = s.tabs[t].loc;
    s.top_host = s.tabs[t].top_host;
    s.status = s.tabs[t].status;
    s.gfx_scroll = s.tabs[t].scroll;
    s.hist = s.tabs[t].hist;
    s.nhist = s.tabs[t].nhist;
    s.fwd = s.tabs[t].fwd;
    s.nfwd = s.tabs[t].nfwd;
    s.focused_input = None;
    s.form_touched = 0;
    s.hover_pt = None;
    s.raw_html.clear();
    s.ext_css.clear();
    w.mode = Mode::Browse;
    w.top = 0;
    if let Some(h) = s.tabs[t].cached_html.as_ref() {
        let take = h.len().min(RAW_HTML_MAX);
        s.raw_html.extend_from_slice(&h[..take]);
    }
    if let Some(c) = s.tabs[t].cached_css.as_ref() {
        let take = c.len().min(EXT_CSS_MAX);
        s.ext_css.extend_from_slice(&c[..take]);
    }
    s.page.reset();
    let html_src: &[u8] = if !s.raw_html.is_empty() { &s.raw_html } else { layout::START_PAGE_HTML };
    s.html.start(false, false);
    s.html.feed(&mut s.page, html_src);
    s.html.finish(&mut s.page);
    if s.tabs[t].title.len() > 0 {
        s.page.title.clear();
        s.page.title.push(s.tabs[t].title.get());
    }
    rewrap(w);
    if s.window {
        load_graphical_assets();
    }
    draw_all(w);
}

fn switch_tab(w: &mut Win, idx: usize) -> bool {
    let s = b();
    if idx >= s.ntabs || idx == s.active_tab {
        return true;
    }
    save_active_tab();
    s.active_tab = idx;
    restore_active_tab(w);
    out(&[b"[dira25] tab select=", Num::new(idx as u64).get(), b" total=", Num::new(b().ntabs as u64).get()]);
    true
}

fn new_tab(w: &mut Win, to: Loc) -> bool {
    let s = b();
    if s.ntabs >= MAX_TABS {
        return true;
    }
    save_active_tab();
    let idx = s.ntabs;
    s.tabs[idx] = TabSlot {
        used: true,
        loc: Some(to),
        top_host: Buf::new(),
        title: Buf::new(),
        status: Buf::new(),
        scroll: 0,
        hist: [None; HIST],
        nhist: 0,
        fwd: [None; HIST],
        nfwd: 0,
        cached_html: None,
        cached_css: None,
    };
    s.ntabs += 1;
    s.active_tab = idx;
    s.hist = [None; HIST];
    s.nhist = 0;
    s.fwd = [None; HIST];
    s.nfwd = 0;
    let ok = go(w, to, false);
    out(&[b"[dira25] tab new=", Num::new(idx as u64).get(), b" total=", Num::new(b().ntabs as u64).get()]);
    ok
}

fn close_tab(w: &mut Win, idx: usize) -> bool {
    let s = b();
    if s.ntabs <= 1 || idx >= s.ntabs {
        return true;
    }
    s.tabs[idx].cached_html = None;
    s.tabs[idx].cached_css = None;
    for k in idx..s.ntabs - 1 {
        let next = core::mem::replace(&mut s.tabs[k + 1], TabSlot {
            used: false, loc: None, top_host: Buf::new(), title: Buf::new(), status: Buf::new(), scroll: 0,
            hist: [None; HIST], nhist: 0, fwd: [None; HIST], nfwd: 0, cached_html: None, cached_css: None,
        });
        s.tabs[k] = next;
    }
    s.tabs[s.ntabs - 1].used = false;
    s.ntabs -= 1;
    if s.active_tab >= s.ntabs {
        s.active_tab = s.ntabs - 1;
    } else if idx < s.active_tab {
        s.active_tab -= 1;
    }
    restore_active_tab(w);
    out(&[b"[dira25] tab close=", Num::new(idx as u64).get(), b" total=", Num::new(b().ntabs as u64).get()]);
    true
}

fn submit_form(w: &mut Win, form_idx: u8) -> bool {
    let s = b();
    if (form_idx as usize) >= s.doc.nforms {
        return true;
    }
    let is_post = s.doc.forms[form_idx as usize].is_post;
    let action_bytes = s.doc.form_action(form_idx);
    let mut act_buf: Buf<{ html::LINK_MAX }> = Buf::new();
    act_buf.push(action_bytes);

    let mut pairs: [(&[u8], &[u8]); layout::MAX_INPUTS] = [(b"", b""); layout::MAX_INPUTS];
    let mut np = 0usize;
    for idx in 0..s.doc.ninputs.min(layout::MAX_INPUTS) {
        let inp = s.doc.inputs[idx];
        if inp.form_idx != form_idx || inp.kind == layout::InputKind::Submit {
            continue;
        }
        let k = s.doc.input_name(idx);
        if k.is_empty() {
            continue;
        }
        let v = if (s.form_touched & (1u16 << idx)) != 0 {
            s.form_vals[idx].get()
        } else {
            s.doc.input_val(idx)
        };
        pairs[np] = (k, v);
        np += 1;
    }

    let mut enc_buf = [0u8; 768];
    let enc_len = http::form_urlencode(&pairs[..np], &mut enc_buf).unwrap_or(0);
    let target = if act_buf.len() == 0 {
        match s.loc {
            Some(Loc::Net(u)) => Ok(Some(u)),
            _ => Err("empty form action"),
        }
    } else {
        match &s.loc {
            Some(Loc::Net(base)) => url::resolve(base, act_buf.get()),
            _ => url::parse(act_buf.get()).map(Some),
        }
    };
    let Ok(Some(mut dest)) = target else {
        set_status(&[b"bad form address"]);
        draw_foot(w);
        return true;
    };
    if is_post {
        out(&[b"[dira25] submit form=", Num::new(form_idx as u64).get(), b" method=post"]);
        go_req(w, Loc::Net(dest), true, Method::Post, &enc_buf[..enc_len])
    } else {
        if enc_len > 0 {
            let p = dest.path.get();
            let qpos = p.iter().position(|&c| c == b'?').unwrap_or(p.len());
            dest.path.truncate(qpos);
            let _ = dest.path.push_byte(b'?');
            let _ = dest.path.push(&enc_buf[..enc_len]);
        }
        out(&[b"[dira25] submit form=", Num::new(form_idx as u64).get(), b" method=get"]);
        go_req(w, Loc::Net(dest), true, Method::Get, b"")
    }
}

fn go(w: &mut Win, to: Loc, remember: bool) -> bool {
    go_req(w, to, remember, Method::Get, b"")
}

fn go_req(w: &mut Win, to: Loc, remember: bool, method: Method, body: &[u8]) -> bool {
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
    s.focused_input = None;
    s.form_touched = 0;
    s.hover_pt = None;
    for fv in &mut s.form_vals {
        fv.clear();
    }
    s.loc = Some(to);
    s.page.reset();
    s.raw_html.clear();
    s.gfx_scroll = 0;
    s.gfx_dirty = true;
    s.nrows = 0;
    w.top = 0;
    let mut shown = Shown::new();
    loc_text(&to, &mut shown);
    set_status(&[b"Loading ", shown.get()]);
    draw_all(w);
    load_req(to, method, body);
    if !s.web2_mode && s.resp.status == 200 && s.resp.kind == Kind::Html && s.page.n < 40 && s.page.nlinks == 0 {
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
    save_active_tab();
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
                s.focused_input = None;
                draw_bar(w);
                draw_foot(w);
                draw_gfx(w);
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
                draw_gfx(w);
            } else if k < 0x80 && (0x20..0x7f).contains(&c) {
                s.typed.push_byte(c);
                draw_bar(w);
                draw_gfx(w);
            }
        }
        Mode::FormInput(idx) => {
            let ii = idx as usize;
            if k == 0x09 {
                let mut next = None;
                let mut pos = ii + 1;
                while pos < s.doc.ninputs.min(layout::MAX_INPUTS) {
                    if matches!(s.doc.inputs[pos].kind, layout::InputKind::Text | layout::InputKind::Password) {
                        next = Some(pos);
                        break;
                    }
                    pos += 1;
                }
                if let Some(ni) = next {
                    if (s.form_touched & (1u16 << ni)) == 0 {
                        s.form_vals[ni].clear();
                        let _ = s.form_vals[ni].push(s.doc.input_val(ni));
                        s.form_touched |= 1u16 << ni;
                    }
                    s.focused_input = Some(ni as u8);
                    w.mode = Mode::FormInput(ni as u8);
                } else {
                    s.focused_input = None;
                    w.mode = Mode::Browse;
                }
                draw_foot(w);
                draw_gfx(w);
            } else if enter {
                w.mode = Mode::Browse;
                s.focused_input = None;
                let fidx = if ii < s.doc.ninputs { s.doc.inputs[ii].form_idx } else { 0 };
                return submit_form(w, fidx);
            } else if back {
                if ii < layout::MAX_INPUTS {
                    s.form_touched |= 1u16 << ii;
                    s.form_vals[ii].pop();
                    draw_gfx(w);
                }
            } else if k < 0x80 && (0x20..0x7f).contains(&c) {
                if ii < layout::MAX_INPUTS {
                    s.form_touched |= 1u16 << ii;
                    s.form_vals[ii].push_byte(c);
                    draw_gfx(w);
                }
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
                0x09 => {
                    for ii in 0..s.doc.ninputs.min(layout::MAX_INPUTS) {
                        if matches!(s.doc.inputs[ii].kind, layout::InputKind::Text | layout::InputKind::Password) {
                            if (s.form_touched & (1u16 << ii)) == 0 {
                                s.form_vals[ii].clear();
                                let _ = s.form_vals[ii].push(s.doc.input_val(ii));
                                s.form_touched |= 1u16 << ii;
                            }
                            s.focused_input = Some(ii as u8);
                            w.mode = Mode::FormInput(ii as u8);
                            draw_foot(w);
                            draw_gfx(w);
                            break;
                        }
                    }
                }
                0x14 => return new_tab(w, home_loc()),
                0x17 => return close_tab(w, s.active_tab),
                0x5B => {
                    let prev = s.active_tab.saturating_sub(1);
                    return switch_tab(w, prev);
                }
                0x5D => {
                    let next = (s.active_tab + 1).min(s.ntabs.saturating_sub(1));
                    return switch_tab(w, next);
                }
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
                    draw_gfx(w);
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

fn pointer_hits_hover_box(s: &State, pt: Option<(u16, u16)>) -> Option<usize> {
    let (px, py) = pt?;
    if py < layout::CHROME_H || px >= s.gfx_vw.saturating_sub(layout::SCROLLBAR_W) {
        return None;
    }
    let dy = s.gfx_scroll.saturating_add((py - layout::CHROME_H) as u32);
    for (idx, bx) in s.doc.boxes[..s.doc.nboxes].iter().enumerate().rev() {
        if (bx.hover_bg >> 24) != 0 || (bx.hover_fg >> 24) != 0 || (bx.hover_border >> 24) != 0 {
            if px >= bx.x && px < bx.x.saturating_add(bx.w) && dy >= bx.y && dy < bx.y.saturating_add(bx.h as u32) {
                return Some(idx);
            }
        }
    }
    None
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
                if act == 0 {
                    let s = b();
                    let old = pointer_hits_hover_box(s, s.hover_pt);
                    s.hover_pt = Some((px, py));
                    let now = pointer_hits_hover_box(s, s.hover_pt);
                    if old != now {
                        draw_gfx(&w);
                    }
                } else if act == 1 && btn == 1 {
                    let s = b();
                    let ntabs = s.ntabs;
                    match s.doc.hit_test_full(px, py, s.gfx_vw, s.gfx_vh, s.gfx_scroll, ntabs) {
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
                            s.focused_input = None;
                            draw_all(&w);
                        }
                        layout::HitTarget::TabSelect(ti) => {
                            open = switch_tab(&mut w, ti as usize);
                        }
                        layout::HitTarget::TabClose(ti) => {
                            open = close_tab(&mut w, ti as usize);
                        }
                        layout::HitTarget::TabNew => {
                            open = new_tab(&mut w, home_loc());
                        }
                        layout::HitTarget::FormInput(idx) => {
                            let ii = idx as usize;
                            if ii < layout::MAX_INPUTS {
                                if (s.form_touched & (1u16 << ii)) == 0 {
                                    s.form_vals[ii].clear();
                                    let _ = s.form_vals[ii].push(s.doc.input_val(ii));
                                    s.form_touched |= 1u16 << ii;
                                }
                                s.focused_input = Some(idx);
                                w.mode = Mode::FormInput(idx);
                                draw_gfx(&w);
                            }
                        }
                        layout::HitTarget::FormSubmit(fidx) => {
                            open = submit_form(&mut w, fidx);
                        }
                        layout::HitTarget::ScrollTrack(ratio) => {
                            let body_h = s.gfx_vh.saturating_sub(layout::CHROME_H) as u32;
                            let max_s = s.doc.doc_h.saturating_sub(body_h);
                            s.gfx_scroll = (max_s.saturating_mul(ratio as u32)) / 1000;
                            draw_gfx(&w);
                        }
                        layout::HitTarget::Link(idx) => {
                            if let Some(href) = s.doc.href_of(idx) {
                                if let Some(js_code) = href.strip_prefix(b"@js://") {
                                    let code_copy = js_code.to_vec();
                                    run_onclick_handler(&mut w, &code_copy);
                                } else {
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
                let (mut c, mut r) = (((payload >> 14) & 0x3FFF) as usize, (payload & 0x3FFF) as usize);
                let g = sys(SYS_CELL_SIZE, cell(), 0, 0, 0, 0);
                if g > 0 {
                    let g = g as u64;
                    c = ((g >> 14) & 0x3FFF) as usize;
                    r = (g & 0x3FFF) as usize;
                }
                w.cols = c.min(COLS_MAX);
                w.rows = r;
                b().gfx_dirty = true;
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
    clear_kernel_images();
    out(&[b"[dira] closed (", if b().stop == Stop::Close { &b"the close box"[..] } else { &b"q"[..] }, b")"]);
}
