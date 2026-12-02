//! Ring-3 `AFR-0013` AfriCloud one-step pairing & rotating LAN discovery daemon (`userland/afri-pair`, SC-2).
//! Confined under ADR 0007: `mesh-noise`, `mesh-crypto`, `zeroize`, and crate-free `afri-pair-proto`.
//! All secrets are seeded from `SYS_RANDOM_FILL` (`77`, fail-closed `E_NOSOURCE`) and wiped on drop/exit.

#![no_std]
#![no_main]

extern crate alloc;

mod heap;

use afri_pair_proto::{
    beacon_key_from_code, build_prologue, compute_confirm_r, ct_eq, decode_pair_frame,
    derive_confirm_key, encode_beacon, encode_pair_frame, format_cluster_conf, format_code_dashed,
    format_epoch_dat, format_peers_db, generate_code_from_bytes, parse_cluster_conf,
    parse_epoch_dat, parse_peers_db, verify_beacon, verify_confirm_i, verify_confirm_r,
    BeaconReplayCache, ClusterConf, PairAccept, PairFrame, PairGate, PeerRecord,
    BEACON_FLAG_JOIN_MODE, CLUSTER_TCP_PORT, CLUSTER_UDP_PORT, MAX_PAIR_FRAME_PT, MAX_PEERS,
    PAIR_CODE_LEN, REJECT_BAD_CONFIRM, REJECT_EXPIRED, REJECT_LOCKED_OUT, ROLE_HOST, ROLE_NODE,
    TRANSPORT_LAN,
};
use alloc::vec::Vec;
use core::arch::{asm, global_asm};
use core::panic::PanicInfo;
use mesh_noise::{public_key, CipherState, Handshake};
use zeroize::Zeroize;

global_asm!(
    r#"
.section .text.entry
.global _start
_start:
    jmp pair_start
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
const SYS_TIME_NOW: u64 = 78;
const SYS_CLOCK_MONOTONIC: u64 = 79;
const SYS_TCP_LISTEN: u64 = 80;
const SYS_TCP_ACCEPT: u64 = 81;
const SYS_UDP_BIND: u64 = 82;
const SYS_UDP_RECV_FROM: u64 = 83;
const SYS_UDP_SEND_TO: u64 = 84;
const SYS_VFS_STAT: u64 = 85;
const SYS_VFS_READ: u64 = 86;
const SYS_VFS_WRITE_AT: u64 = 89;
const SYS_VFS_DELETE: u64 = 90;
const SYS_VFS_LIST: u64 = 91;
const SYS_NET_LOCAL_IP: u64 = 96;

const E_PERM: i64 = -1;
const E_INVAL: i64 = -5;
const E_WOULDBLOCK: i64 = -7;
const E_CANCELED: i64 = -10;
const E_NOSOURCE: i64 = -12;
const E_ROFS: i64 = -39;

const H_NET: u64 = 0;
const H_CLUSTER_WR: u64 = 1;
const H_RAND: u64 = 2;
const H_TIME: u64 = 3;
const H_CLUSTER_RO: u64 = 4;

const USER_BASE: u64 = 0x100_0000_0000;
const DATA_VA: u64 = USER_BASE + 0x10_0000;
const MAP_LO: u64 = USER_BASE + 0x4000_0000;
const STATE_MAX: usize = 64 * 1024;
const STACK_BYTES: u64 = 256 * 1024;
const HEAP_BYTES: u64 = 384 * 1024;
const HEAP_SLOT_VA: u64 = DATA_VA + 4032;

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

fn put_i64(v: i64) {
    if v < 0 {
        puts(b"-");
        put_u64(v.wrapping_neg() as u64);
    } else {
        put_u64(v as u64);
    }
}

fn put_ip(ip: [u8; 4]) {
    put_u64(ip[0] as u64);
    puts(b".");
    put_u64(ip[1] as u64);
    puts(b".");
    put_u64(ip[2] as u64);
    puts(b".");
    put_u64(ip[3] as u64);
}

fn clock_ns() -> u64 {
    sys5(SYS_CLOCK_MONOTONIC, 0, 0, 0, 0, 0) as u64
}

fn epoch_60s_now() -> u64 {
    let mut tb = [0u8; 16];
    if sys5(SYS_TIME_NOW, H_TIME, tb.as_mut_ptr() as u64, 0, 0, 0) == 0 {
        let secs = u64::from_le_bytes(tb[0..8].try_into().unwrap());
        if secs > 0 {
            return secs / 60;
        }
    }
    clock_ns() / 60_000_000_000
}

fn random_fill(dst: &mut [u8]) -> bool {
    let r = sys5(SYS_RANDOM_FILL, H_RAND, dst.as_mut_ptr() as u64, dst.len() as u64, 0, 0);
    if r == E_NOSOURCE || r != 0 {
        dst.zeroize();
        return false;
    }
    true
}

fn random_32() -> Option<[u8; 32]> {
    let mut out = [0u8; 32];
    if !random_fill(&mut out) {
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

struct PairAlloc;

unsafe impl core::alloc::GlobalAlloc for PairAlloc {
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
static ALLOC: PairAlloc = PairAlloc;

struct State {
    node_sk: [u8; 32],
    node_pk: [u8; 32],
    conf: ClusterConf,
    has_conf: bool,
    epoch: u64,
    peers: [PeerRecord; MAX_PEERS],
    peer_count: usize,
    gate: PairGate,
    replay: BeaconReplayCache,
    io_buf: [u8; 4096],
    pkt_buf: [u8; MAX_PAIR_FRAME_PT + 64],
}

const _: () = assert!(core::mem::size_of::<State>() <= STATE_MAX);

fn st() -> &'static mut State {
    // SAFETY: `pair_start` maps `STATE_MAX` at `MAP_LO` before entering `pair_main`.
    unsafe { &mut *(MAP_LO as *mut State) }
}

fn wipe_secrets() {
    let s = st();
    s.node_sk.zeroize();
    s.conf.beacon_key.zeroize();
    s.gate.code.zeroize();
    s.io_buf.zeroize();
    s.pkt_buf.zeroize();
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
    sys6(
        SYS_VFS_WRITE_AT,
        scope_h,
        rel.as_ptr() as u64,
        rel.len() as u64,
        0,
        data.as_ptr() as u64,
        data.len() as u64,
    ) == data.len() as i64
}

fn load_or_init_cluster_state(want_host_conf: bool) -> bool {
    let s = st();
    s.peers = [PeerRecord::empty(); MAX_PEERS];
    s.peer_count = 0;
    s.gate = PairGate::new();
    s.replay = BeaconReplayCache::new();

    let mut sk_buf = [0u8; 64];
    if let Some(n) = vfs_read_whole(H_CLUSTER_WR, b"node.sk", &mut sk_buf) {
        if n >= 32 {
            s.node_sk.copy_from_slice(&sk_buf[..32]);
        } else {
            sk_buf.zeroize();
            return false;
        }
    } else {
        let Some(sk) = random_32() else {
            return false;
        };
        s.node_sk = sk;
        let wrote = vfs_write_whole(H_CLUSTER_WR, b"node.sk", &s.node_sk);
        if !wrote {
            puts(b"[afri-pair] note: ephemeral node.sk (no rw disk)\n");
        }
    }
    sk_buf.zeroize();
    s.node_pk = public_key(&s.node_sk);

    let io_len = s.io_buf.len();
    let mut conf_bytes = [0u8; 256];
    if let Some(n) = vfs_read_whole(H_CLUSTER_WR, b"cluster.conf", &mut conf_bytes) {
        if let Some(c) = parse_cluster_conf(&conf_bytes[..n]) {
            s.conf = c;
            s.has_conf = true;
        }
    }
    conf_bytes.zeroize();

    if !s.has_conf && want_host_conf {
        let mut cid = [0u8; 16];
        let mut bkey = [0u8; 32];
        if !random_fill(&mut cid) || !random_fill(&mut bkey) {
            return false;
        }
        s.conf = ClusterConf { cluster_id: cid, beacon_key: bkey, role: ROLE_HOST };
        s.has_conf = true;
        let mut cbuf = [0u8; 256];
        if let Some(cn) = format_cluster_conf(&s.conf, &mut cbuf) {
            let _ = vfs_write_whole(H_CLUSTER_WR, b"cluster.conf", &cbuf[..cn]);
        }
        cbuf.zeroize();
    }

    if let Some(n) = vfs_read_whole(H_CLUSTER_WR, b"peers.db", &mut s.io_buf[..io_len]) {
        s.peer_count = parse_peers_db(&s.io_buf[..n], &mut s.peers);
    }
    s.io_buf.zeroize();

    let mut ebuf = [0u8; 32];
    if let Some(en) = vfs_read_whole(H_CLUSTER_WR, b"epoch.dat", &mut ebuf) {
        s.epoch = parse_epoch_dat(&ebuf[..en]).unwrap_or(0);
    } else {
        s.epoch = 0;
    }
    true
}

fn save_cluster_peers_and_epoch(new_peer: PeerRecord) {
    let s = st();
    if let Some(pos) = s.peers[..s.peer_count].iter().position(|r| ct_eq(&r.pk, &new_peer.pk)) {
        s.peers[pos] = new_peer;
    } else if s.peer_count < MAX_PEERS {
        s.peers[s.peer_count] = new_peer;
        s.peer_count += 1;
    }
    if let Some(pn) = format_peers_db(&s.peers[..s.peer_count], &mut s.io_buf) {
        let _ = vfs_write_whole(H_CLUSTER_WR, b"peers.db", &s.io_buf[..pn]);
    }
    s.io_buf.zeroize();

    s.epoch = s.epoch.saturating_add(1).max(new_peer.last_epoch);
    let mut ebuf = [0u8; 32];
    if let Some(en) = format_epoch_dat(s.epoch, &mut ebuf) {
        let _ = vfs_write_whole(H_CLUSTER_WR, b"epoch.dat", &ebuf[..en]);
    }

    let mut cbuf = [0u8; 256];
    if s.has_conf {
        if let Some(cn) = format_cluster_conf(&s.conf, &mut cbuf) {
            let _ = vfs_write_whole(H_CLUSTER_WR, b"cluster.conf", &cbuf[..cn]);
        }
    }
    cbuf.zeroize();
}

fn tcp_write_all(conn_h: u64, mut data: &[u8]) -> bool {
    while !data.is_empty() {
        let chunk = data.len().min(4096);
        let n = sys5(SYS_TCP_SEND, conn_h, data.as_ptr() as u64, chunk as u64, 0, 0);
        if n <= 0 {
            return false;
        }
        data = &data[n as usize..];
    }
    true
}

fn tcp_read_exact(conn_h: u64, out: &mut [u8], timeout_ms: i64) -> Result<(), i64> {
    let mut off = 0usize;
    while off < out.len() {
        let r = sys5(
            SYS_TCP_RECV,
            conn_h,
            out[off..].as_mut_ptr() as u64,
            (out.len() - off) as u64,
            timeout_ms as u64,
            0,
        );
        if r == E_CANCELED {
            return Err(E_CANCELED);
        }
        if r <= 0 {
            return Err(r);
        }
        off += r as usize;
    }
    Ok(())
}

fn send_len_prefixed(conn_h: u64, msg: &[u8]) -> bool {
    if msg.len() > 2048 {
        return false;
    }
    let len_le = (msg.len() as u16).to_le_bytes();
    tcp_write_all(conn_h, &len_le) && tcp_write_all(conn_h, msg)
}

fn recv_len_prefixed(conn_h: u64, out: &mut [u8], timeout_ms: i64) -> Result<usize, i64> {
    let mut len_le = [0u8; 2];
    tcp_read_exact(conn_h, &mut len_le, timeout_ms)?;
    let n = u16::from_le_bytes(len_le) as usize;
    if n == 0 || n > out.len() {
        return Err(E_INVAL);
    }
    tcp_read_exact(conn_h, &mut out[..n], timeout_ms)?;
    Ok(n)
}

fn send_pair_frame(conn_h: u64, tx: &mut CipherState, frame: &PairFrame) -> bool {
    let mut pt = [0u8; 128];
    let Some(pt_len) = encode_pair_frame(frame, &mut pt) else {
        return false;
    };
    let ok = match tx.encrypt(&[], &pt[..pt_len]) {
        Some(mut ct) => {
            let sent = send_len_prefixed(conn_h, &ct);
            ct.zeroize();
            sent
        }
        None => false,
    };
    pt.zeroize();
    ok
}

fn recv_pair_frame(conn_h: u64, rx: &mut CipherState, timeout_ms: i64) -> Result<PairFrame, i64> {
    let mut buf = [0u8; MAX_PAIR_FRAME_PT + 32];
    let n = recv_len_prefixed(conn_h, &mut buf, timeout_ms)?;
    let res = match rx.decrypt(&[], &buf[..n]) {
        Some(mut pt) => {
            let decoded = decode_pair_frame(&pt).ok_or(E_INVAL);
            pt.zeroize();
            decoded
        }
        None => Err(E_PERM),
    };
    buf.zeroize();
    res
}

fn query_local_ip() -> ([u8; 4], [u8; 4], [u8; 4], u32) {
    let mut buf = [0u8; 16];
    let r = sys5(SYS_NET_LOCAL_IP, H_NET, buf.as_mut_ptr() as u64, 0, 0, 0);
    if r != 0 {
        return ([0; 4], [0; 4], [0; 4], 0);
    }
    let ip = [buf[0], buf[1], buf[2], buf[3]];
    let mask = [buf[4], buf[5], buf[6], buf[7]];
    let gw = [buf[8], buf[9], buf[10], buf[11]];
    let flags = u32::from_le_bytes([buf[12], buf[13], buf[14], buf[15]]);
    (ip, mask, gw, flags)
}

fn emit_udp_beacon(udp_h: i64, beacon_key: &[u8; 32], flags: u8) {
    if udp_h < 0 {
        return;
    }
    let mut nonce8 = [0u8; 8];
    if !random_fill(&mut nonce8) {
        return;
    }
    let ep = epoch_60s_now();
    let Some(pkt) = encode_beacon(beacon_key, ep, &nonce8, flags, CLUSTER_TCP_PORT) else {
        return;
    };
    let mut addr = [0u8; 8];
    addr[0..4].copy_from_slice(&[255, 255, 255, 255]);
    addr[4..6].copy_from_slice(&CLUSTER_UDP_PORT.to_be_bytes());
    let _ = sys5(
        SYS_UDP_SEND_TO,
        udp_h as u64,
        pkt.as_ptr() as u64,
        pkt.len() as u64,
        addr.as_ptr() as u64,
        0,
    );
}

fn handle_inbound_noise_xx(conn_h: u64, peer_ip: [u8; 4], m1: &[u8]) {
    let s = st();
    let now = clock_ns();
    match s.gate.can_accept_noise_xx(now) {
        PairAccept::Ok => {}
        PairAccept::JoinOff => {
            puts(b"[afri-pair] refused Noise XX before m2: join_mode off\n");
            return;
        }
        PairAccept::LockedOut => {
            puts(b"[afri-pair] refused Noise XX before m2: locked out 300s\n");
            return;
        }
        PairAccept::Backoff => {
            puts(b"[afri-pair] refused Noise XX before m2: 5s backoff active\n");
            return;
        }
        PairAccept::Expired => {
            puts(b"[afri-pair] refused Noise XX before m2: pairing code expired\n");
            return;
        }
    }

    let Some(e_r) = random_32() else {
        return;
    };
    let ep = epoch_60s_now();
    let prologue = build_prologue(TRANSPORT_LAN, ep);
    let mut resp = Handshake::xx_responder(s.node_sk, e_r, &prologue);
    let mut tmp = Vec::new();
    let mut m2 = Vec::new();
    if resp.read_message(m1, &mut tmp).is_err() || resp.write_message(&[], &mut m2).is_err() {
        s.gate.record_failure(clock_ns());
        puts(b"[afri-pair] Noise XX m1/m2 failed\n");
        return;
    }
    if !send_len_prefixed(conn_h, &m2) {
        s.gate.record_failure(clock_ns());
        return;
    }
    m2.zeroize();

    let mut m3_buf = [0u8; 256];
    let Ok(m3_len) = recv_len_prefixed(conn_h, &mut m3_buf, 3000) else {
        s.gate.record_failure(clock_ns());
        puts(b"[afri-pair] Noise XX m3 missing or malformed (backoff 5s)\n");
        return;
    };
    tmp.clear();
    if resp.read_message(&m3_buf[..m3_len], &mut tmp).is_err() || !resp.is_finished() {
        s.gate.record_failure(clock_ns());
        puts(b"[afri-pair] Noise XX m3 auth failed (fails=");
        put_u64(s.gate.fails as u64);
        puts(b"/3 backoff=5s)\n");
        return;
    }
    let Some(pk_i) = resp.remote_static() else {
        s.gate.record_failure(clock_ns());
        return;
    };
    let h = resp.handshake_hash();
    let pk_r = s.node_pk;
    let (mut tx, mut rx) = resp.split();

    let frame = match recv_pair_frame(conn_h, &mut rx, 3000) {
        Ok(f) => f,
        Err(_) => {
            s.gate.record_failure(clock_ns());
            puts(b"[afri-pair] missing PAIR_COMMIT (fails=");
            put_u64(s.gate.fails as u64);
            puts(b"/3 backoff=5s)\n");
            return;
        }
    };
    let PairFrame::PairCommit { confirm_i } = frame else {
        s.gate.record_failure(clock_ns());
        let _ = send_pair_frame(conn_h, &mut tx, &PairFrame::PairReject { reason: REJECT_BAD_CONFIRM });
        return;
    };

    let now2 = clock_ns();
    if !s.gate.join_mode || now2 > s.gate.expire_ns {
        s.gate.join_mode = false;
        s.gate.code.zeroize();
        let _ = send_pair_frame(conn_h, &mut tx, &PairFrame::PairReject { reason: REJECT_EXPIRED });
        puts(b"[afri-pair] PAIR_COMMIT expired\n");
        return;
    }

    if !verify_confirm_i(&h, &s.gate.code, &pk_i, &pk_r, &confirm_i) {
        s.gate.record_failure(now2);
        let reason = if s.gate.is_locked_out(now2) {
            REJECT_LOCKED_OUT
        } else {
            REJECT_BAD_CONFIRM
        };
        let _ = send_pair_frame(conn_h, &mut tx, &PairFrame::PairReject { reason });
        puts(b"[afri-pair] PAIR_COMMIT rejected (fails=");
        put_u64(s.gate.fails as u64);
        if s.gate.is_locked_out(now2) {
            puts(b"/3 locked out 300s, code rotated)\n");
        } else {
            puts(b"/3 backoff=5s)\n");
        }
        return;
    }

    let ck = derive_confirm_key(&h, &s.gate.code, &pk_i, &pk_r);
    let confirm_r = compute_confirm_r(&ck, &h, &pk_i, &pk_r);
    s.gate.consume_success();
    save_cluster_peers_and_epoch(PeerRecord {
        pk: pk_i,
        ip: peer_ip,
        port: CLUSTER_TCP_PORT,
        last_epoch: ep,
        caps: 0x0003,
    });

    if send_pair_frame(conn_h, &mut tx, &PairFrame::PairAck { confirm_r })
        && send_pair_frame(
            conn_h,
            &mut tx,
            &PairFrame::ClusterInfo {
                cluster_id: s.conf.cluster_id,
                beacon_key: s.conf.beacon_key,
                peer_role: ROLE_HOST,
                caps: 0x0003,
            },
        )
    {
        if let Ok(PairFrame::ClusterPing { seq, .. }) = recv_pair_frame(conn_h, &mut rx, 1000) {
            let _ = send_pair_frame(
                conn_h,
                &mut tx,
                &PairFrame::ClusterPong { seq, uptime_ms: clock_ns() / 1_000_000 },
            );
        }
        puts(b"[afri-pair] paired peer ok (Noise XX -> Noise KK pinned, join_mode=off)\n");
    }
}

fn handle_inbound_noise_kk(conn_h: u64, m1: &[u8]) {
    let s = st();
    let Some(e_r) = random_32() else {
        return;
    };
    let now_ep = epoch_60s_now();
    let windows = [now_ep, now_ep.saturating_sub(1), now_ep.saturating_add(1)];
    let mut matched: Option<Handshake> = None;
    let mut tmp = Vec::new();

    for p in s.peers[..s.peer_count].iter() {
        for cand in windows {
            let pro = build_prologue(TRANSPORT_LAN, cand);
            let mut hs = Handshake::kk_responder(s.node_sk, e_r, p.pk, &pro);
            tmp.clear();
            if hs.read_message(m1, &mut tmp).is_ok() {
                matched = Some(hs);
                break;
            }
        }
        if matched.is_some() {
            break;
        }
    }

    let Some(mut resp) = matched else {
        puts(b"[afri-pair] refused unpaired Noise KK peer before m2\n");
        return;
    };
    let mut m2 = Vec::new();
    if resp.write_message(&[], &mut m2).is_err() || !send_len_prefixed(conn_h, &m2) {
        return;
    }
    m2.zeroize();
    let (mut tx, mut rx) = resp.split();
    if let Ok(PairFrame::ClusterPing { seq, .. }) = recv_pair_frame(conn_h, &mut rx, 3000) {
        let _ = send_pair_frame(
            conn_h,
            &mut tx,
            &PairFrame::ClusterPong { seq, uptime_ms: clock_ns() / 1_000_000 },
        );
        puts(b"[afri-pair] Noise KK authenticated peer ok\n");
    }
}

fn responder_loop(join_mode: bool) -> u64 {
    if !load_or_init_cluster_state(true) {
        puts(b"[afri-pair] failed to initialize keys/RNG\n");
        return 1;
    }
    let (lip, _, _, flags) = query_local_ip();
    puts(b"[afri-pair] net local_ip=");
    put_ip(lip);
    puts(b" flags=");
    put_u64(flags as u64);
    puts(b"\n");

    let s = st();
    if join_mode {
        let mut r8 = [0u8; 8];
        if !random_fill(&mut r8) {
            puts(b"[afri-pair] SYS_RANDOM_FILL failed closed\n");
            return 1;
        }
        let code = generate_code_from_bytes(&r8);
        r8.zeroize();
        let dashed = format_code_dashed(&code);
        if !s.gate.start_pair(code, clock_ns()) {
            puts(b"[afri-pair] locked out\n");
            return 1;
        }
        puts(b"[afri-pair] PAIR_CODE=");
        puts(&dashed);
        puts(b" (expires 120s, tcp:4400 udp:51821)\n");
    } else {
        puts(b"[afri-pair] Noise KK server listening tcp:4400 udp:51821 (join_mode=off, peers=");
        put_u64(s.peer_count as u64);
        puts(b")\n");
    }

    let udp_h = sys5(SYS_UDP_BIND, H_NET, CLUSTER_UDP_PORT as u64, 0, 0, 0);
    let tcp_h = sys5(SYS_TCP_LISTEN, H_NET, CLUSTER_TCP_PORT as u64, 8, 0, 0);
    if tcp_h < 0 {
        puts(b"[afri-pair] tcp_listen failed: ");
        put_i64(tcp_h);
        puts(b"\n");
        if udp_h >= 0 {
            let _ = sys5(SYS_TCP_CLOSE, udp_h as u64, 0, 0, 0, 0);
        }
        return 1;
    }

    let mut last_beacon_ns = 0u64;
    let mut exit_code = 0u64;
    loop {
        let now = clock_ns();
        let active_join = s.gate.join_mode && now <= s.gate.expire_ns;
        if s.gate.join_mode && now > s.gate.expire_ns {
            s.gate.join_mode = false;
            s.gate.code.zeroize();
            puts(b"[afri-pair] pairing code expired (120s)\n");
        }
        if now.saturating_sub(last_beacon_ns) >= 300_000_000 {
            if active_join {
                let bkey = beacon_key_from_code(&s.gate.code);
                emit_udp_beacon(udp_h, &bkey, BEACON_FLAG_JOIN_MODE);
            } else if s.has_conf {
                emit_udp_beacon(udp_h, &s.conf.beacon_key, 0);
            }
            last_beacon_ns = now;
        }

        // Drain inbound UDP beacons cleanly if any arrived.
        if udp_h >= 0 {
            let mut ubuf = [0u8; 64];
            let mut uaddr = [0u8; 8];
            let _ = sys5(
                SYS_UDP_RECV_FROM,
                udp_h as u64,
                ubuf.as_mut_ptr() as u64,
                ubuf.len() as u64,
                uaddr.as_mut_ptr() as u64,
                0,
            );
        }

        let mut peer_addr = [0u8; 8];
        let conn_h = sys5(
            SYS_TCP_ACCEPT,
            tcp_h as u64,
            peer_addr.as_mut_ptr() as u64,
            100,
            0,
            0,
        );
        if conn_h == E_CANCELED {
            break;
        }
        if conn_h == E_WOULDBLOCK {
            continue;
        }
        if conn_h < 0 {
            puts(b"[afri-pair] accept err=");
            put_i64(conn_h);
            puts(b"\n");
            exit_code = 1;
            break;
        }
        let ch = conn_h as u64;
        let peer_ip = [peer_addr[0], peer_addr[1], peer_addr[2], peer_addr[3]];
        let mut m1_buf = [0u8; 128];
        match recv_len_prefixed(ch, &mut m1_buf, 3000) {
            Ok(32) => handle_inbound_noise_xx(ch, peer_ip, &m1_buf[..32]),
            Ok(48) => handle_inbound_noise_kk(ch, &m1_buf[..48]),
            Ok(_) => {
                if s.gate.join_mode {
                    s.gate.record_failure(clock_ns());
                }
                puts(b"[afri-pair] dropped unexpected handshake m1\n");
            }
            Err(e) => {
                if e == E_CANCELED {
                    let _ = sys5(SYS_TCP_CLOSE, ch, 1, 0, 0, 0);
                    break;
                }
                if s.gate.join_mode {
                    s.gate.record_failure(clock_ns());
                }
            }
        }
        let _ = sys5(SYS_TCP_CLOSE, ch, 0, 0, 0, 0);
    }

    let _ = sys5(SYS_TCP_CLOSE, tcp_h as u64, 0, 0, 0, 0);
    if udp_h >= 0 {
        let _ = sys5(SYS_TCP_CLOSE, udp_h as u64, 0, 0, 0, 0);
    }
    exit_code
}

fn join_main(code_u64: u64) -> u64 {
    let raw = code_u64.to_le_bytes();
    let Some(mut code) = afri_pair_proto::normalize_code(&raw) else {
        puts(b"[afri-pair] invalid pairing code\n");
        return 1;
    };
    if !load_or_init_cluster_state(false) {
        code.zeroize();
        return 1;
    }
    let udp_h = sys5(SYS_UDP_BIND, H_NET, CLUSTER_UDP_PORT as u64, 0, 0, 0);
    if udp_h < 0 {
        code.zeroize();
        puts(b"[afri-pair] udp_bind :51821 failed\n");
        return 1;
    }

    let join_bkey = beacon_key_from_code(&code);
    let s = st();
    let start_ns = clock_ns();
    let deadline_ns = start_ns.saturating_add(15_000_000_000);
    let mut found: Option<([u8; 4], u16, u64)> = None;

    puts(b"[afri-pair] listening udp:51821 for rotating beacon...\n");
    while clock_ns() < deadline_ns {
        let mut ubuf = [0u8; 64];
        let mut uaddr = [0u8; 8];
        let n = sys5(
            SYS_UDP_RECV_FROM,
            udp_h as u64,
            ubuf.as_mut_ptr() as u64,
            ubuf.len() as u64,
            uaddr.as_mut_ptr() as u64,
            250,
        );
        if n == E_CANCELED {
            break;
        }
        if n <= 0 {
            continue;
        }
        let ep = epoch_60s_now();
        if let Some((pkt, matched_ep)) = verify_beacon(&join_bkey, &ubuf[..n as usize], ep) {
            if !s.replay.check_and_insert(&pkt.nonce8, pkt.epoch_lsb) {
                puts(b"[afri-pair] dropped replayed beacon\n");
                continue;
            }
            if (pkt.flags & BEACON_FLAG_JOIN_MODE) == 0 {
                continue;
            }
            let pip = [uaddr[0], uaddr[1], uaddr[2], uaddr[3]];
            found = Some((pip, pkt.tcp_port, matched_ep));
            break;
        } else {
            puts(b"[afri-pair] dropped invalid/stale beacon\n");
        }
    }
    let _ = sys5(SYS_TCP_CLOSE, udp_h as u64, 0, 0, 0, 0);

    let Some((peer_ip, peer_port, matched_ep)) = found else {
        code.zeroize();
        puts(b"[afri-pair] no matching beacon found\n");
        return 1;
    };
    puts(b"[afri-pair] beacon verified peer=");
    put_ip(peer_ip);
    puts(b":");
    put_u64(peer_port as u64);
    puts(b"\n");

    let ip_be = u32::from_be_bytes(peer_ip) as u64;
    let ch = sys5(SYS_TCP_DIAL, H_NET, ip_be, peer_port as u64, 5000, 0);
    if ch < 0 {
        code.zeroize();
        puts(b"[afri-pair] tcp_dial failed: ");
        put_i64(ch);
        puts(b"\n");
        return 1;
    }
    let conn_h = ch as u64;

    let Some(e_i) = random_32() else {
        code.zeroize();
        let _ = sys5(SYS_TCP_CLOSE, conn_h, 0, 0, 0, 0);
        return 1;
    };
    let prologue = build_prologue(TRANSPORT_LAN, matched_ep);
    let mut init = Handshake::xx_initiator(s.node_sk, e_i, &prologue);
    let mut m1 = Vec::new();
    let mut m2_buf = [0u8; 256];
    let mut tmp = Vec::new();
    let mut m3 = Vec::new();
    let ok_xx = init.write_message(&[], &mut m1).is_ok()
        && send_len_prefixed(conn_h, &m1)
        && match recv_len_prefixed(conn_h, &mut m2_buf, 3000) {
            Ok(n) => init.read_message(&m2_buf[..n], &mut tmp).is_ok(),
            Err(_) => false,
        }
        && init.write_message(&[], &mut m3).is_ok()
        && send_len_prefixed(conn_h, &m3)
        && init.is_finished();
    m1.zeroize();
    m3.zeroize();
    m2_buf.zeroize();

    if !ok_xx {
        code.zeroize();
        let _ = sys5(SYS_TCP_CLOSE, conn_h, 1, 0, 0, 0);
        puts(b"[afri-pair] join Noise XX handshake failed\n");
        return 1;
    }
    let Some(pk_r) = init.remote_static() else {
        code.zeroize();
        let _ = sys5(SYS_TCP_CLOSE, conn_h, 1, 0, 0, 0);
        return 1;
    };
    let h = init.handshake_hash();
    let pk_i = s.node_pk;
    let ck = derive_confirm_key(&h, &code, &pk_i, &pk_r);
    let confirm_i = afri_pair_proto::compute_confirm_i(&ck, &h, &pk_i, &pk_r);
    let (mut tx, mut rx) = init.split();

    let mut rc = 1u64;
    if send_pair_frame(conn_h, &mut tx, &PairFrame::PairCommit { confirm_i }) {
        match recv_pair_frame(conn_h, &mut rx, 3000) {
            Ok(PairFrame::PairAck { confirm_r }) => {
                if verify_confirm_r(&h, &code, &pk_i, &pk_r, &confirm_r) {
                    if let Ok(PairFrame::ClusterInfo { cluster_id, beacon_key, caps, .. }) =
                        recv_pair_frame(conn_h, &mut rx, 3000)
                    {
                        s.conf = ClusterConf { cluster_id, beacon_key, role: ROLE_NODE };
                        s.has_conf = true;
                        save_cluster_peers_and_epoch(PeerRecord {
                            pk: pk_r,
                            ip: peer_ip,
                            port: peer_port,
                            last_epoch: matched_ep,
                            caps,
                        });
                        let _ = send_pair_frame(
                            conn_h,
                            &mut tx,
                            &PairFrame::ClusterPing { seq: 1, uptime_ms: clock_ns() / 1_000_000 },
                        );
                        let _ = recv_pair_frame(conn_h, &mut rx, 2000);
                        puts(b"[afri-pair] joined cluster ok (pinned Noise KK)\n");
                        rc = 0;
                    }
                } else {
                    puts(b"[afri-pair] PAIR_ACK confirmation mismatch (MITM rejected)\n");
                }
            }
            Ok(PairFrame::PairReject { reason }) => {
                puts(b"[afri-pair] peer rejected join reason=");
                put_u64(reason as u64);
                puts(b"\n");
            }
            _ => puts(b"[afri-pair] join missing PAIR_ACK\n"),
        }
    }

    code.zeroize();
    let _ = sys5(SYS_TCP_CLOSE, conn_h, 0, 0, 0, 0);
    rc
}

fn selftest_main() -> u64 {
    let mut ok = true;
    let mut list_buf = [0u8; 64];
    let lr_ro = sys5(SYS_VFS_LIST, H_CLUSTER_RO, 0, 0, list_buf.as_mut_ptr() as u64, 64);
    let lr_wr = sys5(SYS_VFS_LIST, H_CLUSTER_WR, 0, 0, list_buf.as_mut_ptr() as u64, 64);
    if lr_ro != E_PERM || lr_wr != E_PERM {
        puts(b"[afri-pair] selftest FAIL: vfs_list on ClusterKeys not E_PERM\n");
        ok = false;
    }

    let ro_wr = sys6(
        SYS_VFS_WRITE_AT,
        H_CLUSTER_RO,
        b"peers.db".as_ptr() as u64,
        8,
        0,
        b"x".as_ptr() as u64,
        1,
    );
    if ro_wr != E_PERM {
        puts(b"[afri-pair] selftest FAIL: ClusterKeys write not E_PERM\n");
        ok = false;
    }

    // Ensure node.sk exists (create once if absent), then confirm overwrite & delete both return E_ROFS.
    let mut sz = 0u64;
    if sys5(SYS_VFS_STAT, H_CLUSTER_WR, b"node.sk".as_ptr() as u64, 7, (&mut sz as *mut u64) as u64, 0) < 0 {
        if let Some(sk) = random_32() {
            let cw = sys6(SYS_VFS_WRITE_AT, H_CLUSTER_WR, b"node.sk".as_ptr() as u64, 7, 0, sk.as_ptr() as u64, 32);
            if cw != 32 {
                puts(b"[afri-pair] selftest FAIL: node.sk create-once failed\n");
                ok = false;
            }
        }
    }
    let ow = sys6(
        SYS_VFS_WRITE_AT,
        H_CLUSTER_WR,
        b"node.sk".as_ptr() as u64,
        7,
        0,
        [0x42u8; 32].as_ptr() as u64,
        32,
    );
    let del = sys5(SYS_VFS_DELETE, H_CLUSTER_WR, b"node.sk".as_ptr() as u64, 7, 0, 0);
    let dot_wr = sys6(
        SYS_VFS_WRITE_AT,
        H_CLUSTER_WR,
        b".env".as_ptr() as u64,
        4,
        0,
        b"x".as_ptr() as u64,
        1,
    );
    if ow != E_ROFS || del != E_ROFS || dot_wr != E_INVAL {
        puts(b"[afri-pair] selftest FAIL: node.sk seal/subpath guard\n");
        ok = false;
    }

    let udp_h = sys5(SYS_UDP_BIND, H_NET, CLUSTER_UDP_PORT as u64, 0, 0, 0);
    if udp_h >= 0 {
        let mut zaddr = [0u8; 8];
        zaddr[4..6].copy_from_slice(&CLUSTER_UDP_PORT.to_be_bytes());
        let zr = sys5(SYS_UDP_SEND_TO, udp_h as u64, b"x".as_ptr() as u64, 1, zaddr.as_ptr() as u64, 0);
        if zr != E_PERM {
            puts(b"[afri-pair] selftest FAIL: udp_send_to 0.0.0.0 not E_PERM\n");
            ok = false;
        }
        let _ = sys5(SYS_TCP_CLOSE, udp_h as u64, 0, 0, 0, 0);
    }

    let mut ip_buf = [0u8; 16];
    if sys5(SYS_NET_LOCAL_IP, H_NET, ip_buf.as_mut_ptr() as u64, 0, 0, 0) != 0 {
        puts(b"[afri-pair] selftest FAIL: SYS_NET_LOCAL_IP failed\n");
        ok = false;
    }

    let _ = PAIR_CODE_LEN;
    if ok {
        puts(b"[afri-pair] selftest PASSED\n");
        0
    } else {
        puts(b"[afri-pair] selftest FAILED\n");
        1
    }
}

extern "C" fn pair_main(mode_arg: u64, code_u64: u64) -> ! {
    let rc = match mode_arg {
        1 => responder_loop(true),
        2 => join_main(code_u64),
        3 => responder_loop(false),
        4 => selftest_main(),
        _ => 1,
    };
    wipe_secrets();
    exit(rc);
}

#[no_mangle]
pub extern "C" fn pair_start(mode_arg: u64, code_u64: u64) -> ! {
    let h_st = sys5(SYS_VMO_CREATE, STATE_MAX as u64, 0, 0, 0, 0);
    let at_st = if h_st >= 0 {
        sys5(SYS_VMO_MAP, h_st as u64, 0, STATE_MAX as u64, 3, 0)
    } else {
        h_st
    };
    if at_st != MAP_LO as i64 {
        puts(b"[afri-pair] failed to map state VMO\n");
        exit(1);
    }
    let h_stk = sys5(SYS_VMO_CREATE, STACK_BYTES, 0, 0, 0, 0);
    let at_stk = if h_stk >= 0 {
        sys5(SYS_VMO_MAP, h_stk as u64, 0, STACK_BYTES, 3, 0)
    } else {
        h_stk
    };
    if at_stk <= 0 {
        puts(b"[afri-pair] failed to map stack VMO\n");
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
            in("rsi") code_u64,
            in("rax") pair_main as extern "C" fn(u64, u64) -> !,
            options(noreturn)
        );
    }
}

#[panic_handler]
fn panic(_: &PanicInfo) -> ! {
    // SAFETY: single thread; read out_of_memory flag from DATA_VA HeapSlot.
    if unsafe { (*heap_slot()).out_of_memory } {
        puts(b"[afri-pair] out of heap memory\n");
        wipe_secrets();
        exit(71);
    }
    puts(b"[afri-pair] panic\n");
    wipe_secrets();
    exit(1);
}
