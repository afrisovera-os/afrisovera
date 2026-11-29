//! ZL-3: clean-room `#![forbid(unsafe_code)]` 4 KiB compressed PageVault codec and slab store.
//!
//! Deterministic LZ4-style token stream with a 512-entry `u16` hash table, fast all-zero tag,
//! bounded output (`<= 3840` B compressed, or `4097` B with 1-byte raw tag / `4096` B raw slab),
//! zero panics on any arbitrary or corrupted compressed input, and caller-provided wiping on
//! restore, unmap, and process exit.

#![forbid(unsafe_code)]
#![allow(dead_code)]

use alloc::vec::Vec;

pub const PAGE_SIZE: usize = 4096;
/// Compressed payload ceiling (<= 93.75% of 4096 B, strictly <= 4095 B).
pub const MAX_COMPRESSED: usize = 3840;
/// Default worst-case slab budget: up to 1024 parked 4 KiB pages (<= 4 MiB RAM).
pub const VAULT_MAX_SLOTS: usize = 1024;

pub const TAG_ZERO: u8 = 0x00;
pub const TAG_RAW: u8 = 0x01;
pub const TAG_LZ: u8 = 0x02;

const MIN_MATCH: usize = 4;
const HASH_BITS: usize = 9;
const HASH_SIZE: usize = 1 << HASH_BITS;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ZVaultErr {
    OutputTooSmall,
    Incompressible,
    Truncated,
    BadTag,
    BadOffset,
    OutputOverflow,
    BadLength,
    Corrupt,
    VaultFull,
    DuplicateKey,
    NotFound,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ParkOutcome {
    pub stored_bytes: usize,
    pub is_zero: bool,
    pub is_raw: bool,
}

/// Returns true iff every byte in the 4 KiB page is zero.
pub fn is_all_zero(src: &[u8; PAGE_SIZE]) -> bool {
    let mut acc = 0u64;
    for c in src.chunks_exact(8) {
        acc |= u64::from_ne_bytes([c[0], c[1], c[2], c[3], c[4], c[5], c[6], c[7]]);
    }
    acc == 0
}

#[inline(always)]
fn hash4(src: &[u8; PAGE_SIZE], pos: usize) -> usize {
    let v = u32::from_le_bytes([src[pos], src[pos + 1], src[pos + 2], src[pos + 3]]);
    ((v.wrapping_mul(2654435761)) >> (32 - HASH_BITS)) as usize
}

#[inline(always)]
fn ext_len_bytes(val: usize) -> usize {
    if val < 15 {
        0
    } else {
        (val - 15) / 255 + 1
    }
}

fn write_ext_len(out: &mut [u8], o: &mut usize, mut rem: usize) {
    while rem >= 255 {
        out[*o] = 255;
        *o += 1;
        rem -= 255;
    }
    out[*o] = rem as u8;
    *o += 1;
}

fn lz_compress(src: &[u8; PAGE_SIZE], out: &mut [u8]) -> Option<usize> {
    let limit = out.len();
    if limit < 2 {
        return None;
    }
    out[0] = TAG_LZ;
    let mut o = 1usize;
    let mut table = [u16::MAX; HASH_SIZE];
    let mut anchor = 0usize;
    let mut ip = 0usize;
    let mflimit = PAGE_SIZE - MIN_MATCH;

    while ip <= mflimit {
        let h = hash4(src, ip);
        let cand = table[h] as usize;
        table[h] = ip as u16;

        if cand < ip
            && (ip - cand) <= 4095
            && src[cand] == src[ip]
            && src[cand + 1] == src[ip + 1]
            && src[cand + 2] == src[ip + 2]
            && src[cand + 3] == src[ip + 3]
        {
            let mut mlen = MIN_MATCH;
            while ip + mlen + 8 <= PAGE_SIZE
                && src[cand + mlen..cand + mlen + 8] == src[ip + mlen..ip + mlen + 8]
            {
                mlen += 8;
            }
            while ip + mlen < PAGE_SIZE && src[cand + mlen] == src[ip + mlen] {
                mlen += 1;
            }

            let lit_len = ip - anchor;
            let m_code = mlen - MIN_MATCH;
            let need = 1 + ext_len_bytes(lit_len) + lit_len + 2 + ext_len_bytes(m_code);
            if o + need > limit {
                return None;
            }

            out[o] = (((lit_len.min(15)) << 4) | (m_code.min(15))) as u8;
            o += 1;
            if lit_len >= 15 {
                write_ext_len(out, &mut o, lit_len - 15);
            }
            if lit_len > 0 {
                out[o..o + lit_len].copy_from_slice(&src[anchor..ip]);
                o += lit_len;
            }
            let off_bytes = ((ip - cand) as u16).to_le_bytes();
            out[o] = off_bytes[0];
            out[o + 1] = off_bytes[1];
            o += 2;
            if m_code >= 15 {
                write_ext_len(out, &mut o, m_code - 15);
            }

            ip += mlen;
            anchor = ip;
            if ip >= 2 && ip <= mflimit {
                let h_prev = hash4(src, ip - 2);
                table[h_prev] = (ip - 2) as u16;
            }
        } else {
            ip += 1;
        }
    }

    if anchor < PAGE_SIZE {
        let lit_len = PAGE_SIZE - anchor;
        let need = 1 + ext_len_bytes(lit_len) + lit_len;
        if o + need > limit {
            return None;
        }
        out[o] = ((lit_len.min(15)) << 4) as u8;
        o += 1;
        if lit_len >= 15 {
            write_ext_len(out, &mut o, lit_len - 15);
        }
        out[o..o + lit_len].copy_from_slice(&src[anchor..PAGE_SIZE]);
        o += lit_len;
    }

    Some(o)
}

fn lz_decompress(src: &[u8], dst: &mut [u8; PAGE_SIZE]) -> Result<usize, ZVaultErr> {
    let mut s = 1usize;
    let mut d = 0usize;

    while s < src.len() {
        if d >= PAGE_SIZE {
            return Err(ZVaultErr::OutputOverflow);
        }
        let token = src[s];
        s += 1;

        let mut lit_len = (token >> 4) as usize;
        if lit_len == 15 {
            loop {
                if s >= src.len() {
                    return Err(ZVaultErr::Truncated);
                }
                let ext = src[s];
                s += 1;
                lit_len = lit_len.checked_add(ext as usize).ok_or(ZVaultErr::Corrupt)?;
                if lit_len > PAGE_SIZE - d {
                    return Err(ZVaultErr::OutputOverflow);
                }
                if ext != 255 {
                    break;
                }
            }
        }

        if lit_len > 0 {
            let s_end = s.checked_add(lit_len).ok_or(ZVaultErr::Truncated)?;
            let d_end = d.checked_add(lit_len).ok_or(ZVaultErr::OutputOverflow)?;
            if s_end > src.len() {
                return Err(ZVaultErr::Truncated);
            }
            if d_end > PAGE_SIZE {
                return Err(ZVaultErr::OutputOverflow);
            }
            dst[d..d_end].copy_from_slice(&src[s..s_end]);
            s = s_end;
            d = d_end;
        }

        if s == src.len() {
            break;
        }

        if s + 2 > src.len() {
            return Err(ZVaultErr::Truncated);
        }
        let offset = u16::from_le_bytes([src[s], src[s + 1]]) as usize;
        s += 2;
        if offset == 0 || offset > d {
            return Err(ZVaultErr::BadOffset);
        }

        let mut match_len = (token & 0x0F) as usize + MIN_MATCH;
        if (token & 0x0F) == 15 {
            loop {
                if s >= src.len() {
                    return Err(ZVaultErr::Truncated);
                }
                let ext = src[s];
                s += 1;
                match_len = match_len.checked_add(ext as usize).ok_or(ZVaultErr::Corrupt)?;
                if match_len > PAGE_SIZE - d {
                    return Err(ZVaultErr::OutputOverflow);
                }
                if ext != 255 {
                    break;
                }
            }
        }

        let d_end = d.checked_add(match_len).ok_or(ZVaultErr::OutputOverflow)?;
        if d_end > PAGE_SIZE {
            return Err(ZVaultErr::OutputOverflow);
        }

        if offset == 1 {
            let fill_byte = dst[d - 1];
            dst[d..d_end].fill(fill_byte);
        } else if offset >= match_len {
            dst.copy_within(d - offset..d - offset + match_len, d);
        } else {
            let mut written = offset;
            dst.copy_within(d - offset..d, d);
            while written < match_len {
                let chunk = written.min(match_len - written);
                dst.copy_within(d..d + chunk, d + written);
                written += chunk;
            }
        }
        d = d_end;
    }

    if d != PAGE_SIZE {
        return Err(ZVaultErr::BadLength);
    }
    Ok(PAGE_SIZE)
}

/// Compress a 4 KiB page into `out` bounded to `<= MAX_COMPRESSED` (3840 <= 4095 B).
/// Returns `Err(ZVaultErr::Incompressible)` when incompressible.
pub fn compress_bounded(src: &[u8; PAGE_SIZE], out: &mut [u8; PAGE_SIZE]) -> Result<usize, ZVaultErr> {
    if is_all_zero(src) {
        out[0] = TAG_ZERO;
        return Ok(1);
    }
    match lz_compress(src, &mut out[..MAX_COMPRESSED]) {
        Some(n) => Ok(n),
        None => Err(ZVaultErr::Incompressible),
    }
}

/// Compress a 4 KiB page into `out`, falling back to `TAG_RAW` + 4096 B when `out.len() >= 4097`
/// and returning `Err(ZVaultErr::Incompressible)` if `out.len() == 4096` and incompressible.
pub fn compress_page(src: &[u8; PAGE_SIZE], out: &mut [u8]) -> Result<usize, ZVaultErr> {
    if out.is_empty() {
        return Err(ZVaultErr::OutputTooSmall);
    }
    if is_all_zero(src) {
        out[0] = TAG_ZERO;
        return Ok(1);
    }
    let max_lz = out.len().min(MAX_COMPRESSED);
    if max_lz >= 2 {
        if let Some(n) = lz_compress(src, &mut out[..max_lz]) {
            return Ok(n);
        }
    }
    if out.len() >= PAGE_SIZE + 1 {
        out[0] = TAG_RAW;
        out[1..PAGE_SIZE + 1].copy_from_slice(src);
        Ok(PAGE_SIZE + 1)
    } else if out.len() < PAGE_SIZE {
        Err(ZVaultErr::OutputTooSmall)
    } else {
        Err(ZVaultErr::Incompressible)
    }
}

/// Decompress any tagged stream into a 4 KiB page. Zero panics on hostile input.
pub fn decompress_page(src: &[u8], dst: &mut [u8; PAGE_SIZE]) -> Result<usize, ZVaultErr> {
    if src.is_empty() {
        return Err(ZVaultErr::Truncated);
    }
    match src[0] {
        TAG_ZERO => {
            if src.len() != 1 {
                return Err(ZVaultErr::BadLength);
            }
            dst.fill(0);
            Ok(PAGE_SIZE)
        }
        TAG_RAW => {
            if src.len() != PAGE_SIZE + 1 {
                return Err(ZVaultErr::BadLength);
            }
            dst.copy_from_slice(&src[1..]);
            Ok(PAGE_SIZE)
        }
        TAG_LZ => {
            if src.len() > MAX_COMPRESSED {
                return Err(ZVaultErr::BadLength);
            }
            lz_decompress(src, dst)
        }
        _ => Err(ZVaultErr::BadTag),
    }
}

enum Payload {
    Empty,
    Zero,
    Compressed(Vec<u8>),
    Raw(Vec<u8>),
}

struct Slot {
    pid: u16,
    key: u64,
    payload: Payload,
}

/// Bounded in-RAM compressed page vault with caller-driven bidirectional wiping.
pub struct PageVault {
    slots: Vec<Slot>,
    scratch: [u8; PAGE_SIZE],
    max_slots: usize,
    used_slots: usize,
    bytes_stored: usize,
}

impl PageVault {
    pub fn new() -> Self {
        Self::with_max_slots(VAULT_MAX_SLOTS)
    }

    pub fn with_max_slots(max_slots: usize) -> Self {
        Self {
            slots: Vec::new(),
            scratch: [0u8; PAGE_SIZE],
            max_slots,
            used_slots: 0,
            bytes_stored: 0,
        }
    }

    pub fn slots_used(&self) -> usize {
        self.used_slots
    }

    pub fn max_slots(&self) -> usize {
        self.max_slots
    }

    pub fn bytes_in(&self) -> usize {
        self.used_slots * PAGE_SIZE
    }

    pub fn bytes_stored(&self) -> usize {
        self.bytes_stored
    }

    pub fn has_pid(&self, pid: u16) -> bool {
        self.slots
            .iter()
            .any(|s| !matches!(s.payload, Payload::Empty) && s.pid == pid)
    }

    /// Compress and store `page` under `(pid, key)`. Caller must wipe plaintext frame afterward.
    pub fn park(
        &mut self,
        pid: u16,
        key: u64,
        page: &[u8; PAGE_SIZE],
        wipe: &mut dyn FnMut(&mut [u8]),
    ) -> Result<ParkOutcome, ZVaultErr> {
        if self.used_slots >= self.max_slots {
            return Err(ZVaultErr::VaultFull);
        }
        if self
            .slots
            .iter()
            .any(|s| !matches!(s.payload, Payload::Empty) && s.pid == pid && s.key == key)
        {
            return Err(ZVaultErr::DuplicateKey);
        }

        let (payload, outcome) = if is_all_zero(page) {
            (
                Payload::Zero,
                ParkOutcome {
                    stored_bytes: 1,
                    is_zero: true,
                    is_raw: false,
                },
            )
        } else if let Some(n) = lz_compress(page, &mut self.scratch[..MAX_COMPRESSED]) {
            let mut v = Vec::with_capacity(n);
            v.extend_from_slice(&self.scratch[..n]);
            wipe(&mut self.scratch[..n]);
            (
                Payload::Compressed(v),
                ParkOutcome {
                    stored_bytes: n,
                    is_zero: false,
                    is_raw: false,
                },
            )
        } else {
            let mut v = Vec::with_capacity(PAGE_SIZE);
            v.extend_from_slice(page);
            (
                Payload::Raw(v),
                ParkOutcome {
                    stored_bytes: PAGE_SIZE,
                    is_zero: false,
                    is_raw: true,
                },
            )
        };

        self.bytes_stored += outcome.stored_bytes;
        self.used_slots += 1;
        if let Some(empty) = self.slots.iter_mut().find(|s| matches!(s.payload, Payload::Empty)) {
            empty.pid = pid;
            empty.key = key;
            empty.payload = payload;
        } else {
            self.slots.push(Slot { pid, key, payload });
        }
        Ok(outcome)
    }

    fn take_slot_at(
        &mut self,
        idx: usize,
        dst: &mut [u8; PAGE_SIZE],
        wipe: &mut dyn FnMut(&mut [u8]),
    ) -> Result<usize, ZVaultErr> {
        let payload = core::mem::replace(&mut self.slots[idx].payload, Payload::Empty);
        self.slots[idx].pid = 0;
        self.slots[idx].key = 0;
        self.used_slots -= 1;

        match payload {
            Payload::Empty => Err(ZVaultErr::NotFound),
            Payload::Zero => {
                self.bytes_stored = self.bytes_stored.saturating_sub(1);
                dst.fill(0);
                Ok(1)
            }
            Payload::Compressed(mut v) => {
                let n = v.len();
                self.bytes_stored = self.bytes_stored.saturating_sub(n);
                let res = decompress_page(&v, dst);
                wipe(&mut v);
                res.map(|_| n)
            }
            Payload::Raw(mut v) => {
                let n = v.len();
                self.bytes_stored = self.bytes_stored.saturating_sub(n);
                let res = if n == PAGE_SIZE {
                    dst.copy_from_slice(&v);
                    Ok(n)
                } else {
                    Err(ZVaultErr::BadLength)
                };
                wipe(&mut v);
                res
            }
        }
    }

    /// Restore `(pid, key)` into `dst`, volatile-wiping the stored slot before freeing it.
    pub fn restore(
        &mut self,
        pid: u16,
        key: u64,
        dst: &mut [u8; PAGE_SIZE],
        wipe: &mut dyn FnMut(&mut [u8]),
    ) -> Result<usize, ZVaultErr> {
        let idx = self
            .slots
            .iter()
            .position(|s| !matches!(s.payload, Payload::Empty) && s.pid == pid && s.key == key)
            .ok_or(ZVaultErr::NotFound)?;
        self.take_slot_at(idx, dst, wipe)
    }

    /// Pop and restore the next parked page belonging to `pid`.
    pub fn take_next_for_pid(
        &mut self,
        pid: u16,
        dst: &mut [u8; PAGE_SIZE],
        wipe: &mut dyn FnMut(&mut [u8]),
    ) -> Option<Result<(u64, usize), ZVaultErr>> {
        let idx = self
            .slots
            .iter()
            .position(|s| !matches!(s.payload, Payload::Empty) && s.pid == pid)?;
        let key = self.slots[idx].key;
        Some(self.take_slot_at(idx, dst, wipe).map(|n| (key, n)))
    }

    /// Wipe and drop a single slot without decompressing (e.g. on `vmo_unmap`).
    pub fn drop_slot(&mut self, pid: u16, key: u64, wipe: &mut dyn FnMut(&mut [u8])) -> bool {
        let Some(idx) = self
            .slots
            .iter()
            .position(|s| !matches!(s.payload, Payload::Empty) && s.pid == pid && s.key == key)
        else {
            return false;
        };
        let payload = core::mem::replace(&mut self.slots[idx].payload, Payload::Empty);
        self.slots[idx].pid = 0;
        self.slots[idx].key = 0;
        self.used_slots -= 1;
        match payload {
            Payload::Empty => {}
            Payload::Zero => self.bytes_stored = self.bytes_stored.saturating_sub(1),
            Payload::Compressed(mut v) | Payload::Raw(mut v) => {
                self.bytes_stored = self.bytes_stored.saturating_sub(v.len());
                wipe(&mut v);
            }
        }
        true
    }

    /// Unconditionally wipe and free every slot owned by `pid` on exit or fault.
    pub fn purge_pid(&mut self, pid: u16, wipe: &mut dyn FnMut(&mut [u8])) -> usize {
        let mut purged = 0usize;
        for s in self.slots.iter_mut() {
            if !matches!(s.payload, Payload::Empty) && s.pid == pid {
                let payload = core::mem::replace(&mut s.payload, Payload::Empty);
                s.pid = 0;
                s.key = 0;
                self.used_slots -= 1;
                match payload {
                    Payload::Empty => {}
                    Payload::Zero => self.bytes_stored = self.bytes_stored.saturating_sub(1),
                    Payload::Compressed(mut v) | Payload::Raw(mut v) => {
                        self.bytes_stored = self.bytes_stored.saturating_sub(v.len());
                        wipe(&mut v);
                    }
                }
                purged += 1;
            }
        }
        if self.used_slots == 0 {
            self.slots = Vec::new();
            wipe(&mut self.scratch);
        }
        purged
    }

    /// Unconditionally wipe every slot and scratch buffer in the vault.
    pub fn wipe_all(&mut self, wipe: &mut dyn FnMut(&mut [u8])) -> usize {
        let mut purged = 0usize;
        for s in self.slots.iter_mut() {
            if !matches!(s.payload, Payload::Empty) {
                let payload = core::mem::replace(&mut s.payload, Payload::Empty);
                match payload {
                    Payload::Empty => {}
                    Payload::Zero => {}
                    Payload::Compressed(mut v) | Payload::Raw(mut v) => wipe(&mut v),
                }
                purged += 1;
            }
        }
        self.slots = Vec::new();
        self.used_slots = 0;
        self.bytes_stored = 0;
        wipe(&mut self.scratch);
        purged
    }
}
