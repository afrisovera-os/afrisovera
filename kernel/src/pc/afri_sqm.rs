//! Pure `#![no_std]` `#![forbid(unsafe_code)]` RFC 8290 FlowQueue-CoDel (`afri-sqm`)
//! Smart Queue Management engine (`SC-10b-net`, Condition 3).
//!
//! Zero `unsafe`, zero floating point, zero SIMD, zero `crate::` hardware imports,
//! and zero idle `.bss` tables: the descriptor pool (`512..=2048` packet slots) and
//! flow queues (`64` or `128`) are lazily allocated on enable and freed on disable.
//! Shared unchanged with `fuzz-host` for host libFuzzer verification (`afri_sqm_proto`).

#![forbid(unsafe_code)]

extern crate alloc;

use alloc::boxed::Box;
use alloc::vec::Vec;

/// Default number of FQ-CoDel hash buckets (power of two).
pub const DEFAULT_FLOWS: usize = 64;
/// Maximum supported FQ-CoDel hash buckets (power of two).
pub const MAX_FLOWS: usize = 128;

/// Minimum allowed bounded packet descriptor pool size.
pub const MIN_POOL_CAP: usize = 512;
/// Default bounded packet descriptor pool size.
pub const DEFAULT_POOL_CAP: usize = 512;
/// Maximum allowed bounded packet descriptor pool size.
pub const MAX_POOL_CAP: usize = 2048;

/// RFC 8290 Section 4.1 default DRR quantum (1 Ethernet MTU, bytes).
pub const DEFAULT_QUANTUM_BYTES: u32 = 1514;
/// RFC 8289 / RFC 8290 default CoDel target sojourn time (5 ms in nanoseconds).
pub const DEFAULT_TARGET_NS: u64 = 5_000_000;
/// RFC 8289 / RFC 8290 default CoDel interval (100 ms in nanoseconds).
pub const DEFAULT_INTERVAL_NS: u64 = 100_000_000;
/// Minimum MTU byte threshold (`maxpacket` in RFC 8289 Section 3.3).
pub const DEFAULT_MTU_BYTES: u32 = 1514;
/// Maximum Ethernet/L3 frame byte length accepted by a descriptor slot.
pub const MAX_PKT_BYTES: usize = 1600;

const NONE_IDX: u16 = u16::MAX;

/// Which DRR scheduling list a flow queue currently belongs to (RFC 8290 Section 4.1).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum FlowList {
    Inactive,
    New,
    Old,
}

/// Configuration parameters for an `AfriSqm` FQ-CoDel queue instance.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct SqmConfig {
    /// Must be `64` or `128`.
    pub num_flows: usize,
    /// Clamped into `512..=2048`.
    pub pool_cap: usize,
    /// DRR quantum per scheduling round (`64..=65535`, default `1514`).
    pub quantum_bytes: u32,
    /// CoDel target sojourn latency in nanoseconds (default `5_000_000`).
    pub target_ns: u64,
    /// CoDel interval in nanoseconds (default `100_000_000`).
    pub interval_ns: u64,
    /// CoDel minimum packet backlog threshold in bytes (default `1514`).
    pub mtu_bytes: u32,
    /// Perturbation key `[k0, k1]` for SipHash-2-4 5-tuple hashing.
    pub hash_seed: [u64; 2],
}

impl SqmConfig {
    /// Return canonical RFC 8290 defaults with the supplied SipHash perturbation key.
    pub const fn new(hash_seed: [u64; 2]) -> Self {
        Self {
            num_flows: DEFAULT_FLOWS,
            pool_cap: DEFAULT_POOL_CAP,
            quantum_bytes: DEFAULT_QUANTUM_BYTES,
            target_ns: DEFAULT_TARGET_NS,
            interval_ns: DEFAULT_INTERVAL_NS,
            mtu_bytes: DEFAULT_MTU_BYTES,
            hash_seed,
        }
    }

    /// Normalize caller-supplied fields into safe strictly-bounded RFC 8290 limits.
    pub const fn sanitized(mut self) -> Self {
        self.num_flows = if self.num_flows >= MAX_FLOWS {
            MAX_FLOWS
        } else {
            DEFAULT_FLOWS
        };
        if self.pool_cap < MIN_POOL_CAP {
            self.pool_cap = MIN_POOL_CAP;
        } else if self.pool_cap > MAX_POOL_CAP {
            self.pool_cap = MAX_POOL_CAP;
        }
        if self.quantum_bytes < 64 {
            self.quantum_bytes = 64;
        } else if self.quantum_bytes > 65535 {
            self.quantum_bytes = 65535;
        }
        if self.target_ns < 100_000 {
            self.target_ns = 100_000;
        }
        if self.interval_ns < self.target_ns.saturating_mul(2) {
            self.interval_ns = self.target_ns.saturating_mul(2);
        }
        if self.mtu_bytes < 64 {
            self.mtu_bytes = 64;
        } else if self.mtu_bytes > 65535 {
            self.mtu_bytes = 65535;
        }
        self
    }
}

/// Extracted 5-tuple or fallback L2 identity for flow classification.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub struct FlowTuple {
    pub ethertype: u16,
    pub proto: u8,
    pub src_ip: [u8; 4],
    pub dst_ip: [u8; 4],
    pub src_port: u16,
    pub dst_port: u16,
}

/// Outcome returned by [`AfriSqm::enqueue`].
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum EnqueueStatus {
    /// Queued cleanly without dropping another packet.
    Queued { flow_idx: u16 },
    /// Pool was full; dropped the oldest packet from the fattest queue to admit this packet.
    QueuedAfterFatDrop { flow_idx: u16, dropped_flow: u16 },
    /// Rejected: frame empty or exceeds `MAX_PKT_BYTES`.
    InvalidFrame,
    /// Rejected: queue is currently disabled (`State == None`).
    Disabled,
    /// Rejected: underlying packet payload buffer failed fallible allocation.
    AllocFailed,
}

/// Dequeued packet metadata when using zero-churn [`AfriSqm::dequeue_into`].
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct DequeuedMeta {
    pub flow_idx: u16,
    pub if_idx: u8,
    pub flags: u8,
    pub from_new_list: bool,
    pub enqueue_ns: u64,
    pub sojourn_ns: u64,
    pub wire_len: u16,
    pub copied_len: usize,
}

/// Dequeued packet handed to the NIC transmit path.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct DequeuedPacket {
    pub flow_idx: u16,
    pub if_idx: u8,
    pub flags: u8,
    pub from_new_list: bool,
    pub enqueue_ns: u64,
    pub sojourn_ns: u64,
    pub wire_len: u16,
    pub data: Vec<u8>,
}

/// Observable SQM telemetry counters.
#[derive(Clone, Copy, Default, PartialEq, Eq, Debug)]
pub struct SqmStats {
    pub enabled: bool,
    pub num_flows: usize,
    pub pool_cap: usize,
    pub in_use: usize,
    pub queued_bytes: u64,
    pub active_new_flows: usize,
    pub active_old_flows: usize,
    pub enqueued: u64,
    pub dequeued: u64,
    pub sparse_dequeues: u64,
    pub old_dequeues: u64,
    pub codel_drops: u64,
    pub backlog_drops: u64,
    pub invalid_drops: u64,
    pub max_sojourn_ns: u64,
}

#[derive(Clone, Debug)]
struct PktDesc {
    in_use: bool,
    next: u16,
    flow_idx: u16,
    if_idx: u8,
    flags: u8,
    wire_len: u16,
    enqueue_ns: u64,
    data: Vec<u8>,
}

impl PktDesc {
    fn new_free(next: u16) -> Self {
        Self {
            in_use: false,
            next,
            flow_idx: 0,
            if_idx: 0,
            flags: 0,
            wire_len: 0,
            enqueue_ns: 0,
            data: Vec::new(),
        }
    }
}

#[derive(Clone, Copy, Debug)]
struct FlowQueue {
    head: u16,
    tail: u16,
    bytes: u32,
    count_pkts: u16,
    list: FlowList,
    next_flow: u16,
    deficit: i32,
    first_above_time_ns: u64,
    drop_next_ns: u64,
    codel_count: u32,
    codel_lastcount: u32,
    dropping: bool,
}

impl FlowQueue {
    const fn new() -> Self {
        Self {
            head: NONE_IDX,
            tail: NONE_IDX,
            bytes: 0,
            count_pkts: 0,
            list: FlowList::Inactive,
            next_flow: NONE_IDX,
            deficit: 0,
            first_above_time_ns: 0,
            drop_next_ns: 0,
            codel_count: 0,
            codel_lastcount: 0,
            dropping: false,
        }
    }
}

/// Pure integer floor square root (`isqrt(n)`), zero floats, zero SIMD, zero overflow.
pub const fn isqrt_u64(n: u64) -> u64 {
    let mut res = 0u64;
    let mut bit = 1u64 << 62;
    let mut rem = n;
    while bit > rem {
        bit >>= 2;
    }
    while bit != 0 {
        let sum = res + bit;
        if rem >= sum {
            rem -= sum;
            res = (res >> 1) + bit;
        } else {
            res >>= 1;
        }
        bit >>= 2;
    }
    res
}

/// RFC 8289 Section 3.3 CoDel drop schedule control law: `t + interval / isqrt(count)`.
#[inline]
pub const fn codel_control_law(now_ns: u64, count: u32, interval_ns: u64) -> u64 {
    let c = if count == 0 { 1 } else { count as u64 };
    let root = isqrt_u64(c);
    let div = if root == 0 { 1 } else { root };
    now_ns.saturating_add(interval_ns / div)
}

#[inline]
fn sip_round(v0: &mut u64, v1: &mut u64, v2: &mut u64, v3: &mut u64) {
    *v0 = v0.wrapping_add(*v1);
    *v1 = v1.rotate_left(13) ^ *v0;
    *v0 = v0.rotate_left(32);
    *v2 = v2.wrapping_add(*v3);
    *v3 = v3.rotate_left(16) ^ *v2;
    *v0 = v0.wrapping_add(*v3);
    *v3 = v3.rotate_left(21) ^ *v0;
    *v2 = v2.wrapping_add(*v1);
    *v1 = v1.rotate_left(17) ^ *v2;
    *v2 = v2.rotate_left(32);
}

/// Clean-room SipHash-2-4 over arbitrary byte slices with 128-bit perturbation seed.
pub fn siphash24(seed: [u64; 2], data: &[u8]) -> u64 {
    let k0 = seed[0];
    let k1 = seed[1];
    let mut v0 = 0x736f_6d65_7073_6575u64 ^ k0;
    let mut v1 = 0x646f_7261_6e64_6f6du64 ^ k1;
    let mut v2 = 0x6c79_6765_6e65_7261u64 ^ k0;
    let mut v3 = 0x7465_6462_7974_6573u64 ^ k1;

    let full_blocks = data.len() / 8;
    let mut i = 0usize;
    while i < full_blocks {
        let base = i * 8;
        let m = u64::from_le_bytes([
            data[base],
            data[base + 1],
            data[base + 2],
            data[base + 3],
            data[base + 4],
            data[base + 5],
            data[base + 6],
            data[base + 7],
        ]);
        v3 ^= m;
        sip_round(&mut v0, &mut v1, &mut v2, &mut v3);
        sip_round(&mut v0, &mut v1, &mut v2, &mut v3);
        v0 ^= m;
        i += 1;
    }

    let tail = &data[full_blocks * 8..];
    let mut b = ((data.len() as u64) & 0xFF) << 56;
    for (idx, &byte) in tail.iter().enumerate() {
        b |= (byte as u64) << (idx * 8);
    }
    v3 ^= b;
    sip_round(&mut v0, &mut v1, &mut v2, &mut v3);
    sip_round(&mut v0, &mut v1, &mut v2, &mut v3);
    v0 ^= b;

    v2 ^= 0xFF;
    for _ in 0..4 {
        sip_round(&mut v0, &mut v1, &mut v2, &mut v3);
    }
    v0 ^ v1 ^ v2 ^ v3
}

/// Extract 5-tuple flow hash bucket (`0..num_flows`) from an Ethernet II frame.
/// Never panics on truncated, VLAN-tagged, fragmented, or non-IP frames.
pub fn extract_flow_hash(seed: [u64; 2], frame: &[u8], num_flows: usize) -> (u16, FlowTuple) {
    let flows = if num_flows.is_power_of_two() && num_flows > 0 {
        num_flows
    } else {
        DEFAULT_FLOWS
    };
    let mut tuple = FlowTuple::default();

    if frame.len() < 14 {
        let h = siphash24(seed, frame);
        return ((h as usize & (flows - 1)) as u16, tuple);
    }

    let mut off = 12usize;
    let mut etype = u16::from_be_bytes([frame[off], frame[off + 1]]);
    off += 2;
    let mut vlan_hops = 0u8;
    while (etype == 0x8100 || etype == 0x88A8) && vlan_hops < 2 {
        if frame.len() < off + 4 {
            let h = siphash24(seed, frame);
            return ((h as usize & (flows - 1)) as u16, tuple);
        }
        etype = u16::from_be_bytes([frame[off + 2], frame[off + 3]]);
        off += 4;
        vlan_hops += 1;
    }
    tuple.ethertype = etype;

    let mut key_bytes = [0u8; 24];
    key_bytes[0..2].copy_from_slice(&etype.to_be_bytes());

    if etype == 0x0800 && frame.len() >= off + 20 {
        let ihl = ((frame[off] & 0x0F) as usize) * 4;
        let ver = frame[off] >> 4;
        if ver == 4 && ihl >= 20 && frame.len() >= off + ihl {
            let proto = frame[off + 9];
            let frag = u16::from_be_bytes([frame[off + 6], frame[off + 7]]) & 0x1FFF;
            tuple.proto = proto;
            tuple.src_ip.copy_from_slice(&frame[off + 12..off + 16]);
            tuple.dst_ip.copy_from_slice(&frame[off + 16..off + 20]);
            if frag == 0 && (proto == 6 || proto == 17) && frame.len() >= off + ihl + 4 {
                let l4 = off + ihl;
                tuple.src_port = u16::from_be_bytes([frame[l4], frame[l4 + 1]]);
                tuple.dst_port = u16::from_be_bytes([frame[l4 + 2], frame[l4 + 3]]);
            }
            key_bytes[2] = proto;
            key_bytes[4..8].copy_from_slice(&tuple.src_ip);
            key_bytes[8..12].copy_from_slice(&tuple.dst_ip);
            key_bytes[12..14].copy_from_slice(&tuple.src_port.to_be_bytes());
            key_bytes[14..16].copy_from_slice(&tuple.dst_port.to_be_bytes());
            let h = siphash24(seed, &key_bytes[..16]);
            return ((h as usize & (flows - 1)) as u16, tuple);
        }
    } else if etype == 0x86DD && frame.len() >= off + 40 && (frame[off] >> 4) == 6 {
        let next_hdr = frame[off + 6];
        tuple.proto = next_hdr;
        let mut v6_key = [0u8; 40];
        v6_key[0] = next_hdr;
        v6_key[1..33].copy_from_slice(&frame[off + 8..off + 40]);
        if (next_hdr == 6 || next_hdr == 17) && frame.len() >= off + 44 {
            tuple.src_port = u16::from_be_bytes([frame[off + 40], frame[off + 41]]);
            tuple.dst_port = u16::from_be_bytes([frame[off + 42], frame[off + 43]]);
            v6_key[33..37].copy_from_slice(&frame[off + 40..off + 44]);
        }
        let h = siphash24(seed, &v6_key[..37]);
        return ((h as usize & (flows - 1)) as u16, tuple);
    }

    // Non-IP fallback (ARP, discovery, or malformed L3): hash dst/src MAC + EtherType.
    key_bytes[2..14].copy_from_slice(&frame[..12]);
    let h = siphash24(seed, &key_bytes[..14]);
    ((h as usize & (flows - 1)) as u16, tuple)
}

#[derive(Debug)]
struct SqmState {
    cfg: SqmConfig,
    flows: Vec<FlowQueue>,
    descs: Vec<PktDesc>,
    free_head: u16,
    in_use: usize,
    queued_bytes: u64,
    new_head: u16,
    new_tail: u16,
    old_head: u16,
    old_tail: u16,
    active_new: usize,
    active_old: usize,
    enqueued: u64,
    dequeued: u64,
    sparse_dequeues: u64,
    old_dequeues: u64,
    codel_drops: u64,
    backlog_drops: u64,
    invalid_drops: u64,
    max_sojourn_ns: u64,
}

impl SqmState {
    fn try_new(cfg: SqmConfig) -> Option<Box<Self>> {
        let cfg = cfg.sanitized();
        let mut flows = Vec::new();
        flows.try_reserve_exact(cfg.num_flows).ok()?;
        flows.resize_with(cfg.num_flows, FlowQueue::new);

        let mut descs = Vec::new();
        descs.try_reserve_exact(cfg.pool_cap).ok()?;
        for i in 0..cfg.pool_cap {
            let next = if i + 1 < cfg.pool_cap {
                (i + 1) as u16
            } else {
                NONE_IDX
            };
            descs.push(PktDesc::new_free(next));
        }

        Some(Box::new(Self {
            cfg,
            flows,
            descs,
            free_head: 0,
            in_use: 0,
            queued_bytes: 0,
            new_head: NONE_IDX,
            new_tail: NONE_IDX,
            old_head: NONE_IDX,
            old_tail: NONE_IDX,
            active_new: 0,
            active_old: 0,
            enqueued: 0,
            dequeued: 0,
            sparse_dequeues: 0,
            old_dequeues: 0,
            codel_drops: 0,
            backlog_drops: 0,
            invalid_drops: 0,
            max_sojourn_ns: 0,
        }))
    }

    fn alloc_desc(&mut self) -> Option<u16> {
        let idx = self.free_head;
        if idx == NONE_IDX {
            return None;
        }
        let d = &mut self.descs[idx as usize];
        self.free_head = d.next;
        d.in_use = true;
        d.next = NONE_IDX;
        self.in_use += 1;
        Some(idx)
    }

    fn free_desc(&mut self, idx: u16) {
        let d = &mut self.descs[idx as usize];
        if !d.in_use {
            return;
        }
        d.in_use = false;
        d.next = self.free_head;
        d.wire_len = 0;
        d.enqueue_ns = 0;
        d.data.clear();
        self.free_head = idx;
        self.in_use -= 1;
    }

    fn push_flow(&mut self, list: FlowList, flow_idx: u16) {
        let f = &mut self.flows[flow_idx as usize];
        f.next_flow = NONE_IDX;
        f.list = list;
        match list {
            FlowList::New => {
                if self.new_tail == NONE_IDX {
                    self.new_head = flow_idx;
                    self.new_tail = flow_idx;
                } else {
                    self.flows[self.new_tail as usize].next_flow = flow_idx;
                    self.new_tail = flow_idx;
                }
                self.active_new += 1;
            }
            FlowList::Old => {
                if self.old_tail == NONE_IDX {
                    self.old_head = flow_idx;
                    self.old_tail = flow_idx;
                } else {
                    self.flows[self.old_tail as usize].next_flow = flow_idx;
                    self.old_tail = flow_idx;
                }
                self.active_old += 1;
            }
            FlowList::Inactive => {}
        }
    }

    fn pop_head_flow(&mut self, list: FlowList) -> Option<u16> {
        let idx = match list {
            FlowList::New => {
                let h = self.new_head;
                if h == NONE_IDX {
                    return None;
                }
                let nxt = self.flows[h as usize].next_flow;
                self.new_head = nxt;
                if nxt == NONE_IDX {
                    self.new_tail = NONE_IDX;
                }
                self.active_new -= 1;
                h
            }
            FlowList::Old => {
                let h = self.old_head;
                if h == NONE_IDX {
                    return None;
                }
                let nxt = self.flows[h as usize].next_flow;
                self.old_head = nxt;
                if nxt == NONE_IDX {
                    self.old_tail = NONE_IDX;
                }
                self.active_old -= 1;
                h
            }
            FlowList::Inactive => return None,
        };
        self.flows[idx as usize].next_flow = NONE_IDX;
        self.flows[idx as usize].list = FlowList::Inactive;
        Some(idx)
    }

    fn pop_pkt_from_flow(&mut self, flow_idx: u16) -> Option<u16> {
        let f = &mut self.flows[flow_idx as usize];
        let head = f.head;
        if head == NONE_IDX {
            return None;
        }
        let next = self.descs[head as usize].next;
        let wire_len = self.descs[head as usize].wire_len as u32;
        f.head = next;
        if next == NONE_IDX {
            f.tail = NONE_IDX;
        }
        f.bytes = f.bytes.saturating_sub(wire_len);
        f.count_pkts = f.count_pkts.saturating_sub(1);
        self.queued_bytes = self.queued_bytes.saturating_sub(wire_len as u64);
        self.descs[head as usize].next = NONE_IDX;
        Some(head)
    }

    fn find_fattest_flow(&self) -> Option<u16> {
        let mut best: Option<(u16, u32)> = None;
        for (i, f) in self.flows.iter().enumerate() {
            if f.head == NONE_IDX {
                continue;
            }
            match best {
                None => best = Some((i as u16, f.bytes)),
                Some((_, b)) if f.bytes > b => best = Some((i as u16, f.bytes)),
                _ => {}
            }
        }
        best.map(|(i, _)| i)
    }

    fn drop_fattest_head(&mut self) -> Option<u16> {
        let fat = self.find_fattest_flow()?;
        let pkt = self.pop_pkt_from_flow(fat)?;
        self.free_desc(pkt);
        self.backlog_drops += 1;
        Some(fat)
    }

    fn ok_to_drop(&mut self, flow_idx: u16, sojourn_ns: u64, now_ns: u64) -> bool {
        let f = &mut self.flows[flow_idx as usize];
        if sojourn_ns < self.cfg.target_ns || f.bytes <= self.cfg.mtu_bytes {
            f.first_above_time_ns = 0;
            return false;
        }
        if f.first_above_time_ns == 0 {
            f.first_above_time_ns = now_ns.saturating_add(self.cfg.interval_ns);
            return false;
        }
        now_ns >= f.first_above_time_ns
    }

    /// Run CoDel drop-schedule decisions at head of `flow_idx`, returning the next packet index to transmit
    /// (or `None` if all packets in this flow were dropped by CoDel or the queue was empty).
    fn codel_dequeue_flow(&mut self, flow_idx: u16, now_ns: u64) -> Option<u16> {
        let first = self.pop_pkt_from_flow(flow_idx)?;
        let sojourn0 = now_ns.saturating_sub(self.descs[first as usize].enqueue_ns);
        if sojourn0 > self.max_sojourn_ns {
            self.max_sojourn_ns = sojourn0;
        }
        let mut ok = self.ok_to_drop(flow_idx, sojourn0, now_ns);
        let mut cur = first;

        if self.flows[flow_idx as usize].dropping {
            if !ok {
                self.flows[flow_idx as usize].dropping = false;
                return Some(cur);
            }
            // Drop and pull next while interval elapsed (bounded strictly by pool_cap).
            let mut steps = 0usize;
            while now_ns >= self.flows[flow_idx as usize].drop_next_ns
                && self.flows[flow_idx as usize].dropping
                && steps < self.cfg.pool_cap
            {
                steps += 1;
                self.free_desc(cur);
                self.codel_drops += 1;
                let Some(nxt) = self.pop_pkt_from_flow(flow_idx) else {
                    self.flows[flow_idx as usize].dropping = false;
                    self.flows[flow_idx as usize].first_above_time_ns = 0;
                    return None;
                };
                cur = nxt;
                let sj = now_ns.saturating_sub(self.descs[cur as usize].enqueue_ns);
                if sj > self.max_sojourn_ns {
                    self.max_sojourn_ns = sj;
                }
                ok = self.ok_to_drop(flow_idx, sj, now_ns);
                if !ok {
                    self.flows[flow_idx as usize].dropping = false;
                } else {
                    let f = &mut self.flows[flow_idx as usize];
                    f.codel_count = f.codel_count.saturating_add(1).max(1);
                    f.drop_next_ns =
                        codel_control_law(f.drop_next_ns, f.codel_count, self.cfg.interval_ns);
                }
            }
            return Some(cur);
        }

        if ok {
            self.free_desc(cur);
            self.codel_drops += 1;
            let next_pkt = self.pop_pkt_from_flow(flow_idx);
            if let Some(nxt) = next_pkt {
                let sj = now_ns.saturating_sub(self.descs[nxt as usize].enqueue_ns);
                if sj > self.max_sojourn_ns {
                    self.max_sojourn_ns = sj;
                }
                let _ = self.ok_to_drop(flow_idx, sj, now_ns);
            } else {
                self.flows[flow_idx as usize].first_above_time_ns = 0;
            }
            let f = &mut self.flows[flow_idx as usize];
            let delta = f.codel_count.saturating_sub(f.codel_lastcount);
            if now_ns.saturating_sub(f.drop_next_ns) < self.cfg.interval_ns.saturating_mul(16) {
                f.codel_count = if delta > 1 { delta } else { 1 };
            } else {
                f.codel_count = 1;
            }
            f.codel_lastcount = f.codel_count;
            f.dropping = true;
            f.drop_next_ns = codel_control_law(now_ns, f.codel_count, self.cfg.interval_ns);
            return next_pkt;
        }

        Some(cur)
    }

    fn enqueue(
        &mut self,
        frame: &[u8],
        if_idx: u8,
        flags: u8,
        now_ns: u64,
    ) -> EnqueueStatus {
        if frame.is_empty() || frame.len() > MAX_PKT_BYTES {
            self.invalid_drops += 1;
            return EnqueueStatus::InvalidFrame;
        }
        let (flow_idx, _) = extract_flow_hash(self.cfg.hash_seed, frame, self.cfg.num_flows);

        let mut dropped_flow = None;
        if self.in_use >= self.cfg.pool_cap {
            dropped_flow = self.drop_fattest_head();
        }
        let Some(desc_idx) = self.alloc_desc() else {
            self.invalid_drops += 1;
            return EnqueueStatus::AllocFailed;
        };

        let wire_len = frame.len() as u16;
        let desc = &mut self.descs[desc_idx as usize];
        desc.data.clear();
        if frame.len() > desc.data.capacity()
            && desc.data.try_reserve(frame.len() - desc.data.len()).is_err()
        {
            self.free_desc(desc_idx);
            self.invalid_drops += 1;
            return EnqueueStatus::AllocFailed;
        }
        desc.data.extend_from_slice(frame);
        desc.flow_idx = flow_idx;
        desc.if_idx = if_idx;
        desc.flags = flags;
        desc.wire_len = wire_len;
        desc.enqueue_ns = now_ns;
        desc.next = NONE_IDX;

        let f = &mut self.flows[flow_idx as usize];
        if f.tail == NONE_IDX {
            f.head = desc_idx;
            f.tail = desc_idx;
        } else {
            self.descs[f.tail as usize].next = desc_idx;
            f.tail = desc_idx;
        }
        f.bytes = f.bytes.saturating_add(wire_len as u32);
        f.count_pkts = f.count_pkts.saturating_add(1);
        self.queued_bytes = self.queued_bytes.saturating_add(wire_len as u64);
        self.enqueued += 1;

        if f.list == FlowList::Inactive {
            f.deficit = self.cfg.quantum_bytes as i32;
            self.push_flow(FlowList::New, flow_idx);
        }

        match dropped_flow {
            Some(df) => EnqueueStatus::QueuedAfterFatDrop {
                flow_idx,
                dropped_flow: df,
            },
            None => EnqueueStatus::Queued { flow_idx },
        }
    }

    fn dequeue_step(&mut self, now_ns: u64) -> Option<(u16, u16, bool)> {
        let max_hops = self.cfg.num_flows * 32;
        for _ in 0..max_hops {
            let (from_new, flow_idx) = if self.new_head != NONE_IDX {
                (true, self.new_head)
            } else if self.old_head != NONE_IDX {
                (false, self.old_head)
            } else {
                return None;
            };

            if self.flows[flow_idx as usize].deficit <= 0 {
                let list = if from_new { FlowList::New } else { FlowList::Old };
                let _ = self.pop_head_flow(list);
                self.flows[flow_idx as usize].deficit = self.flows[flow_idx as usize]
                    .deficit
                    .saturating_add(self.cfg.quantum_bytes as i32);
                self.push_flow(FlowList::Old, flow_idx);
                continue;
            }

            if let Some(pkt_idx) = self.codel_dequeue_flow(flow_idx, now_ns) {
                return Some((pkt_idx, flow_idx, from_new));
            }

            // RFC 8290 Section 4.1.2: empty queue in `new_flows` rotates to `old_flows` so a
            // previously active flow cannot immediately re-enter `new_flows`; in `old_flows`
            // it retires to `Inactive`.
            if from_new {
                let _ = self.pop_head_flow(FlowList::New);
                self.push_flow(FlowList::Old, flow_idx);
            } else {
                let _ = self.pop_head_flow(FlowList::Old);
                self.flows[flow_idx as usize].first_above_time_ns = 0;
                self.flows[flow_idx as usize].dropping = false;
            }
        }
        None
    }

    fn finish_dequeue(&mut self, pkt_idx: u16, flow_idx: u16, from_new: bool, now_ns: u64) -> DequeuedMeta {
        let wire_len = self.descs[pkt_idx as usize].wire_len;
        let if_idx = self.descs[pkt_idx as usize].if_idx;
        let flags = self.descs[pkt_idx as usize].flags;
        let enqueue_ns = self.descs[pkt_idx as usize].enqueue_ns;
        let sojourn_ns = now_ns.saturating_sub(enqueue_ns);
        let copied_len = self.descs[pkt_idx as usize].data.len();

        self.flows[flow_idx as usize].deficit = self.flows[flow_idx as usize]
            .deficit
            .saturating_sub(wire_len as i32);
        self.dequeued += 1;
        if from_new {
            self.sparse_dequeues += 1;
        } else {
            self.old_dequeues += 1;
        }
        DequeuedMeta {
            flow_idx,
            if_idx,
            flags,
            from_new_list: from_new,
            enqueue_ns,
            sojourn_ns,
            wire_len,
            copied_len,
        }
    }

    fn dequeue(&mut self, now_ns: u64) -> Option<DequeuedPacket> {
        let (pkt_idx, flow_idx, from_new) = self.dequeue_step(now_ns)?;
        let mut out = Vec::new();
        core::mem::swap(&mut out, &mut self.descs[pkt_idx as usize].data);
        let meta = self.finish_dequeue(pkt_idx, flow_idx, from_new, now_ns);
        self.free_desc(pkt_idx);
        Some(DequeuedPacket {
            flow_idx: meta.flow_idx,
            if_idx: meta.if_idx,
            flags: meta.flags,
            from_new_list: meta.from_new_list,
            enqueue_ns: meta.enqueue_ns,
            sojourn_ns: meta.sojourn_ns,
            wire_len: meta.wire_len,
            data: out,
        })
    }

    fn dequeue_into(&mut self, now_ns: u64, dst: &mut [u8]) -> Option<DequeuedMeta> {
        let (pkt_idx, flow_idx, from_new) = self.dequeue_step(now_ns)?;
        let n = self.descs[pkt_idx as usize].data.len().min(dst.len());
        dst[..n].copy_from_slice(&self.descs[pkt_idx as usize].data[..n]);
        let mut meta = self.finish_dequeue(pkt_idx, flow_idx, from_new, now_ns);
        meta.copied_len = n;
        self.free_desc(pkt_idx);
        Some(meta)
    }

    fn stats(&self) -> SqmStats {
        SqmStats {
            enabled: true,
            num_flows: self.cfg.num_flows,
            pool_cap: self.cfg.pool_cap,
            in_use: self.in_use,
            queued_bytes: self.queued_bytes,
            active_new_flows: self.active_new,
            active_old_flows: self.active_old,
            enqueued: self.enqueued,
            dequeued: self.dequeued,
            sparse_dequeues: self.sparse_dequeues,
            old_dequeues: self.old_dequeues,
            codel_drops: self.codel_drops,
            backlog_drops: self.backlog_drops,
            invalid_drops: self.invalid_drops,
            max_sojourn_ns: self.max_sojourn_ns,
        }
    }
}

/// Top-level `afri-sqm` container with `0` bytes of pool storage while disabled.
#[derive(Debug, Default)]
pub struct AfriSqm {
    state: Option<Box<SqmState>>,
}

impl AfriSqm {
    /// Construct a disabled `AfriSqm` instance (`0` heap allocations until `enable`).
    pub const fn disabled() -> Self {
        Self { state: None }
    }

    /// Allocate the bounded FQ-CoDel pool lazily on enable. Returns `false` if allocation fails.
    pub fn enable(&mut self, cfg: SqmConfig) -> bool {
        match SqmState::try_new(cfg) {
            Some(st) => {
                self.state = Some(st);
                true
            }
            None => false,
        }
    }

    /// Disable SQM and return all descriptor and flow queue memory to the heap.
    pub fn disable(&mut self) {
        self.state = None;
    }

    pub fn is_enabled(&self) -> bool {
        self.state.is_some()
    }

    pub fn enqueue(
        &mut self,
        frame: &[u8],
        if_idx: u8,
        flags: u8,
        now_ns: u64,
    ) -> EnqueueStatus {
        let Some(st) = self.state.as_mut() else {
            return EnqueueStatus::Disabled;
        };
        st.enqueue(frame, if_idx, flags, now_ns)
    }

    pub fn dequeue(&mut self, now_ns: u64) -> Option<DequeuedPacket> {
        self.state.as_mut()?.dequeue(now_ns)
    }

    /// Dequeue the next packet into `dst` without reallocating the internal descriptor buffer.
    pub fn dequeue_into(&mut self, now_ns: u64, dst: &mut [u8]) -> Option<DequeuedMeta> {
        self.state.as_mut()?.dequeue_into(now_ns, dst)
    }

    /// Drain all remaining packets through FQ-CoDel at `now_ns`, returning how many packets exited.
    pub fn drain_all(&mut self, now_ns: u64) -> usize {
        let Some(st) = self.state.as_mut() else {
            return 0;
        };
        let mut n = 0usize;
        let cap = st.cfg.pool_cap + 16;
        while n < cap {
            if st.dequeue(now_ns).is_none() {
                break;
            }
            n += 1;
        }
        n
    }

    pub fn stats(&self) -> SqmStats {
        match &self.state {
            Some(st) => st.stats(),
            None => SqmStats::default(),
        }
    }

    /// Return the internal sum of `flow.bytes` and `flow.count_pkts` for invariant checks.
    pub fn debug_accounting(&self) -> (usize, u64, usize) {
        let Some(st) = &self.state else {
            return (0, 0, 0);
        };
        let flow_bytes: u64 = st.flows.iter().map(|f| f.bytes as u64).sum();
        let flow_pkts: usize = st.flows.iter().map(|f| f.count_pkts as usize).sum();
        let live_descs = st.descs.iter().filter(|d| d.in_use).count();
        (flow_pkts, flow_bytes, live_descs)
    }
}

/// Deterministic kernel-callable sanity check for `afri-sqm` RFC 8290 behavior:
/// sparse-flow boost (`new_flows` beats `old_flows`), `isqrt` drop schedule,
/// fattest-flow head-drop under saturation, and zero descriptor leaks after drain.
pub fn selftest_verify() -> bool {
    let mut sqm = AfriSqm::disabled();
    if sqm.is_enabled() {
        return false;
    }
    let cfg = SqmConfig::new([0x1234_5678_9ABC_DEF0, 0x0FED_CBA9_8765_4321]);
    if !sqm.enable(cfg) {
        return false;
    }

    let mut bulk = [0u8; 1400];
    bulk[0..6].copy_from_slice(&[0x52, 0x54, 0x00, 0x11, 0x22, 0x33]);
    bulk[6..12].copy_from_slice(&[0x52, 0x55, 0x00, 0x44, 0x55, 0x66]);
    bulk[12..14].copy_from_slice(&0x0800u16.to_be_bytes());
    bulk[14] = 0x45;
    bulk[16..18].copy_from_slice(&1386u16.to_be_bytes());
    bulk[22] = 64;
    bulk[23] = 6;
    bulk[26..30].copy_from_slice(&[192, 168, 50, 10]);
    bulk[30..34].copy_from_slice(&[198, 51, 100, 2]);
    bulk[34..36].copy_from_slice(&50000u16.to_be_bytes());
    bulk[36..38].copy_from_slice(&8080u16.to_be_bytes());

    let mut sparse = [0u8; 64];
    sparse[0..6].copy_from_slice(&[0x52, 0x54, 0x00, 0x11, 0x22, 0x33]);
    sparse[6..12].copy_from_slice(&[0x52, 0x55, 0x00, 0x44, 0x55, 0x66]);
    sparse[12..14].copy_from_slice(&0x0800u16.to_be_bytes());
    sparse[14] = 0x45;
    sparse[16..18].copy_from_slice(&50u16.to_be_bytes());
    sparse[22] = 64;
    sparse[23] = 17;
    sparse[26..30].copy_from_slice(&[192, 168, 50, 10]);
    sparse[30..34].copy_from_slice(&[198, 51, 100, 2]);
    sparse[34..36].copy_from_slice(&50001u16.to_be_bytes());
    sparse[36..38].copy_from_slice(&53u16.to_be_bytes());

    let (bulk_flow, _) = extract_flow_hash(cfg.hash_seed, &bulk, cfg.num_flows);
    let (sparse_flow, _) = extract_flow_hash(cfg.hash_seed, &sparse, cfg.num_flows);
    if bulk_flow == sparse_flow {
        return false;
    }

    // Start bulk flow and transmit two packets so DRR rotates bulk flow to `old_flows`.
    let t0 = 1_000_000_000u64;
    for i in 0..560u64 {
        let _ = sqm.enqueue(&bulk, 0, 0, t0 + i * 1_000);
        if i == 3 {
            let _ = sqm.dequeue(t0 + 4_000);
            let _ = sqm.dequeue(t0 + 5_000);
        }
    }
    let st_mid = sqm.stats();
    if st_mid.backlog_drops == 0 || st_mid.in_use != MIN_POOL_CAP {
        return false;
    }

    // Inject interactive DNS packet while pool is saturated: fattest bulk queue drops, DNS wins head of line.
    let eq = sqm.enqueue(&sparse, 0, 0, t0 + 120_000_000);
    if !matches!(eq, EnqueueStatus::QueuedAfterFatDrop { dropped_flow, .. } if dropped_flow == bulk_flow) {
        return false;
    }
    let first_out = match sqm.dequeue(t0 + 121_000_000) {
        Some(p) => p,
        None => return false,
    };
    if first_out.flow_idx != sparse_flow || !first_out.from_new_list {
        return false;
    }

    // Sample one bulk packet past target (> 5 ms) to arm CoDel's interval window,
    // then advance past interval (100 ms) so CoDel engages its 1/isqrt(count) drops.
    let mut probe = [0u8; MAX_PKT_BYTES];
    let _ = sqm.dequeue_into(t0 + 122_000_000, &mut probe);
    let _ = sqm.drain_all(t0 + 250_000_000);
    let st_end = sqm.stats();
    let (fp, fb, ld) = sqm.debug_accounting();
    isqrt_u64(1) == 1
        && isqrt_u64(9) == 3
        && isqrt_u64(u64::MAX) == 4_294_967_295
        && st_end.codel_drops > 0
        && st_end.in_use == 0
        && st_end.queued_bytes == 0
        && st_end.active_new_flows == 0
        && st_end.active_old_flows == 0
        && fp == 0
        && fb == 0
        && ld == 0
}
