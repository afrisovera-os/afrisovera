//! Ring-3 HTTP/1.1 + TLS 1.3 + ACME HTTP-01 + afri-drive server daemon (`userland/afri-httpd`, AFR-0001 7.9).
//! Runs strictly in CPL 3 with inbound-only `Grant::Net` (`classes == 0`), confined read-only scopes
//! (`Www`, `AcmeChallenge`, `TlsKeys`), read/write `Drive`, `SYS_RANDOM_FILL` (77), and `SYS_TIME_NOW` (78).

#![no_std]
#![no_main]

extern crate alloc;

mod heap;
mod tls_srv;

use afri_drive_proto::{
    format_drive_error, format_drive_headers, format_propfind_xml, parse_drive_request,
    verify_share_token, DriveMethod, DriveParseStatus, DriveTarget, ShareErr,
    MAX_HEADER_BYTES as DRV_MAX_HDR, RIGHT_DELETE, RIGHT_LIST, RIGHT_READ, RIGHT_WRITE,
};
use afri_httpd_proto::{
    content_type_for, format_afrigate_request, format_error_response, format_https_redirect,
    format_response_headers, parse_cgi_response, parse_request, Method, ParseStatus, RouteKind,
    MAX_APP_BODY, MAX_CGI_REQ, MAX_CGI_RESP, MAX_HEADER_BYTES,
};
use alloc::sync::Arc;
use core::arch::{asm, global_asm};
use core::panic::PanicInfo;
use rustls::server::UnbufferedServerConnection;
use rustls::unbuffered::{AppDataRecord, ConnectionState, UnbufferedStatus};
use zeroize::Zeroize;

global_asm!(
    r#"
.section .text.entry
.global _start
_start:
    jmp httpd_start
"#
);

const SYS_EXIT: u64 = 0;
const SYS_PUTC: u64 = 11;
const SYS_VMO_CREATE: u64 = 32;
const SYS_VMO_MAP: u64 = 33;
const SYS_TCP_DIAL: u64 = 72;
const SYS_TCP_SEND: u64 = 73;
const SYS_TCP_RECV: u64 = 74;
const SYS_TCP_CLOSE: u64 = 75;
const SYS_DNS_A: u64 = 76;
const SYS_CLOCK_MONOTONIC: u64 = 79;
const SYS_TCP_LISTEN: u64 = 80;
const SYS_TCP_ACCEPT: u64 = 81;
const SYS_VFS_STAT: u64 = 85;
const SYS_VFS_READ: u64 = 86;
const SYS_VFS_WRITE_AT: u64 = 89;
const SYS_VFS_DELETE: u64 = 90;
const SYS_VFS_LIST: u64 = 91;
const SYS_AFRIGATE_CALL: u64 = 95;

const E_PERM: i64 = -1;
const E_INVAL: i64 = -5;
const E_WOULDBLOCK: i64 = -7;
const E_CANCELED: i64 = -10;
const E_NOENT: i64 = -32;
const E_NOTFILE: i64 = -33;
const E_NOSPC: i64 = -37;
const E_ROFS: i64 = -39;

const H_NET: u64 = 0;
const H_WWW: u64 = 1;
const H_ACME: u64 = 2;
const H_TLS: u64 = 3;
const H_DRIVE: u64 = 4;
const H_GATE: u64 = 7;
const AFRIGATE_TIMEOUT_MS: u64 = 5000;

const HEADER_DEADLINE_NS: u64 = 5_000_000_000;
const IDLE_TIMEOUT_MS: i64 = 10_000;
const ACCEPT_POLL_MS_HTTP_ONLY: i64 = 2_000;
const ACCEPT_POLL_MS_DUAL: i64 = 50;
const TCP_SEND_CHUNK: usize = 512;
const VFS_IO_CHUNK: usize = 4096;

const USER_BASE: u64 = 0x100_0000_0000;
const DATA_VA: u64 = USER_BASE + 0x10_0000;
const MAP_LO: u64 = USER_BASE + 0x4000_0000;
const MEM_BYTES: u64 = 256 * 1024;
const STATE_MAX: usize = 128 * 1024;
const HEAP_BYTES: u64 = 512 * 1024;
const HEAP_SLOT_VA: u64 = DATA_VA + 4032;

const HTTPS_CONN_HEAP_NEED: usize = 64 * 1024 + tls_srv::IN_MAX + tls_srv::OUT_MAX + 32 * 1024;

#[inline(always)]
pub(crate) fn sys6(n: u64, a: u64, b: u64, c: u64, d: u64, e: u64, f: u64) -> i64 {
    let r: u64;
    // SAFETY: Mansa `int 0x80` syscall gate; kernel preserves non-rax registers.
    unsafe {
        asm!(
            "int 0x80",
            inlateout("rax") n => r,
            in("rdi") a,
            in("rsi") b,
            in("rdx") c,
            in("rcx") d,
            in("r8") e,
            in("r9") f,
            options(nostack)
        );
    }
    r as i64
}

pub(crate) fn sys5(n: u64, a: u64, b: u64, c: u64, d: u64, e: u64) -> i64 {
    sys6(n, a, b, c, d, e, 0)
}

fn exit(code: u64) -> ! {
    let _ = sys5(SYS_EXIT, code, 0, 0, 0, 0);
    loop {
        core::hint::spin_loop();
    }
}

fn puts(s: &[u8]) {
    for &b in s {
        let _ = sys5(SYS_PUTC, b as u64, 0, 0, 0, 0);
    }
}

fn clock_ns() -> u64 {
    sys5(SYS_CLOCK_MONOTONIC, 0, 0, 0, 0, 0) as u64
}

// ---------------------------------------------------------------------------
// Zeroing heap & GlobalAlloc in DATA_VA + VMO
// ---------------------------------------------------------------------------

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

fn heap() -> Option<&'static mut heap::Heap<'static>> {
    // SAFETY: single-threaded daemon; HEAP_SLOT_VA sits inside kernel-mapped writable DATA_VA.
    unsafe {
        let hs = &mut *heap_slot();
        if hs.heap.is_none() && !hs.failed {
            let h = sys5(SYS_VMO_CREATE, HEAP_BYTES, 0, 0, 0, 0);
            let at = if h >= 0 {
                sys5(SYS_VMO_MAP, h as u64, 0, HEAP_BYTES, 3, 0)
            } else {
                h
            };
            if at <= 0 {
                hs.failed = true;
                return None;
            }
            hs.base = at as usize;
            let mem = core::slice::from_raw_parts_mut(at as *mut u8, HEAP_BYTES as usize);
            hs.heap = Some(heap::Heap::new(mem));
        }
        hs.heap.as_mut()
    }
}

fn heap_room_for_https() -> bool {
    heap().map_or(false, |h| h.largest_free() >= HTTPS_CONN_HEAP_NEED)
}

struct HttpdAlloc;

// SAFETY: pointers come strictly from `heap::Heap` inside our VMO arena, non-overlapping and aligned.
unsafe impl core::alloc::GlobalAlloc for HttpdAlloc {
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
static ALLOC: HttpdAlloc = HttpdAlloc;

// ---------------------------------------------------------------------------
// State buffers placed in the mapped VMO at MAP_LO (zero .data / .bss)
// ---------------------------------------------------------------------------

struct State {
    req_buf: [u8; MAX_HEADER_BYTES + 256],
    in_buf: [u8; tls_srv::IN_MAX],
    out_buf: [u8; tls_srv::OUT_MAX],
    plain_buf: [u8; 16384 + 256],
    chunk_buf: [u8; VFS_IO_CHUNK],
    list_buf: [u8; VFS_IO_CHUNK],
    hdr_buf: [u8; 512],
    xml_buf: [u8; 8192],
    gate_req_buf: [u8; MAX_CGI_REQ],
    gate_resp_buf: [u8; MAX_CGI_RESP],
    gate_body_buf: [u8; MAX_APP_BODY],
    drive_key: [u8; 32],
    has_drive_key: bool,
    tls_cfg: Option<Arc<rustls::ServerConfig>>,
}

const _: () = assert!(core::mem::size_of::<State>() <= STATE_MAX);

fn st() -> &'static mut State {
    // SAFETY: `httpd_start` maps MEM_BYTES at MAP_LO and initializes every field before `httpd_main`.
    unsafe { &mut *(MAP_LO as *mut State) }
}

// ---------------------------------------------------------------------------
// Socket, VFS, and HTTP/TLS helpers
// ---------------------------------------------------------------------------

fn send_all(conn_h: u64, data: &[u8]) -> bool {
    let mut off = 0usize;
    while off < data.len() {
        let end = (off + TCP_SEND_CHUNK).min(data.len());
        let r = sys5(
            SYS_TCP_SEND,
            conn_h,
            data[off..end].as_ptr() as u64,
            (end - off) as u64,
            0,
            0,
        );
        if r <= 0 {
            return false;
        }
        off += r as usize;
    }
    true
}

fn send_plain_err(conn_h: u64, status: u16, keep_alive: bool) {
    let s = st();
    if let Some(n) = format_error_response(&mut s.hdr_buf, status, keep_alive) {
        let _ = send_all(conn_h, &s.hdr_buf[..n]);
    }
}

fn vfs_read_whole(scope_h: u64, rel: &[u8], out: &mut [u8]) -> Option<usize> {
    let mut size: u64 = 0;
    if sys5(
        SYS_VFS_STAT,
        scope_h,
        rel.as_ptr() as u64,
        rel.len() as u64,
        (&mut size as *mut u64) as u64,
        0,
    ) < 0
    {
        return None;
    }
    if size == 0 || size as usize > out.len() {
        return None;
    }
    let total = size as usize;
    let mut off = 0usize;
    while off < total {
        let want = (total - off).min(VFS_IO_CHUNK);
        let r = sys6(
            SYS_VFS_READ,
            scope_h,
            rel.as_ptr() as u64,
            rel.len() as u64,
            off as u64,
            out[off..].as_mut_ptr() as u64,
            want as u64,
        );
        if r <= 0 {
            return None;
        }
        off += r as usize;
    }
    Some(total)
}

fn load_tls_and_drive_keys() {
    let s = st();
    let mut cert_buf = [0u8; 8192];
    let mut key_buf = [0u8; 512];
    if let Some(cn) = vfs_read_whole(H_TLS, b"cert.der", &mut cert_buf) {
        if let Some(kn) = vfs_read_whole(H_TLS, b"key.der", &mut key_buf) {
            if let Ok(cfg) = tls_srv::build_server_config(&cert_buf[..cn], &key_buf[..kn]) {
                s.tls_cfg = Some(cfg);
            }
        }
    }
    key_buf.zeroize();
    let mut dk = [0u8; 32];
    if vfs_read_whole(H_TLS, b"drive.key", &mut dk) == Some(32) {
        s.drive_key.copy_from_slice(&dk);
        s.has_drive_key = true;
    }
    dk.zeroize();
}

fn wipe_plain_scratch(s: &mut State) {
    s.req_buf.zeroize();
    s.chunk_buf.zeroize();
    s.hdr_buf.zeroize();
}

#[inline(never)]
fn handle_plain_connection(conn_h: u64) -> bool {
    let keep_going = handle_plain_connection_inner(conn_h);
    wipe_plain_scratch(st());
    keep_going
}

#[inline(never)]
fn handle_plain_connection_inner(conn_h: u64) -> bool {
    let s = st();
    let mut filled = 0usize;
    let tls_armed = s.tls_cfg.is_some();

    loop {
        if filled == 0 {
            let r = sys5(
                SYS_TCP_RECV,
                conn_h,
                s.req_buf.as_mut_ptr() as u64,
                s.req_buf.len() as u64,
                IDLE_TIMEOUT_MS as u64,
                0,
            );
            if r == E_CANCELED {
                return false;
            }
            if r <= 0 {
                return true;
            }
            filled = r as usize;
        }

        let deadline = clock_ns().saturating_add(HEADER_DEADLINE_NS);
        let meta = loop {
            match parse_request(&s.req_buf[..filled]) {
                ParseStatus::Complete(m) => break Some(m),
                ParseStatus::Reject(code) => {
                    send_plain_err(conn_h, code, false);
                    break None;
                }
                ParseStatus::Incomplete => {
                    if filled >= MAX_HEADER_BYTES {
                        send_plain_err(conn_h, 431, false);
                        break None;
                    }
                    let now = clock_ns();
                    if now >= deadline {
                        send_plain_err(conn_h, 408, false);
                        break None;
                    }
                    let rem_ms = ((deadline - now) / 1_000_000).clamp(1, 5000);
                    let avail = MAX_HEADER_BYTES - filled;
                    let r = sys5(
                        SYS_TCP_RECV,
                        conn_h,
                        s.req_buf[filled..].as_mut_ptr() as u64,
                        avail as u64,
                        rem_ms,
                        0,
                    );
                    if r == E_CANCELED {
                        return false;
                    }
                    if r == E_WOULDBLOCK {
                        if clock_ns() >= deadline {
                            send_plain_err(conn_h, 408, false);
                            break None;
                        }
                        continue;
                    }
                    if r <= 0 {
                        break None;
                    }
                    filled += r as usize;
                }
            }
        };

        let Some(meta) = meta else {
            return true;
        };

        if tls_armed && !matches!(meta.path.kind, RouteKind::AcmeChallenge) {
            let mut raw_p = [0u8; 260];
            raw_p[0] = b'/';
            let rel_b = meta.path.as_bytes();
            let plen = (1 + rel_b.len()).min(raw_p.len());
            raw_p[1..plen].copy_from_slice(&rel_b[..plen - 1]);
            if let Some(n) = format_https_redirect(&mut s.hdr_buf, b"afrisovera.local", &raw_p[..plen]) {
                let _ = send_all(conn_h, &s.hdr_buf[..n]);
            }
            return true;
        }

        let scope_h = match meta.path.kind {
            RouteKind::Static => H_WWW,
            RouteKind::AcmeChallenge => H_ACME,
            RouteKind::AppCell { .. } => {
                send_plain_err(conn_h, 403, false);
                return true;
            }
        };
        let rel = meta.path.as_bytes();
        let mut size: u64 = 0;
        let sr = sys5(
            SYS_VFS_STAT,
            scope_h,
            rel.as_ptr() as u64,
            rel.len() as u64,
            (&mut size as *mut u64) as u64,
            0,
        );
        if sr < 0 {
            send_plain_err(conn_h, 404, meta.keep_alive);
        } else {
            let ct = content_type_for(&meta.path);
            let Some(hlen) = format_response_headers(&mut s.hdr_buf, 200, ct, size, meta.keep_alive) else {
                send_plain_err(conn_h, 500, false);
                return true;
            };
            if !send_all(conn_h, &s.hdr_buf[..hlen]) {
                return true;
            }
            if matches!(meta.method, Method::Get) && size > 0 {
                let mut off = 0u64;
                while off < size {
                    let want = ((size - off) as usize).min(VFS_IO_CHUNK);
                    let rr = sys6(
                        SYS_VFS_READ,
                        scope_h,
                        rel.as_ptr() as u64,
                        rel.len() as u64,
                        off,
                        s.chunk_buf.as_mut_ptr() as u64,
                        want as u64,
                    );
                    if rr <= 0 {
                        return true;
                    }
                    let got = rr as usize;
                    if !send_all(conn_h, &s.chunk_buf[..got]) {
                        return true;
                    }
                    off += got as u64;
                }
            }
        }

        if filled > meta.header_end {
            s.req_buf.copy_within(meta.header_end..filled, 0);
            filled -= meta.header_end;
        } else {
            filled = 0;
        }
        if !meta.keep_alive {
            return true;
        }
    }
}

// ---------------------------------------------------------------------------
// TLS 1.3 + /drive/ handlers
// ---------------------------------------------------------------------------

fn tls_send_bytes(
    conn: &mut UnbufferedServerConnection,
    conn_h: u64,
    out_buf: &mut [u8],
    data: &[u8],
) -> bool {
    let mut off = 0usize;
    while off < data.len() {
        let end = (off + tls_srv::FRAGMENT).min(data.len());
        let chunk = &data[off..end];
        let mut out_len = 0usize;
        let mut sent_chunk = false;
        for _ in 0..8 {
            let UnbufferedStatus { state, .. } = conn.process_tls_records(&mut []);
            match state {
                Ok(ConnectionState::WriteTraffic(mut wt)) => {
                    let Ok(n) = wt.encrypt(chunk, &mut out_buf[out_len..]) else {
                        return false;
                    };
                    out_len += n;
                    if !send_all(conn_h, &out_buf[..out_len]) {
                        return false;
                    }
                    sent_chunk = true;
                    break;
                }
                Ok(ConnectionState::EncodeTlsData(mut st)) => {
                    let Ok(n) = st.encode(&mut out_buf[out_len..]) else {
                        return false;
                    };
                    out_len += n;
                }
                Ok(ConnectionState::TransmitTlsData(st)) => {
                    if !send_all(conn_h, &out_buf[..out_len]) {
                        return false;
                    }
                    out_len = 0;
                    st.done();
                }
                _ => return false,
            }
        }
        if !sent_chunk {
            return false;
        }
        off = end;
    }
    true
}

fn tls_send_close_notify(
    conn: &mut UnbufferedServerConnection,
    conn_h: u64,
    out_buf: &mut [u8],
) {
    let UnbufferedStatus { state, .. } = conn.process_tls_records(&mut []);
    if let Ok(ConnectionState::WriteTraffic(mut wt)) = state {
        if let Ok(n) = wt.queue_close_notify(out_buf) {
            let _ = send_all(conn_h, &out_buf[..n]);
        }
    }
}

fn tls_pump_step(
    conn: &mut UnbufferedServerConnection,
    conn_h: u64,
    in_buf: &mut [u8],
    in_len: &mut usize,
    out_buf: &mut [u8],
    out_len: &mut usize,
    plain_buf: &mut [u8],
    plain_len: &mut usize,
    rem_ms: i64,
) -> Result<bool, bool> {
    let UnbufferedStatus { mut discard, state } = conn.process_tls_records(&mut in_buf[..*in_len]);
    let mut need_more = false;
    let mut closed = false;
    match state {
        Ok(ConnectionState::EncodeTlsData(mut st)) => {
            let Ok(n) = st.encode(&mut out_buf[*out_len..]) else {
                return Err(true);
            };
            *out_len += n;
        }
        Ok(ConnectionState::TransmitTlsData(st)) => {
            if *out_len > 0 && !send_all(conn_h, &out_buf[..*out_len]) {
                return Err(true);
            }
            *out_len = 0;
            st.done();
        }
        Ok(ConnectionState::BlockedHandshake) => need_more = true,
        Ok(ConnectionState::WriteTraffic(_)) => need_more = true,
        Ok(ConnectionState::ReadTraffic(mut rt)) => {
            while let Some(rec) = rt.next_record() {
                let Ok(AppDataRecord { discard: d, payload }) = rec else {
                    return Err(true);
                };
                discard += d;
                let space = plain_buf.len() - *plain_len;
                if payload.len() > space {
                    return Err(true);
                }
                plain_buf[*plain_len..*plain_len + payload.len()].copy_from_slice(payload);
                *plain_len += payload.len();
            }
        }
        Ok(ConnectionState::PeerClosed) | Ok(ConnectionState::Closed) => closed = true,
        _ => {
            if *out_len > 0 {
                let _ = send_all(conn_h, &out_buf[..*out_len]);
                *out_len = 0;
            }
            return Err(true);
        }
    }
    if discard != 0 {
        in_buf.copy_within(discard..*in_len, 0);
        *in_len -= discard;
    }
    if closed {
        return Ok(false);
    }
    if need_more {
        if *in_len == in_buf.len() {
            return Err(true);
        }
        let r = sys5(
            SYS_TCP_RECV,
            conn_h,
            in_buf[*in_len..].as_mut_ptr() as u64,
            (in_buf.len() - *in_len) as u64,
            rem_ms.max(1) as u64,
            0,
        );
        if r == E_CANCELED {
            return Err(false);
        }
        if r <= 0 {
            return Err(true);
        }
        *in_len += r as usize;
    }
    Ok(true)
}

fn is_drive_route(buf: &[u8]) -> bool {
    let Some(sp1) = buf.iter().position(|&b| b == b' ') else {
        return false;
    };
    let rest = &buf[sp1 + 1..];
    rest.starts_with(b"/drive/")
}

fn build_scope_rel(target: &DriveTarget, out: &mut [u8; 192]) -> Option<usize> {
    let b = target.bucket_bytes();
    if b.is_empty() || b.len() > out.len() {
        return None;
    }
    out[..b.len()].copy_from_slice(b);
    let mut pos = b.len();
    if !target.is_bucket_root {
        let r = target.rel_bytes();
        if pos + 1 + r.len() > out.len() {
            return None;
        }
        out[pos] = b'/';
        pos += 1;
        out[pos..pos + r.len()].copy_from_slice(r);
        pos += r.len();
    }
    Some(pos)
}

fn send_tls_drive_err(
    conn: &mut UnbufferedServerConnection,
    conn_h: u64,
    out_buf: &mut [u8],
    hdr_buf: &mut [u8],
    status: u16,
    keep_alive: bool,
) -> bool {
    let Some(n) = format_drive_error(hdr_buf, status, keep_alive) else {
        return false;
    };
    tls_send_bytes(conn, conn_h, out_buf, &hdr_buf[..n])
}

fn send_tls_http_err(
    conn: &mut UnbufferedServerConnection,
    conn_h: u64,
    out_buf: &mut [u8],
    hdr_buf: &mut [u8],
    status: u16,
    keep_alive: bool,
) -> bool {
    let Some(n) = format_error_response(hdr_buf, status, keep_alive) else {
        return false;
    };
    tls_send_bytes(conn, conn_h, out_buf, &hdr_buf[..n])
}

fn wipe_tls_scratch(s: &mut State) {
    s.plain_buf.zeroize();
    s.chunk_buf.zeroize();
    s.in_buf.zeroize();
    s.out_buf.zeroize();
    s.hdr_buf.zeroize();
    s.list_buf.zeroize();
    s.xml_buf.zeroize();
    s.gate_req_buf.zeroize();
    s.gate_resp_buf.zeroize();
    s.gate_body_buf.zeroize();
}

#[inline(never)]
fn handle_tls_connection(conn_h: u64) -> bool {
    let keep_going = handle_tls_connection_inner(conn_h);
    wipe_tls_scratch(st());
    keep_going
}

#[inline(never)]
fn handle_tls_connection_inner(conn_h: u64) -> bool {
    if !heap_room_for_https() {
        puts(b"[afri-httpd] tls 503 low heap\n");
        return true;
    }
    if tls_srv::now().is_none() {
        puts(b"[afri-httpd] tls refused: clock unset\n");
        return true;
    }
    let s = st();
    let Some(cfg) = s.tls_cfg.as_ref() else {
        return true;
    };
    let Ok(mut conn) = UnbufferedServerConnection::new(Arc::clone(cfg)) else {
        return true;
    };

    let mut in_len = 0usize;
    let mut out_len = 0usize;
    let mut plain_len = 0usize;

    loop {
        if plain_len == 0 {
            let deadline = clock_ns().saturating_add(HEADER_DEADLINE_NS);
            while plain_len == 0 {
                let now = clock_ns();
                if now >= deadline {
                    return true;
                }
                let rem_ms = ((deadline - now) / 1_000_000).clamp(1, 5000) as i64;
                match tls_pump_step(
                    &mut conn,
                    conn_h,
                    &mut s.in_buf,
                    &mut in_len,
                    &mut s.out_buf,
                    &mut out_len,
                    &mut s.plain_buf,
                    &mut plain_len,
                    rem_ms,
                ) {
                    Ok(true) => {}
                    Ok(false) => return true,
                    Err(keep_going) => return keep_going,
                }
            }
        }

        // Complete request headers inside plain_buf.
        let hdr_deadline = clock_ns().saturating_add(HEADER_DEADLINE_NS);
        loop {
            let have_end = s.plain_buf[..plain_len].windows(4).any(|w| w == b"\r\n\r\n");
            if have_end || plain_len >= DRV_MAX_HDR {
                break;
            }
            let now = clock_ns();
            if now >= hdr_deadline {
                let _ = send_tls_http_err(&mut conn, conn_h, &mut s.out_buf, &mut s.hdr_buf, 408, false);
                tls_send_close_notify(&mut conn, conn_h, &mut s.out_buf);
                return true;
            }
            let rem_ms = ((hdr_deadline - now) / 1_000_000).clamp(1, 5000) as i64;
            match tls_pump_step(
                &mut conn,
                conn_h,
                &mut s.in_buf,
                &mut in_len,
                &mut s.out_buf,
                &mut out_len,
                &mut s.plain_buf,
                &mut plain_len,
                rem_ms,
            ) {
                Ok(true) => {}
                Ok(false) => return true,
                Err(keep_going) => return keep_going,
            }
        }

        if is_drive_route(&s.plain_buf[..plain_len]) {
            match parse_drive_request(&s.plain_buf[..plain_len]) {
                DriveParseStatus::Reject(code) => {
                    let _ = send_tls_drive_err(&mut conn, conn_h, &mut s.out_buf, &mut s.hdr_buf, code, false);
                    tls_send_close_notify(&mut conn, conn_h, &mut s.out_buf);
                    return true;
                }
                DriveParseStatus::Incomplete => {
                    let _ = send_tls_drive_err(&mut conn, conn_h, &mut s.out_buf, &mut s.hdr_buf, 431, false);
                    tls_send_close_notify(&mut conn, conn_h, &mut s.out_buf);
                    return true;
                }
                DriveParseStatus::Complete(meta) => {
                    let Some(tok_bytes) = meta.token_bytes() else {
                        let _ = send_tls_drive_err(&mut conn, conn_h, &mut s.out_buf, &mut s.hdr_buf, 403, false);
                        tls_send_close_notify(&mut conn, conn_h, &mut s.out_buf);
                        return true;
                    };
                    if !s.has_drive_key {
                        let _ = send_tls_drive_err(&mut conn, conn_h, &mut s.out_buf, &mut s.hdr_buf, 403, false);
                        tls_send_close_notify(&mut conn, conn_h, &mut s.out_buf);
                        return true;
                    }
                    let req_right = match meta.method {
                        DriveMethod::Get | DriveMethod::Head => RIGHT_READ,
                        DriveMethod::Put => RIGHT_WRITE,
                        DriveMethod::Delete => RIGHT_DELETE,
                        DriveMethod::Propfind => RIGHT_LIST,
                    };
                    let now_unix = tls_srv::now().unwrap_or(0);
                    let mut auth_res = verify_share_token(
                        &s.drive_key,
                        tok_bytes,
                        meta.target.bucket_bytes(),
                        meta.target.rel_bytes(),
                        req_right,
                        now_unix,
                    );
                    if matches!(auth_res, Err(ShareErr::BadSignature)) && !meta.target.is_bucket_root {
                        auth_res = verify_share_token(
                            &s.drive_key,
                            tok_bytes,
                            meta.target.bucket_bytes(),
                            b"",
                            req_right,
                            now_unix,
                        );
                    }
                    if auth_res.is_err() {
                        let _ = send_tls_drive_err(&mut conn, conn_h, &mut s.out_buf, &mut s.hdr_buf, 403, false);
                        tls_send_close_notify(&mut conn, conn_h, &mut s.out_buf);
                        return true;
                    }

                    let mut rel_buf = [0u8; 192];
                    let Some(rel_len) = build_scope_rel(&meta.target, &mut rel_buf) else {
                        let _ = send_tls_drive_err(&mut conn, conn_h, &mut s.out_buf, &mut s.hdr_buf, 400, false);
                        tls_send_close_notify(&mut conn, conn_h, &mut s.out_buf);
                        return true;
                    };
                    let scope_rel = &rel_buf[..rel_len];

                    match meta.method {
                        DriveMethod::Put => {
                            let mut off = 0u64;
                            let total = meta.content_length;
                            let mut write_err: Option<u16> = None;

                            // First drain leftover plaintext already decrypted past header_end.
                            let mut stage_len = 0usize;
                            let initial_body = plain_len - meta.header_end;
                            if initial_body > 0 {
                                let take = (initial_body as u64).min(total) as usize;
                                let src = &s.plain_buf[meta.header_end..meta.header_end + take];
                                let mut sp = 0usize;
                                while sp < src.len() {
                                    let cp = (src.len() - sp).min(VFS_IO_CHUNK - stage_len);
                                    s.chunk_buf[stage_len..stage_len + cp].copy_from_slice(&src[sp..sp + cp]);
                                    stage_len += cp;
                                    sp += cp;
                                    if stage_len == VFS_IO_CHUNK {
                                        let wr = sys6(
                                            SYS_VFS_WRITE_AT,
                                            H_DRIVE,
                                            scope_rel.as_ptr() as u64,
                                            scope_rel.len() as u64,
                                            off,
                                            s.chunk_buf.as_ptr() as u64,
                                            stage_len as u64,
                                        );
                                        if wr < 0 {
                                            write_err = Some(map_vfs_http_status(wr));
                                            break;
                                        }
                                        off += stage_len as u64;
                                        stage_len = 0;
                                    }
                                }
                                if take < initial_body {
                                    s.plain_buf.copy_within(meta.header_end + take..plain_len, 0);
                                    plain_len -= meta.header_end + take;
                                } else {
                                    plain_len = 0;
                                }
                            } else {
                                plain_len = 0;
                            }

                            while write_err.is_none() && (off + stage_len as u64) < total {
                                if plain_len == 0 {
                                    match tls_pump_step(
                                        &mut conn,
                                        conn_h,
                                        &mut s.in_buf,
                                        &mut in_len,
                                        &mut s.out_buf,
                                        &mut out_len,
                                        &mut s.plain_buf,
                                        &mut plain_len,
                                        IDLE_TIMEOUT_MS,
                                    ) {
                                        Ok(true) => {}
                                        Ok(false) => return true,
                                        Err(keep_going) => return keep_going,
                                    }
                                    continue;
                                }
                                let rem_need = (total - (off + stage_len as u64)) as usize;
                                let take = plain_len.min(rem_need).min(VFS_IO_CHUNK - stage_len);
                                s.chunk_buf[stage_len..stage_len + take].copy_from_slice(&s.plain_buf[..take]);
                                stage_len += take;
                                if take < plain_len {
                                    s.plain_buf.copy_within(take..plain_len, 0);
                                    plain_len -= take;
                                } else {
                                    plain_len = 0;
                                }
                                if stage_len == VFS_IO_CHUNK || (off + stage_len as u64) == total {
                                    let wr = sys6(
                                        SYS_VFS_WRITE_AT,
                                        H_DRIVE,
                                        scope_rel.as_ptr() as u64,
                                        scope_rel.len() as u64,
                                        off,
                                        s.chunk_buf.as_ptr() as u64,
                                        stage_len as u64,
                                    );
                                    if wr < 0 {
                                        write_err = Some(map_vfs_http_status(wr));
                                        break;
                                    }
                                    off += stage_len as u64;
                                    stage_len = 0;
                                }
                            }

                            if write_err.is_none() && (stage_len > 0 || total == 0) {
                                let wr = sys6(
                                    SYS_VFS_WRITE_AT,
                                    H_DRIVE,
                                    scope_rel.as_ptr() as u64,
                                    scope_rel.len() as u64,
                                    off,
                                    s.chunk_buf.as_ptr() as u64,
                                    stage_len as u64,
                                );
                                if wr < 0 {
                                    write_err = Some(map_vfs_http_status(wr));
                                }
                            }

                            if let Some(st_code) = write_err {
                                let _ = send_tls_drive_err(&mut conn, conn_h, &mut s.out_buf, &mut s.hdr_buf, st_code, false);
                                tls_send_close_notify(&mut conn, conn_h, &mut s.out_buf);
                                return true;
                            }
                            let Some(hl) = format_drive_headers(&mut s.hdr_buf, 201, "text/plain; charset=utf-8", 0, meta.keep_alive) else {
                                return true;
                            };
                            if !tls_send_bytes(&mut conn, conn_h, &mut s.out_buf, &s.hdr_buf[..hl]) {
                                return true;
                            }
                        }
                        DriveMethod::Get | DriveMethod::Head => {
                            if plain_len > meta.header_end {
                                s.plain_buf.copy_within(meta.header_end..plain_len, 0);
                                plain_len -= meta.header_end;
                            } else {
                                plain_len = 0;
                            }
                            let mut size = 0u64;
                            let sr = sys5(
                                SYS_VFS_STAT,
                                H_DRIVE,
                                scope_rel.as_ptr() as u64,
                                scope_rel.len() as u64,
                                (&mut size as *mut u64) as u64,
                                0,
                            );
                            if sr < 0 {
                                let _ = send_tls_drive_err(&mut conn, conn_h, &mut s.out_buf, &mut s.hdr_buf, map_vfs_http_status(sr), meta.keep_alive);
                            } else {
                                let Some(hl) = format_drive_headers(&mut s.hdr_buf, 200, "application/octet-stream", size, meta.keep_alive) else {
                                    return true;
                                };
                                if !tls_send_bytes(&mut conn, conn_h, &mut s.out_buf, &s.hdr_buf[..hl]) {
                                    return true;
                                }
                                if matches!(meta.method, DriveMethod::Get) && size > 0 {
                                    let mut off = 0u64;
                                    while off < size {
                                        let want = ((size - off) as usize).min(VFS_IO_CHUNK);
                                        let rr = sys6(
                                            SYS_VFS_READ,
                                            H_DRIVE,
                                            scope_rel.as_ptr() as u64,
                                            scope_rel.len() as u64,
                                            off,
                                            s.chunk_buf.as_mut_ptr() as u64,
                                            want as u64,
                                        );
                                        if rr <= 0 {
                                            return true;
                                        }
                                        let got = rr as usize;
                                        if !tls_send_bytes(&mut conn, conn_h, &mut s.out_buf, &s.chunk_buf[..got]) {
                                            return true;
                                        }
                                        off += got as u64;
                                    }
                                }
                            }
                        }
                        DriveMethod::Delete => {
                            if plain_len > meta.header_end {
                                s.plain_buf.copy_within(meta.header_end..plain_len, 0);
                                plain_len -= meta.header_end;
                            } else {
                                plain_len = 0;
                            }
                            let dr = sys5(SYS_VFS_DELETE, H_DRIVE, scope_rel.as_ptr() as u64, scope_rel.len() as u64, 0, 0);
                            if dr < 0 {
                                let _ = send_tls_drive_err(&mut conn, conn_h, &mut s.out_buf, &mut s.hdr_buf, map_vfs_http_status(dr), meta.keep_alive);
                            } else {
                                let Some(hl) = format_drive_headers(&mut s.hdr_buf, 204, "text/plain; charset=utf-8", 0, meta.keep_alive) else {
                                    return true;
                                };
                                if !tls_send_bytes(&mut conn, conn_h, &mut s.out_buf, &s.hdr_buf[..hl]) {
                                    return true;
                                }
                            }
                        }
                        DriveMethod::Propfind => {
                            if meta.content_length > 4096 {
                                let _ = send_tls_drive_err(&mut conn, conn_h, &mut s.out_buf, &mut s.hdr_buf, 413, false);
                                tls_send_close_notify(&mut conn, conn_h, &mut s.out_buf);
                                return true;
                            }
                            let body_consume = meta.content_length as usize;
                            let avail = plain_len.saturating_sub(meta.header_end);
                            let already = avail.min(body_consume);
                            let mut rem_body = body_consume - already;
                            let consumed_end = meta.header_end + already;
                            if plain_len > consumed_end {
                                s.plain_buf.copy_within(consumed_end..plain_len, 0);
                                plain_len -= consumed_end;
                            } else {
                                plain_len = 0;
                            }
                            if rem_body > 0 {
                                let body_deadline = clock_ns().saturating_add(HEADER_DEADLINE_NS);
                                while rem_body > 0 {
                                    if plain_len == 0 {
                                        let now = clock_ns();
                                        if now >= body_deadline {
                                            let _ = send_tls_drive_err(&mut conn, conn_h, &mut s.out_buf, &mut s.hdr_buf, 408, false);
                                            tls_send_close_notify(&mut conn, conn_h, &mut s.out_buf);
                                            return true;
                                        }
                                        let rem_ms = ((body_deadline - now) / 1_000_000).clamp(1, 5000) as i64;
                                        match tls_pump_step(
                                            &mut conn,
                                            conn_h,
                                            &mut s.in_buf,
                                            &mut in_len,
                                            &mut s.out_buf,
                                            &mut out_len,
                                            &mut s.plain_buf,
                                            &mut plain_len,
                                            rem_ms,
                                        ) {
                                            Ok(true) => {}
                                            Ok(false) => return true,
                                            Err(keep_going) => return keep_going,
                                        }
                                        continue;
                                    }
                                    let take = plain_len.min(rem_body);
                                    rem_body -= take;
                                    if take < plain_len {
                                        s.plain_buf.copy_within(take..plain_len, 0);
                                        plain_len -= take;
                                    } else {
                                        plain_len = 0;
                                    }
                                }
                            }
                            let list_len = if meta.depth == 0 {
                                0usize
                            } else {
                                let lr = sys5(
                                    SYS_VFS_LIST,
                                    H_DRIVE,
                                    scope_rel.as_ptr() as u64,
                                    scope_rel.len() as u64,
                                    s.list_buf.as_mut_ptr() as u64,
                                    s.list_buf.len() as u64,
                                );
                                if lr < 0 {
                                    let _ = send_tls_drive_err(&mut conn, conn_h, &mut s.out_buf, &mut s.hdr_buf, map_vfs_http_status(lr), meta.keep_alive);
                                    if !meta.keep_alive {
                                        tls_send_close_notify(&mut conn, conn_h, &mut s.out_buf);
                                        return true;
                                    }
                                    continue;
                                }
                                lr as usize
                            };
                            let Some(xlen) = format_propfind_xml(&meta.target, &s.list_buf[..list_len], &mut s.xml_buf) else {
                                let _ = send_tls_drive_err(&mut conn, conn_h, &mut s.out_buf, &mut s.hdr_buf, 500, false);
                                tls_send_close_notify(&mut conn, conn_h, &mut s.out_buf);
                                return true;
                            };
                            let Some(hl) = format_drive_headers(&mut s.hdr_buf, 207, "application/xml; charset=utf-8", xlen as u64, meta.keep_alive) else {
                                return true;
                            };
                            if !tls_send_bytes(&mut conn, conn_h, &mut s.out_buf, &s.hdr_buf[..hl])
                                || !tls_send_bytes(&mut conn, conn_h, &mut s.out_buf, &s.xml_buf[..xlen])
                            {
                                return true;
                            }
                        }
                    }

                    if !meta.keep_alive {
                        tls_send_close_notify(&mut conn, conn_h, &mut s.out_buf);
                        return true;
                    }
                    continue;
                }
            }
        }

        // Standard static / ACME route over TLS 1.3.
        match parse_request(&s.plain_buf[..plain_len]) {
            ParseStatus::Reject(code) => {
                let _ = send_tls_http_err(&mut conn, conn_h, &mut s.out_buf, &mut s.hdr_buf, code, false);
                tls_send_close_notify(&mut conn, conn_h, &mut s.out_buf);
                return true;
            }
            ParseStatus::Incomplete => {
                let _ = send_tls_http_err(&mut conn, conn_h, &mut s.out_buf, &mut s.hdr_buf, 431, false);
                tls_send_close_notify(&mut conn, conn_h, &mut s.out_buf);
                return true;
            }
            ParseStatus::Complete(meta) => {
                if matches!(meta.path.kind, RouteKind::AppCell { .. }) {
                    let body_len = meta.content_length;
                    let avail = plain_len.saturating_sub(meta.header_end);
                    let mut got = avail.min(body_len);
                    if got > 0 {
                        s.gate_body_buf[..got].copy_from_slice(&s.plain_buf[meta.header_end..meta.header_end + got]);
                    }
                    let consumed_end = meta.header_end + got;
                    if plain_len > consumed_end {
                        s.plain_buf.copy_within(consumed_end..plain_len, 0);
                        plain_len -= consumed_end;
                    } else {
                        plain_len = 0;
                    }
                    if got < body_len {
                        let body_deadline = clock_ns().saturating_add(HEADER_DEADLINE_NS);
                        while got < body_len {
                            if plain_len == 0 {
                                let now = clock_ns();
                                if now >= body_deadline {
                                    let _ = send_tls_http_err(&mut conn, conn_h, &mut s.out_buf, &mut s.hdr_buf, 408, false);
                                    tls_send_close_notify(&mut conn, conn_h, &mut s.out_buf);
                                    return true;
                                }
                                let rem_ms = ((body_deadline - now) / 1_000_000).clamp(1, 5000) as i64;
                                match tls_pump_step(
                                    &mut conn,
                                    conn_h,
                                    &mut s.in_buf,
                                    &mut in_len,
                                    &mut s.out_buf,
                                    &mut out_len,
                                    &mut s.plain_buf,
                                    &mut plain_len,
                                    rem_ms,
                                ) {
                                    Ok(true) => {}
                                    Ok(false) => return true,
                                    Err(keep_going) => return keep_going,
                                }
                                continue;
                            }
                            let take = plain_len.min(body_len - got);
                            s.gate_body_buf[got..got + take].copy_from_slice(&s.plain_buf[..take]);
                            got += take;
                            if take < plain_len {
                                s.plain_buf.copy_within(take..plain_len, 0);
                                plain_len -= take;
                            } else {
                                plain_len = 0;
                            }
                        }
                    }
                    let mut send_ok = true;
                    match format_afrigate_request(&meta, &s.gate_body_buf[..body_len], &mut s.gate_req_buf) {
                        None => {
                            send_ok = send_tls_http_err(&mut conn, conn_h, &mut s.out_buf, &mut s.hdr_buf, 400, meta.keep_alive);
                        }
                        Some(req_len) => {
                            let gr = sys6(
                                SYS_AFRIGATE_CALL,
                                H_GATE,
                                s.gate_req_buf.as_ptr() as u64,
                                req_len as u64,
                                s.gate_resp_buf.as_mut_ptr() as u64,
                                s.gate_resp_buf.len() as u64,
                                AFRIGATE_TIMEOUT_MS,
                            );
                            if gr == E_CANCELED {
                                s.gate_req_buf.zeroize();
                                s.gate_resp_buf.zeroize();
                                s.gate_body_buf.zeroize();
                                return false;
                            } else if gr < 0 {
                                let status = match gr {
                                    E_NOENT => 404,
                                    E_WOULDBLOCK => 504,
                                    E_PERM => 403,
                                    _ => 502,
                                };
                                send_ok = send_tls_http_err(&mut conn, conn_h, &mut s.out_buf, &mut s.hdr_buf, status, meta.keep_alive);
                            } else {
                                let rlen = (gr as usize).min(s.gate_resp_buf.len());
                                match parse_cgi_response(&s.gate_resp_buf[..rlen]) {
                                    Err(_) => {
                                        send_ok = send_tls_http_err(&mut conn, conn_h, &mut s.out_buf, &mut s.hdr_buf, 502, meta.keep_alive);
                                    }
                                    Ok(cgi) => {
                                        let ct = core::str::from_utf8(cgi.content_type).unwrap_or("application/octet-stream");
                                        let Some(hl) = format_response_headers(&mut s.hdr_buf, cgi.status, ct, cgi.body.len() as u64, meta.keep_alive) else {
                                            s.gate_req_buf.zeroize();
                                            s.gate_resp_buf.zeroize();
                                            s.gate_body_buf.zeroize();
                                            return true;
                                        };
                                        if !tls_send_bytes(&mut conn, conn_h, &mut s.out_buf, &s.hdr_buf[..hl])
                                            || (!matches!(meta.method, Method::Head)
                                                && !cgi.body.is_empty()
                                                && !tls_send_bytes(&mut conn, conn_h, &mut s.out_buf, cgi.body))
                                        {
                                            send_ok = false;
                                        }
                                    }
                                }
                            }
                        }
                    }
                    s.gate_req_buf.zeroize();
                    s.gate_resp_buf.zeroize();
                    s.gate_body_buf.zeroize();
                    if !send_ok {
                        return true;
                    }
                    if !meta.keep_alive {
                        tls_send_close_notify(&mut conn, conn_h, &mut s.out_buf);
                        return true;
                    }
                    continue;
                }

                if plain_len > meta.header_end {
                    s.plain_buf.copy_within(meta.header_end..plain_len, 0);
                    plain_len -= meta.header_end;
                } else {
                    plain_len = 0;
                }
                let scope_h = match meta.path.kind {
                    RouteKind::Static => H_WWW,
                    RouteKind::AcmeChallenge => H_ACME,
                    RouteKind::AppCell { .. } => unreachable!(),
                };
                let rel = meta.path.as_bytes();
                let mut size = 0u64;
                let sr = sys5(
                    SYS_VFS_STAT,
                    scope_h,
                    rel.as_ptr() as u64,
                    rel.len() as u64,
                    (&mut size as *mut u64) as u64,
                    0,
                );
                if sr < 0 {
                    let _ = send_tls_http_err(&mut conn, conn_h, &mut s.out_buf, &mut s.hdr_buf, 404, meta.keep_alive);
                } else {
                    let ct = content_type_for(&meta.path);
                    let Some(hl) = format_response_headers(&mut s.hdr_buf, 200, ct, size, meta.keep_alive) else {
                        return true;
                    };
                    if !tls_send_bytes(&mut conn, conn_h, &mut s.out_buf, &s.hdr_buf[..hl]) {
                        return true;
                    }
                    if matches!(meta.method, Method::Get) && size > 0 {
                        let mut off = 0u64;
                        while off < size {
                            let want = ((size - off) as usize).min(VFS_IO_CHUNK);
                            let rr = sys6(
                                SYS_VFS_READ,
                                scope_h,
                                rel.as_ptr() as u64,
                                rel.len() as u64,
                                off,
                                s.chunk_buf.as_mut_ptr() as u64,
                                want as u64,
                            );
                            if rr <= 0 {
                                return true;
                            }
                            let got = rr as usize;
                            if !tls_send_bytes(&mut conn, conn_h, &mut s.out_buf, &s.chunk_buf[..got]) {
                                return true;
                            }
                            off += got as u64;
                        }
                    }
                }
                if !meta.keep_alive {
                    tls_send_close_notify(&mut conn, conn_h, &mut s.out_buf);
                    return true;
                }
            }
        }
    }
}

fn map_vfs_http_status(code: i64) -> u16 {
    match code {
        E_NOSPC => 507,
        E_ROFS | E_PERM => 403,
        E_NOENT | E_NOTFILE => 404,
        E_INVAL => 400,
        _ => 500,
    }
}

// ---------------------------------------------------------------------------
// Entry & VMO setup
// ---------------------------------------------------------------------------

#[no_mangle]
pub extern "C" fn httpd_start() -> ! {
    let h = sys5(SYS_VMO_CREATE, MEM_BYTES, 0, 0, 0, 0);
    let at = if h >= 0 {
        sys5(SYS_VMO_MAP, h as u64, 0, MEM_BYTES, 3, 0)
    } else {
        h
    };
    if at != MAP_LO as i64 {
        puts(b"[afri-httpd] failed to map state/stack VMO\n");
        exit(1);
    }
    // SAFETY: MAP_LO..MAP_LO+MEM_BYTES is zeroed and exclusively ours; switch stack to its top.
    unsafe {
        asm!(
            "mov rsp, {top}",
            "call {f}",
            "ud2",
            top = in(reg) MAP_LO + MEM_BYTES,
            f = in(reg) httpd_main as extern "C" fn() -> !,
            options(noreturn)
        );
    }
}

extern "C" fn httpd_main() -> ! {
    // SAFETY: initialize Option fields inside zeroed VMO at MAP_LO cleanly.
    unsafe {
        let p = MAP_LO as *mut State;
        core::ptr::addr_of_mut!((*p).tls_cfg).write(None);
    }

    // Capability isolation proof: outbound dial, arbitrary DNS lookup, and unauthorized port must fail E_PERM.
    let gw = u32::from_be_bytes([10, 0, 2, 2]) as u64;
    let dial_r = sys5(SYS_TCP_DIAL, H_NET, gw, 80, 100, 0);
    let dns_name = b"example.com";
    let dns_r = sys5(SYS_DNS_A, H_NET, dns_name.as_ptr() as u64, dns_name.len() as u64, 100, 0);
    let bad_port_r = sys5(SYS_TCP_LISTEN, H_NET, 8080, 4, 0, 0);
    if dial_r == E_PERM && dns_r == E_PERM && bad_port_r == E_PERM {
        puts(b"[afri-httpd] outbound dial refused E_PERM\n");
    } else {
        puts(b"[afri-httpd] capability check FAILED\n");
        exit(2);
    }

    // Verify read-only AcmeChallenge capability refuses write_at (E_PERM).
    let probe = b"readonly-probe-0123";
    let ro_wr = sys6(
        SYS_VFS_WRITE_AT,
        H_ACME,
        probe.as_ptr() as u64,
        probe.len() as u64,
        0,
        probe.as_ptr() as u64,
        4,
    );
    if ro_wr == E_PERM {
        puts(b"[afri-httpd] readonly scope write refused E_PERM\n");
    }

    // Verify AFR-0001 §7.9 vfs_write_at edge cases: len==0 && off!=0 -> E_INVAL,
    // off+len > 16 MiB -> E_INVAL, and off>0 on missing file -> E_NOENT (or E_ROFS on trial).
    let edge_rel = b"docs/nonexistent-edge-89.bin";
    let edge_zero = sys6(
        SYS_VFS_WRITE_AT,
        H_DRIVE,
        edge_rel.as_ptr() as u64,
        edge_rel.len() as u64,
        1,
        probe.as_ptr() as u64,
        0,
    );
    let edge_over = sys6(
        SYS_VFS_WRITE_AT,
        H_DRIVE,
        edge_rel.as_ptr() as u64,
        edge_rel.len() as u64,
        16 * 1024 * 1024,
        probe.as_ptr() as u64,
        4,
    );
    let edge_noent = sys6(
        SYS_VFS_WRITE_AT,
        H_DRIVE,
        edge_rel.as_ptr() as u64,
        edge_rel.len() as u64,
        1,
        probe.as_ptr() as u64,
        4,
    );
    if edge_zero != E_INVAL
        || edge_over != E_INVAL
        || (edge_noent != E_NOENT && edge_noent != E_ROFS && edge_noent != E_NOSPC)
    {
        puts(b"[afri-httpd] vfs_write_at edge check FAILED\n");
        exit(2);
    }
    if edge_noent == E_NOENT {
        puts(b"[afri-httpd] vfs_write_at edge E_INVAL+E_NOENT\n");
    }

    load_tls_and_drive_keys();

    let listen80 = sys5(SYS_TCP_LISTEN, H_NET, 80, 4, 0, 0);
    if listen80 < 0 {
        puts(b"[afri-httpd] listen :80 failed\n");
        exit(1);
    }
    puts(b"[afri-httpd] listening :80\n");

    let listen443 = if st().tls_cfg.is_some() {
        let l443 = sys5(SYS_TCP_LISTEN, H_NET, 443, 4, 0, 0);
        if l443 < 0 {
            puts(b"[afri-httpd] listen :443 failed\n");
            let _ = sys5(SYS_TCP_CLOSE, listen80 as u64, 0, 0, 0, 0);
            exit(1);
        }
        puts(b"[afri-httpd] listening :443 TLS 1.3\n");
        Some(l443 as u64)
    } else {
        None
    };

    let poll_ms = if listen443.is_some() {
        ACCEPT_POLL_MS_DUAL
    } else {
        ACCEPT_POLL_MS_HTTP_ONLY
    };
    let mut peer = [0u8; 8];

    loop {
        let c80 = sys5(
            SYS_TCP_ACCEPT,
            listen80 as u64,
            peer.as_mut_ptr() as u64,
            poll_ms as u64,
            0,
            0,
        );
        if c80 == E_CANCELED {
            break;
        }
        if c80 >= 0 {
            let keep_going = handle_plain_connection(c80 as u64);
            let _ = sys5(SYS_TCP_CLOSE, c80 as u64, 0, 0, 0, 0);
            if !keep_going {
                break;
            }
        } else if c80 != E_WOULDBLOCK && c80 < 0 {
            // continue polling
        }

        if let Some(l443) = listen443 {
            let c443 = sys5(
                SYS_TCP_ACCEPT,
                l443,
                peer.as_mut_ptr() as u64,
                poll_ms as u64,
                0,
                0,
            );
            if c443 == E_CANCELED {
                break;
            }
            if c443 >= 0 {
                let keep_going = handle_tls_connection(c443 as u64);
                let _ = sys5(SYS_TCP_CLOSE, c443 as u64, 0, 0, 0, 0);
                if !keep_going {
                    break;
                }
            }
        }
    }

    if let Some(l443) = listen443 {
        let _ = sys5(SYS_TCP_CLOSE, l443, 0, 0, 0, 0);
    }
    let _ = sys5(SYS_TCP_CLOSE, listen80 as u64, 0, 0, 0, 0);
    st().tls_cfg = None;
    st().drive_key.zeroize();
    st().has_drive_key = false;
    puts(b"[afri-httpd] exit 0\n");
    exit(0);
}

#[panic_handler]
fn panic(_: &PanicInfo) -> ! {
    // SAFETY: single thread; read out_of_memory flag from DATA_VA HeapSlot.
    if unsafe { (*heap_slot()).out_of_memory } {
        puts(b"[afri-httpd] out of heap memory\n");
        exit(71);
    }
    puts(b"[afri-httpd] panic\n");
    exit(1);
}
