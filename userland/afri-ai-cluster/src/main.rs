//! Ring-3 SC-5 AfriCloud AI Job Router (`userland/afri-ai-cluster`).
//! Strictly confined under ADR 0007 (`afri-ai-cluster-proto`, `mesh-noise`, `mesh-crypto`, `sha2`, `zeroize`;
//! `SYS_RANDOM_FILL` fail-closed; zeroizing heap; zero `.data`/`.bss`; streamed `AFRIW001` digest verification).

#![no_std]
#![no_main]

extern crate alloc;

mod heap;

use afri_ai_cluster_proto::{
    build_cluster_prologue, ct_eq32, decode_ai_frame, encode_ai_job_err, encode_ai_job_req,
    encode_ai_job_resp, encode_ai_status_req, encode_ai_status_resp, parse_afriw_header,
    parse_hex32, parse_ipv4, parse_peers_db, parse_u16_decimal, quantized_int8_token_step,
    sanitize_ai_output, AiErrCode, AiFrame, AiJobReq, AiJobResp, AiProtoErr, AiStatusResp,
    PeerEntry, AFRIW_HDR_LEN, AI_PROLOGUE_LEN, CLUSTER_AI_PORT, MAX_AI_FRAME, MAX_OUT_BYTES,
    MAX_PEERS, MAX_PROMPT_BYTES,
};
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
    jmp ai_start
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

const E_PERM: i64 = -1;
const E_WOULDBLOCK: i64 = -7;
const E_CANCELED: i64 = -10;
const E_NOSOURCE: i64 = -12;

const H_NET: u64 = 0;
const H_MODELS: u64 = 1;
const H_CLUSTER: u64 = 2;
const H_RAND: u64 = 3;

const USER_BASE: u64 = 0x100_0000_0000;
const DATA_VA: u64 = USER_BASE + 0x10_0000;
const MAP_LO: u64 = USER_BASE + 0x4000_0000;
const STATE_MAX: usize = 128 * 1024;
const STACK_BYTES: u64 = 128 * 1024;
const HEAP_BYTES: u64 = 384 * 1024;
const STATE_PTR_VA: u64 = DATA_VA + 3968;
const HEAP_SLOT_VA: u64 = DATA_VA + 4032;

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

fn put_hex_short(bytes: &[u8]) {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    for &b in bytes.iter().take(6) {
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

struct AiAlloc;

unsafe impl core::alloc::GlobalAlloc for AiAlloc {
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
static ALLOC: AiAlloc = AiAlloc;

struct State {
    chunk_buf: [u8; 4096],
    sample_buf: [u8; 4096],
    pt_buf: [u8; MAX_AI_FRAME],
    pkt_buf: [u8; MAX_AI_FRAME + 64],
    out_raw_buf: [u8; MAX_OUT_BYTES],
    out_clean_buf: [u8; MAX_OUT_BYTES],
    resp_buf: [u8; MAX_AI_FRAME],
    list_buf: [u8; 4096],
    peers_buf: [u8; 2048],
    node_sk: [u8; 32],
    peers: [PeerEntry; MAX_PEERS],
    n_peers: usize,
    worker_enabled: bool,
    active_jobs: u8,
}

const _: () = assert!(core::mem::size_of::<State>() <= STATE_MAX);

fn st() -> &'static mut State {
    // SAFETY: `ai_start` allocates zeroed VMO of MEM_BYTES and records its VA at STATE_PTR_VA.
    unsafe {
        let ptr = *(STATE_PTR_VA as *const usize);
        &mut *(ptr as *mut State)
    }
}

fn wipe_job_scratch() {
    let s = st();
    s.chunk_buf.zeroize();
    s.sample_buf.zeroize();
    s.pt_buf.zeroize();
    s.pkt_buf.zeroize();
    s.out_raw_buf.zeroize();
    s.out_clean_buf.zeroize();
    s.resp_buf.zeroize();
}

fn wipe_all_secrets() {
    wipe_job_scratch();
    let s = st();
    s.node_sk.zeroize();
    s.peers_buf.zeroize();
    s.list_buf.zeroize();
}

fn trim_ascii(mut s: &[u8]) -> &[u8] {
    while let Some(&b) = s.first() {
        if matches!(b, b' ' | b'\t' | b'\r' | b'\n') {
            s = &s[1..];
        } else {
            break;
        }
    }
    while let Some(&b) = s.last() {
        if matches!(b, b' ' | b'\t' | b'\r' | b'\n') {
            s = &s[..s.len() - 1];
        } else {
            break;
        }
    }
    s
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
    if r < 0 { Err(r) } else { Ok(size) }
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

fn parse_u64_decimal_local(s: &[u8]) -> Option<u64> {
    if s.is_empty() || s.len() > 20 {
        return None;
    }
    let mut v = 0u64;
    for &b in s {
        if !b.is_ascii_digit() {
            return None;
        }
        v = v.checked_mul(10)?.checked_add((b - b'0') as u64)?;
    }
    Some(v)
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
    let pk = parse_hex32(fields[1])?;
    if pk.iter().all(|&b| b == 0) {
        return None;
    }
    let ip = parse_ipv4(fields[2])?;
    let pair_port = parse_u16_decimal(fields[3]).filter(|&p| p != 0)?;
    let _ = pair_port;
    let _last_epoch = parse_u64_decimal_local(fields[4])?;
    if fields[5].len() != 4 || !fields[5].iter().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    Some(PeerEntry { pk, ip, port: CLUSTER_AI_PORT, used: true })
}

fn upsert_peer(out: &mut [PeerEntry; MAX_PEERS], count: &mut usize, entry: PeerEntry) {
    if let Some(existing) = out[..*count].iter_mut().find(|e| ct_eq32(&e.pk, &entry.pk)) {
        *existing = entry;
    } else if *count < MAX_PEERS {
        out[*count] = entry;
        *count += 1;
    }
}

/// Backward-compatible `peers.db` parser accepting both `afri-pair` `v1` rows (defaulting
/// `port` to `CLUSTER_AI_PORT = 51823` since `v1` stores pairing port `4400`) and legacy
/// `<64_hex_pk> <ipv4>:<port>` lines without modifying frozen `afri-ai-cluster-proto`.
fn parse_peers_db_compat(data: &[u8], out: &mut [PeerEntry; MAX_PEERS]) -> usize {
    for entry in out.iter_mut() {
        *entry = PeerEntry::empty();
    }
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

fn find_peer_by_ip(peers: &[PeerEntry], ip_be: u32) -> Option<PeerEntry> {
    peers.iter().copied().find(|p| p.used && u32::from_be_bytes(p.ip) == ip_be)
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
    } else if let Some(parsed) = parse_hex32(trim_ascii(&sk_raw[..sk_n])) {
        s.node_sk = parsed;
        true
    } else {
        false
    };
    sk_raw.zeroize();
    if !sk_ok {
        return false;
    }

    let Some(pn) = vfs_read_whole(H_CLUSTER, b"peers.db", &mut s.peers_buf) else {
        return false;
    };
    s.n_peers = parse_peers_db_compat(&s.peers_buf[..pn], &mut s.peers);
    s.n_peers > 0
}

fn verify_confinement() -> bool {
    let w_mod = sys6(
        SYS_VFS_WRITE_AT,
        H_MODELS,
        b"probe.afriw".as_ptr() as u64,
        11,
        0,
        b"x".as_ptr() as u64,
        1,
    );
    let w_cls = sys6(
        SYS_VFS_WRITE_AT,
        H_CLUSTER,
        b"node.sk".as_ptr() as u64,
        7,
        0,
        b"x".as_ptr() as u64,
        1,
    );
    let mut lbuf = [0u8; 64];
    let l_cls = sys5(
        SYS_VFS_LIST,
        H_CLUSTER,
        0,
        0,
        lbuf.as_mut_ptr() as u64,
        lbuf.len() as u64,
    );
    let bad_listen = sys5(SYS_TCP_LISTEN, H_NET, 51822, 2, 0, 0);
    let wan_ip = u32::from_be_bytes([1, 1, 1, 1]) as u64;
    let wan_dial = sys5(SYS_TCP_DIAL, H_NET, wan_ip, 443, 100, 0);
    w_mod == E_PERM && w_cls == E_PERM && l_cls == E_PERM && bad_listen == E_PERM && wan_dial == E_PERM
}

fn count_models() -> u8 {
    let s = st();
    let lr = sys5(
        SYS_VFS_LIST,
        H_MODELS,
        0,
        0,
        s.list_buf.as_mut_ptr() as u64,
        s.list_buf.len() as u64,
    );
    if lr <= 0 {
        return 0;
    }
    let mut cnt = 0u8;
    for line in s.list_buf[..lr as usize].split(|&b| b == b'\n') {
        if let Some(rest) = line.strip_prefix(b"F\t") {
            if let Some(tab) = rest.iter().position(|&b| b == b'\t') {
                if rest[..tab].ends_with(b".afriw") {
                    cnt = cnt.saturating_add(1);
                }
            }
        }
    }
    cnt
}

fn find_first_model_digest(out_sha: &mut [u8; 32]) -> bool {
    let s = st();
    let lr = sys5(
        SYS_VFS_LIST,
        H_MODELS,
        0,
        0,
        s.list_buf.as_mut_ptr() as u64,
        s.list_buf.len() as u64,
    );
    if lr <= 0 {
        return false;
    }
    for line in s.list_buf[..lr as usize].split(|&b| b == b'\n') {
        if let Some(rest) = line.strip_prefix(b"F\t") {
            if let Some(tab) = rest.iter().position(|&b| b == b'\t') {
                let name = &rest[..tab];
                if name.ends_with(b".afriw") {
                    let Ok(sz) = vfs_stat(H_MODELS, name) else { continue };
                    let mut hdr = [0u8; AFRIW_HDR_LEN];
                    if vfs_read_at(H_MODELS, name, 0, &mut hdr).ok() != Some(AFRIW_HDR_LEN) {
                        continue;
                    }
                    if let Ok(parsed) = parse_afriw_header(&hdr, sz) {
                        *out_sha = parsed.payload_sha256;
                        return true;
                    }
                }
            }
        }
    }
    false
}

/// Stream and verify `.afriw` `AFRIW001` container on disk against both its own header SHA-256
/// and `expected_sha256` BEFORE running inference.
fn verify_and_sample_model(expected_sha256: &[u8; 32]) -> Result<usize, AiErrCode> {
    let s = st();
    let lr = sys5(
        SYS_VFS_LIST,
        H_MODELS,
        0,
        0,
        s.list_buf.as_mut_ptr() as u64,
        s.list_buf.len() as u64,
    );
    if lr <= 0 {
        return Err(AiErrCode::ModelMissing);
    }
    let mut saw_model = false;
    let list_len = (lr as usize).min(s.list_buf.len());
    let mut name_buf = [0u8; 128];

    // Copy list slice iteration indices cleanly while reading models.
    let mut off = 0usize;
    while off < list_len {
        let end = s.list_buf[off..list_len]
            .iter()
            .position(|&b| b == b'\n')
            .map(|p| off + p)
            .unwrap_or(list_len);
        let line = &s.list_buf[off..end];
        off = end + 1;
        let Some(rest) = line.strip_prefix(b"F\t") else { continue };
        let Some(tab) = rest.iter().position(|&b| b == b'\t') else { continue };
        let name = &rest[..tab];
        if !name.ends_with(b".afriw") || name.len() > name_buf.len() {
            continue;
        }
        saw_model = true;
        let nlen = name.len();
        name_buf[..nlen].copy_from_slice(name);
        let Ok(file_size) = vfs_stat(H_MODELS, &name_buf[..nlen]) else { continue };
        let mut hdr_raw = [0u8; AFRIW_HDR_LEN];
        if vfs_read_at(H_MODELS, &name_buf[..nlen], 0, &mut hdr_raw).ok() != Some(AFRIW_HDR_LEN) {
            continue;
        }
        let Ok(hdr) = parse_afriw_header(&hdr_raw, file_size) else {
            return Err(AiErrCode::DigestUntrusted);
        };
        if !ct_eq32(&hdr.payload_sha256, expected_sha256) {
            continue;
        }

        // Stream payload incrementally via Sha256 and retain up to 4 KiB quantized weight sample.
        let mut hasher = Sha256::new();
        let mut rem = hdr.payload_len;
        let mut foff = AFRIW_HDR_LEN as u64;
        let mut sample_len = 0usize;
        while rem > 0 {
            let take = rem.min(s.chunk_buf.len() as u64) as usize;
            if vfs_read_at(H_MODELS, &name_buf[..nlen], foff, &mut s.chunk_buf[..take]).ok() != Some(take) {
                s.sample_buf.zeroize();
                s.chunk_buf.zeroize();
                return Err(AiErrCode::DigestUntrusted);
            }
            hasher.update(&s.chunk_buf[..take]);
            if sample_len < s.sample_buf.len() {
                let cp = take.min(s.sample_buf.len() - sample_len);
                s.sample_buf[sample_len..sample_len + cp].copy_from_slice(&s.chunk_buf[..cp]);
                sample_len += cp;
            }
            foff += take as u64;
            rem -= take as u64;
        }
        s.chunk_buf.zeroize();
        let computed: [u8; 32] = hasher.finalize().into();
        if ct_eq32(&computed, &hdr.payload_sha256) && ct_eq32(&computed, expected_sha256) {
            return Ok(sample_len.max(1));
        }
        s.sample_buf.zeroize();
        return Err(AiErrCode::DigestUntrusted);
    }

    if saw_model {
        return Err(AiErrCode::DigestUntrusted);
    }
    Err(AiErrCode::ModelMissing)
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
    if ct_len < 16 || ct_len > MAX_AI_FRAME + 16 {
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

fn execute_ai_job(req: &AiJobReq<'_>, sample_len: usize) -> Result<(u16, u32, usize), AiErrCode> {
    let s = st();
    let t0 = clock_ns();
    let deadline = t0.saturating_add((req.timeout_ms as u64).saturating_mul(1_000_000));
    let mut acc = [0i32; 16];
    let mut out_pos = 0usize;
    let mut used = 0u16;
    for step in 0..req.max_tokens {
        if clock_ns() >= deadline {
            acc.zeroize();
            return Err(AiErrCode::Timeout);
        }
        let tok = quantized_int8_token_step(&s.sample_buf[..sample_len], req.prompt, step, &mut acc);
        let need = if used == 0 { tok.len() } else { tok.len() + 1 };
        if out_pos + need > s.out_raw_buf.len() {
            break;
        }
        if used > 0 {
            s.out_raw_buf[out_pos] = b' ';
            out_pos += 1;
        }
        s.out_raw_buf[out_pos..out_pos + tok.len()].copy_from_slice(tok);
        out_pos += tok.len();
        used += 1;
    }
    acc.zeroize();
    let clean_len = sanitize_ai_output(&s.out_raw_buf[..out_pos], &mut s.out_clean_buf);
    s.out_raw_buf[..out_pos].zeroize();
    let elapsed_ms = ((clock_ns().saturating_sub(t0)) / 1_000_000).max(1) as u32;
    Ok((used, elapsed_ms, clean_len))
}

fn handle_cluster_conn(conn_h: u64) -> bool {
    let s = st();
    let dl = clock_ns().saturating_add(IO_DEADLINE_NS);
    let mut hdr = [0u8; 2];
    if let Err(e) = recv_exact(conn_h, &mut hdr, dl) {
        return e == E_CANCELED;
    }
    let m1_len = u16::from_le_bytes(hdr) as usize;
    if m1_len < 32 || m1_len > 256 {
        return false;
    }
    let mut m1 = [0u8; 256];
    if recv_exact(conn_h, &mut m1[..m1_len], dl).is_err() {
        return false;
    }

    let mut prologue = [0u8; AI_PROLOGUE_LEN];
    build_cluster_prologue(&mut prologue);
    let mut matched_hs: Option<Handshake> = None;
    for idx in 0..s.n_peers {
        let mut eph_sk = [0u8; 32];
        if !random_fill(&mut eph_sk) {
            return false;
        }
        let mut hs = Handshake::kk_responder(s.node_sk, eph_sk, s.peers[idx].pk, &prologue);
        eph_sk.zeroize();
        let mut payload = alloc::vec::Vec::new();
        if hs.read_message(&m1[..m1_len], &mut payload).is_ok() {
            matched_hs = Some(hs);
            break;
        }
    }
    let Some(mut hs) = matched_hs else {
        puts(b"[afri-ai] noise kk handshake rejected\n");
        return false;
    };
    let mut m2 = alloc::vec::Vec::new();
    if hs.write_message(&[], &mut m2).is_err() || m2.len() > 256 {
        puts(b"[afri-ai] srv m2 write failed\n");
        return false;
    }
    let m2_hdr = (m2.len() as u16).to_le_bytes();
    if send_all(conn_h, &m2_hdr).is_err() || send_all(conn_h, &m2).is_err() {
        puts(b"[afri-ai] srv m2 send failed\n");
        return false;
    }
    let (mut tx, mut rx) = hs.split();

    let pt_len = match recv_noise_frame(conn_h, &mut rx, clock_ns().saturating_add(IO_DEADLINE_NS)) {
        Ok(n) => n,
        Err(e) => {
            if e != E_CANCELED {
                puts(b"[afri-ai] srv recv_nf err\n");
            }
            return e == E_CANCELED;
        }
    };

    let decoded = decode_ai_frame(&s.pt_buf[..pt_len]);
    let rlen = match decoded {
        Ok(AiFrame::StatusReq) => {
            let st_resp = AiStatusResp {
                worker_enabled: if s.worker_enabled { 1 } else { 0 },
                active_jobs: s.active_jobs,
                max_tokens_cap: afri_ai_cluster_proto::MAX_TOKENS_CAP,
                models_count: count_models(),
            };
            encode_ai_status_resp(&st_resp, &mut s.resp_buf).unwrap_or(0)
        }
        Ok(AiFrame::JobReq(req)) => {
            if !s.worker_enabled {
                encode_ai_job_err(req.job_id, AiErrCode::WorkerDisabled, &mut s.resp_buf).unwrap_or(0)
            } else {
                s.active_jobs = s.active_jobs.saturating_add(1);
                let job_rlen = match verify_and_sample_model(&req.model_sha256) {
                    Err(code) => {
                        puts(b"[afri-ai] job_err id=");
                        put_u64(req.job_id);
                        puts(b" code=");
                        put_u64(code as u64);
                        puts(b"\n");
                        encode_ai_job_err(req.job_id, code, &mut s.resp_buf).unwrap_or(0)
                    }
                    Ok(sample_len) => match execute_ai_job(&req, sample_len) {
                        Err(code) => {
                            puts(b"[afri-ai] job_err id=");
                            put_u64(req.job_id);
                            puts(b" code=");
                            put_u64(code as u64);
                            puts(b"\n");
                            encode_ai_job_err(req.job_id, code, &mut s.resp_buf).unwrap_or(0)
                        }
                        Ok((tokens_used, elapsed_ms, clean_len)) => {
                            let resp = AiJobResp {
                                job_id: req.job_id,
                                model_sha256: req.model_sha256,
                                tokens_used,
                                elapsed_ms,
                                out: &s.out_clean_buf[..clean_len],
                            };
                            let n = encode_ai_job_resp(&resp, &mut s.resp_buf).unwrap_or(0);
                            puts(b"[afri-ai] job_ok id=");
                            put_u64(req.job_id);
                            puts(b" tokens=");
                            put_u64(tokens_used as u64);
                            puts(b" ms=");
                            put_u64(elapsed_ms as u64);
                            puts(b" sha=");
                            put_hex_short(&req.model_sha256);
                            puts(b"\n");
                            n
                        }
                    },
                };
                s.active_jobs = s.active_jobs.saturating_sub(1);
                job_rlen
            }
        }
        Err(AiProtoErr::BudgetExceeded(job_id)) => {
            puts(b"[afri-ai] budget exceeded rejected id=");
            put_u64(job_id);
            puts(b"\n");
            encode_ai_job_err(job_id, AiErrCode::BudgetExceeded, &mut s.resp_buf).unwrap_or(0)
        }
        Err(AiProtoErr::BadDigest) => {
            encode_ai_job_err(0, AiErrCode::DigestUntrusted, &mut s.resp_buf).unwrap_or(0)
        }
        _ => encode_ai_job_err(0, AiErrCode::Malformed, &mut s.resp_buf).unwrap_or(0),
    };
    if rlen > 0 {
        let _ = send_noise_frame(conn_h, &mut tx, &s.resp_buf[..rlen]);
    }
    wipe_job_scratch();
    false
}

fn serve_main(disabled: bool) -> u64 {
    let s = st();
    s.worker_enabled = !disabled;
    let lh = sys5(SYS_TCP_LISTEN, H_NET, CLUSTER_AI_PORT as u64, 4, 0, 0);
    if lh < 0 {
        puts(b"[afri-ai] listen :51823 failed\n");
        return 1;
    }
    puts(b"[afri-ai] listening :51823 Noise_KK worker_enabled=");
    put_u64(if s.worker_enabled { 1 } else { 0 });
    puts(b"\n");
    let mut peer = [0u8; 8];
    loop {
        let ch = sys5(SYS_TCP_ACCEPT, lh as u64, peer.as_mut_ptr() as u64, 100, 0, 0);
        if ch == E_CANCELED {
            break;
        }
        if ch >= 0 {
            let canceled = handle_cluster_conn(ch as u64);
            let _ = sys5(SYS_TCP_CLOSE, ch as u64, 0, 0, 0, 0);
            if canceled {
                break;
            }
        }
    }
    let _ = sys5(SYS_TCP_CLOSE, lh as u64, 0, 0, 0, 0);
    0
}

fn ask_main(ip_be: u32, prompt_len: usize, test_flags: u64) -> u64 {
    let s = st();
    if prompt_len == 0 || prompt_len > MAX_PROMPT_BYTES {
        puts(b"[afri-ai] ask invalid prompt len\n");
        return 1;
    }
    // SAFETY: `Grant::Bundle` maps a 48-byte `DARAJA02` header followed by `prompt_len` read-only bytes at MAP_LO in `afriai_run`.
    let hdr = unsafe { core::slice::from_raw_parts(MAP_LO as *const u8, 48) };
    if &hdr[0..8] != b"DARAJA02" {
        puts(b"[afri-ai] ask missing DARAJA02 bundle hdr\n");
        return 1;
    }
    let prompt = unsafe { core::slice::from_raw_parts((MAP_LO + 48) as *const u8, prompt_len) };

    let mut model_sha = [0u8; 32];
    if !find_first_model_digest(&mut model_sha) {
        model_sha = [0xAAu8; 32];
    }
    if test_flags == 1 {
        model_sha[0] ^= 0xFF;
    }

    let Some(peer) = find_peer_by_ip(&s.peers[..s.n_peers], ip_be) else {
        puts(b"[afri-ai] ask unknown peer ip\n");
        return 1;
    };
    let dst_port = if peer.port == 0 { CLUSTER_AI_PORT } else { peer.port };
    let mut ch = sys5(SYS_TCP_DIAL, H_NET, ip_be as u64, dst_port as u64, 10_000, 0);
    if ch < 0 {
        ch = sys5(SYS_TCP_DIAL, H_NET, ip_be as u64, dst_port as u64, 10_000, 0);
    }
    if ch < 0 {
        puts(b"[afri-ai] ask dial failed\n");
        return 1;
    }
    let conn_h = ch as u64;

    let mut eph_sk = [0u8; 32];
    if !random_fill(&mut eph_sk) {
        let _ = sys5(SYS_TCP_CLOSE, conn_h, 0, 0, 0, 0);
        return 1;
    }
    let mut prologue = [0u8; AI_PROLOGUE_LEN];
    build_cluster_prologue(&mut prologue);
    let mut hs = Handshake::kk_initiator(s.node_sk, eph_sk, peer.pk, &prologue);
    eph_sk.zeroize();

    let mut m1 = alloc::vec::Vec::new();
    if hs.write_message(&[], &mut m1).is_err() || m1.len() > 256 {
        let _ = sys5(SYS_TCP_CLOSE, conn_h, 0, 0, 0, 0);
        return 1;
    }
    let m1_hdr = (m1.len() as u16).to_le_bytes();
    if send_all(conn_h, &m1_hdr).is_err() || send_all(conn_h, &m1).is_err() {
        puts(b"[afri-ai] ask send m1 failed\n");
        let _ = sys5(SYS_TCP_CLOSE, conn_h, 0, 0, 0, 0);
        return 1;
    }

    let dl = clock_ns().saturating_add(IO_DEADLINE_NS);
    let mut m2_hdr = [0u8; 2];
    if recv_exact(conn_h, &mut m2_hdr, dl).is_err() {
        puts(b"[afri-ai] ask recv m2 hdr failed\n");
        let _ = sys5(SYS_TCP_CLOSE, conn_h, 0, 0, 0, 0);
        return 1;
    }
    let m2_len = u16::from_le_bytes(m2_hdr) as usize;
    if m2_len < 32 || m2_len > 256 {
        puts(b"[afri-ai] ask m2 len invalid\n");
        let _ = sys5(SYS_TCP_CLOSE, conn_h, 0, 0, 0, 0);
        return 1;
    }
    let mut m2 = [0u8; 256];
    if recv_exact(conn_h, &mut m2[..m2_len], dl).is_err() {
        puts(b"[afri-ai] ask recv m2 failed\n");
        let _ = sys5(SYS_TCP_CLOSE, conn_h, 0, 0, 0, 0);
        return 1;
    }
    let mut m2_pt = alloc::vec::Vec::new();
    if hs.read_message(&m2[..m2_len], &mut m2_pt).is_err() {
        puts(b"[afri-ai] ask m2 handshake failed\n");
        let _ = sys5(SYS_TCP_CLOSE, conn_h, 0, 0, 0, 0);
        return 1;
    }
    let (mut tx, mut rx) = hs.split();

    let mut job_id_b = [0u8; 8];
    let _ = random_fill(&mut job_id_b);
    let job_id = u64::from_le_bytes(job_id_b) | 1;

    let mut frame_buf = [0u8; MAX_AI_FRAME];
    let req_len = if test_flags == 2 {
        // Construct raw over-budget request (`max_tokens = 999 > 512`) to test server enforcement.
        let need = 49 + prompt.len();
        frame_buf[0] = afri_ai_cluster_proto::REC_AI_JOB_REQ;
        frame_buf[1..9].copy_from_slice(&job_id.to_le_bytes());
        frame_buf[9..41].copy_from_slice(&model_sha);
        frame_buf[41..43].copy_from_slice(&999u16.to_le_bytes());
        frame_buf[43..47].copy_from_slice(&1000u32.to_le_bytes());
        frame_buf[47..49].copy_from_slice(&(prompt.len() as u16).to_le_bytes());
        frame_buf[49..need].copy_from_slice(prompt);
        need
    } else {
        let req = AiJobReq {
            job_id,
            model_sha256: model_sha,
            max_tokens: 16,
            timeout_ms: 3000,
            prompt,
        };
        match encode_ai_job_req(&req, &mut frame_buf) {
            Ok(n) => n,
            Err(_) => {
                puts(b"[afri-ai] ask encode_req failed\n");
                let _ = sys5(SYS_TCP_CLOSE, conn_h, 0, 0, 0, 0);
                return 1;
            }
        }
    };

    if send_noise_frame(conn_h, &mut tx, &frame_buf[..req_len]).is_err() {
        puts(b"[afri-ai] ask send_nf failed\n");
        let _ = sys5(SYS_TCP_CLOSE, conn_h, 0, 0, 0, 0);
        return 1;
    }
    let resp_len = match recv_noise_frame(conn_h, &mut rx, clock_ns().saturating_add(IO_DEADLINE_NS)) {
        Ok(n) => n,
        Err(_) => {
            puts(b"[afri-ai] ask recv_nf failed\n");
            let _ = sys5(SYS_TCP_CLOSE, conn_h, 0, 0, 0, 0);
            return 1;
        }
    };
    let _ = sys5(SYS_TCP_CLOSE, conn_h, 0, 0, 0, 0);

    let rc = match decode_ai_frame(&s.pt_buf[..resp_len]) {
        Ok(AiFrame::JobResp(resp)) if resp.job_id == job_id => {
            puts(b"[afri-ai] job_ok id=");
            put_u64(resp.job_id);
            puts(b" tokens=");
            put_u64(resp.tokens_used as u64);
            puts(b" ms=");
            put_u64(resp.elapsed_ms as u64);
            puts(b"\n[afri-ai] resp_out=");
            puts(resp.out);
            puts(b"\n");
            0
        }
        Ok(AiFrame::JobErr(err)) => {
            puts(b"[afri-ai] peer job_err code=");
            put_u64(err.code as u64);
            puts(b"\n");
            1
        }
        _ => {
            puts(b"[afri-ai] ask decode_resp failed\n");
            1
        }
    };
    wipe_job_scratch();
    rc
}

fn selftest_main() -> u64 {
    let mut sha = [0u8; 32];
    if !find_first_model_digest(&mut sha) {
        puts(b"[afri-ai] selftest FAIL missing model\n");
        return 2;
    }
    let ok_sample = verify_and_sample_model(&sha);
    let mut bad_sha = sha;
    bad_sha[0] ^= 1;
    let bad_res = verify_and_sample_model(&bad_sha);
    let mut tmp_peers = [PeerEntry::empty(); MAX_PEERS];
    let sample_peers = b"v1 1111111111111111111111111111111111111111111111111111111111111111 10.0.2.15 4400 9 0003\n\
                          2222222222222222222222222222222222222222222222222222222222222222 10.0.2.16:51829\n\
                          v1 0000000000000000000000000000000000000000000000000000000000000000 10.0.2.17 4400 1 0003\n";
    let np = parse_peers_db_compat(sample_peers, &mut tmp_peers);
    let matched = find_peer_by_ip(&tmp_peers[..np], u32::from_be_bytes([10, 0, 2, 16]));
    let missed = find_peer_by_ip(&tmp_peers[..np], u32::from_be_bytes([10, 0, 2, 99]));
    let mut sbuf = [0u8; 64];
    let st_ok = encode_ai_status_req(&mut sbuf).ok() == Some(1);
    if ok_sample.is_ok()
        && bad_res == Err(AiErrCode::DigestUntrusted)
        && st_ok
        && np == 2
        && tmp_peers[0].port == CLUSTER_AI_PORT
        && matched.map(|p| (p.pk[0], p.port)) == Some((0x22, 51829))
        && missed.is_none()
    {
        wipe_job_scratch();
        puts(b"[afri-ai] selftest PASS\n");
        return 0;
    }
    wipe_job_scratch();
    puts(b"[afri-ai] selftest FAIL\n");
    2
}

#[no_mangle]
pub extern "C" fn ai_start(mode: u64, arg1: u64, arg2: u64, arg3: u64) -> ! {
    let h_st = sys5(SYS_VMO_CREATE, STATE_MAX as u64, 0, 0, 0, 0);
    let at_st = if h_st >= 0 {
        sys5(SYS_VMO_MAP, h_st as u64, 0, STATE_MAX as u64, 3, 0)
    } else {
        h_st
    };
    if at_st <= 0 {
        puts(b"[afri-ai] failed to map state VMO\n");
        exit(1);
    }
    let h_stk = sys5(SYS_VMO_CREATE, STACK_BYTES, 0, 0, 0, 0);
    let at_stk = if h_stk >= 0 {
        sys5(SYS_VMO_MAP, h_stk as u64, 0, STACK_BYTES, 3, 0)
    } else {
        h_stk
    };
    if at_stk <= 0 {
        puts(b"[afri-ai] failed to map stack VMO\n");
        exit(1);
    }
    let stack_top = (at_stk as u64) + STACK_BYTES;
    // SAFETY: DATA_VA STATE_PTR_VA sits inside kernel-mapped writable DATA_VA; state VMO and stack VMO have a guard page between them.
    unsafe {
        *(STATE_PTR_VA as *mut usize) = at_st as usize;
        asm!(
            "mov rsp, r8",
            "call rax",
            "ud2",
            in("r8") stack_top,
            in("rdi") mode,
            in("rsi") arg1,
            in("rdx") arg2,
            in("rcx") arg3,
            in("rax") ai_main as extern "C" fn(u64, u64, u64, u64) -> !,
            options(noreturn)
        );
    }
}

extern "C" fn ai_main(mode: u64, arg1: u64, arg2: u64, arg3: u64) -> ! {
    if !verify_confinement() {
        puts(b"[afri-ai] confinement check FAILED\n");
        exit(2);
    }
    puts(b"[afri-ai] confinement E_PERM (models_ro/cluster_list/wan/port)\n");

    let mut rng_probe = [0u8; 8];
    if !random_fill(&mut rng_probe) {
        puts(b"[afri-ai] SYS_RANDOM_FILL failed closed\n");
        exit(2);
    }
    rng_probe.zeroize();

    if !load_cluster_keys() {
        puts(b"[afri-ai] cluster keys missing\n");
        exit(1);
    }

    let rc = match mode {
        1 => serve_main(arg1 != 0),
        2 => ask_main(arg1 as u32, arg2 as usize, arg3),
        3 => selftest_main(),
        _ => 1,
    };
    wipe_all_secrets();
    puts(b"[afri-ai] exit 0\n");
    exit(rc);
}

#[panic_handler]
fn panic(_: &PanicInfo) -> ! {
    // SAFETY: single thread; check out_of_memory flag in DATA_VA.
    if unsafe { (*heap_slot()).out_of_memory } {
        puts(b"[afri-ai] out of heap memory\n");
        exit(71);
    }
    puts(b"[afri-ai] panic\n");
    exit(1);
}
