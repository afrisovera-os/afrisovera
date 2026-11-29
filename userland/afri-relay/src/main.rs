//! Ring-3 AFR-0012 AfriRelay / AfriIngress daemon (`userland/afri-relay`, SC-12a).
//! Implements both:
//!   - Edge Relay (`:443` SNI, `:80` ACME/301, `:4401` Noise KK tunnel listener) with ZERO TLS keys
//!     and ZERO HTTP plaintext (`# [forbid(unsafe_code)]` via `afri-sni-proto`).
//!   - Private Server Connector (outbound Noise KK dial to `:4401`, splicing streams to local
//!     `127.0.0.1:443` / `:80` `afri-httpd`).
//! Strictly confined under ADR 0007 (`mesh-noise` + `mesh-crypto`, `SYS_RANDOM_FILL` fail-closed,
//! zeroizing heap arena, zero `.data`/`.bss`).

#![no_std]
#![no_main]

extern crate alloc;

mod heap;

use afri_sni_proto::{
    build_prologue, classify_http_80, decode_relay_frame, encode_close, encode_data, encode_open,
    encode_ping, encode_register, encode_stream_close, encode_window, format_https_redirect,
    iter_register_domains, normalize_hostname, parse_tls_sni, Http80Verdict, RelayAcl, RelayFrame,
    SniVerdict, CAP_BIT_ACME_80, CAP_BIT_HTTPS_443, CLOSE_NOISE_FAILURE, CLOSE_STALE_EPOCH,
    CLOSE_UNAUTHORIZED_DOMAIN, DEFAULT_INIT_WINDOW, MAX_HOST_LEN, MAX_RELAY_FRAME,
    PROTO_HTTP_80_ACME, PROTO_TLS_443,
};
use alloc::vec::Vec;
use core::arch::{asm, global_asm};
use core::panic::PanicInfo;
use mesh_noise::{CipherState, Handshake};
use zeroize::Zeroize;

global_asm!(
    r#"
.section .text.entry
.global _start
_start:
    jmp relay_start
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
const SYS_RANDOM_FILL: u64 = 77;
const SYS_CLOCK_MONOTONIC: u64 = 79;
const SYS_TCP_LISTEN: u64 = 80;
const SYS_TCP_ACCEPT: u64 = 81;
const SYS_VFS_STAT: u64 = 85;
const SYS_VFS_READ: u64 = 86;
const SYS_VFS_WRITE_AT: u64 = 89;
const SYS_VFS_LIST: u64 = 91;

#[allow(dead_code)]
const E_PERM: i64 = -1;
const E_WOULDBLOCK: i64 = -7;
const E_CANCELED: i64 = -10;
const E_NOSOURCE: i64 = -12;

const H_NET: u64 = 0;
const H_RELAY: u64 = 1;
const H_RAND: u64 = 2;
#[allow(dead_code)]
const H_TIME: u64 = 3;

const USER_BASE: u64 = 0x100_0000_0000;
const DATA_VA: u64 = USER_BASE + 0x10_0000;
const MAP_LO: u64 = USER_BASE + 0x4000_0000;
const STATE_MAX: usize = 128 * 1024;
const STACK_BYTES: u64 = 256 * 1024;
const HEAP_BYTES: u64 = 512 * 1024;
const HEAP_SLOT_VA: u64 = DATA_VA + 4032;

const SLOWLORIS_DEADLINE_NS: u64 = 5_000_000_000;
const PING_INTERVAL_NS: u64 = 3_000_000_000;
const HANDOVER_GRACE_NS: u64 = 25_000_000_000;
const TCP_SEND_CHUNK: usize = 4096;
const MAX_TUNNEL_STREAMS: usize = 8;
const STREAM_CLOSE_EOF: u8 = 0x00;
const STREAM_CLOSE_RESET: u8 = 0x01;
const STREAM_CLOSE_TIMEOUT: u8 = 0x02;

#[inline(always)]
fn sys6(n: u64, a: u64, b: u64, c: u64, d: u64, e: u64, f: u64) -> i64 {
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

fn sys5(n: u64, a: u64, b: u64, c: u64, d: u64, e: u64) -> i64 {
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

fn put_u64(mut v: u64) {
    if v == 0 {
        puts(b"0");
        return;
    }
    let mut tmp = [0u8; 20];
    let mut n = 0usize;
    while v > 0 {
        tmp[n] = b'0' + (v % 10) as u8;
        v /= 10;
        n += 1;
    }
    while n > 0 {
        n -= 1;
        puts(&[tmp[n]]);
    }
}

fn put_hex_byte(b: u8) {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    puts(&[HEX[(b >> 4) as usize], HEX[(b & 0x0f) as usize]]);
}

fn clock_ns() -> u64 {
    sys5(SYS_CLOCK_MONOTONIC, 0, 0, 0, 0, 0) as u64
}

fn random_32() -> Option<[u8; 32]> {
    let mut out = [0u8; 32];
    let r = sys5(SYS_RANDOM_FILL, H_RAND, out.as_mut_ptr() as u64, 32, 0, 0);
    if r == E_NOSOURCE || r != 0 {
        out.zeroize();
        return None;
    }
    Some(out)
}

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
    // SAFETY: single-threaded daemon; HEAP_SLOT_VA sits inside kernel-mapped DATA_VA.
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

struct RelayAlloc;

unsafe impl core::alloc::GlobalAlloc for RelayAlloc {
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
static ALLOC: RelayAlloc = RelayAlloc;

struct State {
    pt_buf: [u8; MAX_RELAY_FRAME],
    pkt_buf: [u8; MAX_RELAY_FRAME + 32],
    io_buf: [u8; 4096],
    conf_buf: [u8; 2048],
    acl_buf: [u8; 2048],
    dom_buf: [u8; 2048],
    node_sk: [u8; 32],
    peer_pk: [u8; 32],
    acl: RelayAcl,
}

const _: () = assert!(core::mem::size_of::<State>() <= STATE_MAX);

fn st() -> &'static mut State {
    // SAFETY: `relay_start` maps MEM_BYTES at MAP_LO cleanly before calling `relay_main`.
    unsafe { &mut *(MAP_LO as *mut State) }
}

fn wipe_secrets() {
    let s = st();
    s.node_sk.zeroize();
    s.peer_pk.zeroize();
    s.pt_buf.zeroize();
    s.pkt_buf.zeroize();
    s.io_buf.zeroize();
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
        let want = (total - off).min(4096);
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

fn vfs_write_whole(scope_h: u64, rel: &[u8], data: &[u8]) -> bool {
    if data.len() > 4096 {
        return false;
    }
    let r = sys6(
        SYS_VFS_WRITE_AT,
        scope_h,
        rel.as_ptr() as u64,
        rel.len() as u64,
        0,
        data.as_ptr() as u64,
        data.len() as u64,
    );
    r == data.len() as i64
}

fn trim_ascii(mut s: &[u8]) -> &[u8] {
    while let Some((&b, r)) = s.split_first() {
        if matches!(b, b' ' | b'\t' | b'\r' | b'\n') {
            s = r;
        } else {
            break;
        }
    }
    while let Some((&b, r)) = s.split_last() {
        if matches!(b, b' ' | b'\t' | b'\r' | b'\n') {
            s = r;
        } else {
            break;
        }
    }
    s
}

fn hex_nibble(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

fn parse_key32(raw: &[u8], out: &mut [u8; 32]) -> bool {
    if raw.len() == 32 {
        out.copy_from_slice(raw);
        return true;
    }
    let t = trim_ascii(raw);
    if t.len() == 32 && raw.len() != 64 {
        out.copy_from_slice(t);
        return true;
    }
    if t.len() != 64 {
        return false;
    }
    for i in 0..32 {
        let Some(hi) = hex_nibble(t[i * 2]) else { return false };
        let Some(lo) = hex_nibble(t[i * 2 + 1]) else { return false };
        out[i] = (hi << 4) | lo;
    }
    true
}

fn parse_ipv4(s: &[u8]) -> Option<[u8; 4]> {
    let s = trim_ascii(s);
    let mut octs = [0u8; 4];
    let mut idx = 0usize;
    for part in s.split(|&b| b == b'.') {
        if idx >= 4 || part.is_empty() {
            return None;
        }
        let mut v = 0u16;
        for &b in part {
            if !b.is_ascii_digit() {
                return None;
            }
            v = v * 10 + (b - b'0') as u16;
            if v > 255 {
                return None;
            }
        }
        octs[idx] = v as u8;
        idx += 1;
    }
    if idx == 4 { Some(octs) } else { None }
}

fn parse_u16(s: &[u8]) -> Option<u16> {
    let s = trim_ascii(s);
    if s.is_empty() {
        return None;
    }
    let mut v = 0u32;
    for &b in s {
        if !b.is_ascii_digit() {
            return None;
        }
        v = v * 10 + (b - b'0') as u32;
        if v > u16::MAX as u32 {
            return None;
        }
    }
    Some(v as u16)
}

fn read_epoch() -> u64 {
    let mut buf = [0u8; 32];
    let Some(n) = vfs_read_whole(H_RELAY, b"epoch.dat", &mut buf) else {
        return 0;
    };
    if n == 8 {
        return u64::from_le_bytes([buf[0], buf[1], buf[2], buf[3], buf[4], buf[5], buf[6], buf[7]]);
    }
    let t = trim_ascii(&buf[..n]);
    let mut v = 0u64;
    if t.is_empty() {
        return 0;
    }
    for &b in t {
        if !b.is_ascii_digit() {
            return 0;
        }
        v = v.saturating_mul(10).saturating_add((b - b'0') as u64);
    }
    v
}

fn write_epoch(epoch: u64) -> bool {
    vfs_write_whole(H_RELAY, b"epoch.dat", &epoch.to_le_bytes())
}

struct RelayConfig {
    mode: u8, // 1 = edge, 2 = connector
    relay_ip: [u8; 4],
    relay_port: u16,
    local_ip: [u8; 4],
}

fn load_config(mode_arg: u64) -> RelayConfig {
    let mut cfg = RelayConfig {
        mode: match mode_arg {
            1 => 1,
            2 => 2,
            _ => 0,
        },
        relay_ip: [10, 0, 2, 2],
        relay_port: 4401,
        local_ip: [127, 0, 0, 1],
    };
    let s = st();
    let Some(n) = vfs_read_whole(H_RELAY, b"relay.conf", &mut s.conf_buf) else {
        return cfg;
    };
    let text = &s.conf_buf[..n];
    for line in text.split(|&b| b == b'\n') {
        let line = trim_ascii(line);
        if line.is_empty() || line.starts_with(b"#") {
            continue;
        }
        let Some(eq) = line.iter().position(|&b| b == b'=') else {
            continue;
        };
        let k = trim_ascii(&line[..eq]);
        let v = trim_ascii(&line[eq + 1..]);
        if k == b"mode" && cfg.mode == 0 {
            if v == b"edge" {
                cfg.mode = 1;
            } else if v == b"connector" {
                cfg.mode = 2;
            }
        } else if k == b"relay_ip" {
            if let Some(ip) = parse_ipv4(v) {
                cfg.relay_ip = ip;
            }
        } else if k == b"relay_port" {
            if let Some(p) = parse_u16(v) {
                cfg.relay_port = p;
            }
        } else if k == b"local_ip" {
            if let Some(ip) = parse_ipv4(v) {
                cfg.local_ip = ip;
            }
        }
    }
    cfg
}

fn load_keys_and_acl(mode: u8) -> bool {
    let s = st();
    let mut sk_raw = [0u8; 128];
    let mut pk_raw = [0u8; 128];
    let Some(sk_n) = vfs_read_whole(H_RELAY, b"node.sk", &mut sk_raw) else {
        sk_raw.zeroize();
        return false;
    };
    let sk_ok = parse_key32(&sk_raw[..sk_n], &mut s.node_sk);
    sk_raw.zeroize();
    if !sk_ok {
        return false;
    }

    let Some(pk_n) = vfs_read_whole(H_RELAY, b"peer.pk", &mut pk_raw) else {
        pk_raw.zeroize();
        return false;
    };
    let pk_ok = parse_key32(&pk_raw[..pk_n], &mut s.peer_pk);
    pk_raw.zeroize();
    if !pk_ok {
        return false;
    }

    if mode == 1 {
        s.acl.clear();
        let Some(an) = vfs_read_whole(H_RELAY, b"acl.txt", &mut s.acl_buf) else {
            return false;
        };
        for line in s.acl_buf[..an].split(|&b| b == b'\n') {
            let line = trim_ascii(line);
            if line.is_empty() || line.starts_with(b"#") {
                continue;
            }
            let Some(sp) = line.iter().position(|&b| b == b' ' || b == b'\t') else {
                continue;
            };
            let mut pk = [0u8; 32];
            if !parse_key32(&line[..sp], &mut pk) {
                continue;
            }
            let doms_raw = trim_ascii(&line[sp + 1..]);
            let mut list: [&[u8]; 16] = [&[]; 16];
            let mut cnt = 0usize;
            for d in doms_raw.split(|&b| b == b',' || b == b' ' || b == b'\t') {
                let d = trim_ascii(d);
                if !d.is_empty() && cnt < 16 {
                    list[cnt] = d;
                    cnt += 1;
                }
            }
            if cnt > 0 && s.acl.add_peer(pk, &list[..cnt]).is_err() {
                return false;
            }
        }
    }
    true
}

fn send_all(conn_h: u64, data: &[u8]) -> Result<(), i64> {
    let mut off = 0usize;
    let mut spins = 0u32;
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
        if r == E_CANCELED {
            return Err(E_CANCELED);
        }
        if r == E_WOULDBLOCK {
            spins += 1;
            if spins > 4000 {
                return Err(E_WOULDBLOCK);
            }
            core::hint::spin_loop();
            continue;
        }
        if r <= 0 {
            return Err(r);
        }
        off += r as usize;
        spins = 0;
    }
    Ok(())
}

fn recv_exact(conn_h: u64, out: &mut [u8], deadline_ns: u64) -> Result<(), i64> {
    let mut got = 0usize;
    while got < out.len() {
        let now = clock_ns();
        if now >= deadline_ns {
            return Err(E_WOULDBLOCK);
        }
        let rem_ms = ((deadline_ns - now) / 1_000_000).clamp(5, 50) as u64;
        let want = (out.len() - got).min(4096);
        let r = sys5(
            SYS_TCP_RECV,
            conn_h,
            out[got..].as_mut_ptr() as u64,
            want as u64,
            rem_ms,
            0,
        );
        if r == E_CANCELED {
            return Err(E_CANCELED);
        }
        if r == E_WOULDBLOCK {
            continue;
        }
        if r <= 0 {
            return Err(if r == 0 { -8 } else { r });
        }
        got += r as usize;
    }
    Ok(())
}

fn send_tunnel_cipher(conn_h: u64, tx: &mut CipherState, pt: &[u8]) -> Result<(), i64> {
    let Some(ct) = tx.encrypt(&[], pt) else {
        return Err(-5);
    };
    if ct.len() > u16::MAX as usize {
        return Err(-9);
    }
    let hdr = (ct.len() as u16).to_le_bytes();
    send_all(conn_h, &hdr)?;
    send_all(conn_h, &ct)?;
    Ok(())
}

fn send_close_frame(conn_h: u64, tx: &mut CipherState, reason: u8) {
    let mut pt = [0u8; 4];
    if let Some(n) = encode_close(reason, &mut pt) {
        let _ = send_tunnel_cipher(conn_h, tx, &pt[..n]);
    }
}

struct RegisteredDomains {
    domains: [[u8; MAX_HOST_LEN]; 16],
    lens: [u8; 16],
    count: usize,
    caps: u16,
}

impl RegisteredDomains {
    fn new() -> Self {
        Self {
            domains: [[0; MAX_HOST_LEN]; 16],
            lens: [0; 16],
            count: 0,
            caps: 0,
        }
    }

    fn matches(&self, host: &[u8]) -> bool {
        let mut norm = [0u8; MAX_HOST_LEN];
        let Some(hn) = normalize_hostname(host, &mut norm) else {
            return false;
        };
        let target = &norm[..hn];
        for i in 0..self.count {
            let d = &self.domains[i][..self.lens[i] as usize];
            if d == target {
                return true;
            }
        }
        false
    }
}

struct TunnelSession {
    conn_h: u64,
    tx: CipherState,
    rx: CipherState,
    rx_buf: Vec<u8>,
    last_ping_ns: u64,
    ping_seq: u64,
}

enum EdgeStream {
    Free,
    Active {
        stream_id: u32,
        conn_h: u64,
        is_tls: bool,
        opened: bool,
        deadline_ns: u64,
        init_buf: Vec<u8>,
        tx_credit: u32,
        rx_consumed: u32,
    },
}

fn pump_tunnel_rx(tun: &mut TunnelSession, out_frames: &mut Vec<Vec<u8>>) -> Result<bool, i64> {
    let s = st();
    let mut did = false;
    loop {
        let r = sys5(
            SYS_TCP_RECV,
            tun.conn_h,
            s.io_buf.as_mut_ptr() as u64,
            s.io_buf.len() as u64,
            0,
            0,
        );
        if r == E_CANCELED {
            return Err(E_CANCELED);
        }
        if r == E_WOULDBLOCK {
            break;
        }
        if r <= 0 {
            return Err(-8);
        }
        did = true;
        tun.rx_buf.extend_from_slice(&s.io_buf[..r as usize]);
        if tun.rx_buf.len() > 64 * 1024 {
            return Err(-9);
        }
    }
    while tun.rx_buf.len() >= 2 {
        let ct_len = u16::from_le_bytes([tun.rx_buf[0], tun.rx_buf[1]]) as usize;
        if ct_len < 17 || ct_len > MAX_RELAY_FRAME + 16 {
            return Err(-5);
        }
        if tun.rx_buf.len() < 2 + ct_len {
            break;
        }
        let Some(pt) = tun.rx.decrypt(&[], &tun.rx_buf[2..2 + ct_len]) else {
            return Err(-1);
        };
        tun.rx_buf.drain(..2 + ct_len);
        out_frames.push(pt);
        did = true;
    }
    Ok(did)
}

fn try_accept_edge_tunnel(l4401: u64, last_epoch: &mut u64) -> Result<Option<(TunnelSession, RegisteredDomains)>, i64> {
    let mut peer = [0u8; 8];
    let ch = sys5(SYS_TCP_ACCEPT, l4401, peer.as_mut_ptr() as u64, 0, 0, 0);
    if ch == E_CANCELED {
        return Err(E_CANCELED);
    }
    if ch < 0 {
        return Ok(None);
    }
    accept_edge_tunnel_conn(ch as u64, last_epoch)
}

fn accept_edge_tunnel_conn(conn_h: u64, last_epoch: &mut u64) -> Result<Option<(TunnelSession, RegisteredDomains)>, i64> {
    let deadline = clock_ns().saturating_add(3_000_000_000);

    let mut prefix = [0u8; 10];
    if recv_exact(conn_h, &mut prefix, deadline).is_err() {
        let _ = sys5(SYS_TCP_CLOSE, conn_h, 1, 0, 0, 0);
        return Ok(None);
    }
    let session_epoch = u64::from_le_bytes([
        prefix[0], prefix[1], prefix[2], prefix[3], prefix[4], prefix[5], prefix[6], prefix[7],
    ]);
    let m1_len = u16::from_le_bytes([prefix[8], prefix[9]]) as usize;
    if !(32..=256).contains(&m1_len) {
        let _ = sys5(SYS_TCP_CLOSE, conn_h, 1, 0, 0, 0);
        return Ok(None);
    }
    let mut m1 = [0u8; 256];
    if recv_exact(conn_h, &mut m1[..m1_len], deadline).is_err() {
        let _ = sys5(SYS_TCP_CLOSE, conn_h, 1, 0, 0, 0);
        return Ok(None);
    }

    let Some(mut eph) = random_32() else {
        puts(b"[afri-relay] edge RNG fail-closed\n");
        let _ = sys5(SYS_TCP_CLOSE, conn_h, 1, 0, 0, 0);
        return Err(E_NOSOURCE);
    };
    let prologue = build_prologue(session_epoch);
    let s = st();
    let mut hs = Handshake::kk_responder(s.node_sk, eph, s.peer_pk, &prologue);
    eph.zeroize();
    let mut tmp = Vec::new();
    if hs.read_message(&m1[..m1_len], &mut tmp).is_err() {
        let own_pk = mesh_noise::public_key(&s.node_sk);
        puts(b"[afri-relay] edge noise kk msg1 rejected epoch=");
        put_u64(session_epoch);
        puts(b" len=");
        put_u64(m1_len as u64);
        puts(b" own=");
        for i in 0..4 { put_hex_byte(own_pk[i]); }
        puts(b" peer=");
        for i in 0..4 { put_hex_byte(s.peer_pk[i]); }
        puts(b" m1=");
        for i in 0..4 { put_hex_byte(m1[i]); }
        puts(b"\n");
        let _ = sys5(SYS_TCP_CLOSE, conn_h, 1, 0, 0, 0);
        return Ok(None);
    }
    let mut m2 = Vec::new();
    if hs.write_message(&[], &mut m2).is_err() || m2.len() > u16::MAX as usize {
        let _ = sys5(SYS_TCP_CLOSE, conn_h, 1, 0, 0, 0);
        return Ok(None);
    }
    let m2_hdr = (m2.len() as u16).to_le_bytes();
    if send_all(conn_h, &m2_hdr).is_err() || send_all(conn_h, &m2).is_err() {
        let _ = sys5(SYS_TCP_CLOSE, conn_h, 1, 0, 0, 0);
        return Ok(None);
    }
    let (mut tx, rx) = hs.split();

    if session_epoch == 0 || session_epoch <= *last_epoch {
        puts(b"[afri-relay] edge close reason=0x08 StaleEpoch\n");
        send_close_frame(conn_h, &mut tx, CLOSE_STALE_EPOCH);
        let _ = sys5(SYS_TCP_CLOSE, conn_h, 0, 0, 0, 0);
        return Ok(None);
    }

    let mut tun = TunnelSession {
        conn_h,
        tx,
        rx,
        rx_buf: Vec::new(),
        last_ping_ns: clock_ns(),
        ping_seq: 1,
    };

    // Wait for RELAY_REGISTER frame.
    let mut reg_ok: Option<RegisteredDomains> = None;
    let reg_deadline = clock_ns().saturating_add(2_000_000_000);
    while clock_ns() < reg_deadline {
        let mut frames = Vec::new();
        match pump_tunnel_rx(&mut tun, &mut frames) {
            Ok(_) => {
                if let Some(pt) = frames.into_iter().next() {
                    if let Ok(RelayFrame::Register {
                        session_epoch: reg_epoch,
                        caps_bitmap,
                        n_domains,
                        domains_tlv,
                    }) = decode_relay_frame(&pt)
                    {
                        if reg_epoch != session_epoch || reg_epoch <= *last_epoch {
                            puts(b"[afri-relay] edge close reason=0x08 StaleEpoch\n");
                            send_close_frame(tun.conn_h, &mut tun.tx, CLOSE_STALE_EPOCH);
                            let _ = sys5(SYS_TCP_CLOSE, tun.conn_h, 0, 0, 0, 0);
                            return Ok(None);
                        }
                        let peer_pk = st().peer_pk;
                        let mut rd = RegisteredDomains::new();
                        rd.caps = caps_bitmap;
                        let mut all_ok = n_domains > 0;
                        let peer_acl = &st().acl;
                        for dom in iter_register_domains(n_domains, domains_tlv) {
                            if !peer_acl.permits(&peer_pk, dom) || rd.count >= 16 {
                                all_ok = false;
                                break;
                            }
                            let mut norm = [0u8; MAX_HOST_LEN];
                            let Some(dn) = normalize_hostname(dom, &mut norm) else {
                                all_ok = false;
                                break;
                            };
                            rd.domains[rd.count][..dn].copy_from_slice(&norm[..dn]);
                            rd.lens[rd.count] = dn as u8;
                            rd.count += 1;
                        }
                        if !all_ok || rd.count != n_domains as usize {
                            puts(b"[afri-relay] edge close reason=0x07 UnauthorizedDomain\n");
                            send_close_frame(tun.conn_h, &mut tun.tx, CLOSE_UNAUTHORIZED_DOMAIN);
                            let _ = sys5(SYS_TCP_CLOSE, tun.conn_h, 0, 0, 0, 0);
                            return Ok(None);
                        }
                        reg_ok = Some(rd);
                    } else {
                        send_close_frame(tun.conn_h, &mut tun.tx, CLOSE_NOISE_FAILURE);
                        let _ = sys5(SYS_TCP_CLOSE, tun.conn_h, 0, 0, 0, 0);
                        return Ok(None);
                    }
                    break;
                }
            }
            Err(E_CANCELED) => {
                let _ = sys5(SYS_TCP_CLOSE, tun.conn_h, 1, 0, 0, 0);
                return Err(E_CANCELED);
            }
            Err(_) => {
                let _ = sys5(SYS_TCP_CLOSE, tun.conn_h, 1, 0, 0, 0);
                return Ok(None);
            }
        }
        // Brief poll yield using accept or short recv on tun socket.
        let io = &mut st().io_buf;
        let r = sys5(SYS_TCP_RECV, tun.conn_h, io.as_mut_ptr() as u64, io.len() as u64, 5, 0);
        if r == E_CANCELED {
            let _ = sys5(SYS_TCP_CLOSE, tun.conn_h, 1, 0, 0, 0);
            return Err(E_CANCELED);
        }
        if r > 0 {
            tun.rx_buf.extend_from_slice(&io[..r as usize]);
        } else if r == 0 {
            let _ = sys5(SYS_TCP_CLOSE, tun.conn_h, 1, 0, 0, 0);
            return Ok(None);
        }
    }

    let Some(rd) = reg_ok else {
        let _ = sys5(SYS_TCP_CLOSE, tun.conn_h, 1, 0, 0, 0);
        return Ok(None);
    };
    *last_epoch = session_epoch;
    let _ = write_epoch(session_epoch);
    puts(b"[afri-relay] edge tunnel established epoch=");
    put_u64(session_epoch);
    puts(b" domains=");
    put_u64(rd.count as u64);
    puts(b"\n");
    Ok(Some((tun, rd)))
}

fn close_all_streams(streams: &mut [EdgeStream]) {
    for slot in streams.iter_mut() {
        if let EdgeStream::Active { conn_h, .. } = slot {
            let _ = sys5(SYS_TCP_CLOSE, *conn_h, 1, 0, 0, 0);
        }
        *slot = EdgeStream::Free;
    }
}

fn edge_main() -> u64 {
    if !load_keys_and_acl(1) {
        puts(b"[afri-relay] edge missing node.sk, peer.pk, or acl.txt\n");
        return 1;
    }
    let l4401 = sys5(SYS_TCP_LISTEN, H_NET, 4401, 4, 0, 0);
    let l443 = sys5(SYS_TCP_LISTEN, H_NET, 443, 8, 0, 0);
    let l80 = sys5(SYS_TCP_LISTEN, H_NET, 80, 8, 0, 0);
    if l4401 < 0 || l443 < 0 || l80 < 0 {
        puts(b"[afri-relay] edge listen failed\n");
        if l4401 >= 0 { let _ = sys5(SYS_TCP_CLOSE, l4401 as u64, 0, 0, 0, 0); }
        if l443 >= 0 { let _ = sys5(SYS_TCP_CLOSE, l443 as u64, 0, 0, 0, 0); }
        if l80 >= 0 { let _ = sys5(SYS_TCP_CLOSE, l80 as u64, 0, 0, 0, 0); }
        return 1;
    }
    puts(b"[afri-relay] edge listening :443 :80 :4401 (0 TLS keys, 0 HTTP plaintext)\n");

    let mut last_epoch = read_epoch();
    let mut tunnel: Option<TunnelSession> = None;
    let mut registered: Option<RegisteredDomains> = None;
    let mut grace_until_ns: u64 = 0;
    let mut next_stream_id: u32 = 1;
    let mut streams: Vec<EdgeStream> = Vec::with_capacity(MAX_TUNNEL_STREAMS);
    for _ in 0..MAX_TUNNEL_STREAMS {
        streams.push(EdgeStream::Free);
    }

    let mut peer = [0u8; 8];
    loop {
        let mut busy = false;
        match try_accept_edge_tunnel(l4401 as u64, &mut last_epoch) {
            Ok(Some((new_tun, new_rd))) => {
                if let Some(old) = tunnel.take() {
                    let _ = sys5(SYS_TCP_CLOSE, old.conn_h, 0, 0, 0, 0);
                }
                close_all_streams(&mut streams);
                tunnel = Some(new_tun);
                registered = Some(new_rd);
                grace_until_ns = 0;
                busy = true;
            }
            Ok(None) => {}
            Err(E_CANCELED) => break,
            Err(_) => break,
        }

        let now = clock_ns();
        if tunnel.is_none() && grace_until_ns != 0 && now >= grace_until_ns {
            registered = None;
            grace_until_ns = 0;
            close_all_streams(&mut streams);
        }

        if let Some(tun) = tunnel.as_mut() {
            let mut frames = Vec::new();
            match pump_tunnel_rx(tun, &mut frames) {
                Ok(did) => {
                    if did {
                        busy = true;
                    }
                    for pt in frames {
                        match decode_relay_frame(&pt) {
                            Ok(RelayFrame::Data { stream_id, data }) => {
                                if let Some(EdgeStream::Active { conn_h, .. }) = streams.iter_mut().find(|s| {
                                    matches!(s, EdgeStream::Active { stream_id: sid, .. } if *sid == stream_id)
                                }) {
                                    if send_all(*conn_h, data).is_err() {
                                        let _ = sys5(SYS_TCP_CLOSE, *conn_h, 1, 0, 0, 0);
                                        if let Some(sl) = streams.iter_mut().find(|s| {
                                            matches!(s, EdgeStream::Active { stream_id: sid, .. } if *sid == stream_id)
                                        }) {
                                            *sl = EdgeStream::Free;
                                        }
                                        let mut cbuf = [0u8; 8];
                                        if let Some(n) = encode_stream_close(stream_id, STREAM_CLOSE_RESET, &mut cbuf) {
                                            let _ = send_tunnel_cipher(tun.conn_h, &mut tun.tx, &cbuf[..n]);
                                        }
                                    } else if let Some(EdgeStream::Active { rx_consumed, .. }) = streams.iter_mut().find(|s| {
                                        matches!(s, EdgeStream::Active { stream_id: sid, .. } if *sid == stream_id)
                                    }) {
                                        *rx_consumed = rx_consumed.saturating_add(data.len() as u32);
                                        if *rx_consumed >= 16384 {
                                            let grant = *rx_consumed;
                                            *rx_consumed = 0;
                                            let mut wbuf = [0u8; 16];
                                            if let Some(n) = encode_window(stream_id, grant, &mut wbuf) {
                                                let _ = send_tunnel_cipher(tun.conn_h, &mut tun.tx, &wbuf[..n]);
                                            }
                                        }
                                    }
                                }
                            }
                            Ok(RelayFrame::Window { stream_id, credit_bytes }) => {
                                if let Some(EdgeStream::Active { tx_credit, .. }) = streams.iter_mut().find(|s| {
                                    matches!(s, EdgeStream::Active { stream_id: sid, .. } if *sid == stream_id)
                                }) {
                                    *tx_credit = tx_credit.saturating_add(credit_bytes);
                                }
                            }
                            Ok(RelayFrame::StreamClose { stream_id, .. }) => {
                                if let Some(sl) = streams.iter_mut().find(|s| {
                                    matches!(s, EdgeStream::Active { stream_id: sid, .. } if *sid == stream_id)
                                }) {
                                    if let EdgeStream::Active { conn_h, .. } = sl {
                                        let _ = sys5(SYS_TCP_CLOSE, *conn_h, 0, 0, 0, 0);
                                    }
                                    *sl = EdgeStream::Free;
                                }
                            }
                            Ok(RelayFrame::Ping { seq, .. }) => {
                                let mut pbuf = [0u8; 24];
                                if let Some(n) = encode_ping(true, seq, now / 1_000_000, &mut pbuf) {
                                    let _ = send_tunnel_cipher(tun.conn_h, &mut tun.tx, &pbuf[..n]);
                                }
                            }
                            Ok(RelayFrame::Close { reason }) => {
                                puts(b"[afri-relay] edge peer closed tunnel reason=0x");
                                put_hex_byte(reason);
                                puts(b"\n");
                                let _ = sys5(SYS_TCP_CLOSE, tun.conn_h, 0, 0, 0, 0);
                                tunnel = None;
                                grace_until_ns = now.saturating_add(HANDOVER_GRACE_NS);
                                break;
                            }
                            _ => {}
                        }
                    }
                    if let Some(tun) = tunnel.as_mut() {
                        if now.saturating_sub(tun.last_ping_ns) >= PING_INTERVAL_NS {
                            let mut pbuf = [0u8; 24];
                            let seq = tun.ping_seq;
                            tun.ping_seq = tun.ping_seq.wrapping_add(1);
                            tun.last_ping_ns = now;
                            if let Some(n) = encode_ping(false, seq, now / 1_000_000, &mut pbuf) {
                                let _ = send_tunnel_cipher(tun.conn_h, &mut tun.tx, &pbuf[..n]);
                            }
                        }
                    }
                }
                Err(E_CANCELED) => break,
                Err(_) => {
                    let _ = sys5(SYS_TCP_CLOSE, tun.conn_h, 1, 0, 0, 0);
                    tunnel = None;
                    grace_until_ns = now.saturating_add(HANDOVER_GRACE_NS);
                    puts(b"[afri-relay] edge tunnel dropped; 25s handover grace active\n");
                }
            }
        }

        if tunnel.is_some() && registered.is_some() {
            for (l_h, is_tls) in [(l443 as u64, true), (l80 as u64, false)] {
                if let Some(free_slot) = streams.iter_mut().find(|s| matches!(s, EdgeStream::Free)) {
                    let c = sys5(SYS_TCP_ACCEPT, l_h, peer.as_mut_ptr() as u64, 0, 0, 0);
                    if c == E_CANCELED {
                        for s in streams.iter_mut() {
                            if let EdgeStream::Active { conn_h, .. } = s {
                                let _ = sys5(SYS_TCP_CLOSE, *conn_h, 1, 0, 0, 0);
                            }
                        }
                        if let Some(t) = tunnel.take() {
                            let _ = sys5(SYS_TCP_CLOSE, t.conn_h, 0, 0, 0, 0);
                        }
                        let _ = sys5(SYS_TCP_CLOSE, l4401 as u64, 0, 0, 0, 0);
                        let _ = sys5(SYS_TCP_CLOSE, l443 as u64, 0, 0, 0, 0);
                        let _ = sys5(SYS_TCP_CLOSE, l80 as u64, 0, 0, 0, 0);
                        return 0;
                    }
                    if c >= 0 {
                        let sid = next_stream_id;
                        next_stream_id = next_stream_id.wrapping_add(1).max(1);
                        *free_slot = EdgeStream::Active {
                            stream_id: sid,
                            conn_h: c as u64,
                            is_tls,
                            opened: false,
                            deadline_ns: now.saturating_add(SLOWLORIS_DEADLINE_NS),
                            init_buf: Vec::new(),
                            tx_credit: DEFAULT_INIT_WINDOW,
                            rx_consumed: 0,
                        };
                        busy = true;
                    }
                }
            }
        }

        let s_io = st();
        for slot in streams.iter_mut() {
            let EdgeStream::Active {
                stream_id,
                conn_h,
                is_tls,
                opened,
                deadline_ns,
                init_buf,
                tx_credit,
                ..
            } = slot else {
                continue;
            };
            if !*opened {
                if now >= *deadline_ns {
                    let _ = sys5(SYS_TCP_CLOSE, *conn_h, 1, 0, 0, 0);
                    *slot = EdgeStream::Free;
                    continue;
                }
                let r = sys5(SYS_TCP_RECV, *conn_h, s_io.io_buf.as_mut_ptr() as u64, 4096, 0, 0);
                if r == E_CANCELED {
                    break;
                }
                if r > 0 {
                    busy = true;
                    let take = (4096 - init_buf.len()).min(r as usize);
                    init_buf.extend_from_slice(&s_io.io_buf[..take]);
                } else if r != E_WOULDBLOCK {
                    let _ = sys5(SYS_TCP_CLOSE, *conn_h, 0, 0, 0, 0);
                    *slot = EdgeStream::Free;
                    continue;
                }
                if init_buf.is_empty() {
                    continue;
                }
                let (Some(tun), Some(reg)) = (tunnel.as_mut(), registered.as_ref()) else {
                    continue;
                };
                if *is_tls {
                    match parse_tls_sni(init_buf) {
                        SniVerdict::Forward { host, host_len, .. } => {
                            let hslice = &host[..host_len as usize];
                            if !reg.matches(hslice) {
                                puts(b"[afri-relay] edge drop unknown sni\n");
                                let _ = sys5(SYS_TCP_CLOSE, *conn_h, 1, 0, 0, 0);
                                *slot = EdgeStream::Free;
                                continue;
                            }
                            let mut obuf = [0u8; 320];
                            let mut open_ok = false;
                            if let Some(n) = encode_open(*stream_id, PROTO_TLS_443, 443, DEFAULT_INIT_WINDOW, hslice, &mut obuf) {
                                open_ok = send_tunnel_cipher(tun.conn_h, &mut tun.tx, &obuf[..n]).is_ok();
                            }
                            if open_ok {
                                let send_len = init_buf.len();
                                if let Some(dn) = encode_data(*stream_id, init_buf, &mut s_io.pt_buf) {
                                    if send_tunnel_cipher(tun.conn_h, &mut tun.tx, &s_io.pt_buf[..dn]).is_ok() {
                                        *tx_credit = tx_credit.saturating_sub(send_len as u32);
                                        *opened = true;
                                        *init_buf = Vec::new();
                                        continue;
                                    }
                                }
                            }
                            let _ = sys5(SYS_TCP_CLOSE, *conn_h, 1, 0, 0, 0);
                            *slot = EdgeStream::Free;
                        }
                        SniVerdict::NeedMore => {
                            if init_buf.len() >= 4096 {
                                let _ = sys5(SYS_TCP_CLOSE, *conn_h, 1, 0, 0, 0);
                                *slot = EdgeStream::Free;
                            }
                        }
                        SniVerdict::Drop => {
                            let _ = sys5(SYS_TCP_CLOSE, *conn_h, 1, 0, 0, 0);
                            *slot = EdgeStream::Free;
                        }
                    }
                } else {
                    match classify_http_80(init_buf) {
                        Http80Verdict::AcmeChallenge { host, host_len, .. } => {
                            let hslice = &host[..host_len as usize];
                            if !reg.matches(hslice) || (reg.caps & CAP_BIT_ACME_80) == 0 {
                                let _ = sys5(SYS_TCP_CLOSE, *conn_h, 1, 0, 0, 0);
                                *slot = EdgeStream::Free;
                                continue;
                            }
                            let mut obuf = [0u8; 320];
                            if let Some(n) = encode_open(*stream_id, PROTO_HTTP_80_ACME, 80, DEFAULT_INIT_WINDOW, hslice, &mut obuf) {
                                if send_tunnel_cipher(tun.conn_h, &mut tun.tx, &obuf[..n]).is_ok() {
                                    let send_len = init_buf.len();
                                    if let Some(dn) = encode_data(*stream_id, init_buf, &mut s_io.pt_buf) {
                                        if send_tunnel_cipher(tun.conn_h, &mut tun.tx, &s_io.pt_buf[..dn]).is_ok() {
                                            *tx_credit = tx_credit.saturating_sub(send_len as u32);
                                            *opened = true;
                                            *init_buf = Vec::new();
                                            continue;
                                        }
                                    }
                                }
                            }
                            let _ = sys5(SYS_TCP_CLOSE, *conn_h, 1, 0, 0, 0);
                            *slot = EdgeStream::Free;
                        }
                        Http80Verdict::RedirectHttps { host, host_len, path, path_len } => {
                            let hslice = &host[..host_len as usize];
                            if reg.matches(hslice) {
                                let mut rbuf = [0u8; 768];
                                if let Some(rn) = format_https_redirect(hslice, &path[..path_len as usize], &mut rbuf) {
                                    let _ = send_all(*conn_h, &rbuf[..rn]);
                                }
                            }
                            let _ = sys5(SYS_TCP_CLOSE, *conn_h, 0, 0, 0, 0);
                            *slot = EdgeStream::Free;
                        }
                        Http80Verdict::NeedMore => {
                            if init_buf.len() >= 4096 {
                                let _ = sys5(SYS_TCP_CLOSE, *conn_h, 1, 0, 0, 0);
                                *slot = EdgeStream::Free;
                            }
                        }
                        Http80Verdict::Drop => {
                            let _ = sys5(SYS_TCP_CLOSE, *conn_h, 1, 0, 0, 0);
                            *slot = EdgeStream::Free;
                        }
                    }
                }
                continue;
            }

            if *tx_credit == 0 {
                continue;
            }
            let Some(tun) = tunnel.as_mut() else {
                continue;
            };
            let max_read = (*tx_credit as usize).min(4096);
            let r = sys5(SYS_TCP_RECV, *conn_h, s_io.io_buf.as_mut_ptr() as u64, max_read as u64, 0, 0);
            if r == E_CANCELED {
                break;
            }
            if r > 0 {
                busy = true;
                let n = r as usize;
                if let Some(fn_len) = encode_data(*stream_id, &s_io.io_buf[..n], &mut s_io.pt_buf) {
                    if send_tunnel_cipher(tun.conn_h, &mut tun.tx, &s_io.pt_buf[..fn_len]).is_ok() {
                        *tx_credit = tx_credit.saturating_sub(n as u32);
                        continue;
                    }
                }
                let _ = sys5(SYS_TCP_CLOSE, *conn_h, 1, 0, 0, 0);
                *slot = EdgeStream::Free;
            } else if r != E_WOULDBLOCK {
                let mut cbuf = [0u8; 8];
                if let Some(cn) = encode_stream_close(*stream_id, STREAM_CLOSE_EOF, &mut cbuf) {
                    let _ = send_tunnel_cipher(tun.conn_h, &mut tun.tx, &cbuf[..cn]);
                }
                let _ = sys5(SYS_TCP_CLOSE, *conn_h, 0, 0, 0, 0);
                *slot = EdgeStream::Free;
            }
        }

        if !busy {
            if let Some(tun) = tunnel.as_mut() {
                let r = sys5(
                    SYS_TCP_RECV,
                    tun.conn_h,
                    s_io.io_buf.as_mut_ptr() as u64,
                    s_io.io_buf.len() as u64,
                    5,
                    0,
                );
                if r == E_CANCELED {
                    break;
                }
                if r > 0 {
                    tun.rx_buf.extend_from_slice(&s_io.io_buf[..r as usize]);
                } else if r != E_WOULDBLOCK {
                    let _ = sys5(SYS_TCP_CLOSE, tun.conn_h, 1, 0, 0, 0);
                    tunnel = None;
                    grace_until_ns = clock_ns().saturating_add(HANDOVER_GRACE_NS);
                    puts(b"[afri-relay] edge tunnel dropped; 25s handover grace active\n");
                }
            } else {
                let c = sys5(SYS_TCP_ACCEPT, l4401 as u64, peer.as_mut_ptr() as u64, 5, 0, 0);
                if c == E_CANCELED {
                    break;
                }
                if c >= 0 {
                    match accept_edge_tunnel_conn(c as u64, &mut last_epoch) {
                        Ok(Some((new_tun, new_rd))) => {
                            close_all_streams(&mut streams);
                            tunnel = Some(new_tun);
                            registered = Some(new_rd);
                            grace_until_ns = 0;
                        }
                        Ok(None) => {}
                        Err(_) => break,
                    }
                }
            }
        }
    }

    for slot in streams.iter_mut() {
        if let EdgeStream::Active { conn_h, .. } = slot {
            let _ = sys5(SYS_TCP_CLOSE, *conn_h, 0, 0, 0, 0);
        }
    }
    if let Some(tun) = tunnel.take() {
        let _ = sys5(SYS_TCP_CLOSE, tun.conn_h, 0, 0, 0, 0);
    }
    let _ = sys5(SYS_TCP_CLOSE, l4401 as u64, 0, 0, 0, 0);
    let _ = sys5(SYS_TCP_CLOSE, l443 as u64, 0, 0, 0, 0);
    let _ = sys5(SYS_TCP_CLOSE, l80 as u64, 0, 0, 0, 0);
    puts(b"[afri-relay] edge exit 0\n");
    0
}

enum ConnStream {
    Free,
    Active {
        stream_id: u32,
        local_h: u64,
        tx_credit: u32,
        rx_consumed: u32,
    },
}

fn load_connector_domains<'a>(out: &mut [&'a [u8]; 16], raw: &'a [u8]) -> usize {
    let mut cnt = 0usize;
    for tok in raw.split(|&b| matches!(b, b'\n' | b'\r' | b',' | b' ' | b'\t')) {
        let t = trim_ascii(tok);
        if !t.is_empty() && !t.starts_with(b"#") && cnt < 16 {
            out[cnt] = t;
            cnt += 1;
        }
    }
    cnt
}

fn connector_main(cfg: &RelayConfig) -> u64 {
    if !load_keys_and_acl(2) {
        puts(b"[afri-relay] connector missing node.sk or peer.pk\n");
        return 1;
    }
    let s = st();
    let Some(dn) = vfs_read_whole(H_RELAY, b"domains.txt", &mut s.dom_buf) else {
        puts(b"[afri-relay] connector missing domains.txt\n");
        return 1;
    };
    let mut epoch = read_epoch();
    let relay_ip_be = u32::from_be_bytes(cfg.relay_ip) as u64;
    let local_ip_be = u32::from_be_bytes(cfg.local_ip) as u64;

    puts(b"[afri-relay] connector starting\n");
    loop {
        epoch = epoch.saturating_add(1);
        let _ = write_epoch(epoch);

        let th = sys5(SYS_TCP_DIAL, H_NET, relay_ip_be, cfg.relay_port as u64, 3000, 0);
        if th == E_CANCELED {
            break;
        }
        if th < 0 {
            puts(b"[afri-relay] connector dial failed, retrying\n");
            continue;
        }
        let tun_h = th as u64;
        let Some(mut eph) = random_32() else {
            puts(b"[afri-relay] connector RNG fail-closed\n");
            let _ = sys5(SYS_TCP_CLOSE, tun_h, 1, 0, 0, 0);
            return 1;
        };
        let prologue = build_prologue(epoch);
        let mut hs = Handshake::kk_initiator(st().node_sk, eph, st().peer_pk, &prologue);
        eph.zeroize();
        let mut m1 = Vec::new();
        if hs.write_message(&[], &mut m1).is_err() || m1.len() > u16::MAX as usize {
            let _ = sys5(SYS_TCP_CLOSE, tun_h, 1, 0, 0, 0);
            return 1;
        }
        let mut prefix = [0u8; 10];
        prefix[..8].copy_from_slice(&epoch.to_le_bytes());
        prefix[8..10].copy_from_slice(&(m1.len() as u16).to_le_bytes());
        if send_all(tun_h, &prefix).is_err() || send_all(tun_h, &m1).is_err() {
            puts(b"[afri-relay] connector m1 send err\n");
            let _ = sys5(SYS_TCP_CLOSE, tun_h, 1, 0, 0, 0);
            continue;
        }
        let mut m2_hdr = [0u8; 2];
        let hs_deadline = clock_ns().saturating_add(3_000_000_000);
        if recv_exact(tun_h, &mut m2_hdr, hs_deadline).is_err() {
            puts(b"[afri-relay] connector m2 hdr err\n");
            let _ = sys5(SYS_TCP_CLOSE, tun_h, 1, 0, 0, 0);
            continue;
        }
        let m2_len = u16::from_le_bytes(m2_hdr) as usize;
        if !(32..=256).contains(&m2_len) {
            puts(b"[afri-relay] connector m2 bad len\n");
            let _ = sys5(SYS_TCP_CLOSE, tun_h, 1, 0, 0, 0);
            continue;
        }
        let mut m2 = [0u8; 256];
        if recv_exact(tun_h, &mut m2[..m2_len], hs_deadline).is_err() {
            puts(b"[afri-relay] connector m2 body err\n");
            let _ = sys5(SYS_TCP_CLOSE, tun_h, 1, 0, 0, 0);
            continue;
        }
        let mut tmp = Vec::new();
        if hs.read_message(&m2[..m2_len], &mut tmp).is_err() || !hs.is_finished() {
            puts(b"[afri-relay] connector m2 read err\n");
            let _ = sys5(SYS_TCP_CLOSE, tun_h, 1, 0, 0, 0);
            continue;
        }
        let (tx, rx) = hs.split();
        let mut tun = TunnelSession {
            conn_h: tun_h,
            tx,
            rx,
            rx_buf: Vec::new(),
            last_ping_ns: clock_ns(),
            ping_seq: 1,
        };

        let mut dom_slices: [&[u8]; 16] = [&[]; 16];
        let dcnt = load_connector_domains(&mut dom_slices, &st().dom_buf[..dn]);
        let mut rbuf = [0u8; MAX_RELAY_FRAME];
        let Some(rn) = encode_register(epoch, CAP_BIT_HTTPS_443 | CAP_BIT_ACME_80, &dom_slices[..dcnt], &mut rbuf) else {
            let _ = sys5(SYS_TCP_CLOSE, tun.conn_h, 1, 0, 0, 0);
            return 1;
        };
        if send_tunnel_cipher(tun.conn_h, &mut tun.tx, &rbuf[..rn]).is_err() {
            let _ = sys5(SYS_TCP_CLOSE, tun.conn_h, 1, 0, 0, 0);
            continue;
        }
        puts(b"[afri-relay] connector tunnel registered epoch=");
        put_u64(epoch);
        puts(b"\n");

        let mut streams: Vec<ConnStream> = Vec::with_capacity(MAX_TUNNEL_STREAMS);
        for _ in 0..MAX_TUNNEL_STREAMS {
            streams.push(ConnStream::Free);
        }
        let mut fatal_reject = false;
        let mut canceled = false;

        loop {
            let mut busy = false;
            let mut frames = Vec::new();
            match pump_tunnel_rx(&mut tun, &mut frames) {
                Ok(did) => {
                    if did {
                        busy = true;
                    }
                    let now = clock_ns();
                    for pt in frames {
                        match decode_relay_frame(&pt) {
                            Ok(RelayFrame::Open { stream_id, dst_port, init_window, .. }) => {
                                if let Some(slot) = streams.iter_mut().find(|s| matches!(s, ConnStream::Free)) {
                                    let lh = sys5(SYS_TCP_DIAL, H_NET, local_ip_be, dst_port as u64, 2000, 0);
                                    if lh >= 0 {
                                        *slot = ConnStream::Active {
                                            stream_id,
                                            local_h: lh as u64,
                                            tx_credit: init_window,
                                            rx_consumed: 0,
                                        };
                                    } else {
                                        let mut cbuf = [0u8; 8];
                                        if let Some(cn) = encode_stream_close(stream_id, STREAM_CLOSE_RESET, &mut cbuf) {
                                            let _ = send_tunnel_cipher(tun.conn_h, &mut tun.tx, &cbuf[..cn]);
                                        }
                                    }
                                } else {
                                    let mut cbuf = [0u8; 8];
                                    if let Some(cn) = encode_stream_close(stream_id, STREAM_CLOSE_TIMEOUT, &mut cbuf) {
                                        let _ = send_tunnel_cipher(tun.conn_h, &mut tun.tx, &cbuf[..cn]);
                                    }
                                }
                            }
                            Ok(RelayFrame::Data { stream_id, data }) => {
                                if let Some(ConnStream::Active { local_h, rx_consumed, .. }) = streams.iter_mut().find(|s| {
                                    matches!(s, ConnStream::Active { stream_id: sid, .. } if *sid == stream_id)
                                }) {
                                    if send_all(*local_h, data).is_err() {
                                        let _ = sys5(SYS_TCP_CLOSE, *local_h, 1, 0, 0, 0);
                                        if let Some(sl) = streams.iter_mut().find(|s| {
                                            matches!(s, ConnStream::Active { stream_id: sid, .. } if *sid == stream_id)
                                        }) {
                                            *sl = ConnStream::Free;
                                        }
                                        let mut cbuf = [0u8; 8];
                                        if let Some(cn) = encode_stream_close(stream_id, STREAM_CLOSE_RESET, &mut cbuf) {
                                            let _ = send_tunnel_cipher(tun.conn_h, &mut tun.tx, &cbuf[..cn]);
                                        }
                                    } else {
                                        *rx_consumed = rx_consumed.saturating_add(data.len() as u32);
                                        if *rx_consumed >= 16384 {
                                            let grant = *rx_consumed;
                                            *rx_consumed = 0;
                                            let mut wbuf = [0u8; 16];
                                            if let Some(wn) = encode_window(stream_id, grant, &mut wbuf) {
                                                let _ = send_tunnel_cipher(tun.conn_h, &mut tun.tx, &wbuf[..wn]);
                                            }
                                        }
                                    }
                                }
                            }
                            Ok(RelayFrame::Window { stream_id, credit_bytes }) => {
                                if let Some(ConnStream::Active { tx_credit, .. }) = streams.iter_mut().find(|s| {
                                    matches!(s, ConnStream::Active { stream_id: sid, .. } if *sid == stream_id)
                                }) {
                                    *tx_credit = tx_credit.saturating_add(credit_bytes);
                                }
                            }
                            Ok(RelayFrame::StreamClose { stream_id, .. }) => {
                                if let Some(sl) = streams.iter_mut().find(|s| {
                                    matches!(s, ConnStream::Active { stream_id: sid, .. } if *sid == stream_id)
                                }) {
                                    if let ConnStream::Active { local_h, .. } = sl {
                                        let _ = sys5(SYS_TCP_CLOSE, *local_h, 0, 0, 0, 0);
                                    }
                                    *sl = ConnStream::Free;
                                }
                            }
                            Ok(RelayFrame::Ping { seq, .. }) => {
                                let mut pbuf = [0u8; 24];
                                if let Some(n) = encode_ping(true, seq, now / 1_000_000, &mut pbuf) {
                                    let _ = send_tunnel_cipher(tun.conn_h, &mut tun.tx, &pbuf[..n]);
                                }
                            }
                            Ok(RelayFrame::Close { reason }) => {
                                puts(b"[afri-relay] connector close reason=0x");
                                put_hex_byte(reason);
                                puts(b"\n");
                                if reason == CLOSE_UNAUTHORIZED_DOMAIN || reason == CLOSE_STALE_EPOCH {
                                    fatal_reject = true;
                                }
                                break;
                            }
                            _ => {}
                        }
                    }
                    if fatal_reject {
                        break;
                    }
                    if now.saturating_sub(tun.last_ping_ns) >= PING_INTERVAL_NS {
                        let mut pbuf = [0u8; 24];
                        let seq = tun.ping_seq;
                        tun.ping_seq = tun.ping_seq.wrapping_add(1);
                        tun.last_ping_ns = now;
                        if let Some(n) = encode_ping(false, seq, now / 1_000_000, &mut pbuf) {
                            let _ = send_tunnel_cipher(tun.conn_h, &mut tun.tx, &pbuf[..n]);
                        }
                    }
                }
                Err(E_CANCELED) => {
                    canceled = true;
                    break;
                }
                Err(_) => break,
            }

            let s_io = st();
            for slot in streams.iter_mut() {
                let ConnStream::Active { stream_id, local_h, tx_credit, .. } = slot else {
                    continue;
                };
                if *tx_credit == 0 {
                    continue;
                }
                let max_read = (*tx_credit as usize).min(4096);
                let r = sys5(SYS_TCP_RECV, *local_h, s_io.io_buf.as_mut_ptr() as u64, max_read as u64, 0, 0);
                if r == E_CANCELED {
                    canceled = true;
                    break;
                }
                if r > 0 {
                    busy = true;
                    let n = r as usize;
                    if let Some(fn_len) = encode_data(*stream_id, &s_io.io_buf[..n], &mut s_io.pt_buf) {
                        if send_tunnel_cipher(tun.conn_h, &mut tun.tx, &s_io.pt_buf[..fn_len]).is_ok() {
                            *tx_credit = tx_credit.saturating_sub(n as u32);
                            continue;
                        }
                    }
                    let _ = sys5(SYS_TCP_CLOSE, *local_h, 1, 0, 0, 0);
                    *slot = ConnStream::Free;
                } else if r != E_WOULDBLOCK {
                    let mut cbuf = [0u8; 8];
                    if let Some(cn) = encode_stream_close(*stream_id, STREAM_CLOSE_EOF, &mut cbuf) {
                        let _ = send_tunnel_cipher(tun.conn_h, &mut tun.tx, &cbuf[..cn]);
                    }
                    let _ = sys5(SYS_TCP_CLOSE, *local_h, 0, 0, 0, 0);
                    *slot = ConnStream::Free;
                }
            }
            if canceled {
                break;
            }
            if !busy {
                let r = sys5(
                    SYS_TCP_RECV,
                    tun.conn_h,
                    s_io.io_buf.as_mut_ptr() as u64,
                    s_io.io_buf.len() as u64,
                    5,
                    0,
                );
                if r == E_CANCELED {
                    canceled = true;
                    break;
                }
                if r > 0 {
                    tun.rx_buf.extend_from_slice(&s_io.io_buf[..r as usize]);
                } else if r != E_WOULDBLOCK {
                    break;
                }
            }
        }

        for slot in streams.iter_mut() {
            if let ConnStream::Active { local_h, .. } = slot {
                let _ = sys5(SYS_TCP_CLOSE, *local_h, 0, 0, 0, 0);
            }
        }
        let _ = sys5(SYS_TCP_CLOSE, tun.conn_h, 0, 0, 0, 0);
        if canceled || fatal_reject {
            break;
        }
    }
    puts(b"[afri-relay] connector exit 0\n");
    0
}

#[no_mangle]
pub extern "C" fn relay_start(mode_arg: u64) -> ! {
    let h_st = sys5(SYS_VMO_CREATE, STATE_MAX as u64, 0, 0, 0, 0);
    let at_st = if h_st >= 0 {
        sys5(SYS_VMO_MAP, h_st as u64, 0, STATE_MAX as u64, 3, 0)
    } else {
        h_st
    };
    if at_st != MAP_LO as i64 {
        puts(b"[afri-relay] failed to map state VMO\n");
        exit(1);
    }
    let h_stk = sys5(SYS_VMO_CREATE, STACK_BYTES, 0, 0, 0, 0);
    let at_stk = if h_stk >= 0 {
        sys5(SYS_VMO_MAP, h_stk as u64, 0, STACK_BYTES, 3, 0)
    } else {
        h_stk
    };
    if at_stk <= 0 {
        puts(b"[afri-relay] failed to map stack VMO\n");
        exit(1);
    }
    let stack_top = (at_stk as u64) + STACK_BYTES;
    // SAFETY: state VMO and stack VMO are separated by a guard page; switch stack cleanly.
    unsafe {
        asm!(
            "mov rsp, rcx",
            "call rax",
            "ud2",
            in("rcx") stack_top,
            in("rdi") mode_arg,
            in("rax") relay_main as extern "C" fn(u64) -> !,
            options(noreturn)
        );
    }
}

fn verify_relay_confinement() -> bool {
    let w = sys6(
        SYS_VFS_WRITE_AT,
        H_RELAY,
        b"node.sk".as_ptr() as u64,
        7,
        0,
        b"x".as_ptr() as u64,
        1,
    );
    let mut list_buf = [0u8; 64];
    let l = sys5(
        SYS_VFS_LIST,
        H_RELAY,
        0,
        0,
        list_buf.as_mut_ptr() as u64,
        list_buf.len() as u64,
    );
    if w >= 0 || l >= 0 {
        puts(b"[afri-relay] confinement violation\n");
        return false;
    }
    puts(b"[afri-relay] key write/list refused\n");
    true
}

extern "C" fn relay_main(mode_arg: u64) -> ! {
    let cfg = load_config(mode_arg);
    if (cfg.mode == 1 || cfg.mode == 2) && !verify_relay_confinement() {
        wipe_secrets();
        exit(1);
    }
    let code = match cfg.mode {
        1 => edge_main(),
        2 => connector_main(&cfg),
        _ => {
            puts(b"[afri-relay] usage: mode=edge or mode=connector\n");
            1
        }
    };
    wipe_secrets();
    exit(code);
}

#[panic_handler]
fn panic(_: &PanicInfo) -> ! {
    // SAFETY: single thread; read out_of_memory flag from DATA_VA HeapSlot.
    if unsafe { (*heap_slot()).out_of_memory } {
        puts(b"[afri-relay] out of heap memory\n");
        wipe_secrets();
        exit(71);
    }
    puts(b"[afri-relay] panic\n");
    wipe_secrets();
    exit(1);
}
