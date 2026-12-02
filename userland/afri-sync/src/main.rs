//! Ring-3 AFR-0014 AfriSync replicated afrifs V3 storage & crash-atomic encrypted backup daemon (SC-3).
//! Strictly confined under ADR 0007 (`afri-sync-proto`, `mesh-noise`, `mesh-crypto`, `chacha20poly1305`,
//! `sha2`, `zeroize`; `SYS_RANDOM_FILL` fail-closed; zeroizing heap arena; zero `.data`/`.bss`).

#![no_std]
#![no_main]

extern crate alloc;

mod heap;

use afri_sync_proto::{
    build_afsc_aad, build_sync_prologue, check_and_advance_epoch, decode_sync_frame, delta_diff,
    encode_afsc_header, encode_chunk_data, encode_chunk_want, encode_commit_ack,
    encode_manifest_entry, encode_sync_close, encode_sync_done, encode_sync_hello,
    expected_chunk_count, format_epochs_db, has_25pct_headroom, parse_afsc_record, parse_epochs_db,
    parse_hex32, parse_ipv4, parse_peers_db, parse_u16_decimal, parse_u64_decimal,
    validate_bucket_name, validate_manifest_rel_path, validate_scope_rel_pair, CommitStatus,
    EpochEntry, PeerEntry, SyncFrame, SyncProtoErr, AFSC_HEADER_LEN, AFSC_MAX_RECORD, AFSC_OVERHEAD,
    AFSC_TAG_LEN, CHUNK_SIZE, CLOSE_MALFORMED, CLOSE_STALE_EPOCH, CLOSE_UNAUTHORIZED,
    FLAG_SEAL_AT_REST, MAX_BUCKET_LEN, MAX_CHUNKS_PER_FILE, MAX_CHUNK_SLICE, MAX_FILES_PER_BATCH,
    MAX_NOISE_PT, MAX_PEERS, MAX_REL_PATH_LEN, REC_MANIFEST_ENTRY, SYNC_PROLOGUE_LEN,
};
use chacha20poly1305::aead::{AeadInPlace, KeyInit};
use chacha20poly1305::{ChaCha20Poly1305, Key, Nonce, Tag};
use core::arch::{asm, global_asm};
use core::panic::PanicInfo;
use mesh_noise::{CipherState, Handshake};
use sha2::{Digest, Sha256};
use zeroize::Zeroize;

global_asm!(
    r#"
.section .text.entry
.global _start
_start:
    jmp sync_start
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
const SYS_VFS_DELETE: u64 = 90;
const SYS_VFS_LIST: u64 = 91;
const SYS_VFS_MKDIR: u64 = 92;
const SYS_VFS_RENAME: u64 = 93;
const SYS_VFS_STATFS: u64 = 97;

const E_PERM: i64 = -1;
const E_WOULDBLOCK: i64 = -7;
const E_CANCELED: i64 = -10;
const E_NOSOURCE: i64 = -12;
const E_NOSPC: i64 = -37;
const E_ROFS: i64 = -39;

const H_NET: u64 = 0;
const H_DRIVE: u64 = 1;
const H_CLUSTER: u64 = 2;
const H_RAND: u64 = 3;
#[allow(dead_code)]
const H_TIME: u64 = 4;

const USER_BASE: u64 = 0x100_0000_0000;
const DATA_VA: u64 = USER_BASE + 0x10_0000;
const MAP_LO: u64 = USER_BASE + 0x4000_0000;
const STATE_MAX: usize = 256 * 1024;
const STACK_BYTES: u64 = 256 * 1024;
const HEAP_BYTES: u64 = 512 * 1024;
const HEAP_SLOT_VA: u64 = DATA_VA + 4032;

const SYNC_PORT: u16 = 51822;
const TCP_SEND_CHUNK: usize = 4096;
const IO_DEADLINE_NS: u64 = 15_000_000_000;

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

fn put_hex(bytes: &[u8]) {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    for &b in bytes {
        puts(&[HEX[(b >> 4) as usize], HEX[(b & 0x0f) as usize]]);
    }
}

fn clock_ns() -> u64 {
    sys5(SYS_CLOCK_MONOTONIC, 0, 0, 0, 0, 0) as u64
}

fn random_fill(out: &mut [u8]) -> bool {
    if out.is_empty() || out.len() > 256 {
        return false;
    }
    let r = sys5(SYS_RANDOM_FILL, H_RAND, out.as_mut_ptr() as u64, out.len() as u64, 0, 0);
    if r == E_NOSOURCE || r != 0 {
        out.zeroize();
        return false;
    }
    true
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

struct SyncAlloc;

unsafe impl core::alloc::GlobalAlloc for SyncAlloc {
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
static ALLOC: SyncAlloc = SyncAlloc;

struct State {
    chunk_buf: [u8; CHUNK_SIZE],
    sealed_buf: [u8; AFSC_MAX_RECORD],
    pt_buf: [u8; MAX_NOISE_PT],
    pkt_buf: [u8; MAX_NOISE_PT + 64],
    io_buf: [u8; 4096],
    list_buf: [u8; 4096],
    conf_buf: [u8; 2048],
    peers_buf: [u8; 2048],
    epochs_buf: [u8; 4096],
    node_sk: [u8; 32],
    seal_key: [u8; 32],
    has_seal_key: bool,
    peers: [PeerEntry; MAX_PEERS],
    n_peers: usize,
    epochs: [EpochEntry; MAX_PEERS],
    n_epochs: usize,
    local_hashes: [[u8; 32]; MAX_CHUNKS_PER_FILE],
}

const _: () = assert!(core::mem::size_of::<State>() <= STATE_MAX);

fn st() -> &'static mut State {
    // SAFETY: `sync_start` maps STATE_MAX at MAP_LO cleanly before calling `sync_main`.
    unsafe { &mut *(MAP_LO as *mut State) }
}

fn wipe_conn_scratch() {
    let s = st();
    s.chunk_buf.zeroize();
    s.sealed_buf.zeroize();
    s.pt_buf.zeroize();
    s.pkt_buf.zeroize();
    s.io_buf.zeroize();
    for h in &mut s.local_hashes {
        h.zeroize();
    }
}

fn wipe_all_secrets() {
    wipe_conn_scratch();
    let s = st();
    s.node_sk.zeroize();
    s.seal_key.zeroize();
    s.has_seal_key = false;
    s.conf_buf.zeroize();
    s.peers_buf.zeroize();
    s.epochs_buf.zeroize();
    s.list_buf.zeroize();
}

fn vfs_stat(scope_h: u64, rel: &[u8]) -> Result<u64, i64> {
    let mut size: u64 = 0;
    let r = sys5(
        SYS_VFS_STAT,
        scope_h,
        rel.as_ptr() as u64,
        rel.len() as u64,
        (&mut size as *mut u64) as u64,
        0,
    );
    if r < 0 {
        Err(r)
    } else {
        Ok(size)
    }
}

fn vfs_read_at(scope_h: u64, rel: &[u8], off: u64, out: &mut [u8]) -> Result<usize, i64> {
    let mut done = 0usize;
    while done < out.len() {
        let want = (out.len() - done).min(4096);
        let r = sys6(
            SYS_VFS_READ,
            scope_h,
            rel.as_ptr() as u64,
            rel.len() as u64,
            off + done as u64,
            out[done..].as_mut_ptr() as u64,
            want as u64,
        );
        if r < 0 {
            return Err(r);
        }
        if r == 0 {
            break;
        }
        done += r as usize;
    }
    Ok(done)
}

fn vfs_read_whole(scope_h: u64, rel: &[u8], out: &mut [u8]) -> Option<usize> {
    let sz = vfs_stat(scope_h, rel).ok()? as usize;
    if sz == 0 || sz > out.len() {
        return None;
    }
    let got = vfs_read_at(scope_h, rel, 0, &mut out[..sz]).ok()?;
    if got == sz { Some(sz) } else { None }
}

fn vfs_write_stream(scope_h: u64, rel: &[u8], off: u64, data: &[u8]) -> Result<(), i64> {
    if data.is_empty() && off == 0 {
        let r = sys6(
            SYS_VFS_WRITE_AT,
            scope_h,
            rel.as_ptr() as u64,
            rel.len() as u64,
            0,
            rel.as_ptr() as u64,
            0,
        );
        return if r < 0 { Err(r) } else { Ok(()) };
    }
    let mut pos = 0usize;
    while pos < data.len() {
        let take = (data.len() - pos).min(4096);
        let r = sys6(
            SYS_VFS_WRITE_AT,
            scope_h,
            rel.as_ptr() as u64,
            rel.len() as u64,
            off + pos as u64,
            data[pos..].as_ptr() as u64,
            take as u64,
        );
        if r < 0 {
            return Err(r);
        }
        if r == 0 {
            return Err(-41);
        }
        pos += r as usize;
    }
    Ok(())
}

fn vfs_delete(scope_h: u64, rel: &[u8]) -> Result<(), i64> {
    let r = sys5(SYS_VFS_DELETE, scope_h, rel.as_ptr() as u64, rel.len() as u64, 0, 0);
    if r < 0 { Err(r) } else { Ok(()) }
}

fn vfs_mkdir(scope_h: u64, rel: &[u8]) -> Result<(), i64> {
    let r = sys5(SYS_VFS_MKDIR, scope_h, rel.as_ptr() as u64, rel.len() as u64, 0, 0);
    if r < 0 { Err(r) } else { Ok(()) }
}

fn vfs_rename(scope_h: u64, old_rel: &[u8], new_rel: &[u8]) -> Result<(), i64> {
    let r = sys5(
        SYS_VFS_RENAME,
        scope_h,
        old_rel.as_ptr() as u64,
        old_rel.len() as u64,
        new_rel.as_ptr() as u64,
        new_rel.len() as u64,
    );
    if r < 0 { Err(r) } else { Ok(()) }
}

fn vfs_statfs(scope_h: u64) -> Result<(u64, u64), i64> {
    let mut buf = [0u8; 16];
    let r = sys5(SYS_VFS_STATFS, scope_h, buf.as_mut_ptr() as u64, 0, 0, 0);
    if r < 0 {
        return Err(r);
    }
    let area = u64::from_le_bytes([buf[0], buf[1], buf[2], buf[3], buf[4], buf[5], buf[6], buf[7]]);
    let free = u64::from_le_bytes([buf[8], buf[9], buf[10], buf[11], buf[12], buf[13], buf[14], buf[15]]);
    Ok((area, free))
}

fn join_path(a: &[u8], b: &[u8], out: &mut [u8]) -> Option<usize> {
    let need = a.len().checked_add(1)?.checked_add(b.len())?;
    if need > out.len() {
        return None;
    }
    out[..a.len()].copy_from_slice(a);
    out[a.len()] = b'/';
    out[a.len() + 1..need].copy_from_slice(b);
    Some(need)
}

fn trim_ascii(mut s: &[u8]) -> &[u8] {
    while let Some(&b) = s.first() {
        if b == b' ' || b == b'\t' || b == b'\r' || b == b'\n' {
            s = &s[1..];
        } else {
            break;
        }
    }
    while let Some(&b) = s.last() {
        if b == b' ' || b == b'\t' || b == b'\r' || b == b'\n' {
            s = &s[..s.len() - 1];
        } else {
            break;
        }
    }
    s
}

struct SyncConfig {
    bucket: [u8; MAX_BUCKET_LEN],
    bucket_len: usize,
    seal_at_rest: bool,
    peer_ip_override: Option<[u8; 4]>,
    peer_port_override: Option<u16>,
    min_epoch: u64,
}

impl SyncConfig {
    fn bucket(&self) -> &[u8] {
        &self.bucket[..self.bucket_len]
    }
}

fn load_config(flags_arg: u64) -> SyncConfig {
    let mut cfg = SyncConfig {
        bucket: [0u8; MAX_BUCKET_LEN],
        bucket_len: 6,
        seal_at_rest: (flags_arg & 1) != 0,
        peer_ip_override: None,
        peer_port_override: None,
        min_epoch: 0,
    };
    cfg.bucket[..6].copy_from_slice(b"backup");
    let s = st();
    let Some(n) = vfs_read_whole(H_CLUSTER, b"sync.conf", &mut s.conf_buf) else {
        return cfg;
    };
    for raw in s.conf_buf[..n].split(|&b| b == b'\n') {
        let line = trim_ascii(raw);
        if line.is_empty() || line.starts_with(b"#") {
            continue;
        }
        let Some(eq) = line.iter().position(|&b| b == b'=') else {
            continue;
        };
        let k = trim_ascii(&line[..eq]);
        let v = trim_ascii(&line[eq + 1..]);
        if k == b"bucket" && validate_bucket_name(v) {
            cfg.bucket[..v.len()].copy_from_slice(v);
            cfg.bucket_len = v.len();
        } else if k == b"seal_at_rest" {
            if v == b"1" || v == b"true" {
                cfg.seal_at_rest = true;
            }
        } else if k == b"peer_ip" {
            cfg.peer_ip_override = parse_ipv4(v);
        } else if k == b"peer_port" {
            cfg.peer_port_override = parse_u16_decimal(v).filter(|&p| p != 0);
        } else if k == b"sync_epoch" {
            if let Some(ep) = parse_u64_decimal(v) {
                cfg.min_epoch = ep;
            }
        }
    }
    cfg
}

fn parse_v1_peer_line(line: &[u8]) -> Option<PeerEntry> {
    let mut fields: [&[u8]; 7] = [&[]; 7];
    let mut n = 0usize;
    let mut i = 0usize;
    while i < line.len() {
        while i < line.len() && (line[i] == b' ' || line[i] == b'\t') {
            i += 1;
        }
        if i >= line.len() {
            break;
        }
        let start = i;
        while i < line.len() && line[i] != b' ' && line[i] != b'\t' {
            i += 1;
        }
        if n >= fields.len() {
            return None;
        }
        fields[n] = &line[start..i];
        n += 1;
    }
    if n != 6 || fields[0] != b"v1" {
        return None;
    }
    let mut pk = [0u8; 32];
    if !parse_hex32(fields[1], &mut pk) || pk.iter().all(|&b| b == 0) {
        return None;
    }
    let ip = parse_ipv4(fields[2])?;
    let _pair_port = parse_u16_decimal(fields[3]).filter(|&p| p != 0)?;
    let _last_epoch = parse_u64_decimal(fields[4])?;
    if fields[5].len() != 4 || !fields[5].iter().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    Some(PeerEntry { pk, ip, port: SYNC_PORT })
}

fn upsert_peer(out: &mut [PeerEntry; MAX_PEERS], count: &mut usize, entry: PeerEntry) {
    if let Some(existing) = out[..*count].iter_mut().find(|e| e.pk == entry.pk) {
        *existing = entry;
    } else if *count < MAX_PEERS {
        out[*count] = entry;
        *count += 1;
    }
}

/// Backward-compatible `peers.db` parser accepting both `afri-pair` `v1` rows (defaulting sync
/// port to `SYNC_PORT = 51822` since `v1` stores pairing port `4400`) and legacy
/// `<64_hex_pk> <ipv4>[:<port>]` lines without modifying frozen `afri-sync-proto`.
fn parse_peers_db_compat(data: &[u8], out: &mut [PeerEntry; MAX_PEERS]) -> usize {
    let mut count = 0usize;
    for raw_line in data.split(|&b| b == b'\n') {
        let line = trim_ascii(raw_line);
        if line.is_empty() || line.starts_with(b"#") {
            continue;
        }
        if line == b"v1" || line.starts_with(b"v1 ") || line.starts_with(b"v1\t") {
            if let Some(entry) = parse_v1_peer_line(line) {
                upsert_peer(out, &mut count, entry);
            }
        } else {
            let mut one = [PeerEntry::empty(); MAX_PEERS];
            if parse_peers_db(line, &mut one) == 1 {
                upsert_peer(out, &mut count, one[0]);
            }
        }
    }
    count
}

fn load_cluster_keys() -> bool {
    let s = st();
    let mut sk_raw = [0u8; 128];
    let Some(sk_n) = vfs_read_whole(H_CLUSTER, b"node.sk", &mut sk_raw) else {
        sk_raw.zeroize();
        return false;
    };
    let sk_ok = if sk_n == 32 {
        s.node_sk.copy_from_slice(&sk_raw[..32]);
        true
    } else {
        parse_hex32(trim_ascii(&sk_raw[..sk_n]), &mut s.node_sk)
    };
    sk_raw.zeroize();
    if !sk_ok {
        return false;
    }

    let Some(pn) = vfs_read_whole(H_CLUSTER, b"peers.db", &mut s.peers_buf) else {
        return false;
    };
    s.n_peers = parse_peers_db_compat(&s.peers_buf[..pn], &mut s.peers);
    if s.n_peers == 0 {
        return false;
    }

    let mut seal_raw = [0u8; 128];
    if let Some(sn) = vfs_read_whole(H_CLUSTER, b"seal.key", &mut seal_raw) {
        if sn == 32 {
            s.seal_key.copy_from_slice(&seal_raw[..32]);
            s.has_seal_key = true;
        } else if parse_hex32(trim_ascii(&seal_raw[..sn]), &mut s.seal_key) {
            s.has_seal_key = true;
        }
    }
    seal_raw.zeroize();
    true
}

fn verify_confinement() -> bool {
    let w = sys6(
        SYS_VFS_WRITE_AT,
        H_CLUSTER,
        b"node.sk".as_ptr() as u64,
        7,
        0,
        b"x".as_ptr() as u64,
        1,
    );
    let mut lbuf = [0u8; 64];
    let l = sys5(
        SYS_VFS_LIST,
        H_CLUSTER,
        0,
        0,
        lbuf.as_mut_ptr() as u64,
        lbuf.len() as u64,
    );
    if w != E_PERM || l != E_PERM {
        puts(b"[afri-sync] clusterkeys confinement violation\n");
        return false;
    }
    puts(b"[afri-sync] clusterkeys write/list refused E_PERM\n");

    let tok_stat = vfs_stat(H_DRIVE, b"backup/.tokens.db");
    let tok_write = vfs_write_stream(H_DRIVE, b"backup/.tokens.db", 0, b"evil");
    if tok_stat.is_ok() || tok_write.is_ok() {
        puts(b"[afri-sync] drive .tokens.db confinement violation\n");
        return false;
    }
    puts(b"[afri-sync] drive .tokens.db refused\n");
    true
}

fn sweep_sync_tmp(bucket: &[u8]) {
    let s = st();
    let mut dir_rel = [0u8; MAX_REL_PATH_LEN];
    let Some(dlen) = join_path(bucket, b".sync_tmp", &mut dir_rel) else {
        return;
    };
    let lr = sys5(
        SYS_VFS_LIST,
        H_DRIVE,
        dir_rel.as_ptr() as u64,
        dlen as u64,
        s.list_buf.as_mut_ptr() as u64,
        s.list_buf.len() as u64,
    );
    if lr <= 0 {
        return;
    }
    let list_len = lr as usize;
    let mut del_path = [0u8; MAX_REL_PATH_LEN];
    for line in s.list_buf[..list_len].split(|&b| b == b'\n') {
        if line.is_empty() {
            continue;
        }
        let mut fields = line.split(|&b| b == b'\t');
        let Some(kind) = fields.next() else { continue };
        let Some(name) = fields.next() else { continue };
        if kind != b"F" || name.is_empty() || name == b"epochs.db" || name.starts_with(b".") {
            continue;
        }
        if let Some(plen) = join_path(&dir_rel[..dlen], name, &mut del_path) {
            if vfs_delete(H_DRIVE, &del_path[..plen]).is_ok() {
                puts(b"[afri-sync] swept orphan ");
                puts(name);
                puts(b"\n");
            }
        }
    }
}

fn load_epochs_db(bucket: &[u8]) {
    let s = st();
    s.n_epochs = 0;
    let mut ep_path = [0u8; MAX_REL_PATH_LEN];
    let Some(plen) = join_path(bucket, b".sync_tmp/epochs.db", &mut ep_path) else {
        return;
    };
    if let Some(n) = vfs_read_whole(H_DRIVE, &ep_path[..plen], &mut s.epochs_buf) {
        s.n_epochs = parse_epochs_db(&s.epochs_buf[..n], &mut s.epochs);
    }
}

fn save_epochs_db(bucket: &[u8]) -> Result<(), i64> {
    let s = st();
    let mut tmp_dir = [0u8; MAX_REL_PATH_LEN];
    let Some(tdlen) = join_path(bucket, b".sync_tmp", &mut tmp_dir) else {
        return Err(-5);
    };
    vfs_mkdir(H_DRIVE, &tmp_dir[..tdlen])?;
    let mut ep_path = [0u8; MAX_REL_PATH_LEN];
    let Some(plen) = join_path(&tmp_dir[..tdlen], b"epochs.db", &mut ep_path) else {
        return Err(-5);
    };
    let Some(n) = format_epochs_db(&s.epochs[..s.n_epochs], &mut s.epochs_buf) else {
        return Err(-5);
    };
    vfs_write_stream(H_DRIVE, &ep_path[..plen], 0, &s.epochs_buf[..n])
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

fn send_noise_frame(conn_h: u64, tx: &mut CipherState, pt: &[u8]) -> Result<(), i64> {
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

fn recv_noise_frame(conn_h: u64, rx: &mut CipherState, deadline_ns: u64) -> Result<usize, i64> {
    let s = st();
    let mut hdr = [0u8; 2];
    recv_exact(conn_h, &mut hdr, deadline_ns)?;
    let ct_len = u16::from_le_bytes(hdr) as usize;
    if ct_len < 16 || ct_len > MAX_NOISE_PT + 16 {
        return Err(-5);
    }
    recv_exact(conn_h, &mut s.pkt_buf[..ct_len], deadline_ns)?;
    let Some(pt) = rx.decrypt(&[], &s.pkt_buf[..ct_len]) else {
        return Err(-1);
    };
    if pt.is_empty() || pt.len() > s.pt_buf.len() {
        return Err(-9);
    }
    s.pt_buf[..pt.len()].copy_from_slice(&pt);
    Ok(pt.len())
}

fn seal_chunk_afsc(
    seal_key: &[u8; 32],
    bucket: &[u8],
    rel_path: &[u8],
    chunk_idx: u32,
    plain_sha256: &[u8; 32],
    plain_len: usize,
) -> Result<usize, i64> {
    let s = st();
    if plain_len > CHUNK_SIZE {
        return Err(-5);
    }
    let mut nonce12 = [0u8; 12];
    if !random_fill(&mut nonce12) {
        return Err(E_NOSOURCE);
    }
    let mut aad = [0u8; 256];
    let Ok(aad_len) = build_afsc_aad(bucket, rel_path, chunk_idx, plain_sha256, &mut aad) else {
        return Err(-5);
    };
    let mut hdr = [0u8; AFSC_HEADER_LEN];
    encode_afsc_header(chunk_idx, &nonce12, &mut hdr);
    s.sealed_buf[..AFSC_HEADER_LEN].copy_from_slice(&hdr);
    s.sealed_buf[AFSC_HEADER_LEN..AFSC_HEADER_LEN + plain_len]
        .copy_from_slice(&s.chunk_buf[..plain_len]);
    let cipher = ChaCha20Poly1305::new(Key::from_slice(seal_key));
    let Ok(tag) = cipher.encrypt_in_place_detached(
        Nonce::from_slice(&nonce12),
        &aad[..aad_len],
        &mut s.sealed_buf[AFSC_HEADER_LEN..AFSC_HEADER_LEN + plain_len],
    ) else {
        return Err(-5);
    };
    s.sealed_buf[AFSC_HEADER_LEN + plain_len..AFSC_HEADER_LEN + plain_len + AFSC_TAG_LEN]
        .copy_from_slice(tag.as_slice());
    Ok(AFSC_OVERHEAD + plain_len)
}

fn open_chunk_afsc_into_chunk_buf(
    seal_key: &[u8; 32],
    bucket: &[u8],
    rel_path: &[u8],
    expected_chunk_idx: u32,
    expected_plain_sha: &[u8; 32],
    rec_len: usize,
) -> Result<usize, i64> {
    let s = st();
    let Ok(rec) = parse_afsc_record(&s.sealed_buf[..rec_len]) else {
        return Err(-5);
    };
    if rec.chunk_idx != expected_chunk_idx || rec.ct_and_tag.len() < AFSC_TAG_LEN {
        return Err(-5);
    }
    let ct_len = rec.ct_and_tag.len() - AFSC_TAG_LEN;
    let mut aad = [0u8; 256];
    let Ok(aad_len) = build_afsc_aad(bucket, rel_path, expected_chunk_idx, expected_plain_sha, &mut aad) else {
        return Err(-5);
    };
    s.chunk_buf[..ct_len].copy_from_slice(&rec.ct_and_tag[..ct_len]);
    let tag = Tag::from_slice(&rec.ct_and_tag[ct_len..]);
    let cipher = ChaCha20Poly1305::new(Key::from_slice(seal_key));
    if cipher
        .decrypt_in_place_detached(
            Nonce::from_slice(&rec.nonce12),
            &aad[..aad_len],
            &mut s.chunk_buf[..ct_len],
            tag,
        )
        .is_err()
    {
        s.chunk_buf[..ct_len].zeroize();
        return Err(-1);
    }
    let got: [u8; 32] = Sha256::digest(&s.chunk_buf[..ct_len]).into();
    if &got != expected_plain_sha {
        s.chunk_buf[..ct_len].zeroize();
        return Err(-5);
    }
    Ok(ct_len)
}

fn map_vfs_status(e: i64) -> CommitStatus {
    if e == E_NOSPC {
        CommitStatus::NoSpace25Pct
    } else if e == E_ROFS {
        CommitStatus::ReadOnly
    } else {
        CommitStatus::Inval
    }
}

fn status_name(st_val: CommitStatus) -> &'static [u8] {
    match st_val {
        CommitStatus::Ok => b"OK",
        CommitStatus::NoSpace25Pct => b"NoSpace25Pct",
        CommitStatus::ReadOnly => b"ReadOnly",
        CommitStatus::HashMismatch => b"HashMismatch",
        CommitStatus::Inval => b"Inval",
        CommitStatus::StaleEpoch => b"StaleEpoch",
    }
}

fn make_hex_temp_id(out: &mut [u8; 16]) -> bool {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut rnd = [0u8; 8];
    if !random_fill(&mut rnd) {
        return false;
    }
    for (i, &b) in rnd.iter().enumerate() {
        out[i * 2] = HEX[(b >> 4) as usize];
        out[i * 2 + 1] = HEX[(b & 0x0f) as usize];
    }
    rnd.zeroize();
    true
}

fn ensure_parent_dirs(bucket: &[u8], rel_path: &[u8]) -> Result<(), i64> {
    let mut cur = [0u8; MAX_REL_PATH_LEN];
    cur[..bucket.len()].copy_from_slice(bucket);
    let mut cur_len = bucket.len();
    let Some(last_slash) = rel_path.iter().rposition(|&b| b == b'/') else {
        return Ok(());
    };
    for seg in rel_path[..last_slash].split(|&b| b == b'/') {
        if seg.is_empty() {
            continue;
        }
        let next_len = cur_len + 1 + seg.len();
        if next_len > cur.len() {
            return Err(-5);
        }
        cur[cur_len] = b'/';
        cur[cur_len + 1..next_len].copy_from_slice(seg);
        cur_len = next_len;
        vfs_mkdir(H_DRIVE, &cur[..cur_len])?;
    }
    Ok(())
}

fn compute_local_hashes(
    bucket: &[u8],
    rel_path: &[u8],
    total_size: u64,
    n_chunks: u16,
    seal_at_rest: bool,
    manifest_hashes_raw: &[u8],
) {
    let s = st();
    for h in &mut s.local_hashes[..(n_chunks as usize).min(MAX_CHUNKS_PER_FILE)] {
        h.fill(0);
    }
    let mut scope_rel = [0u8; MAX_REL_PATH_LEN];
    let Some(slen) = join_path(bucket, rel_path, &mut scope_rel) else {
        return;
    };
    let Ok(disk_sz) = vfs_stat(H_DRIVE, &scope_rel[..slen]) else {
        return;
    };
    let expected_disk = if seal_at_rest {
        total_size.saturating_add((n_chunks as u64) * (AFSC_OVERHEAD as u64))
    } else {
        total_size
    };
    if disk_sz != expected_disk {
        return;
    }
    let mut disk_off = 0u64;
    for i in 0..(n_chunks as usize) {
        let plain_len = if i + 1 == n_chunks as usize {
            (total_size - (i as u64) * (CHUNK_SIZE as u64)) as usize
        } else {
            CHUNK_SIZE
        };
        if seal_at_rest {
            let rec_len = plain_len + AFSC_OVERHEAD;
            if vfs_read_at(H_DRIVE, &scope_rel[..slen], disk_off, &mut s.sealed_buf[..rec_len])
                .ok()
                != Some(rec_len)
            {
                break;
            }
            disk_off += rec_len as u64;
            let mut mhash = [0u8; 32];
            mhash.copy_from_slice(&manifest_hashes_raw[i * 32..(i + 1) * 32]);
            let key = s.seal_key;
            if open_chunk_afsc_into_chunk_buf(&key, bucket, rel_path, i as u32, &mhash, rec_len).is_ok() {
                s.local_hashes[i] = mhash;
            }
        } else {
            if vfs_read_at(H_DRIVE, &scope_rel[..slen], disk_off, &mut s.chunk_buf[..plain_len])
                .ok()
                != Some(plain_len)
            {
                break;
            }
            disk_off += plain_len as u64;
            s.local_hashes[i] = Sha256::digest(&s.chunk_buf[..plain_len]).into();
        }
    }
}

fn handle_sync_connection(conn_h: u64, cfg: &SyncConfig) -> bool {
    let s = st();
    let dl = clock_ns().saturating_add(IO_DEADLINE_NS);
    let mut prefix = [0u8; 10];
    if let Err(e) = recv_exact(conn_h, &mut prefix, dl) {
        if e == E_CANCELED {
            return true;
        }
        return false;
    }
    let sync_epoch = u64::from_le_bytes([
        prefix[0], prefix[1], prefix[2], prefix[3], prefix[4], prefix[5], prefix[6], prefix[7],
    ]);
    let m1_len = u16::from_le_bytes([prefix[8], prefix[9]]) as usize;
    if sync_epoch == 0 || m1_len < 32 || m1_len > 256 {
        puts(b"[afri-sync] invalid handshake prefix\n");
        return false;
    }
    let mut m1 = [0u8; 256];
    if recv_exact(conn_h, &mut m1[..m1_len], dl).is_err() {
        return false;
    }
    let mut prologue = [0u8; SYNC_PROLOGUE_LEN];
    build_sync_prologue(sync_epoch, &mut prologue);

    let mut matched_peer: Option<PeerEntry> = None;
    let mut hs_matched: Option<Handshake> = None;
    for idx in 0..s.n_peers {
        let mut eph_sk = [0u8; 32];
        if !random_fill(&mut eph_sk) {
            return false;
        }
        let peer = s.peers[idx];
        let mut hs = Handshake::kk_responder(s.node_sk, eph_sk, peer.pk, &prologue);
        eph_sk.zeroize();
        let mut payload = alloc::vec::Vec::new();
        if hs.read_message(&m1[..m1_len], &mut payload).is_ok() {
            matched_peer = Some(peer);
            hs_matched = Some(hs);
            break;
        }
    }
    let (Some(peer), Some(mut hs)) = (matched_peer, hs_matched) else {
        puts(b"[afri-sync] noise kk handshake rejected\n");
        return false;
    };
    let mut m2 = alloc::vec::Vec::new();
    if hs.write_message(&[], &mut m2).is_err() || m2.len() > 256 {
        return false;
    }
    let m2_hdr = (m2.len() as u16).to_le_bytes();
    if send_all(conn_h, &m2_hdr).is_err() || send_all(conn_h, &m2).is_err() {
        return false;
    }
    let (mut tx, mut rx) = hs.split();

    // Expect encrypted SYNC_HELLO
    let hello_len = match recv_noise_frame(conn_h, &mut rx, clock_ns().saturating_add(IO_DEADLINE_NS)) {
        Ok(n) => n,
        Err(e) => {
            if e == E_CANCELED {
                return true;
            }
            return false;
        }
    };
    let mut bucket_buf = [0u8; MAX_BUCKET_LEN];
    let (hello_flags, hello_bucket_len) = {
        let s = st();
        match decode_sync_frame(&s.pt_buf[..hello_len]) {
            Ok(SyncFrame::Hello(h)) => {
                if h.sync_epoch != sync_epoch {
                    let mut out = [0u8; 16];
                    if let Ok(n) = encode_commit_ack(0, CommitStatus::StaleEpoch, &mut out) {
                        let _ = send_noise_frame(conn_h, &mut tx, &out[..n]);
                    }
                    if let Ok(n) = encode_sync_close(CLOSE_STALE_EPOCH, &mut out) {
                        let _ = send_noise_frame(conn_h, &mut tx, &out[..n]);
                    }
                    puts(b"[afri-sync] stale epoch mismatch rejected\n");
                    return false;
                }
                bucket_buf[..h.bucket.len()].copy_from_slice(h.bucket);
                (h.flags, h.bucket.len())
            }
            _ => {
                let mut out = [0u8; 8];
                if let Ok(n) = encode_sync_close(CLOSE_MALFORMED, &mut out) {
                    let _ = send_noise_frame(conn_h, &mut tx, &out[..n]);
                }
                return false;
            }
        }
    };
    let bucket = &bucket_buf[..hello_bucket_len];
    sweep_sync_tmp(bucket);
    load_epochs_db(bucket);

    if !check_and_advance_epoch(&mut s.epochs, &mut s.n_epochs, &peer.pk, sync_epoch) {
        let mut out = [0u8; 16];
        if let Ok(n) = encode_commit_ack(0, CommitStatus::StaleEpoch, &mut out) {
            let _ = send_noise_frame(conn_h, &mut tx, &out[..n]);
        }
        if let Ok(n) = encode_sync_close(CLOSE_STALE_EPOCH, &mut out) {
            let _ = send_noise_frame(conn_h, &mut tx, &out[..n]);
        }
        puts(b"[afri-sync] stale epoch rejected\n");
        return false;
    }

    let seal_at_rest = cfg.seal_at_rest || (hello_flags & FLAG_SEAL_AT_REST) != 0;
    if seal_at_rest && !s.has_seal_key {
        let mut out = [0u8; 8];
        if let Ok(n) = encode_sync_close(CLOSE_UNAUTHORIZED, &mut out) {
            let _ = send_noise_frame(conn_h, &mut tx, &out[..n]);
        }
        puts(b"[afri-sync] seal_at_rest requested without seal.key\n");
        return false;
    }

    let mut sticky_disk_err: Option<CommitStatus> = None;
    if let Err(e) = save_epochs_db(bucket) {
        sticky_disk_err = Some(map_vfs_status(e));
    }

    let (area_blocks, free_blocks) = vfs_statfs(H_DRIVE).unwrap_or((0, 0));
    let mut rsp_hello = [0u8; 64];
    let r_flags = if seal_at_rest { FLAG_SEAL_AT_REST } else { 0 };
    if let Ok(hn) = encode_sync_hello(r_flags, sync_epoch, free_blocks, area_blocks, bucket, &mut rsp_hello) {
        if send_noise_frame(conn_h, &mut tx, &rsp_hello[..hn]).is_err() {
            return false;
        }
    }

    let mut canceled = false;
    let mut aborted = false;
    loop {
        let flen = match recv_noise_frame(conn_h, &mut rx, clock_ns().saturating_add(IO_DEADLINE_NS)) {
            Ok(n) => n,
            Err(e) => {
                if e == E_CANCELED {
                    canceled = true;
                } else {
                    aborted = true;
                }
                break;
            }
        };
        let mut frame_copy = [0u8; MAX_NOISE_PT];
        frame_copy[..flen].copy_from_slice(&s.pt_buf[..flen]);
        s.pt_buf[..flen].zeroize();
        let decoded = decode_sync_frame(&frame_copy[..flen]);
        match decoded {
            Ok(SyncFrame::SyncDone) => {
                frame_copy[..flen].zeroize();
                let mut out = [0u8; 4];
                if let Ok(n) = encode_sync_done(&mut out) {
                    let _ = send_noise_frame(conn_h, &mut tx, &out[..n]);
                }
                break;
            }
            Ok(SyncFrame::Close(_)) => {
                frame_copy[..flen].zeroize();
                break;
            }
            Ok(SyncFrame::Manifest(m)) => {
                let file_idx = m.file_idx;
                if !validate_scope_rel_pair(bucket, m.rel_path) {
                    frame_copy[..flen].zeroize();
                    let mut out = [0u8; 8];
                    if let Ok(n) = encode_commit_ack(file_idx, CommitStatus::Inval, &mut out) {
                        let _ = send_noise_frame(conn_h, &mut tx, &out[..n]);
                    }
                    puts(b"[afri-sync] manifest path rejected\n");
                    continue;
                }
                if let Some(st_err) = sticky_disk_err {
                    frame_copy[..flen].zeroize();
                    let mut out = [0u8; 8];
                    if let Ok(n) = encode_commit_ack(file_idx, st_err, &mut out) {
                        let _ = send_noise_frame(conn_h, &mut tx, &out[..n]);
                    }
                    puts(b"[afri-sync] commit ack status=");
                    puts(status_name(st_err));
                    puts(b"\n");
                    continue;
                }
                let need_bytes = if seal_at_rest {
                    m.total_size.saturating_add((m.n_chunks as u64) * (AFSC_OVERHEAD as u64))
                } else {
                    m.total_size
                };
                let Ok((area_b, free_b)) = vfs_statfs(H_DRIVE) else {
                    frame_copy[..flen].zeroize();
                    let mut out = [0u8; 8];
                    if let Ok(n) = encode_commit_ack(file_idx, CommitStatus::Inval, &mut out) {
                        let _ = send_noise_frame(conn_h, &mut tx, &out[..n]);
                    }
                    continue;
                };
                if !has_25pct_headroom(area_b, free_b, need_bytes) {
                    frame_copy[..flen].zeroize();
                    let mut out = [0u8; 8];
                    if let Ok(n) = encode_commit_ack(file_idx, CommitStatus::NoSpace25Pct, &mut out) {
                        let _ = send_noise_frame(conn_h, &mut tx, &out[..n]);
                    }
                    puts(b"[afri-sync] commit ack status=NoSpace25Pct\n");
                    continue;
                }

                compute_local_hashes(
                    bucket,
                    m.rel_path,
                    m.total_size,
                    m.n_chunks,
                    seal_at_rest,
                    m.chunk_hashes_raw,
                );
                let n_chunks = m.n_chunks as usize;
                let mut wants_buf = [0u16; MAX_CHUNKS_PER_FILE];
                let wants_n = delta_diff(&m, &s.local_hashes[..n_chunks], &mut wants_buf);
                puts(b"[afri-sync] delta file=");
                puts(m.rel_path);
                puts(b" wants=");
                put_u64(wants_n as u64);
                puts(b"/");
                put_u64(n_chunks as u64);
                puts(b"\n");

                if wants_n == 0 {
                    frame_copy[..flen].zeroize();
                    let mut out = [0u8; 8];
                    if let Ok(n) = encode_commit_ack(file_idx, CommitStatus::Ok, &mut out) {
                        let _ = send_noise_frame(conn_h, &mut tx, &out[..n]);
                    }
                    continue;
                }

                let mut hex_id = [0u8; 16];
                if !make_hex_temp_id(&mut hex_id) {
                    frame_copy[..flen].zeroize();
                    break;
                }
                let mut tmp_dir = [0u8; MAX_REL_PATH_LEN];
                let Some(tdlen) = join_path(bucket, b".sync_tmp", &mut tmp_dir) else {
                    frame_copy[..flen].zeroize();
                    break;
                };
                if let Err(e) = vfs_mkdir(H_DRIVE, &tmp_dir[..tdlen]) {
                    frame_copy[..flen].zeroize();
                    let st_err = map_vfs_status(e);
                    let mut out = [0u8; 8];
                    if let Ok(n) = encode_commit_ack(file_idx, st_err, &mut out) {
                        let _ = send_noise_frame(conn_h, &mut tx, &out[..n]);
                    }
                    continue;
                }
                let mut tmp_path = [0u8; MAX_REL_PATH_LEN];
                let Some(tplen) = join_path(&tmp_dir[..tdlen], &hex_id, &mut tmp_path) else {
                    frame_copy[..flen].zeroize();
                    break;
                };
                let mut dst_path = [0u8; MAX_REL_PATH_LEN];
                let Some(dplen) = join_path(bucket, m.rel_path, &mut dst_path) else {
                    frame_copy[..flen].zeroize();
                    break;
                };

                let mut file_hasher = Sha256::new();
                let mut write_off = 0u64;
                let mut src_disk_off = 0u64;
                let mut file_err: Option<CommitStatus> = None;
                let mut conn_broken = false;

                if n_chunks == 0 {
                    if let Err(e) = vfs_write_stream(H_DRIVE, &tmp_path[..tplen], 0, &[]) {
                        file_err = Some(map_vfs_status(e));
                    }
                }

                for ci in 0..n_chunks {
                    let plain_len = if ci + 1 == n_chunks {
                        (m.total_size - (ci as u64) * (CHUNK_SIZE as u64)) as usize
                    } else {
                        CHUNK_SIZE
                    };
                    let want_this = wants_buf[..wants_n].contains(&(ci as u16));
                    if !want_this {
                        if seal_at_rest {
                            let rec_len = plain_len + AFSC_OVERHEAD;
                            if vfs_read_at(
                                H_DRIVE,
                                &dst_path[..dplen],
                                src_disk_off,
                                &mut s.sealed_buf[..rec_len],
                            )
                            .ok()
                                != Some(rec_len)
                            {
                                file_err = Some(CommitStatus::Inval);
                                break;
                            }
                            src_disk_off += rec_len as u64;
                            let Some(ch_hash) = m.chunk_hash(ci as u16) else {
                                file_err = Some(CommitStatus::Inval);
                                break;
                            };
                            let key = s.seal_key;
                            if open_chunk_afsc_into_chunk_buf(
                                &key,
                                bucket,
                                m.rel_path,
                                ci as u32,
                                &ch_hash,
                                rec_len,
                            )
                            .is_err()
                            {
                                file_err = Some(CommitStatus::HashMismatch);
                                break;
                            }
                        } else {
                            if vfs_read_at(
                                H_DRIVE,
                                &dst_path[..dplen],
                                src_disk_off,
                                &mut s.chunk_buf[..plain_len],
                            )
                            .ok()
                                != Some(plain_len)
                            {
                                file_err = Some(CommitStatus::Inval);
                                break;
                            }
                            src_disk_off += plain_len as u64;
                        }
                    } else {
                        if seal_at_rest {
                            src_disk_off += (plain_len + AFSC_OVERHEAD) as u64;
                        } else {
                            src_disk_off += plain_len as u64;
                        }
                        let mut wout = [0u8; 8];
                        let Ok(wn) = encode_chunk_want(m.file_idx, ci as u16, &mut wout) else {
                            conn_broken = true;
                            break;
                        };
                        if send_noise_frame(conn_h, &mut tx, &wout[..wn]).is_err() {
                            conn_broken = true;
                            break;
                        }
                        let mut filled = 0usize;
                        while filled < plain_len {
                            let dlen = match recv_noise_frame(
                                conn_h,
                                &mut rx,
                                clock_ns().saturating_add(IO_DEADLINE_NS),
                            ) {
                                Ok(n) => n,
                                Err(e) => {
                                    if e == E_CANCELED {
                                        canceled = true;
                                    }
                                    conn_broken = true;
                                    break;
                                }
                            };
                            match decode_sync_frame(&s.pt_buf[..dlen]) {
                                Ok(SyncFrame::ChunkData(cd)) => {
                                    if cd.file_idx != m.file_idx
                                        || cd.chunk_idx != ci as u16
                                        || cd.total_chunk_len as usize != plain_len
                                        || cd.slice_off as usize != filled
                                    {
                                        file_err = Some(CommitStatus::Inval);
                                        break;
                                    }
                                    s.chunk_buf[filled..filled + cd.bytes.len()]
                                        .copy_from_slice(cd.bytes);
                                    filled += cd.bytes.len();
                                }
                                Ok(SyncFrame::Close(_)) => {
                                    conn_broken = true;
                                    break;
                                }
                                _ => {
                                    file_err = Some(CommitStatus::Inval);
                                    break;
                                }
                            }
                        }
                        if conn_broken || file_err.is_some() {
                            break;
                        }
                    }

                    let got_chunk_sha: [u8; 32] = Sha256::digest(&s.chunk_buf[..plain_len]).into();
                    let Some(want_chunk_sha) = m.chunk_hash(ci as u16) else {
                        file_err = Some(CommitStatus::Inval);
                        break;
                    };
                    if got_chunk_sha != want_chunk_sha {
                        file_err = Some(CommitStatus::HashMismatch);
                        break;
                    }
                    file_hasher.update(&s.chunk_buf[..plain_len]);

                    if seal_at_rest {
                        let key = s.seal_key;
                        match seal_chunk_afsc(
                            &key,
                            bucket,
                            m.rel_path,
                            ci as u32,
                            &got_chunk_sha,
                            plain_len,
                        ) {
                            Ok(rec_len) => {
                                if let Err(e) = vfs_write_stream(
                                    H_DRIVE,
                                    &tmp_path[..tplen],
                                    write_off,
                                    &s.sealed_buf[..rec_len],
                                ) {
                                    file_err = Some(map_vfs_status(e));
                                    break;
                                }
                                write_off += rec_len as u64;
                            }
                            Err(e) => {
                                file_err = Some(map_vfs_status(e));
                                break;
                            }
                        }
                    } else {
                        if let Err(e) = vfs_write_stream(
                            H_DRIVE,
                            &tmp_path[..tplen],
                            write_off,
                            &s.chunk_buf[..plain_len],
                        ) {
                            file_err = Some(map_vfs_status(e));
                            break;
                        }
                        write_off += plain_len as u64;
                    }
                }

                if conn_broken {
                    frame_copy[..flen].zeroize();
                    wipe_conn_scratch();
                    return canceled;
                }

                if file_err.is_none() {
                    let whole_sha: [u8; 32] = file_hasher.finalize().into();
                    if whole_sha != m.file_sha256 {
                        file_err = Some(CommitStatus::HashMismatch);
                    }
                }

                let ack_status = if let Some(st_err) = file_err {
                    let _ = vfs_delete(H_DRIVE, &tmp_path[..tplen]);
                    st_err
                } else if let Err(e) = ensure_parent_dirs(bucket, m.rel_path) {
                    let _ = vfs_delete(H_DRIVE, &tmp_path[..tplen]);
                    map_vfs_status(e)
                } else if let Err(e) = vfs_rename(H_DRIVE, &tmp_path[..tplen], &dst_path[..dplen]) {
                    let _ = vfs_delete(H_DRIVE, &tmp_path[..tplen]);
                    map_vfs_status(e)
                } else {
                    puts(b"[afri-sync] committed ");
                    puts(&dst_path[..dplen]);
                    puts(b"\n");
                    CommitStatus::Ok
                };

                frame_copy[..flen].zeroize();
                puts(b"[afri-sync] commit ack status=");
                puts(status_name(ack_status));
                puts(b"\n");
                let mut aout = [0u8; 8];
                if let Ok(an) = encode_commit_ack(file_idx, ack_status, &mut aout) {
                    if send_noise_frame(conn_h, &mut tx, &aout[..an]).is_err() {
                        break;
                    }
                }
            }
            Err(SyncProtoErr::BadPath) => {
                let bad_idx = if flen >= 3 && frame_copy[0] == REC_MANIFEST_ENTRY {
                    u16::from_le_bytes([frame_copy[1], frame_copy[2]])
                } else {
                    0
                };
                frame_copy[..flen].zeroize();
                let mut out = [0u8; 8];
                if let Ok(n) = encode_commit_ack(bad_idx, CommitStatus::Inval, &mut out) {
                    if send_noise_frame(conn_h, &mut tx, &out[..n]).is_err() {
                        break;
                    }
                }
                puts(b"[afri-sync] manifest path rejected\n");
            }
            _ => {
                frame_copy[..flen].zeroize();
                let mut out = [0u8; 8];
                if let Ok(n) = encode_commit_ack(0, CommitStatus::Inval, &mut out) {
                    let _ = send_noise_frame(conn_h, &mut tx, &out[..n]);
                }
                if let Ok(n) = encode_sync_close(CLOSE_MALFORMED, &mut out) {
                    let _ = send_noise_frame(conn_h, &mut tx, &out[..n]);
                }
                puts(b"[afri-sync] invalid frame rejected\n");
                break;
            }
        }
    }

    if !aborted {
        sweep_sync_tmp(bucket);
    }
    wipe_conn_scratch();
    canceled
}

fn serve_main(cfg: &SyncConfig) -> u64 {
    sweep_sync_tmp(cfg.bucket());
    let listener = sys5(SYS_TCP_LISTEN, H_NET, SYNC_PORT as u64, 4, 0, 0);
    if listener < 0 {
        puts(b"[afri-sync] failed to listen :51822\n");
        return 1;
    }
    let lh = listener as u64;
    puts(b"[afri-sync] listening :51822\n");
    loop {
        let mut peer_addr = [0u8; 8];
        let ch = sys5(SYS_TCP_ACCEPT, lh, peer_addr.as_mut_ptr() as u64, 25, 0, 0);
        if ch == E_CANCELED {
            break;
        }
        if ch == E_WOULDBLOCK {
            continue;
        }
        if ch < 0 {
            continue;
        }
        let conn_h = ch as u64;
        let canceled = handle_sync_connection(conn_h, cfg);
        let _ = sys5(SYS_TCP_CLOSE, conn_h, 0, 0, 0, 0);
        if canceled {
            break;
        }
    }
    let _ = sys5(SYS_TCP_CLOSE, lh, 0, 0, 0, 0);
    puts(b"[afri-sync] serve exit 0\n");
    0
}

fn collect_bucket_files(
    bucket: &[u8],
    files: &mut [([u8; MAX_REL_PATH_LEN], u8, u64); MAX_FILES_PER_BATCH],
) -> usize {
    let s = st();
    let mut n_files = 0usize;
    let mut dirs = [([0u8; MAX_REL_PATH_LEN], 0u8); 16];
    let mut dir_head = 0usize;
    let mut dir_tail = 1usize; // dirs[0] = empty relative prefix

    while dir_head < dir_tail && n_files < MAX_FILES_PER_BATCH {
        let prefix_len = dirs[dir_head].1 as usize;
        let prefix = dirs[dir_head].0;
        dir_head += 1;

        let mut scope_dir = [0u8; MAX_REL_PATH_LEN];
        let scope_dir_len = if prefix_len == 0 {
            if bucket.len() > scope_dir.len() {
                continue;
            }
            scope_dir[..bucket.len()].copy_from_slice(bucket);
            bucket.len()
        } else {
            let Some(len) = join_path(bucket, &prefix[..prefix_len], &mut scope_dir) else {
                continue;
            };
            len
        };

        let lr = sys5(
            SYS_VFS_LIST,
            H_DRIVE,
            scope_dir.as_ptr() as u64,
            scope_dir_len as u64,
            s.list_buf.as_mut_ptr() as u64,
            s.list_buf.len() as u64,
        );
        if lr <= 0 {
            continue;
        }
        let list_len = lr as usize;
        for line in s.list_buf[..list_len].split(|&b| b == b'\n') {
            if line.is_empty() || n_files >= MAX_FILES_PER_BATCH {
                continue;
            }
            let mut fields = line.split(|&b| b == b'\t');
            let Some(kind) = fields.next() else { continue };
            let Some(name) = fields.next() else { continue };
            let Some(sz_s) = fields.next() else { continue };
            if name.is_empty() || name.starts_with(b".") {
                continue;
            }
            let mut rel = [0u8; MAX_REL_PATH_LEN];
            let rlen = if prefix_len == 0 {
                if name.len() > rel.len() {
                    continue;
                }
                rel[..name.len()].copy_from_slice(name);
                name.len()
            } else {
                let Some(len) = join_path(&prefix[..prefix_len], name, &mut rel) else {
                    continue;
                };
                len
            };
            if kind == b"D" {
                let depth = rel[..rlen].iter().filter(|&&b| b == b'/').count();
                if depth < 4 && dir_tail < dirs.len() && validate_manifest_rel_path(&rel[..rlen]) {
                    dirs[dir_tail].0 = rel;
                    dirs[dir_tail].1 = rlen as u8;
                    dir_tail += 1;
                }
                continue;
            }
            if kind != b"F" || !validate_manifest_rel_path(&rel[..rlen]) {
                continue;
            }
            let Some(sz) = parse_u64_decimal(sz_s) else { continue };
            if expected_chunk_count(sz).is_none() {
                continue;
            }
            files[n_files].0 = rel;
            files[n_files].1 = rlen as u8;
            files[n_files].2 = sz;
            n_files += 1;
        }
    }
    n_files
}

fn push_main(cfg: &SyncConfig) -> u64 {
    let s = st();
    let peer = s.peers[0];
    let dst_ip = cfg.peer_ip_override.unwrap_or(peer.ip);
    let dst_port = cfg.peer_port_override.unwrap_or(peer.port);
    let ip_be = u32::from_be_bytes(dst_ip);

    load_epochs_db(cfg.bucket());
    let cur_ep = s.epochs[..s.n_epochs]
        .iter()
        .find(|e| e.pk == peer.pk)
        .map_or(0, |e| e.last_epoch);
    let sync_epoch = cur_ep.max(cfg.min_epoch).saturating_add(1);
    let _ = check_and_advance_epoch(&mut s.epochs, &mut s.n_epochs, &peer.pk, sync_epoch);
    let _ = save_epochs_db(cfg.bucket());

    let mut files = [([0u8; MAX_REL_PATH_LEN], 0u8, 0u64); MAX_FILES_PER_BATCH];
    let n_files = collect_bucket_files(cfg.bucket(), &mut files);
    puts(b"[afri-sync] push start bucket=");
    puts(cfg.bucket());
    puts(b" epoch=");
    put_u64(sync_epoch);
    puts(b" files=");
    put_u64(n_files as u64);
    puts(b"\n");

    let ch = sys5(SYS_TCP_DIAL, H_NET, ip_be as u64, dst_port as u64, 5000, 0);
    if ch < 0 {
        puts(b"[afri-sync] push dial failed\n");
        return 1;
    }
    let conn_h = ch as u64;

    let mut eph_sk = [0u8; 32];
    if !random_fill(&mut eph_sk) {
        let _ = sys5(SYS_TCP_CLOSE, conn_h, 0, 0, 0, 0);
        return 1;
    }
    let mut prologue = [0u8; SYNC_PROLOGUE_LEN];
    build_sync_prologue(sync_epoch, &mut prologue);
    let mut hs = Handshake::kk_initiator(s.node_sk, eph_sk, peer.pk, &prologue);
    eph_sk.zeroize();

    let mut m1 = alloc::vec::Vec::new();
    if hs.write_message(&[], &mut m1).is_err() {
        let _ = sys5(SYS_TCP_CLOSE, conn_h, 0, 0, 0, 0);
        return 1;
    }
    let mut prefix = [0u8; 10];
    prefix[..8].copy_from_slice(&sync_epoch.to_le_bytes());
    prefix[8..10].copy_from_slice(&(m1.len() as u16).to_le_bytes());
    if send_all(conn_h, &prefix).is_err() || send_all(conn_h, &m1).is_err() {
        let _ = sys5(SYS_TCP_CLOSE, conn_h, 0, 0, 0, 0);
        return 1;
    }

    let dl = clock_ns().saturating_add(IO_DEADLINE_NS);
    let mut m2_hdr = [0u8; 2];
    if recv_exact(conn_h, &mut m2_hdr, dl).is_err() {
        let _ = sys5(SYS_TCP_CLOSE, conn_h, 0, 0, 0, 0);
        return 1;
    }
    let m2_len = u16::from_le_bytes(m2_hdr) as usize;
    if m2_len < 32 || m2_len > 256 {
        let _ = sys5(SYS_TCP_CLOSE, conn_h, 0, 0, 0, 0);
        return 1;
    }
    let mut m2 = [0u8; 256];
    if recv_exact(conn_h, &mut m2[..m2_len], dl).is_err() {
        let _ = sys5(SYS_TCP_CLOSE, conn_h, 0, 0, 0, 0);
        return 1;
    }
    let mut m2_pt = alloc::vec::Vec::new();
    if hs.read_message(&m2[..m2_len], &mut m2_pt).is_err() {
        let _ = sys5(SYS_TCP_CLOSE, conn_h, 0, 0, 0, 0);
        return 1;
    }
    let (mut tx, mut rx) = hs.split();

    let (area_blocks, free_blocks) = vfs_statfs(H_DRIVE).unwrap_or((0, 0));
    let flags = if cfg.seal_at_rest { FLAG_SEAL_AT_REST } else { 0 };
    let mut hbuf = [0u8; 64];
    let Ok(hn) = encode_sync_hello(flags, sync_epoch, free_blocks, area_blocks, cfg.bucket(), &mut hbuf) else {
        let _ = sys5(SYS_TCP_CLOSE, conn_h, 0, 0, 0, 0);
        return 1;
    };
    if send_noise_frame(conn_h, &mut tx, &hbuf[..hn]).is_err() {
        let _ = sys5(SYS_TCP_CLOSE, conn_h, 0, 0, 0, 0);
        return 1;
    }
    let Ok(rhello_len) = recv_noise_frame(conn_h, &mut rx, clock_ns().saturating_add(IO_DEADLINE_NS)) else {
        let _ = sys5(SYS_TCP_CLOSE, conn_h, 0, 0, 0, 0);
        return 1;
    };
    match decode_sync_frame(&s.pt_buf[..rhello_len]) {
        Ok(SyncFrame::Hello(_)) => {}
        Ok(SyncFrame::CommitAck(ack)) => {
            puts(b"[afri-sync] peer rejected hello status=");
            puts(status_name(ack.status));
            puts(b"\n");
            let _ = sys5(SYS_TCP_CLOSE, conn_h, 0, 0, 0, 0);
            return 1;
        }
        Ok(SyncFrame::Close(c)) => {
            puts(b"[afri-sync] peer closed reason=");
            put_u64(c.reason as u64);
            puts(b"\n");
            let _ = sys5(SYS_TCP_CLOSE, conn_h, 0, 0, 0, 0);
            return 1;
        }
        _ => {
            let _ = sys5(SYS_TCP_CLOSE, conn_h, 0, 0, 0, 0);
            return 1;
        }
    }

    let mut exit_code = 0u64;
    for fi in 0..n_files {
        let rlen = files[fi].1 as usize;
        let rel = &files[fi].0[..rlen];
        let total_size = files[fi].2;
        let Some(n_chunks) = expected_chunk_count(total_size) else {
            continue;
        };
        let mut scope_rel = [0u8; MAX_REL_PATH_LEN];
        let Some(slen) = join_path(cfg.bucket(), rel, &mut scope_rel) else {
            continue;
        };
        let mut file_hasher = Sha256::new();
        let mut off = 0u64;
        for ci in 0..(n_chunks as usize) {
            let plain_len = if ci + 1 == n_chunks as usize {
                (total_size - (ci as u64) * (CHUNK_SIZE as u64)) as usize
            } else {
                CHUNK_SIZE
            };
            if vfs_read_at(H_DRIVE, &scope_rel[..slen], off, &mut s.chunk_buf[..plain_len]).ok()
                != Some(plain_len)
            {
                exit_code = 1;
                break;
            }
            off += plain_len as u64;
            file_hasher.update(&s.chunk_buf[..plain_len]);
            s.local_hashes[ci] = Sha256::digest(&s.chunk_buf[..plain_len]).into();
        }
        if exit_code != 0 {
            break;
        }
        let file_sha: [u8; 32] = file_hasher.finalize().into();
        let Ok(mlen) = encode_manifest_entry(
            fi as u16,
            rel,
            total_size,
            &file_sha,
            &s.local_hashes[..n_chunks as usize],
            &mut s.pt_buf,
        ) else {
            exit_code = 1;
            break;
        };
        if send_noise_frame(conn_h, &mut tx, &s.pt_buf[..mlen]).is_err() {
            exit_code = 1;
            break;
        }

        let mut sent_chunks = 0usize;
        loop {
            let flen = match recv_noise_frame(conn_h, &mut rx, clock_ns().saturating_add(IO_DEADLINE_NS)) {
                Ok(n) => n,
                Err(_) => {
                    exit_code = 1;
                    break;
                }
            };
            let mut fcopy = [0u8; 64];
            if flen > fcopy.len() {
                exit_code = 1;
                break;
            }
            fcopy[..flen].copy_from_slice(&s.pt_buf[..flen]);
            match decode_sync_frame(&fcopy[..flen]) {
                Ok(SyncFrame::ChunkWant(cw)) => {
                    if cw.file_idx != fi as u16 || cw.chunk_idx >= n_chunks {
                        exit_code = 1;
                        break;
                    }
                    let ci = cw.chunk_idx as usize;
                    let plain_len = if ci + 1 == n_chunks as usize {
                        (total_size - (ci as u64) * (CHUNK_SIZE as u64)) as usize
                    } else {
                        CHUNK_SIZE
                    };
                    if vfs_read_at(
                        H_DRIVE,
                        &scope_rel[..slen],
                        (ci as u64) * (CHUNK_SIZE as u64),
                        &mut s.chunk_buf[..plain_len],
                    )
                    .ok()
                        != Some(plain_len)
                    {
                        exit_code = 1;
                        break;
                    }
                    let mut slice_off = 0usize;
                    while slice_off < plain_len {
                        let sl = (plain_len - slice_off).min(MAX_CHUNK_SLICE);
                        let Ok(dn) = encode_chunk_data(
                            cw.file_idx,
                            cw.chunk_idx,
                            slice_off as u16,
                            plain_len as u32,
                            &s.chunk_buf[slice_off..slice_off + sl],
                            &mut s.pt_buf,
                        ) else {
                            exit_code = 1;
                            break;
                        };
                        if send_noise_frame(conn_h, &mut tx, &s.pt_buf[..dn]).is_err() {
                            exit_code = 1;
                            break;
                        }
                        slice_off += sl;
                    }
                    if exit_code != 0 {
                        break;
                    }
                    sent_chunks += 1;
                }
                Ok(SyncFrame::CommitAck(ack)) => {
                    puts(b"[afri-sync] push file=");
                    puts(rel);
                    puts(b" sent_chunks=");
                    put_u64(sent_chunks as u64);
                    puts(b" status=");
                    puts(status_name(ack.status));
                    puts(b"\n");
                    if ack.status != CommitStatus::Ok {
                        exit_code = 1;
                    }
                    break;
                }
                _ => {
                    exit_code = 1;
                    break;
                }
            }
        }
        if exit_code != 0 {
            break;
        }
    }

    let mut done_b = [0u8; 4];
    if let Ok(dn) = encode_sync_done(&mut done_b) {
        let _ = send_noise_frame(conn_h, &mut tx, &done_b[..dn]);
    }
    let _ = sys5(SYS_TCP_CLOSE, conn_h, 0, 0, 0, 0);
    wipe_conn_scratch();
    puts(b"[afri-sync] push exit ");
    put_u64(exit_code);
    puts(b"\n");
    exit_code
}

fn selftest_main(cfg: &SyncConfig) -> u64 {
    let s = st();
    let Ok((area_b, free_b)) = vfs_statfs(H_DRIVE) else {
        puts(b"[afri-sync] selftest FAIL statfs\n");
        return 1;
    };
    puts(b"[afri-sync] statfs area=");
    put_u64(area_b);
    puts(b" free=");
    put_u64(free_b);
    puts(b"\n");

    for bad in [
        b"../etc/shadow".as_slice(),
        b".sync_tmp/x",
        b".tokens.db",
        b"a/.tokens.db",
        b"./notes.txt",
        b"a\\b",
    ] {
        if validate_manifest_rel_path(bad) {
            puts(b"[afri-sync] selftest FAIL bad path\n");
            return 1;
        }
    }

    // AFSC seal/open + tampered tag check
    let mut key = [0x33u8; 32];
    if s.has_seal_key {
        key = s.seal_key;
    }
    let msg = b"AfriSync AFSC selftest payload";
    s.chunk_buf[..msg.len()].copy_from_slice(msg);
    let plain_sha: [u8; 32] = Sha256::digest(msg).into();
    let Ok(rec_len) = seal_chunk_afsc(&key, cfg.bucket(), b"selftest.bin", 0, &plain_sha, msg.len()) else {
        key.zeroize();
        puts(b"[afri-sync] selftest FAIL afsc seal\n");
        return 1;
    };
    if open_chunk_afsc_into_chunk_buf(&key, cfg.bucket(), b"selftest.bin", 0, &plain_sha, rec_len).ok()
        != Some(msg.len())
        || &s.chunk_buf[..msg.len()] != msg
    {
        key.zeroize();
        puts(b"[afri-sync] selftest FAIL afsc open\n");
        return 1;
    }
    // Tamper 1 bit in AEAD tag
    s.sealed_buf[rec_len - 1] ^= 0x01;
    if open_chunk_afsc_into_chunk_buf(&key, cfg.bucket(), b"selftest.bin", 0, &plain_sha, rec_len).is_ok() {
        key.zeroize();
        puts(b"[afri-sync] selftest FAIL tampered afsc accepted\n");
        return 1;
    }
    key.zeroize();

    // Check list hiding on backup bucket
    let lr = sys5(
        SYS_VFS_LIST,
        H_DRIVE,
        b"backup".as_ptr() as u64,
        6,
        s.list_buf.as_mut_ptr() as u64,
        s.list_buf.len() as u64,
    );
    if lr > 0 {
        let listing = &s.list_buf[..lr as usize];
        if listing.windows(9).any(|w| w == b".sync_tmp" || w == b".tokens.d") {
            puts(b"[afri-sync] selftest FAIL dotfile leaked in list\n");
            return 1;
        }
    }

    let mut tmp_peers = [PeerEntry::empty(); MAX_PEERS];
    let v1_sample = b"v1 1111111111111111111111111111111111111111111111111111111111111111 10.0.2.15 4400 9 0003\n\
                       2222222222222222222222222222222222222222222222222222222222222222 10.0.2.16:51829\n\
                       v1 0000000000000000000000000000000000000000000000000000000000000000 10.0.2.17 4400 1 0003\n";
    if parse_peers_db_compat(v1_sample, &mut tmp_peers) != 2
        || tmp_peers[0].ip != [10, 0, 2, 15]
        || tmp_peers[0].port != SYNC_PORT
        || tmp_peers[1].ip != [10, 0, 2, 16]
        || tmp_peers[1].port != 51829
    {
        puts(b"[afri-sync] selftest FAIL peers.db compat\n");
        return 1;
    }

    puts(b"[afri-sync] selftest PASS\n");
    0
}

fn verify_main(cfg: &SyncConfig) -> u64 {
    let s = st();
    let lr = sys5(
        SYS_VFS_LIST,
        H_DRIVE,
        cfg.bucket().as_ptr() as u64,
        cfg.bucket().len() as u64,
        s.list_buf.as_mut_ptr() as u64,
        s.list_buf.len() as u64,
    );
    if lr < 0 {
        puts(b"[afri-sync] verify list failed\n");
        return 1;
    }
    let list_len = lr as usize;
    let mut scope_rel = [0u8; MAX_REL_PATH_LEN];
    for line in s.list_buf[..list_len].split(|&b| b == b'\n') {
        if line.is_empty() {
            continue;
        }
        let mut fields = line.split(|&b| b == b'\t');
        let Some(kind) = fields.next() else { continue };
        let Some(name) = fields.next() else { continue };
        let Some(sz_s) = fields.next() else { continue };
        if kind != b"F" {
            continue;
        }
        let Some(sz) = parse_u64_decimal(sz_s) else { continue };
        let Some(slen) = join_path(cfg.bucket(), name, &mut scope_rel) else { continue };
        let mut hasher = Sha256::new();
        let mut off = 0u64;
        while off < sz {
            let take = ((sz - off) as usize).min(CHUNK_SIZE);
            if vfs_read_at(H_DRIVE, &scope_rel[..slen], off, &mut s.chunk_buf[..take]).ok() != Some(take) {
                return 1;
            }
            hasher.update(&s.chunk_buf[..take]);
            off += take as u64;
        }
        let dig: [u8; 32] = hasher.finalize().into();
        puts(b"[afri-sync] verify ");
        puts(&scope_rel[..slen]);
        puts(b" size=");
        put_u64(sz);
        puts(b" sha256=");
        put_hex(&dig);
        puts(b"\n");
    }
    0
}

#[no_mangle]
pub extern "C" fn sync_start(mode_arg: u64, flags_arg: u64) -> ! {
    let h_st = sys5(SYS_VMO_CREATE, STATE_MAX as u64, 0, 0, 0, 0);
    let at_st = if h_st >= 0 {
        sys5(SYS_VMO_MAP, h_st as u64, 0, STATE_MAX as u64, 3, 0)
    } else {
        h_st
    };
    if at_st != MAP_LO as i64 {
        puts(b"[afri-sync] failed to map state VMO\n");
        exit(1);
    }
    let h_stk = sys5(SYS_VMO_CREATE, STACK_BYTES, 0, 0, 0, 0);
    let at_stk = if h_stk >= 0 {
        sys5(SYS_VMO_MAP, h_stk as u64, 0, STACK_BYTES, 3, 0)
    } else {
        h_stk
    };
    if at_stk <= 0 {
        puts(b"[afri-sync] failed to map stack VMO\n");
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
            in("rsi") flags_arg,
            in("rax") sync_main as extern "C" fn(u64, u64) -> !,
            options(noreturn)
        );
    }
}

extern "C" fn sync_main(mode_arg: u64, flags_arg: u64) -> ! {
    let cfg = load_config(flags_arg);
    if !verify_confinement() {
        wipe_all_secrets();
        exit(1);
    }
    let code = match mode_arg {
        1 => {
            if !load_cluster_keys() {
                puts(b"[afri-sync] failed to load cluster keys\n");
                1
            } else {
                serve_main(&cfg)
            }
        }
        2 => {
            if !load_cluster_keys() {
                puts(b"[afri-sync] failed to load cluster keys\n");
                1
            } else {
                push_main(&cfg)
            }
        }
        3 => {
            let _ = load_cluster_keys();
            selftest_main(&cfg)
        }
        4 => verify_main(&cfg),
        _ => 1,
    };
    wipe_all_secrets();
    exit(code);
}

#[panic_handler]
fn panic(_: &PanicInfo) -> ! {
    // SAFETY: single thread; read out_of_memory flag from DATA_VA HeapSlot.
    if unsafe { (*heap_slot()).out_of_memory } {
        puts(b"[afri-sync] out of heap memory\n");
        wipe_all_secrets();
        exit(71);
    }
    puts(b"[afri-sync] panic\n");
    wipe_all_secrets();
    exit(1);
}
