//! `#![no_std]` `#![forbid(unsafe_code)]` wire protocol & crypto confirmation helpers for `AFR-0013`
//! (AfriCloud one-step pairing & rotating UDP `:51821` discovery, 0 external crates).
#![no_std]
#![forbid(unsafe_code)]

/// Unambiguous 32-character Crockford Base32 alphabet (5 bits per character; omits I, L, O, U).
pub const CROCKFORD32: &[u8; 32] = b"0123456789ABCDEFGHJKMNPQRSTVWXYZ";

pub const PAIR_CODE_LEN: usize = 8;
pub const PAIR_CODE_DASHED_LEN: usize = 9;

pub const BEACON_VERSION: u8 = 0x01;
pub const BEACON_FLAG_JOIN_MODE: u8 = 0x01;
pub const BEACON_FLAG_AI_WORKER: u8 = 0x02;
pub const BEACON_FLAGS_MASK: u8 = BEACON_FLAG_JOIN_MODE | BEACON_FLAG_AI_WORKER;
pub const BEACON_LEN: usize = 22;
pub const BEACON_REPLAY_CAP: usize = 64;

pub const TRANSPORT_LAN: u8 = 0x03;
pub const TRANSPORT_WAN: u8 = 0x04;
pub const PROLOGUE_LEN: usize = 30;
pub const PROLOGUE_PREFIX: &[u8; 25] = b"AFRISOVERA-CLOUD-LINK-V1\0";
pub const BEACON_LABEL: &[u8; 27] = b"AFRISOVERA-CLOUD-BEACON-V1\0";
pub const CONFIRM_SAS_PREFIX: &[u8; 29] = b"AFRISOVERA-CLOUD-PAIR-SAS-V1\0";
pub const CONFIRM_I_LABEL: &[u8; 19] = b"AFR-0013-CONFIRM-I\0";
pub const CONFIRM_R_LABEL: &[u8; 19] = b"AFR-0013-CONFIRM-R\0";

pub const CLUSTER_UDP_PORT: u16 = 51821;
pub const CLUSTER_TCP_PORT: u16 = 4400;

pub const FRAME_PAIR_COMMIT: u8 = 0x20;
pub const FRAME_PAIR_ACK: u8 = 0x21;
pub const FRAME_CLUSTER_INFO: u8 = 0x22;
pub const FRAME_PAIR_REJECT: u8 = 0x23;
pub const FRAME_CLUSTER_PING: u8 = 0x24;
pub const FRAME_CLUSTER_PONG: u8 = 0x25;

pub const REJECT_BAD_CONFIRM: u8 = 0x01;
pub const REJECT_EXPIRED: u8 = 0x02;
pub const REJECT_LOCKED_OUT: u8 = 0x03;
pub const REJECT_JOIN_OFF: u8 = 0x04;
pub const REJECT_MALFORMED: u8 = 0x05;

pub const ROLE_HOST: u8 = 0x01;
pub const ROLE_NODE: u8 = 0x02;

pub const MAX_PAIR_FRAME_PT: usize = 1024;
pub const MAX_PEERS: usize = 32;

pub const PAIR_TTL_NS: u64 = 120_000_000_000;
pub const BACKOFF_NS: u64 = 5_000_000_000;
pub const LOCKOUT_NS: u64 = 300_000_000_000;
pub const MAX_FAILS: u8 = 3;

/// Constant-time equality over equal-length slices.
pub fn ct_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    let mut i = 0;
    while i < a.len() {
        diff |= a[i] ^ b[i];
        i += 1;
    }
    diff == 0
}

const SHA256_K: [u32; 64] = [
    0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4, 0xab1c5ed5,
    0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe, 0x9bdc06a7, 0xc19bf174,
    0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f, 0x4a7484aa, 0x5cb0a9dc, 0x76f988da,
    0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7, 0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967,
    0x27b70a85, 0x2e1b2138, 0x4d2c6dfc, 0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85,
    0xa2bfe8a1, 0xa81a664b, 0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070,
    0x19a4c116, 0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
    0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7, 0xc67178f2,
];

/// Streaming FIPS 180-4 SHA-256 hasher.
pub struct Sha256 {
    h: [u32; 8],
    buf: [u8; 64],
    buf_len: usize,
    total_bytes: u64,
}

impl Sha256 {
    pub const fn new() -> Self {
        Self {
            h: [
                0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a,
                0x510e527f, 0x9b05688c, 0x1f83d9ab, 0x5be0cd19,
            ],
            buf: [0u8; 64],
            buf_len: 0,
            total_bytes: 0,
        }
    }

    pub fn update(&mut self, mut data: &[u8]) {
        self.total_bytes = self.total_bytes.saturating_add(data.len() as u64);
        if self.buf_len > 0 {
            let need = 64 - self.buf_len;
            let take = data.len().min(need);
            self.buf[self.buf_len..self.buf_len + take].copy_from_slice(&data[..take]);
            self.buf_len += take;
            data = &data[take..];
            if self.buf_len == 64 {
                let blk = self.buf;
                self.compress(&blk);
                self.buf_len = 0;
            }
        }
        while data.len() >= 64 {
            let mut blk = [0u8; 64];
            blk.copy_from_slice(&data[..64]);
            self.compress(&blk);
            data = &data[64..];
        }
        if !data.is_empty() {
            self.buf[..data.len()].copy_from_slice(data);
            self.buf_len = data.len();
        }
    }

    fn compress(&mut self, block: &[u8; 64]) {
        let mut w = [0u32; 64];
        let mut i = 0;
        while i < 16 {
            let j = i * 4;
            w[i] = u32::from_be_bytes([block[j], block[j + 1], block[j + 2], block[j + 3]]);
            i += 1;
        }
        while i < 64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16].wrapping_add(s0).wrapping_add(w[i - 7]).wrapping_add(s1);
            i += 1;
        }
        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut h] = self.h;
        let mut r = 0;
        while r < 64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ ((!e) & g);
            let t1 = h
                .wrapping_add(s1)
                .wrapping_add(ch)
                .wrapping_add(SHA256_K[r])
                .wrapping_add(w[r]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let t2 = s0.wrapping_add(maj);
            h = g;
            g = f;
            f = e;
            e = d.wrapping_add(t1);
            d = c;
            c = b;
            b = a;
            a = t1.wrapping_add(t2);
            r += 1;
        }
        let add = [a, b, c, d, e, f, g, h];
        let mut idx = 0;
        while idx < 8 {
            self.h[idx] = self.h[idx].wrapping_add(add[idx]);
            idx += 1;
        }
    }

    pub fn finalize(mut self) -> [u8; 32] {
        let bits = self.total_bytes.saturating_mul(8);
        self.buf[self.buf_len] = 0x80;
        self.buf_len += 1;
        if self.buf_len > 56 {
            while self.buf_len < 64 {
                self.buf[self.buf_len] = 0;
                self.buf_len += 1;
            }
            let blk = self.buf;
            self.compress(&blk);
            self.buf_len = 0;
        }
        while self.buf_len < 56 {
            self.buf[self.buf_len] = 0;
            self.buf_len += 1;
        }
        self.buf[56..64].copy_from_slice(&bits.to_be_bytes());
        let blk = self.buf;
        self.compress(&blk);
        self.buf.fill(0);

        let mut out = [0u8; 32];
        let mut idx = 0;
        while idx < 8 {
            out[idx * 4..idx * 4 + 4].copy_from_slice(&self.h[idx].to_be_bytes());
            idx += 1;
        }
        out
    }
}

pub fn sha256(data: &[u8]) -> [u8; 32] {
    let mut s = Sha256::new();
    s.update(data);
    s.finalize()
}

/// RFC 2104 HMAC-SHA256 over multi-part message slices.
pub fn hmac_sha256_parts(key: &[u8], parts: &[&[u8]]) -> [u8; 32] {
    let mut k_block = [0u8; 64];
    if key.len() > 64 {
        let hk = sha256(key);
        k_block[..32].copy_from_slice(&hk);
    } else {
        k_block[..key.len()].copy_from_slice(key);
    }
    let mut ipad = [0x36u8; 64];
    let mut opad = [0x5cu8; 64];
    let mut i = 0;
    while i < 64 {
        ipad[i] ^= k_block[i];
        opad[i] ^= k_block[i];
        i += 1;
    }

    let mut inner = Sha256::new();
    inner.update(&ipad);
    for p in parts {
        inner.update(p);
    }
    let inner_hash = inner.finalize();

    let mut outer = Sha256::new();
    outer.update(&opad);
    outer.update(&inner_hash);
    k_block.fill(0);
    ipad.fill(0);
    opad.fill(0);
    outer.finalize()
}

/// RFC 5869 HKDF-SHA256 for a 32-byte output key.
pub fn hkdf_sha256_32(salt: &[u8], ikm: &[u8], info_parts: &[&[u8]]) -> [u8; 32] {
    let prk = hmac_sha256_parts(salt, &[ikm]);
    let mut k_block = [0u8; 64];
    k_block[..32].copy_from_slice(&prk);
    let mut ipad = [0x36u8; 64];
    let mut opad = [0x5cu8; 64];
    let mut i = 0;
    while i < 64 {
        ipad[i] ^= k_block[i];
        opad[i] ^= k_block[i];
        i += 1;
    }
    let mut inner = Sha256::new();
    inner.update(&ipad);
    for p in info_parts {
        inner.update(p);
    }
    inner.update(&[0x01]);
    let inner_hash = inner.finalize();
    let mut outer = Sha256::new();
    outer.update(&opad);
    outer.update(&inner_hash);
    k_block.fill(0);
    ipad.fill(0);
    opad.fill(0);
    outer.finalize()
}

/// Generate an 8-character Crockford Base32 pairing code (`40` bits of entropy) from 8 CSPRNG bytes.
pub fn generate_code_from_bytes(rand8: &[u8; 8]) -> [u8; PAIR_CODE_LEN] {
    let mut out = [0u8; PAIR_CODE_LEN];
    let mut i = 0;
    while i < PAIR_CODE_LEN {
        out[i] = CROCKFORD32[(rand8[i] & 0x1F) as usize];
        i += 1;
    }
    out
}

/// Format an 8-character normalized pairing code as `XXXX-XXXX`.
pub fn format_code_dashed(norm: &[u8; PAIR_CODE_LEN]) -> [u8; PAIR_CODE_DASHED_LEN] {
    [
        norm[0], norm[1], norm[2], norm[3], b'-', norm[4], norm[5], norm[6], norm[7],
    ]
}

/// Normalize a user-supplied pairing code: strips `-`, spaces, tabs; uppercases ASCII;
/// validates unambiguous Crockford Base32 (`I`, `L`, `O`, `U` rejected) and exact length 8.
pub fn normalize_code(input: &[u8]) -> Option<[u8; PAIR_CODE_LEN]> {
    if input.len() > 64 {
        return None;
    }
    let mut out = [0u8; PAIR_CODE_LEN];
    let mut n = 0usize;
    for &b in input {
        if matches!(b, b'-' | b' ' | b'\t') {
            continue;
        }
        let up = b.to_ascii_uppercase();
        if !CROCKFORD32.contains(&up) {
            return None;
        }
        if n >= PAIR_CODE_LEN {
            return None;
        }
        out[n] = up;
        n += 1;
    }
    if n == PAIR_CODE_LEN {
        Some(out)
    } else {
        None
    }
}

/// Derive the 32-byte join-mode beacon key from an 8-character normalized pairing code.
pub fn beacon_key_from_code(norm_code: &[u8; PAIR_CODE_LEN]) -> [u8; 32] {
    sha256(norm_code)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BeaconPacket {
    pub version: u8,
    pub flags: u8,
    pub epoch_lsb: u16,
    pub nonce8: [u8; 8],
    pub tag8: [u8; 8],
    pub tcp_port: u16,
}

fn beacon_tag8(
    beacon_key: &[u8; 32],
    epoch_60s: u64,
    nonce8: &[u8; 8],
    flags: u8,
    tcp_port: u16,
) -> [u8; 8] {
    let ep_be = epoch_60s.to_be_bytes();
    let fl = [flags];
    let port_le = tcp_port.to_le_bytes();
    let mac = hmac_sha256_parts(beacon_key, &[BEACON_LABEL, &ep_be, nonce8, &fl, &port_le]);
    let mut tag = [0u8; 8];
    tag.copy_from_slice(&mac[..8]);
    tag
}

/// Encode a 22-byte rotating UDP `:51821` discovery beacon with zero cleartext identity.
pub fn encode_beacon(
    beacon_key: &[u8; 32],
    epoch_60s: u64,
    nonce8: &[u8; 8],
    flags: u8,
    tcp_port: u16,
) -> Option<[u8; BEACON_LEN]> {
    if (flags & !BEACON_FLAGS_MASK) != 0 || tcp_port == 0 {
        return None;
    }
    let epoch_lsb = (epoch_60s & 0xFFFF) as u16;
    let tag8 = beacon_tag8(beacon_key, epoch_60s, nonce8, flags, tcp_port);
    let mut out = [0u8; BEACON_LEN];
    out[0] = BEACON_VERSION;
    out[1] = flags;
    out[2..4].copy_from_slice(&epoch_lsb.to_le_bytes());
    out[4..12].copy_from_slice(nonce8);
    out[12..20].copy_from_slice(&tag8);
    out[20..22].copy_from_slice(&tcp_port.to_le_bytes());
    Some(out)
}

/// Parse structural fields of a 22-byte beacon without verifying its tag.
pub fn parse_beacon(raw: &[u8]) -> Option<BeaconPacket> {
    if raw.len() != BEACON_LEN {
        return None;
    }
    let version = raw[0];
    let flags = raw[1];
    if version != BEACON_VERSION || (flags & !BEACON_FLAGS_MASK) != 0 {
        return None;
    }
    let epoch_lsb = u16::from_le_bytes([raw[2], raw[3]]);
    let mut nonce8 = [0u8; 8];
    let mut tag8 = [0u8; 8];
    nonce8.copy_from_slice(&raw[4..12]);
    tag8.copy_from_slice(&raw[12..20]);
    let tcp_port = u16::from_le_bytes([raw[20], raw[21]]);
    if tcp_port == 0 {
        return None;
    }
    Some(BeaconPacket { version, flags, epoch_lsb, nonce8, tag8, tcp_port })
}

/// Verify a 22-byte beacon against `[now_epoch_60s, now - 1, now + 1]` in constant time.
pub fn verify_beacon(
    beacon_key: &[u8; 32],
    raw: &[u8],
    now_epoch_60s: u64,
) -> Option<(BeaconPacket, u64)> {
    let pkt = parse_beacon(raw)?;
    let candidates = [
        now_epoch_60s,
        now_epoch_60s.saturating_sub(1),
        now_epoch_60s.saturating_add(1),
    ];
    for cand in candidates {
        if ((cand & 0xFFFF) as u16) == pkt.epoch_lsb {
            let exp = beacon_tag8(beacon_key, cand, &pkt.nonce8, pkt.flags, pkt.tcp_port);
            if ct_eq(&pkt.tag8, &exp) {
                return Some((pkt, cand));
            }
        }
    }
    None
}

/// Bounded 64-entry `(nonce8, epoch_lsb)` FIFO replay cache for UDP `:51821` discovery beacons.
pub struct BeaconReplayCache {
    nonces: [[u8; 8]; BEACON_REPLAY_CAP],
    epochs: [u16; BEACON_REPLAY_CAP],
    used: [bool; BEACON_REPLAY_CAP],
    next: usize,
}

impl BeaconReplayCache {
    pub const fn new() -> Self {
        Self {
            nonces: [[0u8; 8]; BEACON_REPLAY_CAP],
            epochs: [0u16; BEACON_REPLAY_CAP],
            used: [false; BEACON_REPLAY_CAP],
            next: 0,
        }
    }

    pub fn clear(&mut self) {
        self.used.fill(false);
        self.next = 0;
    }

    /// Returns `true` if `(nonce8, epoch_lsb)` was unseen and inserts it; `false` on replay.
    pub fn check_and_insert(&mut self, nonce8: &[u8; 8], epoch_lsb: u16) -> bool {
        let mut i = 0;
        while i < BEACON_REPLAY_CAP {
            if self.used[i] && self.epochs[i] == epoch_lsb && ct_eq(&self.nonces[i], nonce8) {
                return false;
            }
            i += 1;
        }
        let slot = self.next;
        self.nonces[slot] = *nonce8;
        self.epochs[slot] = epoch_lsb;
        self.used[slot] = true;
        self.next = (slot + 1) % BEACON_REPLAY_CAP;
        true
    }
}

/// Build the 30-byte `AFRISOVERA-CLOUD-LINK-V1\0` Noise prologue.
pub fn build_prologue(transport: u8, epoch_60s: u64) -> [u8; PROLOGUE_LEN] {
    let mut out = [0u8; PROLOGUE_LEN];
    out[..25].copy_from_slice(PROLOGUE_PREFIX);
    out[25] = transport;
    let lo = (epoch_60s & 0xFFFF_FFFF) as u32;
    out[26..30].copy_from_slice(&lo.to_be_bytes());
    out
}

/// Derive `confirm_key = HKDF-SHA256(salt = h, ikm = normalized_code, info = "AFRISOVERA-CLOUD-PAIR-SAS-V1\0" || pk_i || pk_r, L = 32)`.
pub fn derive_confirm_key(
    h: &[u8; 32],
    normalized_code: &[u8; PAIR_CODE_LEN],
    pk_i: &[u8; 32],
    pk_r: &[u8; 32],
) -> [u8; 32] {
    hkdf_sha256_32(h, normalized_code, &[CONFIRM_SAS_PREFIX, pk_i, pk_r])
}

/// Compute `PAIR_COMMIT` initiator MAC (`HMAC-SHA256(confirm_key, "AFR-0013-CONFIRM-I\0" || h || pk_i || pk_r)`).
pub fn compute_confirm_i(
    confirm_key: &[u8; 32],
    h: &[u8; 32],
    pk_i: &[u8; 32],
    pk_r: &[u8; 32],
) -> [u8; 32] {
    hmac_sha256_parts(confirm_key, &[CONFIRM_I_LABEL, h, pk_i, pk_r])
}

/// Compute `PAIR_ACK` responder MAC (`HMAC-SHA256(confirm_key, "AFR-0013-CONFIRM-R\0" || h || pk_i || pk_r)`).
pub fn compute_confirm_r(
    confirm_key: &[u8; 32],
    h: &[u8; 32],
    pk_i: &[u8; 32],
    pk_r: &[u8; 32],
) -> [u8; 32] {
    hmac_sha256_parts(confirm_key, &[CONFIRM_R_LABEL, h, pk_i, pk_r])
}

pub fn verify_confirm_i(
    h: &[u8; 32],
    normalized_code: &[u8; PAIR_CODE_LEN],
    pk_i: &[u8; 32],
    pk_r: &[u8; 32],
    got_confirm_i: &[u8; 32],
) -> bool {
    if ct_eq(pk_i, &[0u8; 32]) || ct_eq(pk_r, &[0u8; 32]) || ct_eq(pk_i, pk_r) {
        return false;
    }
    let ck = derive_confirm_key(h, normalized_code, pk_i, pk_r);
    let exp = compute_confirm_i(&ck, h, pk_i, pk_r);
    ct_eq(&exp, got_confirm_i)
}

pub fn verify_confirm_r(
    h: &[u8; 32],
    normalized_code: &[u8; PAIR_CODE_LEN],
    pk_i: &[u8; 32],
    pk_r: &[u8; 32],
    got_confirm_r: &[u8; 32],
) -> bool {
    if ct_eq(pk_i, &[0u8; 32]) || ct_eq(pk_r, &[0u8; 32]) || ct_eq(pk_i, pk_r) {
        return false;
    }
    let ck = derive_confirm_key(h, normalized_code, pk_i, pk_r);
    let exp = compute_confirm_r(&ck, h, pk_i, pk_r);
    ct_eq(&exp, got_confirm_r)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PairFrame {
    PairCommit { confirm_i: [u8; 32] },
    PairAck { confirm_r: [u8; 32] },
    ClusterInfo {
        cluster_id: [u8; 16],
        beacon_key: [u8; 32],
        peer_role: u8,
        caps: u16,
    },
    PairReject { reason: u8 },
    ClusterPing { seq: u64, uptime_ms: u64 },
    ClusterPong { seq: u64, uptime_ms: u64 },
}

pub fn decode_pair_frame(pt: &[u8]) -> Option<PairFrame> {
    if pt.is_empty() || pt.len() > MAX_PAIR_FRAME_PT {
        return None;
    }
    match pt[0] {
        FRAME_PAIR_COMMIT => {
            if pt.len() != 33 {
                return None;
            }
            let mut confirm_i = [0u8; 32];
            confirm_i.copy_from_slice(&pt[1..33]);
            Some(PairFrame::PairCommit { confirm_i })
        }
        FRAME_PAIR_ACK => {
            if pt.len() != 33 {
                return None;
            }
            let mut confirm_r = [0u8; 32];
            confirm_r.copy_from_slice(&pt[1..33]);
            Some(PairFrame::PairAck { confirm_r })
        }
        FRAME_CLUSTER_INFO => {
            if pt.len() != 52 {
                return None;
            }
            let peer_role = pt[49];
            if peer_role != ROLE_HOST && peer_role != ROLE_NODE {
                return None;
            }
            let mut cluster_id = [0u8; 16];
            let mut beacon_key = [0u8; 32];
            cluster_id.copy_from_slice(&pt[1..17]);
            beacon_key.copy_from_slice(&pt[17..49]);
            let caps = u16::from_le_bytes([pt[50], pt[51]]);
            Some(PairFrame::ClusterInfo { cluster_id, beacon_key, peer_role, caps })
        }
        FRAME_PAIR_REJECT => {
            if pt.len() != 2 || !(REJECT_BAD_CONFIRM..=REJECT_MALFORMED).contains(&pt[1]) {
                return None;
            }
            Some(PairFrame::PairReject { reason: pt[1] })
        }
        FRAME_CLUSTER_PING => {
            if pt.len() != 17 {
                return None;
            }
            let seq = u64::from_le_bytes(pt[1..9].try_into().ok()?);
            let uptime_ms = u64::from_le_bytes(pt[9..17].try_into().ok()?);
            Some(PairFrame::ClusterPing { seq, uptime_ms })
        }
        FRAME_CLUSTER_PONG => {
            if pt.len() != 17 {
                return None;
            }
            let seq = u64::from_le_bytes(pt[1..9].try_into().ok()?);
            let uptime_ms = u64::from_le_bytes(pt[9..17].try_into().ok()?);
            Some(PairFrame::ClusterPong { seq, uptime_ms })
        }
        _ => None,
    }
}

pub fn encode_pair_frame(frame: &PairFrame, out: &mut [u8]) -> Option<usize> {
    match frame {
        PairFrame::PairCommit { confirm_i } => {
            if out.len() < 33 {
                return None;
            }
            out[0] = FRAME_PAIR_COMMIT;
            out[1..33].copy_from_slice(confirm_i);
            Some(33)
        }
        PairFrame::PairAck { confirm_r } => {
            if out.len() < 33 {
                return None;
            }
            out[0] = FRAME_PAIR_ACK;
            out[1..33].copy_from_slice(confirm_r);
            Some(33)
        }
        PairFrame::ClusterInfo { cluster_id, beacon_key, peer_role, caps } => {
            if (*peer_role != ROLE_HOST && *peer_role != ROLE_NODE) || out.len() < 52 {
                return None;
            }
            out[0] = FRAME_CLUSTER_INFO;
            out[1..17].copy_from_slice(cluster_id);
            out[17..49].copy_from_slice(beacon_key);
            out[49] = *peer_role;
            out[50..52].copy_from_slice(&caps.to_le_bytes());
            Some(52)
        }
        PairFrame::PairReject { reason } => {
            if !(REJECT_BAD_CONFIRM..=REJECT_MALFORMED).contains(reason) || out.len() < 2 {
                return None;
            }
            out[0] = FRAME_PAIR_REJECT;
            out[1] = *reason;
            Some(2)
        }
        PairFrame::ClusterPing { seq, uptime_ms } => {
            if out.len() < 17 {
                return None;
            }
            out[0] = FRAME_CLUSTER_PING;
            out[1..9].copy_from_slice(&seq.to_le_bytes());
            out[9..17].copy_from_slice(&uptime_ms.to_le_bytes());
            Some(17)
        }
        PairFrame::ClusterPong { seq, uptime_ms } => {
            if out.len() < 17 {
                return None;
            }
            out[0] = FRAME_CLUSTER_PONG;
            out[1..9].copy_from_slice(&seq.to_le_bytes());
            out[9..17].copy_from_slice(&uptime_ms.to_le_bytes());
            Some(17)
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PairAccept {
    Ok,
    JoinOff,
    LockedOut,
    Backoff,
    Expired,
}

/// Online pairing gate enforcing `120 s` TTL, `5 s` monotonic backoff, and `3`-failure `300 s` lockout.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PairGate {
    pub join_mode: bool,
    pub code: [u8; PAIR_CODE_LEN],
    pub expire_ns: u64,
    pub backoff_until_ns: u64,
    pub lockout_until_ns: u64,
    pub fails: u8,
}

impl PairGate {
    pub const fn new() -> Self {
        Self {
            join_mode: false,
            code: [0u8; PAIR_CODE_LEN],
            expire_ns: 0,
            backoff_until_ns: 0,
            lockout_until_ns: 0,
            fails: 0,
        }
    }

    pub fn is_locked_out(&self, now_ns: u64) -> bool {
        self.lockout_until_ns > now_ns
    }

    /// Arm pairing mode with an 8-character normalized Crockford code (`<= 120 s` TTL).
    pub fn start_pair(&mut self, code: [u8; PAIR_CODE_LEN], now_ns: u64) -> bool {
        if self.is_locked_out(now_ns) {
            return false;
        }
        if self.lockout_until_ns != 0 && now_ns >= self.lockout_until_ns {
            self.fails = 0;
            self.lockout_until_ns = 0;
        }
        self.join_mode = true;
        self.code = code;
        self.expire_ns = now_ns.saturating_add(PAIR_TTL_NS);
        true
    }

    /// Gate incoming `Noise XX` handshake BEFORE emitting `m2`.
    pub fn can_accept_noise_xx(&mut self, now_ns: u64) -> PairAccept {
        if self.is_locked_out(now_ns) {
            self.join_mode = false;
            self.code.fill(0);
            return PairAccept::LockedOut;
        }
        if !self.join_mode {
            return PairAccept::JoinOff;
        }
        if now_ns > self.expire_ns {
            self.join_mode = false;
            self.code.fill(0);
            self.expire_ns = 0;
            return PairAccept::Expired;
        }
        if self.backoff_until_ns > now_ns {
            return PairAccept::Backoff;
        }
        PairAccept::Ok
    }

    /// Record a failed `PAIR_COMMIT` or malformed pairing handshake.
    /// Applies immediate `5 s` backoff and locks out `join_mode` for `300 s` at `3` failures.
    pub fn record_failure(&mut self, now_ns: u64) {
        self.fails = self.fails.saturating_add(1);
        self.backoff_until_ns = now_ns.saturating_add(BACKOFF_NS);
        if self.fails >= MAX_FAILS {
            self.join_mode = false;
            self.code.fill(0);
            self.expire_ns = 0;
            self.lockout_until_ns = now_ns.saturating_add(LOCKOUT_NS);
        }
    }

    /// Consume and zeroize the ephemeral pairing code immediately on first `PAIR_ACK`.
    pub fn consume_success(&mut self) {
        self.join_mode = false;
        self.code.fill(0);
        self.expire_ns = 0;
        self.backoff_until_ns = 0;
        self.fails = 0;
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PeerRecord {
    pub pk: [u8; 32],
    pub ip: [u8; 4],
    pub port: u16,
    pub last_epoch: u64,
    pub caps: u16,
}

impl PeerRecord {
    pub const fn empty() -> Self {
        Self { pk: [0u8; 32], ip: [0u8; 4], port: 0, last_epoch: 0, caps: 0 }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ClusterConf {
    pub cluster_id: [u8; 16],
    pub beacon_key: [u8; 32],
    pub role: u8,
}

fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

pub fn decode_hex(src: &[u8], dst: &mut [u8]) -> bool {
    if src.len() != dst.len() * 2 {
        return false;
    }
    let mut i = 0;
    while i < dst.len() {
        let (Some(hi), Some(lo)) = (hex_val(src[i * 2]), hex_val(src[i * 2 + 1])) else {
            return false;
        };
        dst[i] = (hi << 4) | lo;
        i += 1;
    }
    true
}

pub fn encode_hex(src: &[u8], dst: &mut [u8]) -> Option<usize> {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let need = src.len().checked_mul(2)?;
    if dst.len() < need {
        return None;
    }
    let mut i = 0;
    while i < src.len() {
        dst[i * 2] = HEX[(src[i] >> 4) as usize];
        dst[i * 2 + 1] = HEX[(src[i] & 0x0F) as usize];
        i += 1;
    }
    Some(need)
}

fn parse_u64_dec(s: &[u8]) -> Option<u64> {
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

fn parse_u16_hex(s: &[u8]) -> Option<u16> {
    if s.is_empty() || s.len() > 4 {
        return None;
    }
    let mut v = 0u16;
    for &b in s {
        let d = hex_val(b)? as u16;
        v = (v << 4) | d;
    }
    Some(v)
}

fn parse_ipv4(s: &[u8]) -> Option<[u8; 4]> {
    let mut ip = [0u8; 4];
    let mut idx = 0usize;
    let mut start = 0usize;
    let mut i = 0usize;
    while i <= s.len() {
        if i == s.len() || s[i] == b'.' {
            if idx >= 4 {
                return None;
            }
            let part = &s[start..i];
            let v = parse_u64_dec(part)?;
            if v > 255 {
                return None;
            }
            ip[idx] = v as u8;
            idx += 1;
            start = i + 1;
        }
        i += 1;
    }
    if idx == 4 { Some(ip) } else { None }
}

struct LineWriter<'a> {
    buf: &'a mut [u8],
    pos: usize,
}

impl<'a> LineWriter<'a> {
    fn new(buf: &'a mut [u8]) -> Self {
        Self { buf, pos: 0 }
    }
    fn push(&mut self, s: &[u8]) -> bool {
        let Some(end) = self.pos.checked_add(s.len()) else { return false };
        if end > self.buf.len() {
            return false;
        }
        self.buf[self.pos..end].copy_from_slice(s);
        self.pos = end;
        true
    }
    fn push_byte(&mut self, b: u8) -> bool {
        self.push(&[b])
    }
    fn push_dec(&mut self, mut v: u64) -> bool {
        let mut tmp = [0u8; 20];
        let mut n = 0usize;
        if v == 0 {
            return self.push_byte(b'0');
        }
        while v > 0 {
            tmp[n] = b'0' + (v % 10) as u8;
            v /= 10;
            n += 1;
        }
        while n > 0 {
            n -= 1;
            if !self.push_byte(tmp[n]) {
                return false;
            }
        }
        true
    }
    fn push_hex(&mut self, bytes: &[u8]) -> bool {
        let mut i = 0;
        const HEX: &[u8; 16] = b"0123456789abcdef";
        while i < bytes.len() {
            if !self.push(&[HEX[(bytes[i] >> 4) as usize], HEX[(bytes[i] & 0x0F) as usize]]) {
                return false;
            }
            i += 1;
        }
        true
    }
}

fn split_fields<'a>(line: &'a [u8], out: &mut [&'a [u8]; 8]) -> usize {
    let mut n = 0usize;
    let mut i = 0usize;
    while i < line.len() && n < out.len() {
        while i < line.len() && matches!(line[i], b' ' | b'\t' | b'\r') {
            i += 1;
        }
        let a = i;
        while i < line.len() && !matches!(line[i], b' ' | b'\t' | b'\r') {
            i += 1;
        }
        if i > a {
            out[n] = &line[a..i];
            n += 1;
        }
    }
    n
}

pub fn parse_peers_db(raw: &[u8], out: &mut [PeerRecord; MAX_PEERS]) -> usize {
    let mut count = 0usize;
    let mut i = 0usize;
    while i < raw.len() {
        let end = raw[i..].iter().position(|&c| c == b'\n').map_or(raw.len(), |k| i + k);
        let line = &raw[i..end];
        i = end.saturating_add(1);
        let trimmed_start = line.iter().position(|&c| !matches!(c, b' ' | b'\t' | b'\r')).unwrap_or(line.len());
        let trimmed = &line[trimmed_start..];
        if trimmed.is_empty() || trimmed[0] == b'#' {
            continue;
        }
        let mut fields: [&[u8]; 8] = [&[]; 8];
        if split_fields(trimmed, &mut fields) != 6 {
            continue;
        }
        if fields[0] != b"v1" {
            continue;
        }
        let mut pk = [0u8; 32];
        if !decode_hex(fields[1], &mut pk) || ct_eq(&pk, &[0u8; 32]) {
            continue;
        }
        let Some(ip) = parse_ipv4(fields[2]) else { continue };
        let Some(port_u64) = parse_u64_dec(fields[3]) else { continue };
        if port_u64 == 0 || port_u64 > 65535 {
            continue;
        }
        let Some(last_epoch) = parse_u64_dec(fields[4]) else { continue };
        let Some(caps) = parse_u16_hex(fields[5]) else { continue };
        let rec = PeerRecord { pk, ip, port: port_u64 as u16, last_epoch, caps };
        if let Some(pos) = out[..count].iter().position(|r| ct_eq(&r.pk, &pk)) {
            out[pos] = rec;
        } else if count < MAX_PEERS {
            out[count] = rec;
            count += 1;
        }
    }
    count
}

pub fn format_peers_db(peers: &[PeerRecord], out: &mut [u8]) -> Option<usize> {
    let mut w = LineWriter::new(out);
    for p in peers.iter().take(MAX_PEERS) {
        if ct_eq(&p.pk, &[0u8; 32]) || p.port == 0 {
            continue;
        }
        let caps_bytes = p.caps.to_be_bytes();
        if !w.push(b"v1 ")
            || !w.push_hex(&p.pk)
            || !w.push_byte(b' ')
            || !w.push_dec(p.ip[0] as u64)
            || !w.push_byte(b'.')
            || !w.push_dec(p.ip[1] as u64)
            || !w.push_byte(b'.')
            || !w.push_dec(p.ip[2] as u64)
            || !w.push_byte(b'.')
            || !w.push_dec(p.ip[3] as u64)
            || !w.push_byte(b' ')
            || !w.push_dec(p.port as u64)
            || !w.push_byte(b' ')
            || !w.push_dec(p.last_epoch)
            || !w.push_byte(b' ')
            || !w.push_hex(&caps_bytes)
            || !w.push_byte(b'\n')
        {
            return None;
        }
    }
    Some(w.pos)
}

pub fn parse_cluster_conf(raw: &[u8]) -> Option<ClusterConf> {
    let mut i = 0usize;
    while i < raw.len() {
        let end = raw[i..].iter().position(|&c| c == b'\n').map_or(raw.len(), |k| i + k);
        let line = &raw[i..end];
        i = end.saturating_add(1);
        let ts = line.iter().position(|&c| !matches!(c, b' ' | b'\t' | b'\r')).unwrap_or(line.len());
        let trimmed = &line[ts..];
        if trimmed.is_empty() || trimmed[0] == b'#' {
            continue;
        }
        let mut fields: [&[u8]; 8] = [&[]; 8];
        if split_fields(trimmed, &mut fields) != 4 || fields[0] != b"v1" {
            return None;
        }
        let mut cluster_id = [0u8; 16];
        let mut beacon_key = [0u8; 32];
        if !decode_hex(fields[1], &mut cluster_id) || !decode_hex(fields[2], &mut beacon_key) {
            return None;
        }
        let role_u64 = parse_u64_dec(fields[3])?;
        let role = u8::try_from(role_u64).ok()?;
        if role != ROLE_HOST && role != ROLE_NODE {
            return None;
        }
        return Some(ClusterConf { cluster_id, beacon_key, role });
    }
    None
}

pub fn format_cluster_conf(conf: &ClusterConf, out: &mut [u8]) -> Option<usize> {
    if conf.role != ROLE_HOST && conf.role != ROLE_NODE {
        return None;
    }
    let mut w = LineWriter::new(out);
    if !w.push(b"v1 ")
        || !w.push_hex(&conf.cluster_id)
        || !w.push_byte(b' ')
        || !w.push_hex(&conf.beacon_key)
        || !w.push_byte(b' ')
        || !w.push_dec(conf.role as u64)
        || !w.push_byte(b'\n')
    {
        return None;
    }
    Some(w.pos)
}

pub fn parse_epoch_dat(raw: &[u8]) -> Option<u64> {
    let mut start = 0usize;
    let mut end = raw.len();
    while start < end && matches!(raw[start], b' ' | b'\t' | b'\r' | b'\n') {
        start += 1;
    }
    while end > start && matches!(raw[end - 1], b' ' | b'\t' | b'\r' | b'\n') {
        end -= 1;
    }
    parse_u64_dec(&raw[start..end])
}

pub fn format_epoch_dat(epoch: u64, out: &mut [u8]) -> Option<usize> {
    let mut w = LineWriter::new(out);
    if !w.push_dec(epoch) || !w.push_byte(b'\n') {
        return None;
    }
    Some(w.pos)
}
