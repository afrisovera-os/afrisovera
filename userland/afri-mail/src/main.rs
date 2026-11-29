//! Ring-3 Sovereign Mail Server (`userland/afri-mail`, AfriHost SC-8c, AFR-0001 7.9).
//! Listens on `:25` (SMTP + mandatory STARTTLS before AUTH), `:465` (SMTPS implicit TLS 1.3),
//! and `:993` (IMAPS implicit TLS 1.3); signs/verifies RFC 8463 `ed25519-sha256` DKIM; stores
//! messages in confined `/srv/mail` Maildir via `SYS_VFS_MKDIR` (92), `SYS_VFS_WRITE_AT` (89),
//! `SYS_VFS_RENAME` (93), and `SYS_VFS_DELETE` (90); relays remote recipients via `SYS_DNS_MX`
//! (94), `SYS_DNS_A` (76), and `SYS_TCP_DIAL` (72) with opportunistic TLS 1.3.

#![no_std]
#![no_main]

extern crate alloc;

mod auth;
mod dkim;
mod heap;
mod tls_srv;

use afri_mail_proto::{
    b64_encode, decode_auth_plain, dot_stuff_smtp_data, format_imap_fetch_prefix,
    format_imap_flags, format_imap_tagged, format_mail_dns_zone, format_smtp_client_cmd,
    is_valid_mailbox_name, next_crlf_line, parse_imap_command, parse_rfc5322_headers,
    parse_smtp_reply_line, prepare_dkim_verify, seq_matches, validate_email_addr, DataFeed,
    FetchItems, ImapCmd, ImapParse, LineRead, SmtpSession, SmtpStep, StoreOp, FLAG_DELETED,
    FLAG_SEEN, IMAP_MAX_LINE, MAX_DKIM_INPUT_BYTES, SMTP_MAX_ADDR_LEN, SMTP_MAX_MSG_BYTES,
};
use alloc::string::String;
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
    jmp mail_start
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
const SYS_VFS_MKDIR: u64 = 92;
const SYS_VFS_RENAME: u64 = 93;
const SYS_DNS_MX: u64 = 94;

const E_PERM: i64 = -1;
const E_WOULDBLOCK: i64 = -7;
const E_CANCELED: i64 = -10;
const E_NOSPC: i64 = -37;
const E_ROFS: i64 = -39;

const H_NET: u64 = 0;
const H_MAIL: u64 = 1;
const H_MAIL_KEYS: u64 = 2;

const ACCEPT_POLL_MS: i64 = 25;
const IDLE_TIMEOUT_MS: i64 = 15_000;
const CMD_DEADLINE_NS: u64 = 8_000_000_000;
const DATA_DEADLINE_NS: u64 = 25_000_000_000;
const TCP_SEND_CHUNK: usize = 512;
const VFS_IO_CHUNK: usize = 4096;

const USER_BASE: u64 = 0x100_0000_0000;
const DATA_VA: u64 = USER_BASE + 0x10_0000;
const MAP_LO: u64 = USER_BASE + 0x4000_0000;
const MEM_BYTES: u64 = 2496 * 1024;
const STATE_MAX: usize = 2240 * 1024;
const HEAP_BYTES: u64 = 768 * 1024;
const HEAP_SLOT_VA: u64 = DATA_VA + 4032;

const MAIL_CONN_HEAP_NEED: usize = 64 * 1024 + tls_srv::IN_MAX + tls_srv::OUT_MAX + 32 * 1024;
const MAX_IMAP_MSGS: usize = 64;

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
    // SAFETY: single-threaded daemon; HEAP_SLOT_VA sits in kernel-mapped writable DATA_VA.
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

fn heap_room_for_mail() -> bool {
    heap().map_or(false, |h| h.largest_free() >= MAIL_CONN_HEAP_NEED)
}

struct MailAlloc;

// SAFETY: allocations live strictly inside our VMO-backed zeroing Heap arena.
unsafe impl core::alloc::GlobalAlloc for MailAlloc {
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
static ALLOC: MailAlloc = MailAlloc;

// ---------------------------------------------------------------------------
// State buffers in mapped VMO at MAP_LO (zero .data / .bss)
// ---------------------------------------------------------------------------

struct State {
    msg_buf: [u8; SMTP_MAX_MSG_BYTES],
    tx_buf: [u8; SMTP_MAX_MSG_BYTES + 8192],
    in_buf: [u8; tls_srv::IN_MAX],
    out_buf: [u8; tls_srv::OUT_MAX],
    plain_buf: [u8; 16384 + 256],
    sign_scratch: [u8; MAX_DKIM_INPUT_BYTES + 256],
    dkim_hdr_line: [u8; 1024],
    hdr_buf: [u8; 1024],
    list_buf: [u8; 4096],
    chunk_buf: [u8; 4096],
    users_buf: [u8; 4096],
    users_len: usize,
    domains_buf: [u8; 2048],
    domains_len: usize,
    auth_user: [u8; 256],
    auth_pass: [u8; 256],
    dummy_salt: [u8; 16],
    dkim_seed: Zeroizing<[u8; 32]>,
    dkim_pk: [u8; 32],
    has_dkim: bool,
    msg_seq: u32,
    relay_enabled: bool,
    tls_srv_cfg: Option<Arc<rustls::ServerConfig>>,
    tls_cli_cfg: Option<Arc<rustls::ClientConfig>>,
}

const _: () = assert!(core::mem::size_of::<State>() <= STATE_MAX);

fn st() -> &'static mut State {
    // SAFETY: `mail_start` maps MEM_BYTES at MAP_LO and initializes fields before use.
    unsafe { &mut *(MAP_LO as *mut State) }
}

fn wipe_conn_scratch(s: &mut State) {
    s.msg_buf.zeroize();
    s.tx_buf.zeroize();
    s.in_buf.zeroize();
    s.out_buf.zeroize();
    s.plain_buf.zeroize();
    s.sign_scratch.zeroize();
    s.dkim_hdr_line.zeroize();
    s.hdr_buf.zeroize();
    s.list_buf.zeroize();
    s.chunk_buf.zeroize();
    s.auth_user.zeroize();
    s.auth_pass.zeroize();
}

// ---------------------------------------------------------------------------
// Syscall wrappers (TCP + VFS)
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

fn vfs_write_all(scope_h: u64, rel: &[u8], data: &[u8]) -> i64 {
    let mut off = 0usize;
    if data.is_empty() {
        return sys6(
            SYS_VFS_WRITE_AT,
            scope_h,
            rel.as_ptr() as u64,
            rel.len() as u64,
            0,
            rel.as_ptr() as u64,
            0,
        );
    }
    while off < data.len() {
        let chunk = (data.len() - off).min(VFS_IO_CHUNK);
        let r = sys6(
            SYS_VFS_WRITE_AT,
            scope_h,
            rel.as_ptr() as u64,
            rel.len() as u64,
            off as u64,
            data[off..].as_ptr() as u64,
            chunk as u64,
        );
        if r <= 0 {
            return if r < 0 { r } else { -1 };
        }
        off += r as usize;
    }
    0
}

// ---------------------------------------------------------------------------
// Generic unbuffered TLS 1.3 connection driver (Server & Client)
// ---------------------------------------------------------------------------

enum TlsConn {
    Server(UnbufferedServerConnection),
    Client(UnbufferedClientConnection),
}

macro_rules! with_tls_state {
    ($conn:expr, $buf:expr, |$discard:ident, $state:ident| $body:block) => {
        match $conn {
            TlsConn::Server(c) => {
                let UnbufferedStatus { discard: $discard, state: $state } = c.process_tls_records($buf);
                $body
            }
            TlsConn::Client(c) => {
                let UnbufferedStatus { discard: $discard, state: $state } = c.process_tls_records($buf);
                $body
            }
        }
    };
}

fn tls_send_bytes(
    conn: &mut TlsConn,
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
            let done_chunk = with_tls_state!(conn, &mut [], |_d, state| {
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
                        true
                    }
                    Ok(ConnectionState::EncodeTlsData(mut enc)) => {
                        let Ok(n) = enc.encode(&mut out_buf[out_len..]) else {
                            return false;
                        };
                        out_len += n;
                        false
                    }
                    Ok(ConnectionState::TransmitTlsData(tx)) => {
                        if !send_all(conn_h, &out_buf[..out_len]) {
                            return false;
                        }
                        out_len = 0;
                        tx.done();
                        false
                    }
                    _ => return false,
                }
            });
            if done_chunk {
                break;
            }
        }
        if !sent_chunk {
            return false;
        }
        off = end;
    }
    true
}

fn tls_send_close_notify(conn: &mut TlsConn, conn_h: u64, out_buf: &mut [u8]) {
    with_tls_state!(conn, &mut [], |_d, state| {
        if let Ok(ConnectionState::WriteTraffic(mut wt)) = state {
            if let Ok(n) = wt.queue_close_notify(out_buf) {
                let _ = send_all(conn_h, &out_buf[..n]);
            }
        }
    });
}

fn tls_pump_step(
    conn: &mut TlsConn,
    conn_h: u64,
    in_buf: &mut [u8],
    in_len: &mut usize,
    out_buf: &mut [u8],
    out_len: &mut usize,
    plain_buf: &mut [u8],
    plain_len: &mut usize,
    rem_ms: i64,
    handshake_only: bool,
) -> Result<bool, bool> {
    let mut need_more = false;
    let mut closed = false;
    let mut hs_done = false;
    let mut err_abort = false;
    let mut discard;

    with_tls_state!(conn, &mut in_buf[..*in_len], |d0, state| {
        discard = d0;
        match state {
            Ok(ConnectionState::EncodeTlsData(mut enc)) => {
                if let Ok(n) = enc.encode(&mut out_buf[*out_len..]) {
                    *out_len += n;
                } else {
                    err_abort = true;
                }
            }
            Ok(ConnectionState::TransmitTlsData(tx)) => {
                if *out_len > 0 && !send_all(conn_h, &out_buf[..*out_len]) {
                    err_abort = true;
                } else {
                    *out_len = 0;
                    tx.done();
                }
            }
            Ok(ConnectionState::BlockedHandshake) => need_more = true,
            Ok(ConnectionState::WriteTraffic(_)) => {
                if handshake_only {
                    hs_done = true;
                } else {
                    need_more = true;
                }
            }
            Ok(ConnectionState::ReadTraffic(mut rt)) => {
                while let Some(rec) = rt.next_record() {
                    let Ok(AppDataRecord { discard: d, payload }) = rec else {
                        err_abort = true;
                        break;
                    };
                    discard += d;
                    let space = plain_buf.len() - *plain_len;
                    if payload.len() > space {
                        err_abort = true;
                        break;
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
                err_abort = true;
            }
        }
    });
    if err_abort {
        return Err(true);
    }
    if discard != 0 {
        in_buf.copy_within(discard..*in_len, 0);
        *in_len -= discard;
    }
    if hs_done {
        return Ok(false);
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
        if r == E_WOULDBLOCK {
            return Ok(true);
        }
        if r <= 0 {
            return Ok(false);
        }
        *in_len += r as usize;
    }
    Ok(true)
}

fn tls_complete_handshake(
    conn: &mut TlsConn,
    conn_h: u64,
    in_buf: &mut [u8],
    in_len: &mut usize,
    out_buf: &mut [u8],
    out_len: &mut usize,
    plain_buf: &mut [u8],
    plain_len: &mut usize,
) -> Result<(), bool> {
    let deadline = clock_ns().saturating_add(CMD_DEADLINE_NS);
    loop {
        let now = clock_ns();
        if now >= deadline {
            return Err(true);
        }
        let rem_ms = ((deadline - now) / 1_000_000).clamp(1, 5000) as i64;
        match tls_pump_step(
            conn,
            conn_h,
            in_buf,
            in_len,
            out_buf,
            out_len,
            plain_buf,
            plain_len,
            rem_ms,
            true,
        ) {
            Ok(true) => {}
            Ok(false) => {
                let is_traffic = with_tls_state!(conn, &mut [], |_d, state| {
                    matches!(
                        state,
                        Ok(ConnectionState::WriteTraffic(_)) | Ok(ConnectionState::ReadTraffic(_))
                    )
                });
                if is_traffic {
                    return Ok(());
                }
                return Err(true);
            }
            Err(keep_going) => return Err(keep_going),
        }
    }
}

// ---------------------------------------------------------------------------
// Config loading, domains, and Maildir storage helpers
// ---------------------------------------------------------------------------

fn primary_domain_and_selector(s: &State) -> (&[u8], &[u8]) {
    let raw = &s.domains_buf[..s.domains_len];
    for line in raw.split(|&b| b == b'\n') {
        let line = line.strip_suffix(b"\r").unwrap_or(line);
        let mut t = line;
        while let Some(&b) = t.first() {
            if b == b' ' || b == b'\t' {
                t = &t[1..];
            } else {
                break;
            }
        }
        while let Some(&b) = t.last() {
            if b == b' ' || b == b'\t' {
                t = &t[..t.len() - 1];
            } else {
                break;
            }
        }
        if t.is_empty() || t.starts_with(b"#") {
            continue;
        }
        if let Some(sp) = t.iter().position(|&b| b == b' ') {
            return (&t[..sp], b"s1");
        }
        return (t, b"s1");
    }
    (b"local.test", b"s1")
}

fn is_local_domain(domains: &[u8], dom: &[u8]) -> bool {
    for raw in domains.split(|&b| b == b'\n') {
        let mut line = raw.strip_suffix(b"\r").unwrap_or(raw);
        while let Some(&b) = line.first() {
            if b == b' ' || b == b'\t' {
                line = &line[1..];
            } else {
                break;
            }
        }
        while let Some(&b) = line.last() {
            if b == b' ' || b == b'\t' {
                line = &line[..line.len() - 1];
            } else {
                break;
            }
        }
        if line.is_empty() || line.starts_with(b"#") {
            continue;
        }
        let d = line.split(|&b| b == b' ').next().unwrap_or(b"");
        if d.eq_ignore_ascii_case(dom) {
            return true;
        }
    }
    false
}

fn split_email<'a>(addr: &'a [u8]) -> Option<(&'a [u8], &'a [u8])> {
    if !validate_email_addr(addr) {
        return None;
    }
    let at = addr.iter().position(|&b| b == b'@')?;
    Some((&addr[..at], &addr[at + 1..]))
}

fn push_slice(dst: &mut [u8], pos: &mut usize, src: &[u8]) -> Option<()> {
    let end = pos.checked_add(src.len())?;
    if end > dst.len() {
        return None;
    }
    dst[*pos..end].copy_from_slice(src);
    *pos = end;
    Some(())
}

fn format_hex_u32(v: u32, out: &mut [u8; 8]) {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    for i in 0..8 {
        let shift = (7 - i) * 4;
        out[i] = HEX[((v >> shift) & 0xF) as usize];
    }
}

fn format_maildir_path(
    dom: &[u8],
    user: &[u8],
    sub: &[u8],
    file: &[u8],
    out: &mut [u8; 128],
) -> Option<usize> {
    let mut pos = 0usize;
    for &b in dom {
        push_slice(out, &mut pos, &[b.to_ascii_lowercase()])?;
    }
    push_slice(out, &mut pos, b"/")?;
    for &b in user {
        push_slice(out, &mut pos, &[b.to_ascii_lowercase()])?;
    }
    push_slice(out, &mut pos, b"/")?;
    push_slice(out, &mut pos, sub)?;
    if !file.is_empty() {
        push_slice(out, &mut pos, b"/")?;
        push_slice(out, &mut pos, file)?;
    }
    Some(pos)
}

fn deliver_local_mail(s: &mut State, rcpt: &[u8], msg_len: usize, dkim_len: usize) -> i64 {
    let Some((user, dom)) = split_email(rcpt) else {
        return -5;
    };
    let mut dir_path = [0u8; 128];
    for sub in [b"tmp".as_slice(), b"new", b"cur"] {
        let Some(n) = format_maildir_path(dom, user, sub, b"", &mut dir_path) else {
            return -5;
        };
        let r = sys5(SYS_VFS_MKDIR, H_MAIL, dir_path.as_ptr() as u64, n as u64, 0, 0);
        if r < 0 {
            return r;
        }
    }

    s.msg_seq = s.msg_seq.wrapping_add(1);
    let mut id_hex = [0u8; 8];
    format_hex_u32(s.msg_seq ^ ((clock_ns() & 0xFFFF_FFFF) as u32), &mut id_hex);
    let mut fname = [0u8; 10];
    fname[0] = b'm';
    fname[1..9].copy_from_slice(&id_hex);
    let id = &fname[..9];

    let mut tmp_path = [0u8; 128];
    let Some(tlen) = format_maildir_path(dom, user, b"tmp", id, &mut tmp_path) else {
        return -5;
    };
    let mut new_path = [0u8; 128];
    let Some(nlen) = format_maildir_path(dom, user, b"new", id, &mut new_path) else {
        return -5;
    };

    // Assemble DKIM-Signature + RFC 5322 message into `tx_buf` cleanly when DKIM-signed.
    let total_len = dkim_len + msg_len;
    if total_len > s.tx_buf.len() {
        return E_NOSPC;
    }
    if dkim_len > 0 {
        s.tx_buf[..dkim_len].copy_from_slice(&s.dkim_hdr_line[..dkim_len]);
    }
    s.tx_buf[dkim_len..total_len].copy_from_slice(&s.msg_buf[..msg_len]);

    let wr = vfs_write_all(H_MAIL, &tmp_path[..tlen], &s.tx_buf[..total_len]);
    s.tx_buf[..total_len].zeroize();
    if wr < 0 {
        let _ = sys5(SYS_VFS_DELETE, H_MAIL, tmp_path.as_ptr() as u64, tlen as u64, 0, 0);
        return wr;
    }

    let rn = sys5(
        SYS_VFS_RENAME,
        H_MAIL,
        tmp_path.as_ptr() as u64,
        tlen as u64,
        new_path.as_ptr() as u64,
        nlen as u64,
    );
    if rn < 0 {
        let _ = sys5(SYS_VFS_DELETE, H_MAIL, tmp_path.as_ptr() as u64, tlen as u64, 0, 0);
        return rn;
    }
    0
}

fn load_mail_config(s: &mut State) {
    let mut cert_buf = [0u8; 8192];
    let mut key_buf = Zeroizing::new([0u8; 512]);
    if let Some(cn) = vfs_read_whole(H_MAIL_KEYS, b"cert.der", &mut cert_buf) {
        if let Some(kn) = vfs_read_whole(H_MAIL_KEYS, b"key.der", &mut *key_buf) {
            if let Ok(cfg) = tls_srv::build_server_config(&cert_buf[..cn], &key_buf[..kn]) {
                s.tls_srv_cfg = Some(cfg);
            }
        }
    }
    cert_buf.zeroize();

    if s.relay_enabled {
        if let Ok(cli) = tls_srv::build_client_config() {
            s.tls_cli_cfg = Some(cli);
        }
    }

    if vfs_read_whole(H_MAIL_KEYS, b"dkim.ed25519", &mut *s.dkim_seed) == Some(32) {
        s.dkim_pk = dkim::dkim_pubkey_from_seed(&s.dkim_seed);
        s.has_dkim = true;
    }
    if let Some(dn) = vfs_read_whole(H_MAIL_KEYS, b"domains.conf", &mut s.domains_buf) {
        s.domains_len = dn;
    }
    if let Some(un) = vfs_read_whole(H_MAIL_KEYS, b"users.auth", &mut s.users_buf) {
        s.users_len = un;
    }
}

// ---------------------------------------------------------------------------
// Outbound MX relay client (SYS_DNS_MX 94 + SYS_DNS_A 76 + SYS_TCP_DIAL 72)
// ---------------------------------------------------------------------------

enum RelayTransport<'a> {
    Plain(u64),
    Tls { conn_h: u64, tls: &'a mut TlsConn, out_buf: &'a mut [u8], in_buf: &'a mut [u8], in_len: &'a mut usize },
}

fn relay_send(tr: &mut RelayTransport<'_>, data: &[u8]) -> bool {
    match tr {
        RelayTransport::Plain(h) => send_all(*h, data),
        RelayTransport::Tls { conn_h, tls, out_buf, .. } => tls_send_bytes(tls, *conn_h, out_buf, data),
    }
}

fn relay_read_smtp_reply(
    tr: &mut RelayTransport<'_>,
    plain_buf: &mut [u8],
    plain_len: &mut usize,
) -> Option<(u16, bool)> {
    let mut saw_starttls = false;
    let deadline = clock_ns().saturating_add(CMD_DEADLINE_NS);
    loop {
        match next_crlf_line(&plain_buf[..*plain_len], 512) {
            LineRead::Complete { line, next_off } => {
                let Ok((code, more, text)) = parse_smtp_reply_line(line) else {
                    return None;
                };
                if text.len() >= 8 && text[..8].eq_ignore_ascii_case(b"STARTTLS") {
                    saw_starttls = true;
                }
                plain_buf.copy_within(next_off..*plain_len, 0);
                *plain_len -= next_off;
                if !more {
                    return Some((code, saw_starttls));
                }
                continue;
            }
            LineRead::BadLineEnding | LineRead::TooLong => return None,
            LineRead::Incomplete => {}
        }
        let now = clock_ns();
        if now >= deadline {
            return None;
        }
        let rem_ms = ((deadline - now) / 1_000_000).clamp(1, 5000) as i64;
        match tr {
            RelayTransport::Plain(h) => {
                if *plain_len >= plain_buf.len() {
                    return None;
                }
                let r = sys5(
                    SYS_TCP_RECV,
                    *h,
                    plain_buf[*plain_len..].as_mut_ptr() as u64,
                    (plain_buf.len() - *plain_len) as u64,
                    rem_ms as u64,
                    0,
                );
                if r == E_WOULDBLOCK {
                    continue;
                }
                if r <= 0 {
                    return None;
                }
                *plain_len += r as usize;
            }
            RelayTransport::Tls { conn_h, tls, out_buf, in_buf, in_len } => {
                let mut out_l = 0usize;
                match tls_pump_step(
                    tls,
                    *conn_h,
                    in_buf,
                    in_len,
                    out_buf,
                    &mut out_l,
                    plain_buf,
                    plain_len,
                    rem_ms,
                    false,
                ) {
                    Ok(true) => {}
                    Ok(false) | Err(_) => return None,
                }
            }
        }
    }
}

fn relay_remote_mail(
    s: &mut State,
    mail_from: &[u8],
    rcpt: &[u8],
    msg_len: usize,
    dkim_len: usize,
) -> (u16, &'static [u8]) {
    let Some((_, dom)) = split_email(rcpt) else {
        return (550, b"5.1.1 Invalid recipient address");
    };
    let mut mx_host = [0u8; 254];
    let mx_r = sys6(
        SYS_DNS_MX,
        H_NET,
        dom.as_ptr() as u64,
        dom.len() as u64,
        mx_host.as_mut_ptr() as u64,
        mx_host.len() as u64,
        3000,
    );
    if mx_r == E_PERM {
        return (451, b"4.4.1 Relay disabled in Offline mode");
    }
    if mx_r <= 0 {
        return (451, b"4.4.0 MX lookup failed");
    }
    let mx_len = mx_r as usize;
    let ip_r = sys5(SYS_DNS_A, H_NET, mx_host.as_ptr() as u64, mx_len as u64, 3000, 0);
    if ip_r <= 0 {
        return (451, b"4.4.0 MX A lookup failed");
    }
    let conn_r = sys5(SYS_TCP_DIAL, H_NET, ip_r as u64, 25, 3000, 0);
    if conn_r == E_PERM {
        return (451, b"4.4.1 Relay disabled in Offline mode");
    }
    if conn_r < 0 {
        return (451, b"4.4.1 Unable to connect to remote MX");
    }
    let conn_h = conn_r as u64;

    let mut plain_len = 0usize;
    let mut in_len = 0usize;
    let mut out_len = 0usize;
    s.plain_buf.zeroize();
    s.in_buf.zeroize();
    s.out_buf.zeroize();

    let (helo_dom, _) = primary_domain_and_selector(s);
    let mut helo_copy = [0u8; 253];
    let helo_len = helo_dom.len().min(helo_copy.len());
    helo_copy[..helo_len].copy_from_slice(&helo_dom[..helo_len]);

    let res = {
        let mut tr = RelayTransport::Plain(conn_h);
        let Some((220, _)) = relay_read_smtp_reply(&mut tr, &mut s.plain_buf, &mut plain_len) else {
            let _ = sys5(SYS_TCP_CLOSE, conn_h, 0, 0, 0, 0);
            return (451, b"4.4.2 Remote MX did not greet");
        };
        let Some(n) = format_smtp_client_cmd(b"EHLO ", &helo_copy[..helo_len], false, &mut s.hdr_buf) else {
            let _ = sys5(SYS_TCP_CLOSE, conn_h, 0, 0, 0, 0);
            return (451, b"4.4.0 Bad EHLO domain");
        };
        if !relay_send(&mut tr, &s.hdr_buf[..n]) {
            let _ = sys5(SYS_TCP_CLOSE, conn_h, 0, 0, 0, 0);
            return (451, b"4.4.2 Remote MX write failed");
        }
        let Some((250, has_starttls)) = relay_read_smtp_reply(&mut tr, &mut s.plain_buf, &mut plain_len) else {
            let _ = sys5(SYS_TCP_CLOSE, conn_h, 0, 0, 0, 0);
            return (451, b"4.4.2 Remote MX EHLO rejected");
        };

        let mut tls_opt: Option<TlsConn> = None;
        if has_starttls {
            if let Some(cli_cfg) = s.tls_cli_cfg.as_ref() {
                if relay_send(&mut tr, b"STARTTLS\r\n") {
                    if let Some((220, _)) = relay_read_smtp_reply(&mut tr, &mut s.plain_buf, &mut plain_len) {
                        s.plain_buf.zeroize();
                        plain_len = 0;
                        if tls_srv::now().is_some() {
                            if let Ok(hs_str) = core::str::from_utf8(&mx_host[..mx_len]) {
                                if let Ok(sn) = ServerName::try_from(String::from(hs_str)) {
                                    if let Ok(cli) = UnbufferedClientConnection::new(Arc::clone(cli_cfg), sn) {
                                        let mut tc = TlsConn::Client(cli);
                                        if tls_complete_handshake(
                                            &mut tc,
                                            conn_h,
                                            &mut s.in_buf,
                                            &mut in_len,
                                            &mut s.out_buf,
                                            &mut out_len,
                                            &mut s.plain_buf,
                                            &mut plain_len,
                                        )
                                        .is_ok()
                                        {
                                            tls_opt = Some(tc);
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
                if tls_opt.is_none() {
                    let _ = sys5(SYS_TCP_CLOSE, conn_h, 0, 0, 0, 0);
                    return (451, b"4.7.5 Remote MX STARTTLS failed");
                }
            }
        }

        let did_tls = tls_opt.is_some();
        let mut tr2 = match tls_opt.as_mut() {
            Some(tc) => RelayTransport::Tls {
                conn_h,
                tls: tc,
                out_buf: &mut s.out_buf,
                in_buf: &mut s.in_buf,
                in_len: &mut in_len,
            },
            None => RelayTransport::Plain(conn_h),
        };

        if did_tls {
            let Some(n) = format_smtp_client_cmd(b"EHLO ", &helo_copy[..helo_len], false, &mut s.hdr_buf) else {
                let _ = sys5(SYS_TCP_CLOSE, conn_h, 0, 0, 0, 0);
                return (451, b"4.4.0 Bad EHLO");
            };
            if !relay_send(&mut tr2, &s.hdr_buf[..n])
                || !matches!(relay_read_smtp_reply(&mut tr2, &mut s.plain_buf, &mut plain_len), Some((250, _)))
            {
                let _ = sys5(SYS_TCP_CLOSE, conn_h, 0, 0, 0, 0);
                return (451, b"4.4.2 Remote MX post-TLS EHLO failed");
            }
        }

        let Some(mfn) = format_smtp_client_cmd(b"MAIL FROM:", mail_from, true, &mut s.hdr_buf) else {
            let _ = sys5(SYS_TCP_CLOSE, conn_h, 0, 0, 0, 0);
            return (501, b"5.1.7 Invalid sender");
        };
        if !relay_send(&mut tr2, &s.hdr_buf[..mfn])
            || !matches!(relay_read_smtp_reply(&mut tr2, &mut s.plain_buf, &mut plain_len), Some((250, _)))
        {
            let _ = sys5(SYS_TCP_CLOSE, conn_h, 0, 0, 0, 0);
            return (451, b"4.4.2 Remote MX MAIL FROM rejected");
        }

        let Some(rcn) = format_smtp_client_cmd(b"RCPT TO:", rcpt, true, &mut s.hdr_buf) else {
            let _ = sys5(SYS_TCP_CLOSE, conn_h, 0, 0, 0, 0);
            return (501, b"5.1.3 Invalid recipient");
        };
        if !relay_send(&mut tr2, &s.hdr_buf[..rcn])
            || !matches!(relay_read_smtp_reply(&mut tr2, &mut s.plain_buf, &mut plain_len), Some((250 | 251, _)))
        {
            let _ = sys5(SYS_TCP_CLOSE, conn_h, 0, 0, 0, 0);
            return (550, b"5.1.1 Remote MX rejected recipient");
        }

        if !relay_send(&mut tr2, b"DATA\r\n")
            || !matches!(relay_read_smtp_reply(&mut tr2, &mut s.plain_buf, &mut plain_len), Some((354, _)))
        {
            let _ = sys5(SYS_TCP_CLOSE, conn_h, 0, 0, 0, 0);
            return (451, b"4.4.2 Remote MX DATA rejected");
        }

        // Dot-stuff DKIM header + message into `tx_buf` and transmit.
        let total_raw = dkim_len + msg_len;
        if total_raw > s.msg_buf.len() + dkim_len {
            let _ = sys5(SYS_TCP_CLOSE, conn_h, 0, 0, 0, 0);
            return (552, b"5.3.4 Message too large");
        }
        // Build combined raw buffer in `tx_buf`, or copy message in two steps via `sign_scratch`? Wait:
        // `tx_buf` holds `SMTP_MAX_MSG_BYTES + 8192`; let's stream `dkim_hdr_line` first (starts with `DKIM-Signature:`)
        // then dot-stuff `msg_buf[..msg_len]` into `tx_buf`!
        let ok_hdr = if dkim_len > 0 {
            relay_send(&mut tr2, &s.dkim_hdr_line[..dkim_len])
        } else {
            true
        };
        let Some(st_len) = dot_stuff_smtp_data(&s.msg_buf[..msg_len], &mut s.tx_buf) else {
            let _ = sys5(SYS_TCP_CLOSE, conn_h, 0, 0, 0, 0);
            return (552, b"5.3.4 Dot stuffing overflow");
        };
        let sent_body = ok_hdr && relay_send(&mut tr2, &s.tx_buf[..st_len]);
        s.tx_buf[..st_len].zeroize();
        if !sent_body {
            let _ = sys5(SYS_TCP_CLOSE, conn_h, 0, 0, 0, 0);
            return (451, b"4.4.2 Remote MX DATA write failed");
        }
        let reply = relay_read_smtp_reply(&mut tr2, &mut s.plain_buf, &mut plain_len);
        let _ = relay_send(&mut tr2, b"QUIT\r\n");
        if let RelayTransport::Tls { tls, out_buf, conn_h, .. } = tr2 {
            tls_send_close_notify(tls, conn_h, out_buf);
        }
        match reply {
            Some((250, _)) => (250, b"2.0.0 Ok: queued/relayed".as_slice()),
            Some((c, _)) if c >= 500 => (550, b"5.7.1 Remote MX rejected message".as_slice()),
            _ => (451, b"4.4.2 Remote MX delivery uncertain".as_slice()),
        }
    };
    let _ = sys5(SYS_TCP_CLOSE, conn_h, 0, 0, 0, 0);
    res
}

// ---------------------------------------------------------------------------
// Shared SMTP server loop (cleartext :25 -> STARTTLS upgrade, or implicit TLS :465)
// ---------------------------------------------------------------------------

fn format_smtp_code_line(code: u16, msg: &[u8], out: &mut [u8]) -> usize {
    let mut pos = 0usize;
    let d0 = b'0' + (code / 100) as u8;
    let d1 = b'0' + ((code / 10) % 10) as u8;
    let d2 = b'0' + (code % 10) as u8;
    out[pos] = d0;
    out[pos + 1] = d1;
    out[pos + 2] = d2;
    out[pos + 3] = b' ';
    pos += 4;
    let cp = msg.len().min(out.len().saturating_sub(pos + 2));
    out[pos..pos + cp].copy_from_slice(&msg[..cp]);
    pos += cp;
    out[pos] = b'\r';
    out[pos + 1] = b'\n';
    pos + 2
}

fn trim_ascii_fws(mut b: &[u8]) -> &[u8] {
    while let Some(&c) = b.first() {
        if matches!(c, b' ' | b'\t' | b'\r' | b'\n') {
            b = &b[1..];
        } else {
            break;
        }
    }
    while let Some(&c) = b.last() {
        if matches!(c, b' ' | b'\t' | b'\r' | b'\n') {
            b = &b[..b.len() - 1];
        } else {
            break;
        }
    }
    b
}

fn extract_single_from_addr(raw: &[u8]) -> Option<&[u8]> {
    let t = trim_ascii_fws(raw);
    if t.is_empty() || t.contains(&b',') {
        return None;
    }
    let addr = if let Some(lt) = t.iter().position(|&b| b == b'<') {
        let gt = t[lt + 1..].iter().position(|&b| b == b'>').map(|i| lt + 1 + i)?;
        let tail = trim_ascii_fws(&t[gt + 1..]);
        if !tail.is_empty() || t[lt + 1..gt].contains(&b'<') {
            return None;
        }
        &t[lt + 1..gt]
    } else {
        if t.contains(&b'>') {
            return None;
        }
        t
    };
    if validate_email_addr(addr) {
        Some(addr)
    } else {
        None
    }
}

fn validate_rcpt_policy(s: &State, authenticated: bool, rcpt: &[u8]) -> Result<(), &'static [u8]> {
    let Some((_, rdom)) = split_email(rcpt) else {
        return Err(b"550 5.1.1 Unknown local mailbox\r\n");
    };
    if is_local_domain(&s.domains_buf[..s.domains_len], rdom) {
        if !auth::user_exists(&s.users_buf[..s.users_len], rcpt) {
            return Err(b"550 5.1.1 Unknown local mailbox\r\n");
        }
    } else if !authenticated {
        return Err(b"530 5.7.0 Authentication required for relay\r\n");
    }
    Ok(())
}

fn deliver_smtp_transaction(
    s: &mut State,
    sess: &SmtpSession,
    auth_user: &[u8],
    msg_len: usize,
) -> (u16, &'static [u8]) {
    if sess.rcpt_count == 0 {
        return (550, b"5.1.1 No valid recipients");
    }
    // Pre-delivery validation pass across all recipients before any disk write or remote dial.
    for i in 0..sess.rcpt_count {
        let Some(rcpt) = sess.rcpt_bytes(i) else { continue };
        let Some((_, rdom)) = split_email(rcpt) else {
            return (550, b"5.1.1 Invalid recipient");
        };
        if is_local_domain(&s.domains_buf[..s.domains_len], rdom) {
            if !auth::user_exists(&s.users_buf[..s.users_len], rcpt) {
                return (550, b"5.1.1 Unknown local mailbox");
            }
        } else if !sess.authenticated {
            return (530, b"5.7.0 Authentication required for relay");
        }
    }

    let (dom, sel) = primary_domain_and_selector(s);
    let mut dom_c = [0u8; 253];
    let mut sel_c = [0u8; 63];
    let dl = dom.len().min(dom_c.len());
    let sl = sel.len().min(sel_c.len());
    dom_c[..dl].copy_from_slice(&dom[..dl]);
    sel_c[..sl].copy_from_slice(&sel[..sl]);

    // Enforce authenticated sender/From alignment and sign with `dkim_seed` ONLY when authenticated.
    let mut dkim_len = 0usize;
    s.dkim_hdr_line.zeroize();
    if sess.authenticated {
        if auth_user.is_empty() || !sess.mail_from_bytes().eq_ignore_ascii_case(auth_user) {
            return (550, b"5.7.1 Sender mismatch");
        }
        let Ok(parsed) = parse_rfc5322_headers(&s.msg_buf[..msg_len]) else {
            return (550, b"5.7.1 Sender mismatch");
        };
        let mut from_count = 0usize;
        let mut from_val: Option<&[u8]> = None;
        for h in parsed.header_slice() {
            if h.name.eq_ignore_ascii_case(b"From") {
                from_count += 1;
                from_val = Some(h.value);
            }
        }
        if from_count != 1 {
            return (550, b"5.7.1 Sender mismatch");
        }
        let Some(from_addr) = from_val.and_then(extract_single_from_addr) else {
            return (550, b"5.7.1 Sender mismatch");
        };
        let Some((_, fdom)) = split_email(from_addr) else {
            return (550, b"5.7.1 Sender mismatch");
        };
        if !from_addr.eq_ignore_ascii_case(auth_user) || !fdom.eq_ignore_ascii_case(&dom_c[..dl]) {
            return (550, b"5.7.1 Sender mismatch");
        }
        if s.has_dkim {
            if let Some(n) = dkim::sign_message_dkim(
                &s.dkim_seed,
                &dom_c[..dl],
                &sel_c[..sl],
                &s.msg_buf[..msg_len],
                &mut s.sign_scratch,
                &mut s.dkim_hdr_line,
            ) {
                dkim_len = n;
            }
            s.sign_scratch.zeroize();
        }
    } else if let Ok(parsed) = parse_rfc5322_headers(&s.msg_buf[..msg_len]) {
        if parsed.dkim_sig.is_some() {
            let _ = prepare_dkim_verify(&s.msg_buf[..msg_len], &mut s.sign_scratch);
            s.sign_scratch.zeroize();
        }
    }

    let mut mf_copy = [0u8; SMTP_MAX_ADDR_LEN];
    let mf_len = sess.mail_from_len;
    mf_copy[..mf_len].copy_from_slice(sess.mail_from_bytes());

    let mut last_ok = (250u16, b"2.0.0 Ok: queued".as_slice());
    for i in 0..sess.rcpt_count {
        let Some(rcpt) = sess.rcpt_bytes(i) else { continue };
        let mut rcpt_c = [0u8; SMTP_MAX_ADDR_LEN];
        let rlen = rcpt.len();
        rcpt_c[..rlen].copy_from_slice(rcpt);
        let Some((_, rdom)) = split_email(&rcpt_c[..rlen]) else {
            return (550, b"5.1.1 Invalid recipient");
        };
        if is_local_domain(&s.domains_buf[..s.domains_len], rdom) {
            let r = deliver_local_mail(s, &rcpt_c[..rlen], msg_len, dkim_len);
            if r < 0 {
                return match r {
                    E_NOSPC => (452, b"4.3.1 Insufficient system storage"),
                    E_ROFS | E_PERM => (451, b"4.3.0 Storage read-only"),
                    _ => (451, b"4.3.0 Local delivery failure"),
                };
            }
        } else {
            if !sess.authenticated {
                return (530, b"5.7.0 Authentication required for relay");
            }
            let (code, msg) = relay_remote_mail(s, &mf_copy[..mf_len], &rcpt_c[..rlen], msg_len, dkim_len);
            if code != 250 {
                return (code, msg);
            }
            last_ok = (code, msg);
        }
    }
    s.dkim_hdr_line.zeroize();
    last_ok
}

fn smtp_send_reply(
    conn_h: u64,
    tls: Option<&mut TlsConn>,
    out_buf: &mut [u8],
    data: &[u8],
) -> bool {
    match tls {
        Some(t) => tls_send_bytes(t, conn_h, out_buf, data),
        None => send_all(conn_h, data),
    }
}

fn smtp_recv_more(
    conn_h: u64,
    mut tls: Option<&mut TlsConn>,
    in_buf: &mut [u8],
    in_len: &mut usize,
    out_buf: &mut [u8],
    plain_buf: &mut [u8],
    plain_len: &mut usize,
    rem_ms: i64,
) -> Result<bool, bool> {
    match tls.as_deref_mut() {
        Some(t) => {
            let mut out_l = 0usize;
            tls_pump_step(t, conn_h, in_buf, in_len, out_buf, &mut out_l, plain_buf, plain_len, rem_ms, false)
        }
        None => {
            if *plain_len >= plain_buf.len() {
                return Err(true);
            }
            let r = sys5(
                SYS_TCP_RECV,
                conn_h,
                plain_buf[*plain_len..].as_mut_ptr() as u64,
                (plain_buf.len() - *plain_len) as u64,
                rem_ms.max(1) as u64,
                0,
            );
            if r == E_CANCELED {
                return Err(false);
            }
            if r == E_WOULDBLOCK {
                return Ok(true);
            }
            if r <= 0 {
                return Ok(false);
            }
            *plain_len += r as usize;
            Ok(true)
        }
    }
}

#[inline(never)]
fn handle_smtp_plain_conn(conn_h: u64) -> bool {
    let keep_going = handle_smtp_session_inner(conn_h, false);
    wipe_conn_scratch(st());
    keep_going
}

#[inline(never)]
fn handle_smtps_conn(conn_h: u64) -> bool {
    let keep_going = handle_smtp_session_inner(conn_h, true);
    wipe_conn_scratch(st());
    keep_going
}

#[inline(never)]
fn handle_smtp_session_inner(conn_h: u64, implicit_tls: bool) -> bool {
    if !heap_room_for_mail() {
        if !implicit_tls {
            let _ = send_all(conn_h, b"421 4.3.2 Insufficient heap memory\r\n");
        }
        puts(b"[afri-mail] smtp 421 low heap\n");
        return true;
    }
    let s = st();
    let mut in_len = 0usize;
    let mut out_len = 0usize;
    let mut plain_len = 0usize;
    let mut tls: Option<TlsConn> = None;

    if implicit_tls {
        if tls_srv::now().is_none() {
            puts(b"[afri-mail] tls refused: clock unset\n");
            return true;
        }
        let Some(cfg) = s.tls_srv_cfg.as_ref() else {
            return true;
        };
        let Ok(srv) = UnbufferedServerConnection::new(Arc::clone(cfg)) else {
            return true;
        };
        let mut tc = TlsConn::Server(srv);
        match tls_complete_handshake(
            &mut tc,
            conn_h,
            &mut s.in_buf,
            &mut in_len,
            &mut s.out_buf,
            &mut out_len,
            &mut s.plain_buf,
            &mut plain_len,
        ) {
            Ok(()) => tls = Some(tc),
            Err(keep_going) => return keep_going,
        }
    }

    let mut sess = SmtpSession::new(implicit_tls, implicit_tls);
    let mut conn_auth_user = Zeroizing::new([0u8; 128]);
    let mut conn_auth_user_len = 0usize;
    if !smtp_send_reply(
        conn_h,
        tls.as_mut(),
        &mut s.out_buf,
        b"220 afrisovera.local ESMTP AfriMail ready\r\n",
    ) {
        return true;
    }

    let mut msg_len = 0usize;
    let mut cmd_deadline = clock_ns().saturating_add(CMD_DEADLINE_NS);

    loop {
        if sess.in_data {
            if plain_len > 0 {
                match sess.data_unstuffer.feed(&s.plain_buf[..plain_len], &mut s.msg_buf, &mut msg_len) {
                    DataFeed::NeedMore => {
                        s.plain_buf[..plain_len].zeroize();
                        plain_len = 0;
                    }
                    DataFeed::Done { consumed } => {
                        s.plain_buf.copy_within(consumed..plain_len, 0);
                        plain_len -= consumed;
                        let (code, txt) = deliver_smtp_transaction(
                            s,
                            &sess,
                            &conn_auth_user[..conn_auth_user_len],
                            msg_len,
                        );
                        s.msg_buf[..msg_len].zeroize();
                        msg_len = 0;
                        sess.clear_transaction();
                        let n = format_smtp_code_line(code, txt, &mut s.hdr_buf);
                        if !smtp_send_reply(conn_h, tls.as_mut(), &mut s.out_buf, &s.hdr_buf[..n]) {
                            return true;
                        }
                        cmd_deadline = clock_ns().saturating_add(CMD_DEADLINE_NS);
                        continue;
                    }
                    DataFeed::TooBig => {
                        s.msg_buf[..msg_len].zeroize();
                        sess.clear_transaction();
                        let _ = smtp_send_reply(
                            conn_h,
                            tls.as_mut(),
                            &mut s.out_buf,
                            b"552 5.3.4 Message size exceeds fixed maximum\r\n",
                        );
                        if let Some(ref mut t) = tls {
                            tls_send_close_notify(t, conn_h, &mut s.out_buf);
                        }
                        return true;
                    }
                    DataFeed::BadLineEnding => {
                        s.msg_buf[..msg_len].zeroize();
                        sess.clear_transaction();
                        let _ = smtp_send_reply(
                            conn_h,
                            tls.as_mut(),
                            &mut s.out_buf,
                            b"554 5.5.0 Bare LF/CR or NUL forbidden in DATA\r\n",
                        );
                        if let Some(ref mut t) = tls {
                            tls_send_close_notify(t, conn_h, &mut s.out_buf);
                        }
                        return true;
                    }
                }
            }
        } else {
            let prev_rcpt_count = sess.rcpt_count;
            let step = sess.step_command(&s.plain_buf[..plain_len]);
            match step {
                SmtpStep::NeedMore => {}
                SmtpStep::Reply { consumed, reply, close } => {
                    let mut final_reply = reply;
                    if !close && sess.rcpt_count > prev_rcpt_count {
                        let idx = sess.rcpt_count - 1;
                        let rcpt_ok = {
                            let rcpt = &sess.rcpt_to[idx][..sess.rcpt_lens[idx]];
                            validate_rcpt_policy(s, sess.authenticated, rcpt)
                        };
                        if let Err(err_reply) = rcpt_ok {
                            sess.rcpt_to[idx].fill(0);
                            sess.rcpt_lens[idx] = 0;
                            sess.rcpt_count = prev_rcpt_count;
                            final_reply = err_reply;
                        }
                    }
                    let c = consumed.min(plain_len);
                    let old_plain_len = plain_len;
                    s.plain_buf.copy_within(c..old_plain_len, 0);
                    plain_len = old_plain_len - c;
                    s.plain_buf[plain_len..old_plain_len].zeroize();
                    let ok = smtp_send_reply(conn_h, tls.as_mut(), &mut s.out_buf, final_reply);
                    if !ok || close {
                        if let Some(ref mut t) = tls {
                            tls_send_close_notify(t, conn_h, &mut s.out_buf);
                        }
                        return true;
                    }
                    cmd_deadline = clock_ns().saturating_add(CMD_DEADLINE_NS);
                    continue;
                }
                SmtpStep::UpgradeStartTls { consumed: _, reply } => {
                    if tls_srv::now().is_none() || s.tls_srv_cfg.is_none() {
                        if tls_srv::now().is_none() {
                            puts(b"[afri-mail] tls refused: clock unset\n");
                        }
                        s.plain_buf[..plain_len].zeroize();
                        plain_len = 0;
                        let _ = send_all(conn_h, b"454 4.7.0 TLS temporarily unavailable\r\n");
                        cmd_deadline = clock_ns().saturating_add(CMD_DEADLINE_NS);
                        continue;
                    }
                    if !send_all(conn_h, reply) {
                        return true;
                    }
                    // CVE-2021-33515: unconditionally wipe plain_buf + reset all SMTP session state.
                    s.plain_buf[..plain_len].zeroize();
                    plain_len = 0;
                    s.in_buf.zeroize();
                    in_len = 0;
                    s.out_buf.zeroize();
                    out_len = 0;

                    let Some(cfg) = s.tls_srv_cfg.as_ref() else {
                        return true;
                    };
                    let Ok(srv) = UnbufferedServerConnection::new(Arc::clone(cfg)) else {
                        return true;
                    };
                    let mut tc = TlsConn::Server(srv);
                    match tls_complete_handshake(
                        &mut tc,
                        conn_h,
                        &mut s.in_buf,
                        &mut in_len,
                        &mut s.out_buf,
                        &mut out_len,
                        &mut s.plain_buf,
                        &mut plain_len,
                    ) {
                        Ok(()) => {
                            tls = Some(tc);
                            sess.on_starttls_upgraded();
                            conn_auth_user.zeroize();
                            conn_auth_user_len = 0;
                            cmd_deadline = clock_ns().saturating_add(CMD_DEADLINE_NS);
                            continue;
                        }
                        Err(keep_going) => return keep_going,
                    }
                }
                SmtpStep::VerifyAuthPlain { consumed, b64_start, b64_end } => {
                    let mut ok_auth = false;
                    let mut authed_ulen = 0usize;
                    if let Some((ulen, plen)) = decode_auth_plain(
                        &s.plain_buf[b64_start..b64_end],
                        &mut s.auth_user,
                        &mut s.auth_pass,
                    ) {
                        if ulen > 0 && ulen <= conn_auth_user.len() {
                            ok_auth = auth::verify_users_auth(
                                &s.users_buf[..s.users_len],
                                &s.dummy_salt,
                                &s.auth_user[..ulen],
                                &mut s.auth_pass[..plen],
                            );
                            if ok_auth {
                                conn_auth_user.zeroize();
                                conn_auth_user[..ulen].copy_from_slice(&s.auth_user[..ulen]);
                                authed_ulen = ulen;
                            }
                        }
                    }
                    s.auth_user.zeroize();
                    s.auth_pass.zeroize();
                    let c = consumed.min(plain_len);
                    let old_plain_len = plain_len;
                    s.plain_buf[..c].zeroize();
                    s.plain_buf.copy_within(c..old_plain_len, 0);
                    plain_len = old_plain_len - c;
                    s.plain_buf[plain_len..old_plain_len].zeroize();

                    let reply = if ok_auth {
                        sess.authenticated = true;
                        conn_auth_user_len = authed_ulen;
                        b"235 2.7.0 Authentication succeeded\r\n".as_slice()
                    } else {
                        sess.authenticated = false;
                        conn_auth_user.zeroize();
                        conn_auth_user_len = 0;
                        b"535 5.7.8 Authentication credentials invalid\r\n".as_slice()
                    };
                    if !smtp_send_reply(conn_h, tls.as_mut(), &mut s.out_buf, reply) {
                        return true;
                    }
                    cmd_deadline = clock_ns().saturating_add(CMD_DEADLINE_NS);
                    continue;
                }
                SmtpStep::StartData { consumed, reply } => {
                    let c = consumed.min(plain_len);
                    s.plain_buf.copy_within(c..plain_len, 0);
                    plain_len -= c;
                    msg_len = 0;
                    if !smtp_send_reply(conn_h, tls.as_mut(), &mut s.out_buf, reply) {
                        return true;
                    }
                    cmd_deadline = clock_ns().saturating_add(DATA_DEADLINE_NS);
                    continue;
                }
            }
        }

        let now = clock_ns();
        if now >= cmd_deadline {
            let _ = smtp_send_reply(conn_h, tls.as_mut(), &mut s.out_buf, b"421 4.4.2 Timeout\r\n");
            return true;
        }
        let rem_ms = ((cmd_deadline - now) / 1_000_000).clamp(1, IDLE_TIMEOUT_MS as u64) as i64;
        match smtp_recv_more(
            conn_h,
            tls.as_mut(),
            &mut s.in_buf,
            &mut in_len,
            &mut s.out_buf,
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

// ---------------------------------------------------------------------------
// IMAPS (:993 implicit TLS 1.3 + Maildir storage)
// ---------------------------------------------------------------------------

#[derive(Clone, Copy)]
struct ImapMsg {
    name: [u8; 48],
    name_len: usize,
    in_new: bool,
    size: usize,
    flags: u8,
}

impl ImapMsg {
    const EMPTY: Self = Self { name: [0u8; 48], name_len: 0, in_new: false, size: 0, flags: 0 };
}

fn parse_maildir_flags(name: &[u8]) -> u8 {
    let mut f = 0u8;
    if let Some(us) = name.iter().rposition(|&b| b == b'_') {
        for &c in &name[us + 1..] {
            if c == b'S' {
                f |= FLAG_SEEN;
            } else if c == b'D' {
                f |= FLAG_DELETED;
            }
        }
    }
    f
}

fn format_flagged_name(orig: &[u8], flags: u8, out: &mut [u8; 48]) -> Option<usize> {
    let stem_len = orig.iter().rposition(|&b| b == b'_').unwrap_or(orig.len());
    let mut pos = 0usize;
    push_slice(out, &mut pos, &orig[..stem_len])?;
    push_slice(out, &mut pos, b"_")?;
    if flags & FLAG_SEEN != 0 {
        push_slice(out, &mut pos, b"S")?;
    }
    if flags & FLAG_DELETED != 0 {
        push_slice(out, &mut pos, b"D")?;
    }
    Some(pos)
}

fn scan_imap_inbox(
    dom: &[u8],
    user: &[u8],
    list_buf: &mut [u8],
    msgs: &mut [ImapMsg; MAX_IMAP_MSGS],
    promote_new: bool,
) -> usize {
    let mut count = 0usize;
    let mut path_buf = [0u8; 128];

    // Step 1: scan `new/`, promoting to `cur/<name>_` when rw.
    if let Some(nlen) = format_maildir_path(dom, user, b"new", b"", &mut path_buf) {
        let lr = sys5(
            SYS_VFS_LIST,
            H_MAIL,
            path_buf.as_ptr() as u64,
            nlen as u64,
            list_buf.as_mut_ptr() as u64,
            list_buf.len() as u64,
        );
        if lr > 0 {
            let list_slice = &list_buf[..lr as usize];
            for line in list_slice.split(|&b| b == b'\n') {
                if !line.starts_with(b"F\t") {
                    continue;
                }
                let rest = &line[2..];
                let Some(tab) = rest.iter().position(|&b| b == b'\t') else { continue };
                let name = &rest[..tab];
                if name.is_empty() || name.len() > 40 {
                    continue;
                }
                let sz = core::str::from_utf8(&rest[tab + 1..])
                    .ok()
                    .and_then(|x| x.parse::<usize>().ok())
                    .unwrap_or(0);
                let mut promoted = false;
                if promote_new {
                    let mut cur_name = [0u8; 48];
                    if let Some(cnl) = format_flagged_name(name, 0, &mut cur_name) {
                        let mut old_p = [0u8; 128];
                        let mut new_p = [0u8; 128];
                        if let (Some(ol), Some(nl)) = (
                            format_maildir_path(dom, user, b"new", name, &mut old_p),
                            format_maildir_path(dom, user, b"cur", &cur_name[..cnl], &mut new_p),
                        ) {
                            if sys5(
                                SYS_VFS_RENAME,
                                H_MAIL,
                                old_p.as_ptr() as u64,
                                ol as u64,
                                new_p.as_ptr() as u64,
                                nl as u64,
                            ) == 0
                            {
                                promoted = true;
                            }
                        }
                    }
                }
                if !promoted && count < MAX_IMAP_MSGS {
                    let mut m = ImapMsg::EMPTY;
                    m.name[..name.len()].copy_from_slice(name);
                    m.name_len = name.len();
                    m.in_new = true;
                    m.size = sz;
                    m.flags = 0;
                    msgs[count] = m;
                    count += 1;
                }
            }
        }
    }

    // Step 2: scan `cur/`.
    if let Some(clen) = format_maildir_path(dom, user, b"cur", b"", &mut path_buf) {
        let lr = sys5(
            SYS_VFS_LIST,
            H_MAIL,
            path_buf.as_ptr() as u64,
            clen as u64,
            list_buf.as_mut_ptr() as u64,
            list_buf.len() as u64,
        );
        if lr > 0 {
            let list_slice = &list_buf[..lr as usize];
            for line in list_slice.split(|&b| b == b'\n') {
                if count >= MAX_IMAP_MSGS || !line.starts_with(b"F\t") {
                    continue;
                }
                let rest = &line[2..];
                let Some(tab) = rest.iter().position(|&b| b == b'\t') else { continue };
                let name = &rest[..tab];
                if name.is_empty() || name.len() > 48 || name == b"fill.bin" {
                    continue;
                }
                let sz = core::str::from_utf8(&rest[tab + 1..])
                    .ok()
                    .and_then(|x| x.parse::<usize>().ok())
                    .unwrap_or(0);
                let mut m = ImapMsg::EMPTY;
                m.name[..name.len()].copy_from_slice(name);
                m.name_len = name.len();
                m.in_new = false;
                m.size = sz;
                m.flags = parse_maildir_flags(name);
                msgs[count] = m;
                count += 1;
            }
        }
    }
    count
}

fn imap_rename_flags(dom: &[u8], user: &[u8], m: &mut ImapMsg, new_flags: u8) -> i64 {
    if m.in_new {
        return E_ROFS;
    }
    let mut new_name = [0u8; 48];
    let Some(nnl) = format_flagged_name(&m.name[..m.name_len], new_flags, &mut new_name) else {
        return -5;
    };
    if new_name[..nnl] == m.name[..m.name_len] {
        m.flags = new_flags;
        return 0;
    }
    let mut old_p = [0u8; 128];
    let mut new_p = [0u8; 128];
    let (Some(ol), Some(nl)) = (
        format_maildir_path(dom, user, b"cur", &m.name[..m.name_len], &mut old_p),
        format_maildir_path(dom, user, b"cur", &new_name[..nnl], &mut new_p),
    ) else {
        return -5;
    };
    let r = sys5(
        SYS_VFS_RENAME,
        H_MAIL,
        old_p.as_ptr() as u64,
        ol as u64,
        new_p.as_ptr() as u64,
        nl as u64,
    );
    if r == 0 {
        m.name[..nnl].copy_from_slice(&new_name[..nnl]);
        m.name_len = nnl;
        m.flags = new_flags;
    }
    r
}

fn imap_send_tagged(
    conn: &mut TlsConn,
    conn_h: u64,
    out_buf: &mut [u8],
    hdr_buf: &mut [u8],
    tag: &[u8],
    msg: &[u8],
) -> bool {
    let Some(n) = format_imap_tagged(tag, msg, hdr_buf) else {
        return false;
    };
    tls_send_bytes(conn, conn_h, out_buf, &hdr_buf[..n])
}

#[inline(never)]
fn handle_imaps_conn(conn_h: u64) -> bool {
    let keep_going = handle_imaps_conn_inner(conn_h);
    wipe_conn_scratch(st());
    keep_going
}

#[inline(never)]
fn handle_imaps_conn_inner(conn_h: u64) -> bool {
    if !heap_room_for_mail() {
        puts(b"[afri-mail] imaps BYE low heap\n");
        return true;
    }
    if tls_srv::now().is_none() {
        puts(b"[afri-mail] tls refused: clock unset\n");
        return true;
    }
    let s = st();
    let Some(cfg) = s.tls_srv_cfg.as_ref() else {
        return true;
    };
    let Ok(srv) = UnbufferedServerConnection::new(Arc::clone(cfg)) else {
        return true;
    };
    let mut tls = TlsConn::Server(srv);
    let mut in_len = 0usize;
    let mut out_len = 0usize;
    let mut plain_len = 0usize;

    match tls_complete_handshake(
        &mut tls,
        conn_h,
        &mut s.in_buf,
        &mut in_len,
        &mut s.out_buf,
        &mut out_len,
        &mut s.plain_buf,
        &mut plain_len,
    ) {
        Ok(()) => {}
        Err(keep_going) => return keep_going,
    }

    if !tls_send_bytes(
        &mut tls,
        conn_h,
        &mut s.out_buf,
        b"* OK [CAPABILITY IMAP4rev1 AUTH=PLAIN] AfriMail IMAPS ready\r\n",
    ) {
        return true;
    }

    let mut authed = false;
    let mut selected = false;
    let mut examine_only = false;
    let mut cur_user = [0u8; 128];
    let mut cur_user_len = 0usize;
    let mut cur_dom = [0u8; 128];
    let mut cur_dom_len = 0usize;
    let mut msgs = [ImapMsg::EMPTY; MAX_IMAP_MSGS];
    let mut msg_count = 0usize;
    let mut deadline = clock_ns().saturating_add(CMD_DEADLINE_NS);

    loop {
        match parse_imap_command(&s.plain_buf[..plain_len], true) {
            ImapParse::Incomplete => {}
            ImapParse::BadLineEnding | ImapParse::TooLong => {
                let _ = tls_send_bytes(&mut tls, conn_h, &mut s.out_buf, b"* BAD Invalid line ending or too long\r\n");
                tls_send_close_notify(&mut tls, conn_h, &mut s.out_buf);
                return true;
            }
            ImapParse::Reject { consumed, tag, msg } => {
                let mut tag_c = [0u8; 32];
                let tl = tag.len().min(tag_c.len());
                tag_c[..tl].copy_from_slice(&tag[..tl]);
                s.plain_buf.copy_within(consumed..plain_len, 0);
                plain_len -= consumed;
                if !imap_send_tagged(&mut tls, conn_h, &mut s.out_buf, &mut s.hdr_buf, &tag_c[..tl], msg) {
                    return true;
                }
                deadline = clock_ns().saturating_add(CMD_DEADLINE_NS);
                continue;
            }
            ImapParse::Command { consumed, tag, cmd } => {
                let mut tag_c = [0u8; 32];
                let tl = tag.len().min(tag_c.len());
                tag_c[..tl].copy_from_slice(&tag[..tl]);
                let tag_s = &tag_c[..tl];

                match cmd {
                    ImapCmd::Capability => {
                        s.plain_buf.copy_within(consumed..plain_len, 0);
                        plain_len -= consumed;
                        if !tls_send_bytes(&mut tls, conn_h, &mut s.out_buf, b"* CAPABILITY IMAP4rev1 AUTH=PLAIN\r\n")
                            || !imap_send_tagged(&mut tls, conn_h, &mut s.out_buf, &mut s.hdr_buf, tag_s, b"OK CAPABILITY completed")
                        {
                            return true;
                        }
                    }
                    ImapCmd::Noop => {
                        s.plain_buf.copy_within(consumed..plain_len, 0);
                        plain_len -= consumed;
                        if !imap_send_tagged(&mut tls, conn_h, &mut s.out_buf, &mut s.hdr_buf, tag_s, b"OK NOOP completed") {
                            return true;
                        }
                    }
                    ImapCmd::Logout => {
                        s.plain_buf.copy_within(consumed..plain_len, 0);
                        let _ = tls_send_bytes(&mut tls, conn_h, &mut s.out_buf, b"* BYE AfriMail logging out\r\n");
                        let _ = imap_send_tagged(&mut tls, conn_h, &mut s.out_buf, &mut s.hdr_buf, tag_s, b"OK LOGOUT completed");
                        tls_send_close_notify(&mut tls, conn_h, &mut s.out_buf);
                        return true;
                    }
                    ImapCmd::Login { user, pass } => {
                        if authed {
                            let old_plain_len = plain_len;
                            s.plain_buf[..consumed].zeroize();
                            s.plain_buf.copy_within(consumed..old_plain_len, 0);
                            plain_len = old_plain_len - consumed;
                            s.plain_buf[plain_len..old_plain_len].zeroize();
                            if !imap_send_tagged(&mut tls, conn_h, &mut s.out_buf, &mut s.hdr_buf, tag_s, b"BAD Already authenticated") {
                                return true;
                            }
                        } else {
                            let ul = user.len().min(s.auth_user.len());
                            let pl = pass.len().min(s.auth_pass.len());
                            s.auth_user[..ul].copy_from_slice(&user[..ul]);
                            s.auth_pass[..pl].copy_from_slice(&pass[..pl]);
                            let old_plain_len = plain_len;
                            s.plain_buf[..consumed].zeroize();
                            s.plain_buf.copy_within(consumed..old_plain_len, 0);
                            plain_len = old_plain_len - consumed;
                            s.plain_buf[plain_len..old_plain_len].zeroize();

                            let mut login_ok = false;
                            let ok_cred = auth::verify_users_auth(
                                &s.users_buf[..s.users_len],
                                &s.dummy_salt,
                                &s.auth_user[..ul],
                                &mut s.auth_pass[..pl],
                            );
                            if ok_cred {
                                if let Some((u_part, d_part)) = split_email(&s.auth_user[..ul]) {
                                    let ulen = u_part.len().min(cur_user.len());
                                    let dlen = d_part.len().min(cur_dom.len());
                                    cur_user[..ulen].copy_from_slice(&u_part[..ulen]);
                                    cur_dom[..dlen].copy_from_slice(&d_part[..dlen]);
                                    cur_user_len = ulen;
                                    cur_dom_len = dlen;
                                    authed = true;
                                    login_ok = true;
                                }
                            }
                            s.auth_user.zeroize();
                            s.auth_pass.zeroize();
                            let msg = if login_ok {
                                b"OK LOGIN completed".as_slice()
                            } else {
                                b"NO [AUTHENTICATIONFAILED] Invalid credentials".as_slice()
                            };
                            if !imap_send_tagged(&mut tls, conn_h, &mut s.out_buf, &mut s.hdr_buf, tag_s, msg) {
                                return true;
                            }
                        }
                    }
                    ImapCmd::List { reference: _, pattern: _ } => {
                        s.plain_buf.copy_within(consumed..plain_len, 0);
                        plain_len -= consumed;
                        if !authed {
                            if !imap_send_tagged(&mut tls, conn_h, &mut s.out_buf, &mut s.hdr_buf, tag_s, b"NO Authenticate first") {
                                return true;
                            }
                        } else {
                            if !tls_send_bytes(&mut tls, conn_h, &mut s.out_buf, b"* LIST (\\HasNoChildren) \"/\" \"INBOX\"\r\n")
                                || !imap_send_tagged(&mut tls, conn_h, &mut s.out_buf, &mut s.hdr_buf, tag_s, b"OK LIST completed")
                            {
                                return true;
                            }
                        }
                    }
                    ImapCmd::Select { mailbox, examine } => {
                        let is_inbox = mailbox.eq_ignore_ascii_case(b"INBOX") && is_valid_mailbox_name(mailbox);
                        s.plain_buf.copy_within(consumed..plain_len, 0);
                        plain_len -= consumed;
                        if !authed {
                            if !imap_send_tagged(&mut tls, conn_h, &mut s.out_buf, &mut s.hdr_buf, tag_s, b"NO Authenticate first") {
                                return true;
                            }
                        } else if !is_inbox {
                            if !imap_send_tagged(&mut tls, conn_h, &mut s.out_buf, &mut s.hdr_buf, tag_s, b"NO Unknown mailbox") {
                                return true;
                            }
                        } else {
                            selected = true;
                            examine_only = examine;
                            msg_count = scan_imap_inbox(
                                &cur_dom[..cur_dom_len],
                                &cur_user[..cur_user_len],
                                &mut s.list_buf,
                                &mut msgs,
                                !examine,
                            );
                            let mut info = [0u8; 160];
                            let mut p = 0usize;
                            let _ = push_slice(&mut info, &mut p, b"* ");
                            let mut dec = [0u8; 16];
                            let mut dn = 0usize;
                            let mut x = msg_count;
                            loop {
                                dec[15 - dn] = b'0' + (x % 10) as u8;
                                dn += 1;
                                x /= 10;
                                if x == 0 {
                                    break;
                                }
                            }
                            let _ = push_slice(&mut info, &mut p, &dec[16 - dn..]);
                            let _ = push_slice(&mut info, &mut p, b" EXISTS\r\n* FLAGS (\\Seen \\Deleted)\r\n");
                            if !tls_send_bytes(&mut tls, conn_h, &mut s.out_buf, &info[..p])
                                || !imap_send_tagged(
                                    &mut tls,
                                    conn_h,
                                    &mut s.out_buf,
                                    &mut s.hdr_buf,
                                    tag_s,
                                    if examine { b"OK [READ-ONLY] EXAMINE completed" } else { b"OK [READ-WRITE] SELECT completed" },
                                )
                            {
                                return true;
                            }
                        }
                    }
                    ImapCmd::Fetch { ranges, range_len, items } => {
                        s.plain_buf.copy_within(consumed..plain_len, 0);
                        plain_len -= consumed;
                        if !authed || !selected {
                            if !imap_send_tagged(&mut tls, conn_h, &mut s.out_buf, &mut s.hdr_buf, tag_s, b"BAD Select mailbox first") {
                                return true;
                            }
                        } else {
                            for idx in 0..msg_count {
                                let seq = (idx + 1) as u32;
                                if !seq_matches(&ranges[..range_len], seq, msg_count as u32) {
                                    continue;
                                }
                                if items.body && !items.peek && !examine_only && (msgs[idx].flags & FLAG_SEEN == 0) {
                                    let new_f = msgs[idx].flags | FLAG_SEEN;
                                    let _ = imap_rename_flags(&cur_dom[..cur_dom_len], &cur_user[..cur_user_len], &mut msgs[idx], new_f);
                                }
                                let Some(plen) = format_imap_fetch_prefix(
                                    seq,
                                    items,
                                    msgs[idx].flags,
                                    msgs[idx].size,
                                    &mut s.hdr_buf,
                                ) else {
                                    return true;
                                };
                                if !tls_send_bytes(&mut tls, conn_h, &mut s.out_buf, &s.hdr_buf[..plen]) {
                                    return true;
                                }
                                if items.body {
                                    let sub = if msgs[idx].in_new { b"new".as_slice() } else { b"cur".as_slice() };
                                    let mut fpath = [0u8; 128];
                                    let Some(flen) = format_maildir_path(
                                        &cur_dom[..cur_dom_len],
                                        &cur_user[..cur_user_len],
                                        sub,
                                        &msgs[idx].name[..msgs[idx].name_len],
                                        &mut fpath,
                                    ) else {
                                        return true;
                                    };
                                    let mut off = 0usize;
                                    while off < msgs[idx].size {
                                        let want = (msgs[idx].size - off).min(VFS_IO_CHUNK);
                                        let rr = sys6(
                                            SYS_VFS_READ,
                                            H_MAIL,
                                            fpath.as_ptr() as u64,
                                            flen as u64,
                                            off as u64,
                                            s.chunk_buf.as_mut_ptr() as u64,
                                            want as u64,
                                        );
                                        if rr <= 0 {
                                            break;
                                        }
                                        let got = rr as usize;
                                        if !tls_send_bytes(&mut tls, conn_h, &mut s.out_buf, &s.chunk_buf[..got]) {
                                            return true;
                                        }
                                        off += got;
                                    }
                                    if !tls_send_bytes(&mut tls, conn_h, &mut s.out_buf, b")\r\n") {
                                        return true;
                                    }
                                }
                            }
                            if !imap_send_tagged(&mut tls, conn_h, &mut s.out_buf, &mut s.hdr_buf, tag_s, b"OK FETCH completed") {
                                return true;
                            }
                        }
                    }
                    ImapCmd::Store { ranges, range_len, op, silent, flags } => {
                        s.plain_buf.copy_within(consumed..plain_len, 0);
                        plain_len -= consumed;
                        if !authed || !selected || examine_only {
                            if !imap_send_tagged(&mut tls, conn_h, &mut s.out_buf, &mut s.hdr_buf, tag_s, b"NO Mailbox read-only or unselected") {
                                return true;
                            }
                        } else {
                            let mut err_ro = false;
                            for idx in 0..msg_count {
                                let seq = (idx + 1) as u32;
                                if !seq_matches(&ranges[..range_len], seq, msg_count as u32) {
                                    continue;
                                }
                                let nf = match op {
                                    StoreOp::Add => msgs[idx].flags | flags,
                                    StoreOp::Remove => msgs[idx].flags & !flags,
                                    StoreOp::Replace => flags,
                                };
                                let r = imap_rename_flags(&cur_dom[..cur_dom_len], &cur_user[..cur_user_len], &mut msgs[idx], nf);
                                if r < 0 {
                                    err_ro = true;
                                    break;
                                }
                                if !silent {
                                    let mut fl = [0u8; 32];
                                    let fl_n = format_imap_flags(msgs[idx].flags, &mut fl).unwrap_or(2);
                                    let items_f = FetchItems { flags: true, rfc822_size: false, body: false, peek: false, uid: false };
                                    if let Some(pn) = format_imap_fetch_prefix(seq, items_f, msgs[idx].flags, msgs[idx].size, &mut s.hdr_buf) {
                                        let _ = &fl[..fl_n];
                                        if !tls_send_bytes(&mut tls, conn_h, &mut s.out_buf, &s.hdr_buf[..pn]) {
                                            return true;
                                        }
                                    }
                                }
                            }
                            let msg = if err_ro { b"NO [READ-ONLY] STORE failed".as_slice() } else { b"OK STORE completed".as_slice() };
                            if !imap_send_tagged(&mut tls, conn_h, &mut s.out_buf, &mut s.hdr_buf, tag_s, msg) {
                                return true;
                            }
                        }
                    }
                    ImapCmd::Expunge => {
                        s.plain_buf.copy_within(consumed..plain_len, 0);
                        plain_len -= consumed;
                        if !authed || !selected || examine_only {
                            if !imap_send_tagged(&mut tls, conn_h, &mut s.out_buf, &mut s.hdr_buf, tag_s, b"NO Mailbox read-only or unselected") {
                                return true;
                            }
                        } else {
                            let mut err_del = false;
                            let mut idx = 0usize;
                            while idx < msg_count {
                                if msgs[idx].flags & FLAG_DELETED != 0 {
                                    let sub = if msgs[idx].in_new { b"new".as_slice() } else { b"cur".as_slice() };
                                    let mut fpath = [0u8; 128];
                                    if let Some(flen) = format_maildir_path(
                                        &cur_dom[..cur_dom_len],
                                        &cur_user[..cur_user_len],
                                        sub,
                                        &msgs[idx].name[..msgs[idx].name_len],
                                        &mut fpath,
                                    ) {
                                        if sys5(SYS_VFS_DELETE, H_MAIL, fpath.as_ptr() as u64, flen as u64, 0, 0) < 0 {
                                            err_del = true;
                                            break;
                                        }
                                    }
                                    let mut line = [0u8; 32];
                                    let mut lp = 0usize;
                                    let _ = push_slice(&mut line, &mut lp, b"* ");
                                    let mut dec = [0u8; 12];
                                    let mut dn = 0usize;
                                    let mut x = idx + 1;
                                    loop {
                                        dec[11 - dn] = b'0' + (x % 10) as u8;
                                        dn += 1;
                                        x /= 10;
                                        if x == 0 {
                                            break;
                                        }
                                    }
                                    let _ = push_slice(&mut line, &mut lp, &dec[12 - dn..]);
                                    let _ = push_slice(&mut line, &mut lp, b" EXPUNGE\r\n");
                                    let _ = tls_send_bytes(&mut tls, conn_h, &mut s.out_buf, &line[..lp]);
                                    for j in idx..msg_count - 1 {
                                        msgs[j] = msgs[j + 1];
                                    }
                                    msgs[msg_count - 1] = ImapMsg::EMPTY;
                                    msg_count -= 1;
                                } else {
                                    idx += 1;
                                }
                            }
                            let msg = if err_del { b"NO [READ-ONLY] EXPUNGE failed".as_slice() } else { b"OK EXPUNGE completed".as_slice() };
                            if !imap_send_tagged(&mut tls, conn_h, &mut s.out_buf, &mut s.hdr_buf, tag_s, msg) {
                                return true;
                            }
                        }
                    }
                }
                deadline = clock_ns().saturating_add(CMD_DEADLINE_NS);
                continue;
            }
        }

        let now = clock_ns();
        if now >= deadline {
            let _ = tls_send_bytes(&mut tls, conn_h, &mut s.out_buf, b"* BYE Autologout\r\n");
            return true;
        }
        let rem_ms = ((deadline - now) / 1_000_000).clamp(1, IDLE_TIMEOUT_MS as u64) as i64;
        let mut out_l = 0usize;
        match tls_pump_step(
            &mut tls,
            conn_h,
            &mut s.in_buf,
            &mut in_len,
            &mut s.out_buf,
            &mut out_l,
            &mut s.plain_buf,
            &mut plain_len,
            rem_ms,
            false,
        ) {
            Ok(true) => {}
            Ok(false) => return true,
            Err(keep_going) => return keep_going,
        }
    }
}

// ---------------------------------------------------------------------------
// Entry, capability proofs, zone/selftest modes, & listener loop
// ---------------------------------------------------------------------------

#[no_mangle]
pub extern "C" fn mail_start(mode: u64) -> ! {
    let h = sys5(SYS_VMO_CREATE, MEM_BYTES, 0, 0, 0, 0);
    let at = if h >= 0 {
        sys5(SYS_VMO_MAP, h as u64, 0, MEM_BYTES, 3, 0)
    } else {
        h
    };
    if at != MAP_LO as i64 {
        puts(b"[afri-mail] failed to map state/stack VMO\n");
        exit(1);
    }
    // SAFETY: MAP_LO..MAP_LO+MEM_BYTES is zeroed and exclusively ours; switch rsp to its top.
    unsafe {
        asm!(
            "mov rsp, {top}",
            "mov rdi, {mode}",
            "call {f}",
            "ud2",
            top = in(reg) MAP_LO + MEM_BYTES,
            mode = in(reg) mode,
            f = in(reg) mail_main as extern "C" fn(u64) -> !,
            options(noreturn)
        );
    }
}

extern "C" fn mail_main(mode: u64) -> ! {
    // SAFETY: initialize zeroed VMO fields cleanly.
    unsafe {
        let p = MAP_LO as *mut State;
        core::ptr::addr_of_mut!((*p).tls_srv_cfg).write(None);
        core::ptr::addr_of_mut!((*p).tls_cli_cfg).write(None);
        core::ptr::addr_of_mut!((*p).dkim_seed).write(Zeroizing::new([0u8; 32]));
    }

    let s = st();
    s.relay_enabled = mode == 2;

    if tls_srv::random(&mut s.dummy_salt).is_err() {
        puts(b"[afri-mail] SYS_RANDOM_FILL failed closed\n");
        exit(2);
    }

    // Confinement self-checks: MailKeys list & write MUST return E_PERM, unauthorized port 2525 MUST return E_PERM.
    let list_mk = sys5(
        SYS_VFS_LIST,
        H_MAIL_KEYS,
        b"".as_ptr() as u64,
        0,
        s.list_buf.as_mut_ptr() as u64,
        s.list_buf.len() as u64,
    );
    let wr_mk = sys6(
        SYS_VFS_WRITE_AT,
        H_MAIL_KEYS,
        b"probe".as_ptr() as u64,
        5,
        0,
        b"test".as_ptr() as u64,
        4,
    );
    let bad_p = sys5(SYS_TCP_LISTEN, H_NET, 2525, 4, 0, 0);
    if list_mk == E_PERM && wr_mk == E_PERM && bad_p == E_PERM {
        puts(b"[afri-mail] mailkeys list+write refused E_PERM\n");
    } else {
        puts(b"[afri-mail] confinement check FAILED\n");
        exit(2);
    }

    load_mail_config(s);

    // Zone export mode: 3 = sovereign (include_web_a = true), 4 = Cloudflare split-DNS (include_web_a = false).
    if mode == 3 || mode == 4 {
        let (dom, sel) = primary_domain_and_selector(s);
        let mut dom_c = [0u8; 253];
        let mut sel_c = [0u8; 63];
        let dl = dom.len().min(dom_c.len());
        let sl = sel.len().min(sel_c.len());
        dom_c[..dl].copy_from_slice(&dom[..dl]);
        sel_c[..sl].copy_from_slice(&sel[..sl]);
        let mut mh = [0u8; 254];
        let mut mp = 0usize;
        let _ = push_slice(&mut mh, &mut mp, b"mail.");
        let _ = push_slice(&mut mh, &mut mp, &dom_c[..dl]);
        if let Some(zn) = format_mail_dns_zone(
            &dom_c[..dl],
            &mh[..mp],
            [10, 0, 2, 15],
            &sel_c[..sl],
            &s.dkim_pk,
            mode == 3,
            [10, 0, 2, 15],
            &mut s.out_buf,
        ) {
            puts(&s.out_buf[..zn]);
        }
        wipe_conn_scratch(s);
        s.dkim_seed.zeroize();
        s.users_buf.zeroize();
        exit(0);
    }

    // In-process crypto/DKIM/auth selftest mode: 5.
    if mode == 5 {
        let salt = [0x42u8; 16];
        let v = auth::compute_verifier(&salt, b"test-secret-pw");
        let mut db = [0u8; 192];
        let mut dp = 0usize;
        let _ = push_slice(&mut db, &mut dp, b"alice@local.test:");
        const HEX: &[u8; 16] = b"0123456789abcdef";
        for &b in &salt {
            let _ = push_slice(&mut db, &mut dp, &[HEX[(b >> 4) as usize], HEX[(b & 0xF) as usize]]);
        }
        let _ = push_slice(&mut db, &mut dp, b":");
        for &b in &v {
            let _ = push_slice(&mut db, &mut dp, &[HEX[(b >> 4) as usize], HEX[(b & 0xF) as usize]]);
        }
        let _ = push_slice(&mut db, &mut dp, b"\n");
        let mut pw_ok = *b"test-secret-pw";
        let mut pw_bad = *b"wrong-password";
        let auth_ok = auth::verify_users_auth(&db[..dp], &s.dummy_salt, b"alice@local.test", &mut pw_ok)
            && !auth::verify_users_auth(&db[..dp], &s.dummy_salt, b"alice@local.test", &mut pw_bad)
            && auth::user_exists(&db[..dp], b"ALICE@local.test")
            && !auth::user_exists(&db[..dp], b"nobody@local.test")
            && pw_ok == [0u8; 14];

        let seed = Zeroizing::new([0x11u8; 32]);
        let pk = dkim::dkim_pubkey_from_seed(&seed);
        let raw_msg = b"From: alice@local.test\r\nTo: bob@local.test\r\nSubject: Hi\r\n\r\nHello\r\n";
        let dkim_ok = if let Some(hl) = dkim::sign_message_dkim(
            &seed,
            b"local.test",
            b"s1",
            raw_msg,
            &mut s.sign_scratch,
            &mut s.dkim_hdr_line,
        ) {
            let tot = hl + raw_msg.len();
            s.tx_buf[..hl].copy_from_slice(&s.dkim_hdr_line[..hl]);
            s.tx_buf[hl..tot].copy_from_slice(raw_msg);
            let good = dkim::verify_message_dkim(&pk, &s.tx_buf[..tot], &mut s.sign_scratch);
            s.tx_buf[tot - 3] ^= 1;
            let tampered = dkim::verify_message_dkim(&pk, &s.tx_buf[..tot], &mut s.sign_scratch);
            good && !tampered
        } else {
            false
        };

        let _ = b64_encode(&pk, &mut s.hdr_buf);
        let _ = IMAP_MAX_LINE;
        wipe_conn_scratch(s);
        s.dkim_seed.zeroize();
        s.users_buf.zeroize();
        if auth_ok && dkim_ok {
            puts(b"[afri-mail] selftest PASS\n");
            exit(0);
        } else {
            puts(b"[afri-mail] selftest FAIL\n");
            exit(3);
        }
    }

    let l25 = sys5(SYS_TCP_LISTEN, H_NET, 25, 4, 0, 0);
    if l25 < 0 {
        puts(b"[afri-mail] listen :25 failed\n");
        exit(1);
    }
    puts(b"[afri-mail] listening :25 SMTP/STARTTLS\n");

    let (l465, l993) = if s.tls_srv_cfg.is_some() {
        let a = sys5(SYS_TCP_LISTEN, H_NET, 465, 4, 0, 0);
        let b = sys5(SYS_TCP_LISTEN, H_NET, 993, 4, 0, 0);
        if a < 0 || b < 0 {
            puts(b"[afri-mail] listen :465/:993 failed\n");
            if a >= 0 {
                let _ = sys5(SYS_TCP_CLOSE, a as u64, 0, 0, 0, 0);
            }
            if b >= 0 {
                let _ = sys5(SYS_TCP_CLOSE, b as u64, 0, 0, 0, 0);
            }
            let _ = sys5(SYS_TCP_CLOSE, l25 as u64, 0, 0, 0, 0);
            exit(1);
        }
        puts(b"[afri-mail] listening :465 SMTPS + :993 IMAPS TLS 1.3\n");
        (Some(a as u64), Some(b as u64))
    } else {
        (None, None)
    };

    let mut peer = [0u8; 8];
    loop {
        let c25 = sys5(SYS_TCP_ACCEPT, l25 as u64, peer.as_mut_ptr() as u64, ACCEPT_POLL_MS as u64, 0, 0);
        if c25 == E_CANCELED {
            break;
        }
        if c25 >= 0 {
            let keep = handle_smtp_plain_conn(c25 as u64);
            let _ = sys5(SYS_TCP_CLOSE, c25 as u64, 0, 0, 0, 0);
            if !keep {
                break;
            }
        }

        if let Some(h465) = l465 {
            let c465 = sys5(SYS_TCP_ACCEPT, h465, peer.as_mut_ptr() as u64, ACCEPT_POLL_MS as u64, 0, 0);
            if c465 == E_CANCELED {
                break;
            }
            if c465 >= 0 {
                let keep = handle_smtps_conn(c465 as u64);
                let _ = sys5(SYS_TCP_CLOSE, c465 as u64, 0, 0, 0, 0);
                if !keep {
                    break;
                }
            }
        }

        if let Some(h993) = l993 {
            let c993 = sys5(SYS_TCP_ACCEPT, h993, peer.as_mut_ptr() as u64, ACCEPT_POLL_MS as u64, 0, 0);
            if c993 == E_CANCELED {
                break;
            }
            if c993 >= 0 {
                let keep = handle_imaps_conn(c993 as u64);
                let _ = sys5(SYS_TCP_CLOSE, c993 as u64, 0, 0, 0, 0);
                if !keep {
                    break;
                }
            }
        }
    }

    if let Some(h465) = l465 {
        let _ = sys5(SYS_TCP_CLOSE, h465, 0, 0, 0, 0);
    }
    if let Some(h993) = l993 {
        let _ = sys5(SYS_TCP_CLOSE, h993, 0, 0, 0, 0);
    }
    let _ = sys5(SYS_TCP_CLOSE, l25 as u64, 0, 0, 0, 0);

    wipe_conn_scratch(st());
    st().tls_srv_cfg = None;
    st().tls_cli_cfg = None;
    st().dkim_seed.zeroize();
    st().dkim_pk.zeroize();
    st().users_buf.zeroize();
    st().domains_buf.zeroize();
    st().dummy_salt.zeroize();

    puts(b"[afri-mail] exit 0\n");
    exit(0);
}

#[panic_handler]
fn panic(_: &PanicInfo) -> ! {
    // SAFETY: single thread; read out_of_memory flag from DATA_VA HeapSlot.
    if unsafe { (*heap_slot()).out_of_memory } {
        puts(b"[afri-mail] out of heap memory\n");
        exit(71);
    }
    puts(b"[afri-mail] panic\n");
    exit(1);
}
