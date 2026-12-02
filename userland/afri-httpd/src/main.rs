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
    b64_encode, content_type_for, decode_form_field, extract_cookie_value, extract_mail_summary,
    format_afrigate_request, format_error_response, format_https_redirect, format_response_headers,
    format_smtp_data_msg, format_webmail_redirect_308, format_webmail_response_headers,
    html_escape_trunc, parse_cgi_response, parse_imap_exists_line, parse_imap_fetch_literal_line,
    parse_request, parse_smtp_reply_code, validate_email_addr_simple, validate_no_crlf_nul, Method,
    ParseStatus, RequestMeta, RouteKind, WebmailAction, MAX_APP_BODY, MAX_CGI_REQ, MAX_CGI_RESP,
    MAX_HEADER_BYTES, MAX_WEBMAIL_BODY,
};
use alloc::sync::Arc;
use core::arch::{asm, global_asm};
use core::panic::PanicInfo;
use rustls::client::UnbufferedClientConnection;
use rustls::pki_types::ServerName;
use rustls::server::UnbufferedServerConnection;
use rustls::unbuffered::{AppDataRecord, ConnectionState, UnbufferedStatus};
use zeroize::{Zeroize, Zeroizing};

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
const SYS_DNS_MX: u64 = 94;
const SYS_AFRIGATE_CALL: u64 = 95;

const E_PERM: i64 = -1;
const E_BADHANDLE: i64 = -2;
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
const MEM_BYTES: u64 = 384 * 1024;
const STATE_MAX: usize = 256 * 1024;
const HEAP_BYTES: u64 = 768 * 1024;
const HEAP_SLOT_VA: u64 = DATA_VA + 4032;

const MAX_WM_SESSIONS: usize = 8;
const WM_SESSION_TTL_SECS: u64 = 900;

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

#[derive(Clone, Copy)]
struct WebmailSession {
    used: bool,
    id: [u8; 16],
    issued_unix: u64,
    expires_unix: u64,
    user: [u8; 128],
    user_len: u8,
    nonce: [u8; 12],
    sealed_cred: [u8; 144],
}

impl WebmailSession {
    const EMPTY: Self = Self {
        used: false,
        id: [0u8; 16],
        issued_unix: 0,
        expires_unix: 0,
        user: [0u8; 128],
        user_len: 0,
        nonce: [0u8; 12],
        sealed_cred: [0u8; 144],
    };

    fn wipe(&mut self) {
        self.used = false;
        self.id.zeroize();
        self.issued_unix = 0;
        self.expires_unix = 0;
        self.user.zeroize();
        self.user_len = 0;
        self.nonce.zeroize();
        self.sealed_cred.zeroize();
    }
}

struct State {
    req_buf: [u8; MAX_HEADER_BYTES + 256],
    in_buf: [u8; tls_srv::IN_MAX],
    out_buf: [u8; tls_srv::OUT_MAX],
    plain_buf: [u8; 16384 + 256],
    chunk_buf: [u8; VFS_IO_CHUNK],
    list_buf: [u8; VFS_IO_CHUNK],
    hdr_buf: [u8; 1024],
    xml_buf: [u8; 8192],
    gate_req_buf: [u8; MAX_CGI_REQ],
    gate_resp_buf: [u8; MAX_CGI_RESP],
    gate_body_buf: [u8; MAX_APP_BODY],
    wm_body_buf: [u8; MAX_WEBMAIL_BODY],
    wm_html_buf: [u8; 32768],
    wm_in_buf: [u8; tls_srv::IN_MAX],
    wm_out_buf: [u8; tls_srv::OUT_MAX],
    wm_plain_buf: [u8; 24576],
    wm_smtp_buf: [u8; 20480],
    drive_key: [u8; 32],
    has_drive_key: bool,
    tls_cfg: Option<Arc<rustls::ServerConfig>>,
    mail_cli_cfg: Option<Arc<rustls::ClientConfig>>,
    wm_hmac_key: [u8; 32],
    wm_seal_key: [u8; 32],
    wm_keys_ready: bool,
    wm_sessions: [WebmailSession; MAX_WM_SESSIONS],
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
    let deadline = clock_ns().saturating_add(HEADER_DEADLINE_NS);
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
        if r == E_WOULDBLOCK {
            if clock_ns() >= deadline {
                return false;
            }
            continue;
        }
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

    let mut mail_pin = [0u8; 32];
    if vfs_read_whole(H_TLS, b"mail_cert.sha256", &mut mail_pin) == Some(32) {
        if let Ok(cli_cfg) = tls_srv::build_mail_client_config(mail_pin) {
            s.mail_cli_cfg = Some(cli_cfg);
            puts(b"[afri-httpd] mail cert pin loaded\n");
        }
    }
    mail_pin.zeroize();

    if tls_srv::random(&mut s.wm_hmac_key).is_ok() && tls_srv::random(&mut s.wm_seal_key).is_ok() {
        s.wm_keys_ready = true;
    } else {
        s.wm_hmac_key.zeroize();
        s.wm_seal_key.zeroize();
        s.wm_keys_ready = false;
    }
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

        if matches!(meta.path.kind, RouteKind::Webmail { .. }) {
            let mut raw_p = [0u8; 260];
            raw_p[0] = b'/';
            let rel_b = meta.path.as_bytes();
            let plen = (1 + rel_b.len()).min(raw_p.len());
            raw_p[1..plen].copy_from_slice(&rel_b[..plen - 1]);
            if let Some(n) = format_webmail_redirect_308(&mut s.hdr_buf, b"afrisovera.local", &raw_p[..plen]) {
                let _ = send_all(conn_h, &s.hdr_buf[..n]);
            }
            return true;
        }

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
            RouteKind::AppCell { .. } | RouteKind::Webmail { .. } => {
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
    s.wm_body_buf.zeroize();
    s.wm_html_buf.zeroize();
    s.wm_in_buf.zeroize();
    s.wm_out_buf.zeroize();
    s.wm_plain_buf.zeroize();
    s.wm_smtp_buf.zeroize();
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

                if let RouteKind::Webmail { action } = meta.path.kind {
                    let body_len = meta.content_length.min(MAX_WEBMAIL_BODY);
                    let avail = plain_len.saturating_sub(meta.header_end);
                    let mut got = avail.min(body_len);
                    if got > 0 {
                        s.wm_body_buf[..got].copy_from_slice(&s.plain_buf[meta.header_end..meta.header_end + got]);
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
                                    s.wm_body_buf.zeroize();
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
                                    Ok(false) => {
                                        s.wm_body_buf.zeroize();
                                        return true;
                                    }
                                    Err(keep_going) => {
                                        s.wm_body_buf.zeroize();
                                        return keep_going;
                                    }
                                }
                                continue;
                            }
                            let take = plain_len.min(body_len - got);
                            s.wm_body_buf[got..got + take].copy_from_slice(&s.plain_buf[..take]);
                            got += take;
                            if take < plain_len {
                                s.plain_buf.copy_within(take..plain_len, 0);
                                plain_len -= take;
                            } else {
                                plain_len = 0;
                            }
                        }
                    }
                    let send_ok = handle_webmail_request(&mut conn, conn_h, action, &meta, body_len);
                    s.wm_body_buf[..body_len].zeroize();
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
                    RouteKind::AppCell { .. } | RouteKind::Webmail { .. } => unreachable!(),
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
// Capability-separated /webmail engine (Condition 3.1 & 3.2)
// ---------------------------------------------------------------------------

fn hex_encode_lower(src: &[u8], dst: &mut [u8]) -> usize {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let n = src.len().min(dst.len() / 2);
    for i in 0..n {
        dst[i * 2] = HEX[(src[i] >> 4) as usize];
        dst[i * 2 + 1] = HEX[(src[i] & 0xF) as usize];
    }
    n * 2
}

fn hex_decode(src: &[u8], dst: &mut [u8]) -> Option<usize> {
    if src.len() % 2 != 0 || src.len() / 2 > dst.len() {
        return None;
    }
    let hex_v = |b: u8| -> Option<u8> {
        match b {
            b'0'..=b'9' => Some(b - b'0'),
            b'a'..=b'f' => Some(b - b'a' + 10),
            b'A'..=b'F' => Some(b - b'A' + 10),
            _ => None,
        }
    };
    let n = src.len() / 2;
    for i in 0..n {
        let hi = hex_v(src[i * 2])?;
        let lo = hex_v(src[i * 2 + 1])?;
        dst[i] = (hi << 4) | lo;
    }
    Some(n)
}

fn buf_push(dst: &mut [u8], pos: &mut usize, src: &[u8]) -> bool {
    let Some(end) = pos.checked_add(src.len()) else {
        return false;
    };
    if end > dst.len() {
        return false;
    }
    dst[*pos..end].copy_from_slice(src);
    *pos = end;
    true
}

fn buf_push_u64(dst: &mut [u8], pos: &mut usize, mut n: u64) -> bool {
    let mut tmp = [0u8; 20];
    let mut k = 0usize;
    if n == 0 {
        tmp[0] = b'0';
        k = 1;
    } else {
        while n > 0 {
            tmp[k] = b'0' + (n % 10) as u8;
            n /= 10;
            k += 1;
        }
    }
    while k > 0 {
        k -= 1;
        if !buf_push(dst, pos, &[tmp[k]]) {
            return false;
        }
    }
    true
}

fn wm_compute_csrf(hmac_key: &[u8; 32], sess: &WebmailSession) -> [u8; 32] {
    let exp = sess.issued_unix.to_be_bytes();
    tls_srv::webmail_hmac_sha256(hmac_key, &[b"WEBMAIL-CSRF-V1\0", &sess.id, &exp])
}

fn wm_compute_cookie_mac(hmac_key: &[u8; 32], id: &[u8; 16], issued: u64, user: &[u8]) -> [u8; 32] {
    let ts = issued.to_be_bytes();
    tls_srv::webmail_hmac_sha256(hmac_key, &[b"WEBMAIL-SESS-V1\0", id, &ts, user])
}

fn wm_build_aad(id: &[u8; 16], user: &[u8], expires_unix: u64, aad: &mut [u8; 152]) -> usize {
    let ulen = user.len().min(128);
    aad[..16].copy_from_slice(id);
    aad[16..16 + ulen].copy_from_slice(&user[..ulen]);
    aad[16 + ulen..24 + ulen].copy_from_slice(&expires_unix.to_be_bytes());
    24 + ulen
}

fn wm_find_session(cookie_hdr: &[u8]) -> Option<usize> {
    let now_unix = tls_srv::now()?;
    let s = st();
    if !s.wm_keys_ready {
        return None;
    }
    let raw_val = extract_cookie_value(cookie_hdr, b"afri_wm")?;
    if raw_val.len() != 97 || raw_val[32] != b'.' {
        return None;
    }
    let mut id = [0u8; 16];
    let mut got_mac = [0u8; 32];
    if hex_decode(&raw_val[..32], &mut id) != Some(16)
        || hex_decode(&raw_val[33..97], &mut got_mac) != Some(32)
    {
        return None;
    }
    for i in 0..MAX_WM_SESSIONS {
        if !s.wm_sessions[i].used {
            continue;
        }
        if now_unix >= s.wm_sessions[i].expires_unix {
            s.wm_sessions[i].wipe();
            continue;
        }
        if tls_srv::ct_eq(&s.wm_sessions[i].id, &id) {
            let ulen = (s.wm_sessions[i].user_len as usize).min(128);
            let expected = wm_compute_cookie_mac(
                &s.wm_hmac_key,
                &s.wm_sessions[i].id,
                s.wm_sessions[i].issued_unix,
                &s.wm_sessions[i].user[..ulen],
            );
            if tls_srv::ct_eq(&got_mac, &expected) {
                return Some(i);
            }
            return None;
        }
    }
    None
}

fn wm_unseal_pass(idx: usize, pt_out: &mut [u8; 128]) -> Option<usize> {
    let s = st();
    if idx >= MAX_WM_SESSIONS || !s.wm_sessions[idx].used || !s.wm_keys_ready {
        pt_out.zeroize();
        return None;
    }
    let ulen = (s.wm_sessions[idx].user_len as usize).min(128);
    let mut aad = [0u8; 152];
    let aad_len = wm_build_aad(
        &s.wm_sessions[idx].id,
        &s.wm_sessions[idx].user[..ulen],
        s.wm_sessions[idx].expires_unix,
        &mut aad,
    );
    if tls_srv::webmail_aead_open(
        &s.wm_seal_key,
        &s.wm_sessions[idx].nonce,
        &aad[..aad_len],
        &s.wm_sessions[idx].sealed_cred,
        pt_out,
    )
    .is_err()
    {
        aad.zeroize();
        return None;
    }
    aad.zeroize();
    let plen = pt_out[0] as usize;
    if plen == 0 || plen > 127 {
        pt_out.zeroize();
        return None;
    }
    Some(plen)
}

fn wm_verify_csrf(idx: usize, body: &[u8]) -> bool {
    let s = st();
    if idx >= MAX_WM_SESSIONS || !s.wm_sessions[idx].used || !s.wm_keys_ready {
        return false;
    }
    let mut hex_buf = [0u8; 72];
    let Ok(Some(n)) = decode_form_field(body, b"csrf", &mut hex_buf) else {
        return false;
    };
    if n != 64 {
        return false;
    }
    let mut got = [0u8; 32];
    if hex_decode(&hex_buf[..64], &mut got) != Some(32) {
        return false;
    }
    let expected = wm_compute_csrf(&s.wm_hmac_key, &s.wm_sessions[idx]);
    tls_srv::ct_eq(&got, &expected)
}

fn send_webmail_html(
    conn: &mut UnbufferedServerConnection,
    conn_h: u64,
    status: u16,
    set_cookie: Option<&[u8]>,
    location: Option<&[u8]>,
    body_len: usize,
    keep_alive: bool,
) -> bool {
    let s = st();
    let Some(hl) = format_webmail_response_headers(
        &mut s.hdr_buf,
        status,
        "text/html; charset=utf-8",
        body_len as u64,
        set_cookie,
        location,
        keep_alive,
    ) else {
        return false;
    };
    if !tls_send_bytes(conn, conn_h, &mut s.out_buf, &s.hdr_buf[..hl]) {
        return false;
    }
    if body_len > 0 && !tls_send_bytes(conn, conn_h, &mut s.out_buf, &s.wm_html_buf[..body_len]) {
        return false;
    }
    true
}

fn send_webmail_redirect(
    conn: &mut UnbufferedServerConnection,
    conn_h: u64,
    location: &[u8],
    set_cookie: Option<&[u8]>,
    keep_alive: bool,
) -> bool {
    let s = st();
    let Some(hl) = format_webmail_response_headers(
        &mut s.hdr_buf,
        303,
        "text/html; charset=utf-8",
        0,
        set_cookie,
        Some(location),
        keep_alive,
    ) else {
        return false;
    };
    tls_send_bytes(conn, conn_h, &mut s.out_buf, &s.hdr_buf[..hl])
}

fn send_webmail_status_page(
    conn: &mut UnbufferedServerConnection,
    conn_h: u64,
    status: u16,
    title: &[u8],
    msg: &[u8],
    keep_alive: bool,
) -> bool {
    let s = st();
    let mut p = 0usize;
    let b = &mut s.wm_html_buf;
    let ok = buf_push(b, &mut p, b"<!doctype html><html><head><meta charset=\"utf-8\"><title>")
        && buf_push(b, &mut p, title)
        && buf_push(b, &mut p, b"</title></head><body><h1>")
        && buf_push(b, &mut p, title)
        && buf_push(b, &mut p, b"</h1><p>")
        && buf_push(b, &mut p, msg)
        && buf_push(b, &mut p, b"</p><p><a href=\"/webmail\">Sign in</a></p></body></html>");
    if !ok {
        return false;
    }
    send_webmail_html(conn, conn_h, status, None, None, p, keep_alive)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum MailTlsErr {
    BadCert,
    Io,
}

fn cli_tls_pump_step(
    cli: &mut UnbufferedClientConnection,
    sock_h: u64,
    in_buf: &mut [u8],
    in_len: &mut usize,
    out_buf: &mut [u8],
    out_len: &mut usize,
    plain_buf: &mut [u8],
    plain_len: &mut usize,
    rem_ms: i64,
) -> Result<bool, MailTlsErr> {
    let UnbufferedStatus { mut discard, state } = cli.process_tls_records(&mut in_buf[..*in_len]);
    let mut need_more = false;
    let mut closed = false;
    match state {
        Ok(ConnectionState::EncodeTlsData(mut st)) => {
            let Ok(n) = st.encode(&mut out_buf[*out_len..]) else {
                return Err(MailTlsErr::Io);
            };
            *out_len += n;
        }
        Ok(ConnectionState::TransmitTlsData(st)) => {
            if *out_len > 0 && !send_all(sock_h, &out_buf[..*out_len]) {
                return Err(MailTlsErr::Io);
            }
            *out_len = 0;
            st.done();
        }
        Ok(ConnectionState::BlockedHandshake) | Ok(ConnectionState::WriteTraffic(_)) => {
            need_more = true;
        }
        Ok(ConnectionState::ReadTraffic(mut rt)) => {
            while let Some(rec) = rt.next_record() {
                let Ok(AppDataRecord { discard: d, payload }) = rec else {
                    return Err(MailTlsErr::Io);
                };
                discard += d;
                let space = plain_buf.len() - *plain_len;
                if payload.len() > space {
                    return Err(MailTlsErr::Io);
                }
                plain_buf[*plain_len..*plain_len + payload.len()].copy_from_slice(payload);
                *plain_len += payload.len();
            }
        }
        Ok(ConnectionState::PeerClosed) | Ok(ConnectionState::Closed) => closed = true,
        Err(rustls::Error::InvalidCertificate(_))
        | Err(rustls::Error::InvalidMessage(_)) => {
            if *out_len > 0 {
                let _ = send_all(sock_h, &out_buf[..*out_len]);
                *out_len = 0;
            }
            return Err(MailTlsErr::BadCert);
        }
        _ => {
            if *out_len > 0 {
                let _ = send_all(sock_h, &out_buf[..*out_len]);
                *out_len = 0;
            }
            return Err(MailTlsErr::Io);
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
            return Err(MailTlsErr::Io);
        }
        let r = sys5(
            SYS_TCP_RECV,
            sock_h,
            in_buf[*in_len..].as_mut_ptr() as u64,
            (in_buf.len() - *in_len) as u64,
            rem_ms.max(1) as u64,
            0,
        );
        if r <= 0 {
            return Err(MailTlsErr::Io);
        }
        *in_len += r as usize;
    }
    Ok(true)
}

fn cli_tls_handshake(
    cli: &mut UnbufferedClientConnection,
    sock_h: u64,
    in_buf: &mut [u8],
    in_len: &mut usize,
    out_buf: &mut [u8],
    out_len: &mut usize,
    plain_buf: &mut [u8],
    plain_len: &mut usize,
) -> Result<(), MailTlsErr> {
    let deadline = clock_ns().saturating_add(5_000_000_000);
    loop {
        let now = clock_ns();
        if now >= deadline {
            return Err(MailTlsErr::Io);
        }
        let rem_ms = ((deadline - now) / 1_000_000).clamp(1, 2000) as i64;
        let cont = cli_tls_pump_step(
            cli, sock_h, in_buf, in_len, out_buf, out_len, plain_buf, plain_len, rem_ms,
        )?;
        if !cont {
            return Err(MailTlsErr::Io);
        }
        let UnbufferedStatus { state, .. } = cli.process_tls_records(&mut []);
        match state {
            Ok(ConnectionState::WriteTraffic(_)) => return Ok(()),
            Ok(ConnectionState::EncodeTlsData(mut st)) => {
                let Ok(n) = st.encode(&mut out_buf[*out_len..]) else {
                    return Err(MailTlsErr::Io);
                };
                *out_len += n;
            }
            Ok(ConnectionState::TransmitTlsData(st)) => {
                if *out_len > 0 && !send_all(sock_h, &out_buf[..*out_len]) {
                    return Err(MailTlsErr::Io);
                }
                *out_len = 0;
                st.done();
            }
            Err(rustls::Error::InvalidCertificate(_)) => return Err(MailTlsErr::BadCert),
            _ => {}
        }
    }
}

fn cli_tls_send(
    cli: &mut UnbufferedClientConnection,
    sock_h: u64,
    out_buf: &mut [u8],
    data: &[u8],
) -> bool {
    let mut off = 0usize;
    while off < data.len() {
        let end = (off + tls_srv::FRAGMENT).min(data.len());
        let chunk = &data[off..end];
        let mut out_len = 0usize;
        let mut sent = false;
        for _ in 0..8 {
            let UnbufferedStatus { state, .. } = cli.process_tls_records(&mut []);
            match state {
                Ok(ConnectionState::WriteTraffic(mut wt)) => {
                    let Ok(n) = wt.encrypt(chunk, &mut out_buf[out_len..]) else {
                        return false;
                    };
                    out_len += n;
                    if !send_all(sock_h, &out_buf[..out_len]) {
                        return false;
                    }
                    sent = true;
                    break;
                }
                Ok(ConnectionState::EncodeTlsData(mut st)) => {
                    let Ok(n) = st.encode(&mut out_buf[out_len..]) else {
                        return false;
                    };
                    out_len += n;
                }
                Ok(ConnectionState::TransmitTlsData(st)) => {
                    if !send_all(sock_h, &out_buf[..out_len]) {
                        return false;
                    }
                    out_len = 0;
                    st.done();
                }
                _ => return false,
            }
        }
        if !sent {
            return false;
        }
        off = end;
    }
    true
}

fn cli_tls_close(cli: &mut UnbufferedClientConnection, sock_h: u64, out_buf: &mut [u8]) {
    let UnbufferedStatus { state, .. } = cli.process_tls_records(&mut []);
    if let Ok(ConnectionState::WriteTraffic(mut wt)) = state {
        if let Ok(n) = wt.queue_close_notify(out_buf) {
            let _ = send_all(sock_h, &out_buf[..n]);
        }
    }
}

fn cli_tls_dial_loopback(port: u16) -> Result<(u64, UnbufferedClientConnection, usize, usize, usize), MailTlsErr> {
    let s = st();
    let Some(cfg) = s.mail_cli_cfg.as_ref() else {
        return Err(MailTlsErr::BadCert);
    };
    let Ok(sname) = ServerName::try_from("localhost") else {
        return Err(MailTlsErr::Io);
    };
    let Ok(mut cli) = UnbufferedClientConnection::new(Arc::clone(cfg), sname) else {
        return Err(MailTlsErr::Io);
    };
    let lb_ip = u32::from_be_bytes([127, 0, 0, 1]) as u64;
    let sock_r = sys5(SYS_TCP_DIAL, H_NET, lb_ip, port as u64, 5000, 0);
    if sock_r < 0 {
        return Err(MailTlsErr::Io);
    }
    let sock_h = sock_r as u64;
    s.wm_in_buf.zeroize();
    s.wm_out_buf.zeroize();
    s.wm_plain_buf.zeroize();
    let mut in_len = 0usize;
    let mut out_len = 0usize;
    let mut plain_len = 0usize;
    if let Err(e) = cli_tls_handshake(
        &mut cli,
        sock_h,
        &mut s.wm_in_buf,
        &mut in_len,
        &mut s.wm_out_buf,
        &mut out_len,
        &mut s.wm_plain_buf,
        &mut plain_len,
    ) {
        let _ = sys5(SYS_TCP_CLOSE, sock_h, 0, 0, 0, 0);
        if e == MailTlsErr::BadCert {
            puts(b"[afri-httpd] mail tls BadCert\n");
        }
        return Err(e);
    }
    Ok((sock_h, cli, in_len, out_len, plain_len))
}

fn cli_read_line(
    cli: &mut UnbufferedClientConnection,
    sock_h: u64,
    in_len: &mut usize,
    out_len: &mut usize,
    plain_len: &mut usize,
    line_out: &mut [u8],
) -> Option<usize> {
    let s = st();
    let deadline = clock_ns().saturating_add(5_000_000_000);
    loop {
        if let Some(crlf) = s.wm_plain_buf[..*plain_len].windows(2).position(|w| w == b"\r\n") {
            let copy_n = crlf.min(line_out.len());
            line_out[..copy_n].copy_from_slice(&s.wm_plain_buf[..copy_n]);
            let old = *plain_len;
            s.wm_plain_buf.copy_within(crlf + 2..old, 0);
            *plain_len = old - (crlf + 2);
            s.wm_plain_buf[*plain_len..old].zeroize();
            return Some(copy_n);
        }
        let now = clock_ns();
        if now >= deadline {
            return None;
        }
        let rem_ms = ((deadline - now) / 1_000_000).clamp(1, 2000) as i64;
        match cli_tls_pump_step(
            cli,
            sock_h,
            &mut s.wm_in_buf,
            in_len,
            &mut s.wm_out_buf,
            out_len,
            &mut s.wm_plain_buf,
            plain_len,
            rem_ms,
        ) {
            Ok(true) => {}
            _ => return None,
        }
    }
}

fn cli_imap_login_select(
    user: &[u8],
    pass: &[u8],
) -> Result<(u64, UnbufferedClientConnection, usize, usize, usize, u32), MailTlsErr> {
    let (sock_h, mut cli, mut in_len, mut out_len, mut plain_len) = cli_tls_dial_loopback(993)?;
    let s = st();
    let mut line = [0u8; 512];
    if cli_read_line(&mut cli, sock_h, &mut in_len, &mut out_len, &mut plain_len, &mut line).is_none()
        || !line.starts_with(b"* OK")
    {
        cli_tls_close(&mut cli, sock_h, &mut s.wm_out_buf);
        let _ = sys5(SYS_TCP_CLOSE, sock_h, 0, 0, 0, 0);
        return Err(MailTlsErr::Io);
    }

    let mut cmd = Zeroizing::new([0u8; 320]);
    let mut cp = 0usize;
    let ok_cmd = buf_push(&mut *cmd, &mut cp, b"A1 LOGIN \"")
        && buf_push(&mut *cmd, &mut cp, user)
        && buf_push(&mut *cmd, &mut cp, b"\" \"")
        && buf_push(&mut *cmd, &mut cp, pass)
        && buf_push(&mut *cmd, &mut cp, b"\"\r\n");
    if !ok_cmd || !cli_tls_send(&mut cli, sock_h, &mut s.wm_out_buf, &cmd[..cp]) {
        cmd.zeroize();
        let _ = sys5(SYS_TCP_CLOSE, sock_h, 0, 0, 0, 0);
        return Err(MailTlsErr::Io);
    }
    cmd.zeroize();

    let mut authed = false;
    for _ in 0..8 {
        let Some(ln) = cli_read_line(&mut cli, sock_h, &mut in_len, &mut out_len, &mut plain_len, &mut line) else {
            break;
        };
        let l = &line[..ln];
        if l.starts_with(b"A1 ") {
            authed = l.starts_with(b"A1 OK");
            break;
        }
    }
    if !authed {
        cli_tls_close(&mut cli, sock_h, &mut s.wm_out_buf);
        let _ = sys5(SYS_TCP_CLOSE, sock_h, 0, 0, 0, 0);
        return Err(MailTlsErr::Io);
    }

    if !cli_tls_send(&mut cli, sock_h, &mut s.wm_out_buf, b"A2 SELECT INBOX\r\n") {
        let _ = sys5(SYS_TCP_CLOSE, sock_h, 0, 0, 0, 0);
        return Err(MailTlsErr::Io);
    }
    let mut exists = 0u32;
    let mut sel_ok = false;
    for _ in 0..16 {
        let Some(ln) = cli_read_line(&mut cli, sock_h, &mut in_len, &mut out_len, &mut plain_len, &mut line) else {
            break;
        };
        let l = &line[..ln];
        if let Some(n) = parse_imap_exists_line(l) {
            exists = n;
        }
        if l.starts_with(b"A2 ") {
            sel_ok = l.starts_with(b"A2 OK");
            break;
        }
    }
    if !sel_ok {
        cli_tls_close(&mut cli, sock_h, &mut s.wm_out_buf);
        let _ = sys5(SYS_TCP_CLOSE, sock_h, 0, 0, 0, 0);
        return Err(MailTlsErr::Io);
    }
    Ok((sock_h, cli, in_len, out_len, plain_len, exists))
}

fn cli_read_exact_plain(
    cli: &mut UnbufferedClientConnection,
    sock_h: u64,
    in_len: &mut usize,
    out_len: &mut usize,
    plain_len: &mut usize,
    dst: &mut [u8],
    need: usize,
) -> Option<usize> {
    let s = st();
    let deadline = clock_ns().saturating_add(5_000_000_000);
    while *plain_len < need && *plain_len < s.wm_plain_buf.len() {
        let now = clock_ns();
        if now >= deadline {
            return None;
        }
        let rem_ms = ((deadline - now) / 1_000_000).clamp(1, 2000) as i64;
        match cli_tls_pump_step(
            cli,
            sock_h,
            &mut s.wm_in_buf,
            in_len,
            &mut s.wm_out_buf,
            out_len,
            &mut s.wm_plain_buf,
            plain_len,
            rem_ms,
        ) {
            Ok(true) => {}
            _ => return None,
        }
    }
    if *plain_len < need {
        return None;
    }
    let cp = need.min(dst.len());
    dst[..cp].copy_from_slice(&s.wm_plain_buf[..cp]);
    let old = *plain_len;
    s.wm_plain_buf.copy_within(need..old, 0);
    *plain_len = old - need;
    s.wm_plain_buf[*plain_len..old].zeroize();
    Some(cp)
}

fn cli_smtp_read_reply(
    cli: &mut UnbufferedClientConnection,
    sock_h: u64,
    in_len: &mut usize,
    out_len: &mut usize,
    plain_len: &mut usize,
) -> Option<u16> {
    let mut line = [0u8; 512];
    for _ in 0..16 {
        let ln = cli_read_line(cli, sock_h, in_len, out_len, plain_len, &mut line)?;
        let (code, more) = parse_smtp_reply_code(&line[..ln])?;
        if !more {
            return Some(code);
        }
    }
    None
}

fn wm_smtps_send_loopback(
    user: &[u8],
    pass: &[u8],
    to: &[u8],
    subject: &[u8],
    body: &[u8],
) -> Result<(), MailTlsErr> {
    let s = st();
    let Some(msg_len) = format_smtp_data_msg(user, to, subject, body, &mut s.wm_smtp_buf) else {
        return Err(MailTlsErr::Io);
    };
    let (sock_h, mut cli, mut in_len, mut out_len, mut plain_len) = cli_tls_dial_loopback(465)?;
    let s = st();
    let mut ok = false;
    if cli_smtp_read_reply(&mut cli, sock_h, &mut in_len, &mut out_len, &mut plain_len) == Some(220)
        && cli_tls_send(&mut cli, sock_h, &mut s.wm_out_buf, b"EHLO localhost\r\n")
        && cli_smtp_read_reply(&mut cli, sock_h, &mut in_len, &mut out_len, &mut plain_len) == Some(250)
    {
        let mut raw_auth = Zeroizing::new([0u8; 260]);
        let mut ap = 0usize;
        let auth_ok = buf_push(&mut *raw_auth, &mut ap, b"\0")
            && buf_push(&mut *raw_auth, &mut ap, user)
            && buf_push(&mut *raw_auth, &mut ap, b"\0")
            && buf_push(&mut *raw_auth, &mut ap, pass);
        let mut b64_buf = Zeroizing::new([0u8; 360]);
        let b64_n = if auth_ok {
            b64_encode(&raw_auth[..ap], &mut *b64_buf).unwrap_or(0)
        } else {
            0
        };
        raw_auth.zeroize();
        let mut cmd = Zeroizing::new([0u8; 400]);
        let mut cp = 0usize;
        let sent_auth = b64_n > 0
            && buf_push(&mut *cmd, &mut cp, b"AUTH PLAIN ")
            && buf_push(&mut *cmd, &mut cp, &b64_buf[..b64_n])
            && buf_push(&mut *cmd, &mut cp, b"\r\n")
            && cli_tls_send(&mut cli, sock_h, &mut s.wm_out_buf, &cmd[..cp]);
        b64_buf.zeroize();
        cmd.zeroize();
        if sent_auth
            && cli_smtp_read_reply(&mut cli, sock_h, &mut in_len, &mut out_len, &mut plain_len) == Some(235)
        {
            let mut mf = [0u8; 300];
            let mut mp = 0usize;
            let sent_mf = buf_push(&mut mf, &mut mp, b"MAIL FROM:<")
                && buf_push(&mut mf, &mut mp, user)
                && buf_push(&mut mf, &mut mp, b">\r\n")
                && cli_tls_send(&mut cli, sock_h, &mut s.wm_out_buf, &mf[..mp])
                && cli_smtp_read_reply(&mut cli, sock_h, &mut in_len, &mut out_len, &mut plain_len) == Some(250);
            let mut rt = [0u8; 300];
            let mut rp = 0usize;
            let sent_rt = sent_mf
                && buf_push(&mut rt, &mut rp, b"RCPT TO:<")
                && buf_push(&mut rt, &mut rp, to)
                && buf_push(&mut rt, &mut rp, b">\r\n")
                && cli_tls_send(&mut cli, sock_h, &mut s.wm_out_buf, &rt[..rp])
                && cli_smtp_read_reply(&mut cli, sock_h, &mut in_len, &mut out_len, &mut plain_len) == Some(250);
            if sent_rt
                && cli_tls_send(&mut cli, sock_h, &mut s.wm_out_buf, b"DATA\r\n")
                && cli_smtp_read_reply(&mut cli, sock_h, &mut in_len, &mut out_len, &mut plain_len) == Some(354)
                && cli_tls_send(&mut cli, sock_h, &mut s.wm_out_buf, &s.wm_smtp_buf[..msg_len])
                && cli_smtp_read_reply(&mut cli, sock_h, &mut in_len, &mut out_len, &mut plain_len) == Some(250)
            {
                let _ = cli_tls_send(&mut cli, sock_h, &mut s.wm_out_buf, b"QUIT\r\n");
                ok = true;
            }
        }
    }
    cli_tls_close(&mut cli, sock_h, &mut s.wm_out_buf);
    let _ = sys5(SYS_TCP_CLOSE, sock_h, 0, 0, 0, 0);
    s.wm_smtp_buf[..msg_len].zeroize();
    if ok { Ok(()) } else { Err(MailTlsErr::Io) }
}

fn handle_webmail_request(
    conn: &mut UnbufferedServerConnection,
    conn_h: u64,
    action: WebmailAction,
    meta: &RequestMeta,
    body_len: usize,
) -> bool {
    let s = st();
    let keep = meta.keep_alive;
    let body = &s.wm_body_buf[..body_len];
    let cookie_hdr = &meta.cookie[..meta.cookie_len as usize];

    if !s.wm_keys_ready || s.mail_cli_cfg.is_none() || tls_srv::now().is_none() {
        return send_webmail_status_page(conn, conn_h, 503, b"Webmail Unavailable", b"Mail loopback pin or clock missing.", keep);
    }

    match action {
        WebmailAction::Index => {
            if wm_find_session(cookie_hdr).is_some() {
                return send_webmail_redirect(conn, conn_h, b"/webmail/inbox", None, keep);
            }
            let html = b"<!doctype html><html><head><meta charset=\"utf-8\"><title>AfriMail Webmail</title><style>body{font-family:sans-serif;max-width:480px;margin:2rem auto}</style></head><body><h1>AfriMail Sign In</h1><form method=\"post\" action=\"/webmail/login\"><label>Email <input name=\"user\" type=\"email\" required></label><br><label>Password <input name=\"pass\" type=\"password\" required></label><br><button type=\"submit\">Sign in</button></form></body></html>";
            let n = html.len().min(s.wm_html_buf.len());
            s.wm_html_buf[..n].copy_from_slice(&html[..n]);
            send_webmail_html(conn, conn_h, 200, None, None, n, keep)
        }
        WebmailAction::Login => {
            let mut ubuf = Zeroizing::new([0u8; 128]);
            let mut pbuf = Zeroizing::new([0u8; 128]);
            let ulen = match decode_form_field(body, b"user", &mut *ubuf) {
                Ok(Some(n)) => n,
                _ => return send_webmail_status_page(conn, conn_h, 400, b"Bad Request", b"Missing user.", keep),
            };
            let plen = match decode_form_field(body, b"pass", &mut *pbuf) {
                Ok(Some(n)) => n,
                _ => return send_webmail_status_page(conn, conn_h, 400, b"Bad Request", b"Missing password.", keep),
            };
            if !validate_email_addr_simple(&ubuf[..ulen])
                || plen == 0
                || plen > 127
                || !validate_no_crlf_nul(&pbuf[..plen])
                || pbuf[..plen].iter().any(|&b| b == b'"' || b == b'\\' || b < 0x20 || b == 0x7F)
            {
                return send_webmail_status_page(conn, conn_h, 400, b"Bad Request", b"Invalid credentials format.", keep);
            }
            match cli_imap_login_select(&ubuf[..ulen], &pbuf[..plen]) {
                Err(MailTlsErr::BadCert) => {
                    return send_webmail_status_page(conn, conn_h, 502, b"Bad Gateway", b"Loopback mail cert mismatch.", false);
                }
                Err(MailTlsErr::Io) => {
                    return send_webmail_status_page(conn, conn_h, 401, b"Unauthorized", b"Invalid email or password.", keep);
                }
                Ok((sock_h, mut cli, _, _, _, _)) => {
                    let _ = cli_tls_send(&mut cli, sock_h, &mut s.wm_out_buf, b"A3 LOGOUT\r\n");
                    cli_tls_close(&mut cli, sock_h, &mut s.wm_out_buf);
                    let _ = sys5(SYS_TCP_CLOSE, sock_h, 0, 0, 0, 0);
                }
            }
            let Some(now_unix) = tls_srv::now() else {
                return send_webmail_status_page(conn, conn_h, 503, b"Unavailable", b"Clock unset.", keep);
            };
            let mut slot_idx = 0usize;
            let mut oldest_exp = u64::MAX;
            let mut found_free = false;
            for i in 0..MAX_WM_SESSIONS {
                if !s.wm_sessions[i].used || now_unix >= s.wm_sessions[i].expires_unix {
                    s.wm_sessions[i].wipe();
                    slot_idx = i;
                    found_free = true;
                    break;
                }
                if s.wm_sessions[i].expires_unix < oldest_exp {
                    oldest_exp = s.wm_sessions[i].expires_unix;
                    slot_idx = i;
                }
            }
            if !found_free {
                s.wm_sessions[slot_idx].wipe();
            }

            let mut id = [0u8; 16];
            let mut nonce = [0u8; 12];
            if tls_srv::random(&mut id).is_err() || tls_srv::random(&mut nonce).is_err() {
                id.zeroize();
                nonce.zeroize();
                return send_webmail_status_page(conn, conn_h, 503, b"Unavailable", b"Entropy source unavailable.", keep);
            }
            let expires_unix = now_unix.saturating_add(WM_SESSION_TTL_SECS);
            let mut pt_cred = Zeroizing::new([0u8; 128]);
            pt_cred[0] = plen as u8;
            pt_cred[1..1 + plen].copy_from_slice(&pbuf[..plen]);
            pbuf.zeroize();
            let mut aad = [0u8; 152];
            let aad_len = wm_build_aad(&id, &ubuf[..ulen], expires_unix, &mut aad);
            let mut sealed = [0u8; 144];
            if tls_srv::webmail_aead_seal(&s.wm_seal_key, &nonce, &aad[..aad_len], &*pt_cred, &mut sealed).is_err() {
                pt_cred.zeroize();
                aad.zeroize();
                return send_webmail_status_page(conn, conn_h, 500, b"Error", b"Session seal error.", keep);
            }
            pt_cred.zeroize();
            aad.zeroize();

            let sess = &mut s.wm_sessions[slot_idx];
            sess.used = true;
            sess.id = id;
            sess.issued_unix = now_unix;
            sess.expires_unix = expires_unix;
            sess.user[..ulen].copy_from_slice(&ubuf[..ulen]);
            sess.user_len = ulen as u8;
            sess.nonce = nonce;
            sess.sealed_cred = sealed;

            let mac = wm_compute_cookie_mac(&s.wm_hmac_key, &id, now_unix, &ubuf[..ulen]);
            let mut ck = [0u8; 176];
            let mut cp = 0usize;
            let _ = buf_push(&mut ck, &mut cp, b"afri_wm=");
            cp += hex_encode_lower(&id, &mut ck[cp..]);
            let _ = buf_push(&mut ck, &mut cp, b".");
            cp += hex_encode_lower(&mac, &mut ck[cp..]);
            let _ = buf_push(&mut ck, &mut cp, b"; HttpOnly; Secure; SameSite=Strict; Path=/webmail; Max-Age=900");
            puts(b"[afri-httpd] webmail login ok\n");
            send_webmail_redirect(conn, conn_h, b"/webmail/inbox", Some(&ck[..cp]), keep)
        }
        WebmailAction::Inbox => {
            let Some(idx) = wm_find_session(cookie_hdr) else {
                return send_webmail_status_page(conn, conn_h, 401, b"Unauthorized", b"Please sign in first.", keep);
            };
            let mut user_c = [0u8; 128];
            let ulen = (s.wm_sessions[idx].user_len as usize).min(128);
            user_c[..ulen].copy_from_slice(&s.wm_sessions[idx].user[..ulen]);
            let csrf = wm_compute_csrf(&s.wm_hmac_key, &s.wm_sessions[idx]);
            let mut pass_pt = Zeroizing::new([0u8; 128]);
            let Some(plen) = wm_unseal_pass(idx, &mut *pass_pt) else {
                s.wm_sessions[idx].wipe();
                return send_webmail_status_page(conn, conn_h, 401, b"Unauthorized", b"Session expired.", keep);
            };
            let imap_res = cli_imap_login_select(&user_c[..ulen], &pass_pt[1..1 + plen]);
            pass_pt.zeroize();
            let (sock_h, mut cli, mut in_len, mut out_len, mut plain_len, exists) = match imap_res {
                Ok(v) => v,
                Err(MailTlsErr::BadCert) => {
                    return send_webmail_status_page(conn, conn_h, 502, b"Bad Gateway", b"Loopback mail cert mismatch.", false);
                }
                Err(MailTlsErr::Io) => {
                    return send_webmail_status_page(conn, conn_h, 502, b"Bad Gateway", b"Mail backend error.", keep);
                }
            };

            let mut csrf_hex = [0u8; 64];
            hex_encode_lower(&csrf, &mut csrf_hex);
            let mut hp = 0usize;
            let hb = &mut s.wm_html_buf;
            let mut u_esc = [0u8; 256];
            let u_en = html_escape_trunc(&user_c[..ulen], &mut u_esc);
            let _ = buf_push(hb, &mut hp, b"<!doctype html><html><head><meta charset=\"utf-8\"><title>Inbox - AfriMail</title><style>body{font-family:sans-serif;max-width:720px;margin:1.5rem auto}li{margin:0.5rem 0}</style></head><body><h1>Inbox (");
            let _ = buf_push(hb, &mut hp, &u_esc[..u_en]);
            let _ = buf_push(hb, &mut hp, b")</h1><form method=\"post\" action=\"/webmail/logout\"><input type=\"hidden\" name=\"csrf\" value=\"");
            let _ = buf_push(hb, &mut hp, &csrf_hex);
            let _ = buf_push(hb, &mut hp, b"\"><button type=\"submit\">Sign out</button></form><h2>Messages (");
            let _ = buf_push_u64(hb, &mut hp, exists as u64);
            let _ = buf_push(hb, &mut hp, b")</h2><ul>");

            if exists > 0 {
                let mut fcmd = [0u8; 64];
                let mut fp = 0usize;
                let _ = buf_push(&mut fcmd, &mut fp, b"A3 FETCH 1:");
                let _ = buf_push_u64(&mut fcmd, &mut fp, exists.min(16) as u64);
                let _ = buf_push(&mut fcmd, &mut fp, b" (FLAGS BODY.PEEK[])\r\n");
                if cli_tls_send(&mut cli, sock_h, &mut s.wm_out_buf, &fcmd[..fp]) {
                    let mut line = [0u8; 512];
                    let mut raw_msg = [0u8; 4096];
                    for _ in 0..32 {
                        let Some(ln) = cli_read_line(&mut cli, sock_h, &mut in_len, &mut out_len, &mut plain_len, &mut line) else {
                            break;
                        };
                        let l = &line[..ln];
                        if l.starts_with(b"A3 ") {
                            break;
                        }
                        if let Some((seq, sz)) = parse_imap_fetch_literal_line(l) {
                            let read_n = sz.min(raw_msg.len());
                            if sz <= s.wm_plain_buf.len() {
                                let _ = cli_read_exact_plain(
                                    &mut cli,
                                    sock_h,
                                    &mut in_len,
                                    &mut out_len,
                                    &mut plain_len,
                                    &mut raw_msg[..read_n],
                                    sz,
                                );
                                let _ = cli_read_line(&mut cli, sock_h, &mut in_len, &mut out_len, &mut plain_len, &mut line);
                                let sum = extract_mail_summary(&raw_msg[..read_n]);
                                let mut from_e = [0u8; 256];
                                let mut subj_e = [0u8; 512];
                                let fn_ = html_escape_trunc(sum.from, &mut from_e);
                                let sn_ = html_escape_trunc(sum.subject, &mut subj_e);
                                let _ = buf_push(hb, &mut hp, b"<li><a href=\"/webmail/msg?id=");
                                let _ = buf_push_u64(hb, &mut hp, seq as u64);
                                let _ = buf_push(hb, &mut hp, b"\">");
                                let _ = buf_push(hb, &mut hp, if sn_ > 0 { &subj_e[..sn_] } else { b"(no subject)" });
                                let _ = buf_push(hb, &mut hp, b"</a> from ");
                                let _ = buf_push(hb, &mut hp, &from_e[..fn_]);
                                let _ = buf_push(hb, &mut hp, b" <form method=\"post\" action=\"/webmail/delete\"><input type=\"hidden\" name=\"csrf\" value=\"");
                                let _ = buf_push(hb, &mut hp, &csrf_hex);
                                let _ = buf_push(hb, &mut hp, b"\"><input type=\"hidden\" name=\"id\" value=\"");
                                let _ = buf_push_u64(hb, &mut hp, seq as u64);
                                let _ = buf_push(hb, &mut hp, b"\"><button type=\"submit\">Delete</button></form></li>");
                            } else {
                                break;
                            }
                        }
                    }
                    raw_msg.zeroize();
                }
            }
            let _ = cli_tls_send(&mut cli, sock_h, &mut s.wm_out_buf, b"A4 LOGOUT\r\n");
            cli_tls_close(&mut cli, sock_h, &mut s.wm_out_buf);
            let _ = sys5(SYS_TCP_CLOSE, sock_h, 0, 0, 0, 0);

            let _ = buf_push(hb, &mut hp, b"</ul><h2>Compose</h2><form method=\"post\" action=\"/webmail/send\"><input type=\"hidden\" name=\"csrf\" value=\"");
            let _ = buf_push(hb, &mut hp, &csrf_hex);
            let _ = buf_push(hb, &mut hp, b"\"><label>To <input name=\"to\" required></label><br><label>Subject <input name=\"subject\" required></label><br><label>Body <textarea name=\"body\"></textarea></label><br><button type=\"submit\">Send</button></form></body></html>");
            send_webmail_html(conn, conn_h, 200, None, None, hp, keep)
        }
        WebmailAction::Msg { id } => {
            let Some(idx) = wm_find_session(cookie_hdr) else {
                return send_webmail_status_page(conn, conn_h, 401, b"Unauthorized", b"Please sign in first.", keep);
            };
            let mut user_c = [0u8; 128];
            let ulen = (s.wm_sessions[idx].user_len as usize).min(128);
            user_c[..ulen].copy_from_slice(&s.wm_sessions[idx].user[..ulen]);
            let csrf = wm_compute_csrf(&s.wm_hmac_key, &s.wm_sessions[idx]);
            let mut pass_pt = Zeroizing::new([0u8; 128]);
            let Some(plen) = wm_unseal_pass(idx, &mut *pass_pt) else {
                s.wm_sessions[idx].wipe();
                return send_webmail_status_page(conn, conn_h, 401, b"Unauthorized", b"Session expired.", keep);
            };
            let imap_res = cli_imap_login_select(&user_c[..ulen], &pass_pt[1..1 + plen]);
            pass_pt.zeroize();
            let (sock_h, mut cli, mut in_len, mut out_len, mut plain_len, exists) = match imap_res {
                Ok(v) => v,
                Err(MailTlsErr::BadCert) => {
                    return send_webmail_status_page(conn, conn_h, 502, b"Bad Gateway", b"Loopback mail cert mismatch.", false);
                }
                Err(MailTlsErr::Io) => {
                    return send_webmail_status_page(conn, conn_h, 502, b"Bad Gateway", b"Mail backend error.", keep);
                }
            };
            if id == 0 || id > exists {
                let _ = cli_tls_send(&mut cli, sock_h, &mut s.wm_out_buf, b"A4 LOGOUT\r\n");
                cli_tls_close(&mut cli, sock_h, &mut s.wm_out_buf);
                let _ = sys5(SYS_TCP_CLOSE, sock_h, 0, 0, 0, 0);
                return send_webmail_status_page(conn, conn_h, 404, b"Not Found", b"Message not found.", keep);
            }
            let mut fcmd = [0u8; 64];
            let mut fp = 0usize;
            let _ = buf_push(&mut fcmd, &mut fp, b"A3 FETCH ");
            let _ = buf_push_u64(&mut fcmd, &mut fp, id as u64);
            let _ = buf_push(&mut fcmd, &mut fp, b" (FLAGS BODY.PEEK[])\r\n");
            let mut raw_msg = [0u8; 16384];
            let mut raw_len = 0usize;
            let mut fetched = false;
            if cli_tls_send(&mut cli, sock_h, &mut s.wm_out_buf, &fcmd[..fp]) {
                let mut line = [0u8; 512];
                for _ in 0..8 {
                    let Some(ln) = cli_read_line(&mut cli, sock_h, &mut in_len, &mut out_len, &mut plain_len, &mut line) else {
                        break;
                    };
                    let l = &line[..ln];
                    if l.starts_with(b"A3 ") {
                        break;
                    }
                    if let Some((_seq, sz)) = parse_imap_fetch_literal_line(l) {
                        let read_n = sz.min(raw_msg.len());
                        if cli_read_exact_plain(
                            &mut cli,
                            sock_h,
                            &mut in_len,
                            &mut out_len,
                            &mut plain_len,
                            &mut raw_msg[..read_n],
                            sz.min(s.wm_plain_buf.len()),
                        )
                        .is_some()
                        {
                            raw_len = read_n;
                            fetched = true;
                        }
                        let _ = cli_read_line(&mut cli, sock_h, &mut in_len, &mut out_len, &mut plain_len, &mut line);
                    }
                }
            }
            let _ = cli_tls_send(&mut cli, sock_h, &mut s.wm_out_buf, b"A4 LOGOUT\r\n");
            cli_tls_close(&mut cli, sock_h, &mut s.wm_out_buf);
            let _ = sys5(SYS_TCP_CLOSE, sock_h, 0, 0, 0, 0);

            if !fetched {
                raw_msg.zeroize();
                return send_webmail_status_page(conn, conn_h, 404, b"Not Found", b"Message unavailable.", keep);
            }
            let sum = extract_mail_summary(&raw_msg[..raw_len]);
            let mut from_e = [0u8; 512];
            let mut to_e = [0u8; 512];
            let mut subj_e = [0u8; 1024];
            let mut body_e = [0u8; 16384];
            let fn_ = html_escape_trunc(sum.from, &mut from_e);
            let tn_ = html_escape_trunc(sum.to, &mut to_e);
            let sn_ = html_escape_trunc(sum.subject, &mut subj_e);
            let bn_ = html_escape_trunc(sum.body, &mut body_e);
            raw_msg.zeroize();

            let mut csrf_hex = [0u8; 64];
            hex_encode_lower(&csrf, &mut csrf_hex);
            let mut hp = 0usize;
            let hb = &mut s.wm_html_buf;
            let _ = buf_push(hb, &mut hp, b"<!doctype html><html><head><meta charset=\"utf-8\"><title>");
            let _ = buf_push(hb, &mut hp, &subj_e[..sn_]);
            let _ = buf_push(hb, &mut hp, b"</title><style>body{font-family:sans-serif;max-width:720px;margin:1.5rem auto}pre{white-space:pre-wrap}</style></head><body><h1>");
            let _ = buf_push(hb, &mut hp, &subj_e[..sn_]);
            let _ = buf_push(hb, &mut hp, b"</h1><p>From: ");
            let _ = buf_push(hb, &mut hp, &from_e[..fn_]);
            let _ = buf_push(hb, &mut hp, b"<br>To: ");
            let _ = buf_push(hb, &mut hp, &to_e[..tn_]);
            let _ = buf_push(hb, &mut hp, b"</p><pre>");
            let _ = buf_push(hb, &mut hp, &body_e[..bn_]);
            let _ = buf_push(hb, &mut hp, b"</pre><form method=\"post\" action=\"/webmail/delete\"><input type=\"hidden\" name=\"csrf\" value=\"");
            let _ = buf_push(hb, &mut hp, &csrf_hex);
            let _ = buf_push(hb, &mut hp, b"\"><input type=\"hidden\" name=\"id\" value=\"");
            let _ = buf_push_u64(hb, &mut hp, id as u64);
            let _ = buf_push(hb, &mut hp, b"\"><button type=\"submit\">Delete</button></form><p><a href=\"/webmail/inbox\">Back to Inbox</a></p></body></html>");
            body_e.zeroize();
            send_webmail_html(conn, conn_h, 200, None, None, hp, keep)
        }
        WebmailAction::Send => {
            let Some(idx) = wm_find_session(cookie_hdr) else {
                return send_webmail_status_page(conn, conn_h, 401, b"Unauthorized", b"Please sign in first.", keep);
            };
            if !wm_verify_csrf(idx, body) {
                return send_webmail_status_page(conn, conn_h, 403, b"Forbidden", b"Invalid CSRF token.", keep);
            }
            let mut to_b = [0u8; 256];
            let mut subj_b = [0u8; 516];
            let mut msg_b = [0u8; MAX_WEBMAIL_BODY];
            let to_len = match decode_form_field(body, b"to", &mut to_b) {
                Ok(Some(n)) => n,
                _ => return send_webmail_status_page(conn, conn_h, 400, b"Bad Request", b"Missing recipient.", keep),
            };
            let subj_len = match decode_form_field(body, b"subject", &mut subj_b) {
                Ok(Some(n)) => n,
                _ => return send_webmail_status_page(conn, conn_h, 400, b"Bad Request", b"Missing subject.", keep),
            };
            let msg_len = match decode_form_field(body, b"body", &mut msg_b) {
                Ok(Some(n)) => n,
                Ok(None) => 0,
                Err(()) => return send_webmail_status_page(conn, conn_h, 400, b"Bad Request", b"Malformed body.", keep),
            };
            if !validate_email_addr_simple(&to_b[..to_len])
                || !validate_no_crlf_nul(&subj_b[..subj_len])
                || subj_len > 512
                || msg_b[..msg_len].contains(&0)
            {
                msg_b.zeroize();
                return send_webmail_status_page(conn, conn_h, 400, b"Bad Request", b"Invalid header or recipient.", keep);
            }
            let mut user_c = [0u8; 128];
            let ulen = (s.wm_sessions[idx].user_len as usize).min(128);
            user_c[..ulen].copy_from_slice(&s.wm_sessions[idx].user[..ulen]);
            let mut pass_pt = Zeroizing::new([0u8; 128]);
            let Some(plen) = wm_unseal_pass(idx, &mut *pass_pt) else {
                msg_b.zeroize();
                s.wm_sessions[idx].wipe();
                return send_webmail_status_page(conn, conn_h, 401, b"Unauthorized", b"Session expired.", keep);
            };
            let send_res = wm_smtps_send_loopback(
                &user_c[..ulen],
                &pass_pt[1..1 + plen],
                &to_b[..to_len],
                &subj_b[..subj_len],
                &msg_b[..msg_len],
            );
            pass_pt.zeroize();
            msg_b.zeroize();
            match send_res {
                Ok(()) => {
                    puts(b"[afri-httpd] webmail send ok\n");
                    send_webmail_redirect(conn, conn_h, b"/webmail/inbox", None, keep)
                }
                Err(MailTlsErr::BadCert) => {
                    send_webmail_status_page(conn, conn_h, 502, b"Bad Gateway", b"Loopback mail cert mismatch.", false)
                }
                Err(MailTlsErr::Io) => {
                    send_webmail_status_page(conn, conn_h, 502, b"Bad Gateway", b"SMTPS relay failed.", keep)
                }
            }
        }
        WebmailAction::Delete => {
            let Some(idx) = wm_find_session(cookie_hdr) else {
                return send_webmail_status_page(conn, conn_h, 401, b"Unauthorized", b"Please sign in first.", keep);
            };
            if !wm_verify_csrf(idx, body) {
                return send_webmail_status_page(conn, conn_h, 403, b"Forbidden", b"Invalid CSRF token.", keep);
            }
            let mut id_b = [0u8; 16];
            let id_len = match decode_form_field(body, b"id", &mut id_b) {
                Ok(Some(n)) if n > 0 && n <= 4 => n,
                _ => return send_webmail_status_page(conn, conn_h, 400, b"Bad Request", b"Missing message id.", keep),
            };
            let mut msg_id = 0u32;
            for &b in &id_b[..id_len] {
                if !b.is_ascii_digit() {
                    return send_webmail_status_page(conn, conn_h, 400, b"Bad Request", b"Invalid message id.", keep);
                }
                msg_id = msg_id * 10 + (b - b'0') as u32;
            }
            if msg_id == 0 || msg_id > 4096 {
                return send_webmail_status_page(conn, conn_h, 400, b"Bad Request", b"Invalid message id.", keep);
            }
            let mut user_c = [0u8; 128];
            let ulen = (s.wm_sessions[idx].user_len as usize).min(128);
            user_c[..ulen].copy_from_slice(&s.wm_sessions[idx].user[..ulen]);
            let mut pass_pt = Zeroizing::new([0u8; 128]);
            let Some(plen) = wm_unseal_pass(idx, &mut *pass_pt) else {
                s.wm_sessions[idx].wipe();
                return send_webmail_status_page(conn, conn_h, 401, b"Unauthorized", b"Session expired.", keep);
            };
            let imap_res = cli_imap_login_select(&user_c[..ulen], &pass_pt[1..1 + plen]);
            pass_pt.zeroize();
            let (sock_h, mut cli, mut in_len, mut out_len, mut plain_len, exists) = match imap_res {
                Ok(v) => v,
                Err(MailTlsErr::BadCert) => {
                    return send_webmail_status_page(conn, conn_h, 502, b"Bad Gateway", b"Loopback mail cert mismatch.", false);
                }
                Err(MailTlsErr::Io) => {
                    return send_webmail_status_page(conn, conn_h, 502, b"Bad Gateway", b"Mail backend error.", keep);
                }
            };
            if msg_id <= exists {
                let mut scmd = [0u8; 64];
                let mut sp = 0usize;
                let _ = buf_push(&mut scmd, &mut sp, b"A3 STORE ");
                let _ = buf_push_u64(&mut scmd, &mut sp, msg_id as u64);
                let _ = buf_push(&mut scmd, &mut sp, b" +FLAGS (\\Deleted)\r\n");
                let mut line = [0u8; 512];
                if cli_tls_send(&mut cli, sock_h, &mut s.wm_out_buf, &scmd[..sp]) {
                    for _ in 0..8 {
                        let Some(ln) = cli_read_line(&mut cli, sock_h, &mut in_len, &mut out_len, &mut plain_len, &mut line) else {
                            break;
                        };
                        if line[..ln].starts_with(b"A3 ") {
                            break;
                        }
                    }
                    if cli_tls_send(&mut cli, sock_h, &mut s.wm_out_buf, b"A4 EXPUNGE\r\n") {
                        for _ in 0..8 {
                            let Some(ln) = cli_read_line(&mut cli, sock_h, &mut in_len, &mut out_len, &mut plain_len, &mut line) else {
                                break;
                            };
                            if line[..ln].starts_with(b"A4 ") {
                                break;
                            }
                        }
                    }
                }
            }
            let _ = cli_tls_send(&mut cli, sock_h, &mut s.wm_out_buf, b"A5 LOGOUT\r\n");
            cli_tls_close(&mut cli, sock_h, &mut s.wm_out_buf);
            let _ = sys5(SYS_TCP_CLOSE, sock_h, 0, 0, 0, 0);
            puts(b"[afri-httpd] webmail delete ok\n");
            send_webmail_redirect(conn, conn_h, b"/webmail/inbox", None, keep)
        }
        WebmailAction::Logout => {
            let Some(idx) = wm_find_session(cookie_hdr) else {
                return send_webmail_status_page(conn, conn_h, 401, b"Unauthorized", b"Please sign in first.", keep);
            };
            if !wm_verify_csrf(idx, body) {
                return send_webmail_status_page(conn, conn_h, 403, b"Forbidden", b"Invalid CSRF token.", keep);
            }
            s.wm_sessions[idx].wipe();
            puts(b"[afri-httpd] webmail logout ok\n");
            send_webmail_redirect(
                conn,
                conn_h,
                b"/webmail",
                Some(b"afri_wm=deleted; HttpOnly; Secure; SameSite=Strict; Path=/webmail; Max-Age=0"),
                keep,
            )
        }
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
    // SAFETY: initialize Option and session fields inside zeroed VMO at MAP_LO cleanly.
    unsafe {
        let p = MAP_LO as *mut State;
        core::ptr::addr_of_mut!((*p).tls_cfg).write(None);
        core::ptr::addr_of_mut!((*p).mail_cli_cfg).write(None);
        for slot in &mut (*p).wm_sessions {
            *slot = WebmailSession::EMPTY;
        }
    }

    // Capability isolation proof: outbound WAN/LAN dial, unauthorized loopback ports (:25/:80),
    // DNS A/MX lookup, unauthorized listen port, and absent Mail/MailKeys/ClusterKeys handles must fail.
    let gw = u32::from_be_bytes([10, 0, 2, 2]) as u64;
    let wan = u32::from_be_bytes([1, 1, 1, 1]) as u64;
    let lb = u32::from_be_bytes([127, 0, 0, 1]) as u64;
    let dial_r = sys5(SYS_TCP_DIAL, H_NET, gw, 80, 100, 0);
    let dial_wan = sys5(SYS_TCP_DIAL, H_NET, wan, 443, 100, 0);
    let dial_lb25 = sys5(SYS_TCP_DIAL, H_NET, lb, 25, 100, 0);
    let dial_lb80 = sys5(SYS_TCP_DIAL, H_NET, lb, 80, 100, 0);
    let dns_name = b"example.com";
    let dns_r = sys5(SYS_DNS_A, H_NET, dns_name.as_ptr() as u64, dns_name.len() as u64, 100, 0);
    let mut mx_out = [0u8; 64];
    let dns_mx_r = sys6(
        SYS_DNS_MX,
        H_NET,
        dns_name.as_ptr() as u64,
        dns_name.len() as u64,
        mx_out.as_mut_ptr() as u64,
        mx_out.len() as u64,
        100,
    );
    let bad_port_r = sys5(SYS_TCP_LISTEN, H_NET, 8080, 4, 0, 0);
    let mut unused_sz = 0u64;
    // Slots 0..=7 are pre-granted handles and slot 8 holds our state VMO created in `httpd_start`;
    // slot 15 (`N_CAPS - 1`) is genuinely unallocated (`E_BADHANDLE`), and `H_NET` is non-VFS (`E_PERM`).
    let no_mail_vfs = sys5(
        SYS_VFS_STAT,
        15,
        b"users.auth".as_ptr() as u64,
        10,
        (&mut unused_sz as *mut u64) as u64,
        0,
    );
    let non_vfs_stat = sys5(
        SYS_VFS_STAT,
        H_NET,
        b"users.auth".as_ptr() as u64,
        10,
        (&mut unused_sz as *mut u64) as u64,
        0,
    );
    if dial_r == E_PERM
        && dial_wan == E_PERM
        && dial_lb25 == E_PERM
        && dial_lb80 == E_PERM
        && dns_r == E_PERM
        && dns_mx_r == E_PERM
        && bad_port_r == E_PERM
        && no_mail_vfs == E_BADHANDLE
        && non_vfs_stat == E_PERM
    {
        puts(b"[afri-httpd] outbound dial refused E_PERM\n");
        puts(b"[afri-httpd] loopback confinement E_PERM (25/80/lan/wan/dns_a/dns_mx/no_mail_vfs)\n");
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
    st().mail_cli_cfg = None;
    st().drive_key.zeroize();
    st().has_drive_key = false;
    st().wm_hmac_key.zeroize();
    st().wm_seal_key.zeroize();
    st().wm_keys_ready = false;
    for slot in &mut st().wm_sessions {
        slot.wipe();
    }
    wipe_tls_scratch(st());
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
