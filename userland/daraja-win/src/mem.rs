//! Clean-room `ProcessHeap` and `VirtualAlloc`/`VirtualProtect`/`VirtualFree`/`VirtualQuery` memory manager
//! for `daraja-win` (`Stage W1a`, AFR-0001 7.8, Conditions 2.5 & 2.6).
//!
//! Written from Microsoft Learn Win32 Memory Management & Heap API specifications.
//! Security invariants:
//! - ALL `ProcessHeap` block descriptors and `VirtualAlloc` reservation/protection tables live strictly inside
//!   `daraja-win` bridge memory (never inside guest-writable pages).
//! - `ProcessHeap` grows contiguously upward from `HEAP_BASE` in `PROT_RW` chunks so `foreign.rs` merges all heap
//!   pages into `1` range entry (preserving `RANGES_PER = 128` for `VirtualAlloc`/`VirtualProtect` splits).
//! - Strict post-start `W^X`: `VirtualAlloc` and `VirtualProtect` refuse ALL `PAGE_EXECUTE*` protections (`0x10`,
//!   `0x20`, `0x40`, `0x80`) with `ERROR_ACCESS_DENIED (5)`.
//! - `MEM_RESERVE`-only allocates `0` frames until `MEM_COMMIT`, and `E_NOMEM` translates to `ERROR_NOT_ENOUGH_MEMORY (8)`.

use crate::{HEAP_BASE, HEAP_LIMIT, PEB_VA, PE_AREA, STACK_LEN, STACK_TOP, STUB_DLL_RANGE, TEB_VA, VALLOC_BASE, VALLOC_LIMIT, ENV_VA, ENV_LEN};

pub const PAGE: u64 = 4096;
pub const ALLOC_GRANULARITY: u64 = 0x1_0000; // 64 KiB
pub const PROT_NONE: u64 = 0;
pub const PROT_R: u64 = 1;
pub const PROT_RW: u64 = 3;

pub const HEAP_NO_SERIALIZE: u32 = 0x0000_0001;
pub const HEAP_GENERATE_EXCEPTIONS: u32 = 0x0000_0004;
pub const HEAP_ZERO_MEMORY: u32 = 0x0000_0008;
pub const HEAP_REALLOC_IN_PLACE_ONLY: u32 = 0x0000_0010;

pub const MEM_COMMIT: u32 = 0x1000;
pub const MEM_RESERVE: u32 = 0x2000;
pub const MEM_DECOMMIT: u32 = 0x4000;
pub const MEM_RELEASE: u32 = 0x8000;
pub const MEM_FREE: u32 = 0x1_0000;
pub const MEM_PRIVATE: u32 = 0x2_0000;

pub const PAGE_NOACCESS: u32 = 0x01;
pub const PAGE_READONLY: u32 = 0x02;
pub const PAGE_READWRITE: u32 = 0x04;
pub const PAGE_WRITECOPY: u32 = 0x08;
pub const PAGE_EXECUTE: u32 = 0x10;
pub const PAGE_EXECUTE_READ: u32 = 0x20;
pub const PAGE_EXECUTE_READWRITE: u32 = 0x40;
pub const PAGE_EXECUTE_WRITECOPY: u32 = 0x80;
pub const PAGE_GUARD: u32 = 0x100;

pub const ERROR_ACCESS_DENIED: u32 = 5;
pub const ERROR_NOT_ENOUGH_MEMORY: u32 = 8;
pub const ERROR_INVALID_PARAMETER: u32 = 87;
pub const ERROR_INVALID_ADDRESS: u32 = 487;

const HEAP_ALIGN: usize = 16;
const HEAP_GROW_CHUNK: usize = 64 * 1024;
const MAX_HEAP_BLOCKS: usize = 1024;
const MAX_RESERVES: usize = 64;
const MAX_VRANGES: usize = 128;

pub trait Mapper {
    fn map(&mut self, addr: u64, len: u64, prot: u64) -> Result<(), i64>;
    fn unmap(&mut self, addr: u64, len: u64) -> Result<(), i64>;
    fn protect(&mut self, addr: u64, len: u64, prot: u64) -> Result<(), i64>;
    fn read(&mut self, addr: u64, buf: &mut [u8]) -> Result<(), ()>;
    fn write(&mut self, addr: u64, buf: &[u8]) -> Result<(), ()>;
}

#[derive(Clone, Copy, Default)]
struct HeapBlock {
    off: u32,
    span: u32,
    req_and_used: u32,
}

impl HeapBlock {
    const USED_BIT: u32 = 0x8000_0000;
    fn new(off: u32, span: u32, req: u32, used: bool) -> Self {
        Self {
            off,
            span,
            req_and_used: (req & !Self::USED_BIT) | if used { Self::USED_BIT } else { 0 },
        }
    }
    fn is_used(&self) -> bool {
        (self.req_and_used & Self::USED_BIT) != 0
    }
    fn req_len(&self) -> u32 {
        self.req_and_used & !Self::USED_BIT
    }
}

#[derive(Clone, Copy, Default)]
struct VallocReserve {
    used: bool,
    base: u64,
    pages: u32,
    alloc_prot: u32,
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
#[repr(u8)]
enum VState {
    #[default]
    Free = 0,
    Reserved = 1,
    Committed = 2,
}

#[derive(Clone, Copy, Default)]
struct VallocRange {
    base: u64,
    pages: u32,
    state: VState,
    prot: u32,
}

impl VallocRange {
    fn end(&self) -> u64 {
        self.base + self.pages as u64 * PAGE
    }
}

pub struct MemManager {
    heap_mapped: usize,
    heap_blocks: [HeapBlock; MAX_HEAP_BLOCKS],
    heap_count: usize,
    reserves: [VallocReserve; MAX_RESERVES],
    vranges: [VallocRange; MAX_VRANGES],
    vrange_count: usize,
    valloc_cursor: u64,
}

impl MemManager {
    pub fn new() -> Self {
        Self {
            heap_mapped: 0,
            heap_blocks: [HeapBlock::default(); MAX_HEAP_BLOCKS],
            heap_count: 0,
            reserves: [VallocReserve::default(); MAX_RESERVES],
            vranges: [VallocRange::default(); MAX_VRANGES],
            vrange_count: 0,
            valloc_cursor: VALLOC_BASE,
        }
    }

    // ------------------------------------------------------------------------------- ProcessHeap --

    fn align_heap_span(bytes: usize) -> Result<u32, u32> {
        let span = bytes.max(1).checked_add(HEAP_ALIGN - 1).ok_or(ERROR_NOT_ENOUGH_MEMORY)? & !(HEAP_ALIGN - 1);
        let max_heap = (HEAP_LIMIT - HEAP_BASE) as usize;
        if span > max_heap || bytes > 0x7FFF_FFFF {
            return Err(ERROR_NOT_ENOUGH_MEMORY);
        }
        Ok(span as u32)
    }

    fn zero_guest_range(m: &mut dyn Mapper, addr: u64, len: usize) {
        let zeros = [0u8; 512];
        let mut done = 0usize;
        while done < len {
            let k = (len - done).min(zeros.len());
            let _ = m.write(addr + done as u64, &zeros[..k]);
            done += k;
        }
    }

    fn copy_guest_range(m: &mut dyn Mapper, dst: u64, src: u64, len: usize) -> Result<(), u32> {
        let mut buf = [0u8; 512];
        let mut done = 0usize;
        while done < len {
            let k = (len - done).min(buf.len());
            m.read(src + done as u64, &mut buf[..k]).map_err(|_| ERROR_INVALID_PARAMETER)?;
            m.write(dst + done as u64, &buf[..k]).map_err(|_| ERROR_INVALID_PARAMETER)?;
            done += k;
        }
        Ok(())
    }

    fn insert_heap_block(&mut self, idx: usize, blk: HeapBlock) -> bool {
        if self.heap_count >= MAX_HEAP_BLOCKS {
            return false;
        }
        for i in (idx..self.heap_count).rev() {
            self.heap_blocks[i + 1] = self.heap_blocks[i];
        }
        self.heap_blocks[idx] = blk;
        self.heap_count += 1;
        true
    }

    fn remove_heap_block(&mut self, idx: usize) {
        for i in idx + 1..self.heap_count {
            self.heap_blocks[i - 1] = self.heap_blocks[i];
        }
        self.heap_count -= 1;
        self.heap_blocks[self.heap_count] = HeapBlock::default();
    }

    fn coalesce_free_around(&mut self, mut idx: usize) {
        if idx + 1 < self.heap_count && !self.heap_blocks[idx].is_used() && !self.heap_blocks[idx + 1].is_used() {
            let s = self.heap_blocks[idx + 1].span;
            self.heap_blocks[idx].span += s;
            self.remove_heap_block(idx + 1);
        }
        if idx > 0 && !self.heap_blocks[idx - 1].is_used() && !self.heap_blocks[idx].is_used() {
            let s = self.heap_blocks[idx].span;
            self.heap_blocks[idx - 1].span += s;
            self.remove_heap_block(idx);
            idx -= 1;
        }
        let _ = idx;
    }

    pub fn heap_alloc(&mut self, m: &mut dyn Mapper, flags: u32, bytes: usize) -> Result<u64, u32> {
        if bytes > 0x7FFF_FFFF {
            return Err(ERROR_NOT_ENOUGH_MEMORY);
        }
        let need_span = Self::align_heap_span(bytes)?;
        let req_len = bytes as u32;

        // 1. First-fit search in existing free blocks.
        for i in 0..self.heap_count {
            let b = self.heap_blocks[i];
            if !b.is_used() && b.span >= need_span {
                let rem = b.span - need_span;
                if rem >= HEAP_ALIGN as u32 && self.heap_count < MAX_HEAP_BLOCKS {
                    self.heap_blocks[i] = HeapBlock::new(b.off, need_span, req_len, true);
                    self.insert_heap_block(i + 1, HeapBlock::new(b.off + need_span, rem, 0, false));
                } else {
                    self.heap_blocks[i] = HeapBlock::new(b.off, b.span, req_len, true);
                }
                let ptr = HEAP_BASE + b.off as u64;
                if flags & HEAP_ZERO_MEMORY != 0 {
                    Self::zero_guest_range(m, ptr, need_span as usize);
                }
                return Ok(ptr);
            }
        }

        // 2. Grow contiguously from HEAP_BASE + heap_mapped (1 merged range in foreign.rs).
        let tail_free = if self.heap_count > 0 && !self.heap_blocks[self.heap_count - 1].is_used() {
            self.heap_blocks[self.heap_count - 1].span as usize
        } else {
            0
        };
        let extra_need = (need_span as usize).saturating_sub(tail_free);
        let min_pages = (extra_need + PAGE as usize - 1) & !(PAGE as usize - 1);
        let max_heap = (HEAP_LIMIT - HEAP_BASE) as usize;
        if self.heap_mapped.checked_add(min_pages).is_none_or(|t| t > max_heap) {
            return Err(ERROR_NOT_ENOUGH_MEMORY);
        }
        if tail_free == 0 && self.heap_count >= MAX_HEAP_BLOCKS {
            return Err(ERROR_NOT_ENOUGH_MEMORY);
        }

        let want_grow = min_pages.max(HEAP_GROW_CHUNK).min(max_heap - self.heap_mapped);
        let mapped = if m.map(HEAP_BASE + self.heap_mapped as u64, want_grow as u64, PROT_RW).is_ok() {
            want_grow
        } else if min_pages < want_grow && m.map(HEAP_BASE + self.heap_mapped as u64, min_pages as u64, PROT_RW).is_ok() {
            min_pages
        } else {
            return Err(ERROR_NOT_ENOUGH_MEMORY);
        };

        let new_off = self.heap_mapped as u32;
        self.heap_mapped += mapped;
        if tail_free > 0 {
            let last = self.heap_count - 1;
            self.heap_blocks[last].span += mapped as u32;
        } else {
            let ok = self.insert_heap_block(self.heap_count, HeapBlock::new(new_off, mapped as u32, 0, false));
            if !ok {
                return Err(ERROR_NOT_ENOUGH_MEMORY);
            }
        }

        // Allocate from the newly grown tail block.
        let last = self.heap_count - 1;
        let b = self.heap_blocks[last];
        let rem = b.span - need_span;
        if rem >= HEAP_ALIGN as u32 && self.heap_count < MAX_HEAP_BLOCKS {
            self.heap_blocks[last] = HeapBlock::new(b.off, need_span, req_len, true);
            self.insert_heap_block(last + 1, HeapBlock::new(b.off + need_span, rem, 0, false));
        } else {
            self.heap_blocks[last] = HeapBlock::new(b.off, b.span, req_len, true);
        }
        Ok(HEAP_BASE + b.off as u64)
    }

    fn find_used_block(&self, ptr: u64) -> Option<usize> {
        if ptr < HEAP_BASE || ptr >= HEAP_BASE + self.heap_mapped as u64 {
            return None;
        }
        let off = (ptr - HEAP_BASE) as u32;
        self.heap_blocks[..self.heap_count]
            .iter()
            .position(|b| b.is_used() && b.off == off)
    }

    pub fn heap_free(&mut self, m: &mut dyn Mapper, ptr: u64) -> Result<(), u32> {
        if ptr == 0 {
            return Ok(());
        }
        let idx = self.find_used_block(ptr).ok_or(ERROR_INVALID_PARAMETER)?;
        let b = self.heap_blocks[idx];
        Self::zero_guest_range(m, ptr, b.span as usize);
        self.heap_blocks[idx] = HeapBlock::new(b.off, b.span, 0, false);
        self.coalesce_free_around(idx);
        Ok(())
    }

    pub fn heap_size(&self, ptr: u64) -> Result<u64, u32> {
        let idx = self.find_used_block(ptr).ok_or(ERROR_INVALID_PARAMETER)?;
        Ok(self.heap_blocks[idx].req_len() as u64)
    }

    pub fn heap_realloc(&mut self, m: &mut dyn Mapper, flags: u32, ptr: u64, bytes: usize) -> Result<u64, u32> {
        if ptr == 0 {
            return self.heap_alloc(m, flags, bytes);
        }
        let idx = self.find_used_block(ptr).ok_or(ERROR_INVALID_PARAMETER)?;
        let old = self.heap_blocks[idx];
        let old_req = old.req_len() as usize;
        let need_span = Self::align_heap_span(bytes)?;
        let new_req = bytes as u32;

        // 1. Fits inside current span (shrink or in-place growth within alignment slack).
        if need_span <= old.span {
            if flags & HEAP_ZERO_MEMORY != 0 && bytes > old_req {
                Self::zero_guest_range(m, ptr + old_req as u64, bytes - old_req);
            }
            let rem = old.span - need_span;
            if rem >= HEAP_ALIGN as u32 && self.heap_count < MAX_HEAP_BLOCKS {
                Self::zero_guest_range(m, ptr + need_span as u64, rem as usize);
                self.heap_blocks[idx] = HeapBlock::new(old.off, need_span, new_req, true);
                self.insert_heap_block(idx + 1, HeapBlock::new(old.off + need_span, rem, 0, false));
                self.coalesce_free_around(idx + 1);
            } else {
                self.heap_blocks[idx] = HeapBlock::new(old.off, old.span, new_req, true);
            }
            return Ok(ptr);
        }

        // 2. Absorb adjacent next free block in place if large enough.
        if idx + 1 < self.heap_count && !self.heap_blocks[idx + 1].is_used() {
            let combined = old.span + self.heap_blocks[idx + 1].span;
            if combined >= need_span {
                self.remove_heap_block(idx + 1);
                let rem = combined - need_span;
                if rem >= HEAP_ALIGN as u32 && self.heap_count < MAX_HEAP_BLOCKS {
                    self.heap_blocks[idx] = HeapBlock::new(old.off, need_span, new_req, true);
                    self.insert_heap_block(idx + 1, HeapBlock::new(old.off + need_span, rem, 0, false));
                } else {
                    self.heap_blocks[idx] = HeapBlock::new(old.off, combined, new_req, true);
                }
                if flags & HEAP_ZERO_MEMORY != 0 && bytes > old_req {
                    Self::zero_guest_range(m, ptr + old_req as u64, bytes - old_req);
                }
                return Ok(ptr);
            }
        }

        if flags & HEAP_REALLOC_IN_PLACE_ONLY != 0 {
            return Err(ERROR_NOT_ENOUGH_MEMORY);
        }

        // 3. Allocate new block, copy min(old_req, bytes), free old block.
        let new_ptr = self.heap_alloc(m, flags, bytes)?;
        let copy_len = old_req.min(bytes);
        if copy_len > 0 {
            if let Err(e) = Self::copy_guest_range(m, new_ptr, ptr, copy_len) {
                let _ = self.heap_free(m, new_ptr);
                return Err(e);
            }
        }
        let _ = self.heap_free(m, ptr);
        Ok(new_ptr)
    }

    // ------------------------------------------------------------------------------- VirtualAlloc / Protect / Free --

    fn check_wx_and_prot(prot: u32) -> Result<u64, u32> {
        let base_prot = prot & !PAGE_GUARD;
        if prot & (PAGE_EXECUTE | PAGE_EXECUTE_READ | PAGE_EXECUTE_READWRITE | PAGE_EXECUTE_WRITECOPY) != 0 {
            return Err(ERROR_ACCESS_DENIED);
        }
        if prot & PAGE_GUARD != 0 {
            return Err(ERROR_INVALID_PARAMETER);
        }
        match base_prot {
            PAGE_NOACCESS => Ok(PROT_NONE),
            PAGE_READONLY => Ok(PROT_R),
            PAGE_READWRITE => Ok(PROT_RW),
            PAGE_WRITECOPY => Err(ERROR_ACCESS_DENIED),
            _ => Err(ERROR_INVALID_PARAMETER),
        }
    }

    fn find_reserve_idx(&self, start: u64, end: u64) -> Option<usize> {
        self.reserves
            .iter()
            .position(|r| r.used && start >= r.base && end <= r.base + r.pages as u64 * PAGE)
    }

    fn insert_vrange(&mut self, idx: usize, r: VallocRange) -> bool {
        if self.vrange_count >= MAX_VRANGES {
            return false;
        }
        for i in (idx..self.vrange_count).rev() {
            self.vranges[i + 1] = self.vranges[i];
        }
        self.vranges[idx] = r;
        self.vrange_count += 1;
        true
    }

    fn remove_vrange(&mut self, idx: usize) {
        for i in idx + 1..self.vrange_count {
            self.vranges[i - 1] = self.vranges[i];
        }
        self.vrange_count -= 1;
        self.vranges[self.vrange_count] = VallocRange::default();
    }

    fn count_splits_needed(&self, start: u64, end: u64) -> usize {
        self.vranges[..self.vrange_count]
            .iter()
            .map(|r| {
                let mut s = 0usize;
                if r.base < start && start < r.end() {
                    s += 1;
                }
                if r.base < end && end < r.end() {
                    s += 1;
                }
                s
            })
            .sum()
    }

    fn split_vranges_at(&mut self, at: u64) {
        for i in 0..self.vrange_count {
            let r = self.vranges[i];
            if r.base < at && at < r.end() {
                let left_pages = ((at - r.base) / PAGE) as u32;
                let right = VallocRange {
                    base: at,
                    pages: r.pages - left_pages,
                    state: r.state,
                    prot: r.prot,
                };
                self.vranges[i].pages = left_pages;
                let _ = self.insert_vrange(i + 1, right);
                break;
            }
        }
    }

    fn coalesce_vranges(&mut self) {
        let mut i = 0usize;
        while i + 1 < self.vrange_count {
            let a = self.vranges[i];
            let b = self.vranges[i + 1];
            if a.end() == b.base
                && a.state == b.state
                && a.prot == b.prot
                && self.find_reserve_idx(a.base, b.end()).is_some()
            {
                self.vranges[i].pages += b.pages;
                self.remove_vrange(i + 1);
            } else {
                i += 1;
            }
        }
    }

    fn page_align_span(addr: u64, size: usize, zero_err: u32, overflow_err: u32) -> Result<(u64, u64), u32> {
        let start = addr & !(PAGE - 1);
        let end = addr
            .checked_add(size as u64)
            .and_then(|e| e.checked_add(PAGE - 1))
            .ok_or(overflow_err)?
            & !(PAGE - 1);
        if start >= end {
            return Err(zero_err);
        }
        Ok((start, end))
    }

    pub fn virtual_alloc(&mut self, m: &mut dyn Mapper, addr: u64, size: usize, alloc_type: u32, protect: u32) -> Result<u64, u32> {
        if size == 0 {
            return Err(ERROR_INVALID_PARAMETER);
        }
        // Check W^X first so PAGE_EXECUTE* always returns ERROR_ACCESS_DENIED (5).
        let kprot = Self::check_wx_and_prot(protect)?;
        let valid_flags = MEM_COMMIT | MEM_RESERVE;
        if alloc_type == 0 || (alloc_type & !valid_flags) != 0 {
            return Err(ERROR_INVALID_PARAMETER);
        }

        if alloc_type & MEM_RESERVE != 0 {
            let pages_u64 = ((size as u64).checked_add(PAGE - 1).ok_or(ERROR_NOT_ENOUGH_MEMORY)?) / PAGE;
            let pages = u32::try_from(pages_u64).map_err(|_| ERROR_NOT_ENOUGH_MEMORY)?;
            let span_gran = (pages_u64 * PAGE).checked_add(ALLOC_GRANULARITY - 1).ok_or(ERROR_NOT_ENOUGH_MEMORY)?
                & !(ALLOC_GRANULARITY - 1);

            let base = if addr == 0 {
                let b = self.valloc_cursor;
                let end_gran = b.checked_add(span_gran).ok_or(ERROR_NOT_ENOUGH_MEMORY)?;
                if end_gran > VALLOC_LIMIT {
                    return Err(ERROR_NOT_ENOUGH_MEMORY);
                }
                b
            } else {
                let b = addr & !(ALLOC_GRANULARITY - 1);
                let end_pages = b.checked_add(pages_u64 * PAGE).ok_or(ERROR_INVALID_ADDRESS)?;
                if b < VALLOC_BASE || end_pages > VALLOC_LIMIT {
                    return Err(ERROR_INVALID_ADDRESS);
                }
                let overlap = self.reserves.iter().any(|r| {
                    r.used && b < r.base + r.pages as u64 * PAGE && r.base < end_pages
                });
                if overlap {
                    return Err(ERROR_INVALID_ADDRESS);
                }
                b
            };

            let res_slot = self.reserves.iter().position(|r| !r.used).ok_or(ERROR_NOT_ENOUGH_MEMORY)?;
            if self.vrange_count >= MAX_VRANGES {
                return Err(ERROR_NOT_ENOUGH_MEMORY);
            }

            let commit_now = (alloc_type & MEM_COMMIT) != 0;
            if commit_now {
                let map_prot = if kprot == PROT_R { PROT_R } else { PROT_RW };
                if m.map(base, pages_u64 * PAGE, map_prot).is_err() {
                    return Err(ERROR_NOT_ENOUGH_MEMORY);
                }
                if kprot == PROT_NONE && m.protect(base, pages_u64 * PAGE, PROT_NONE).is_err() {
                    let _ = m.unmap(base, pages_u64 * PAGE);
                    return Err(ERROR_NOT_ENOUGH_MEMORY);
                }
            }

            if addr == 0 {
                self.valloc_cursor = base + span_gran;
            }
            self.reserves[res_slot] = VallocReserve { used: true, base, pages, alloc_prot: protect };
            let insert_at = self.vranges[..self.vrange_count]
                .iter()
                .position(|r| r.base > base)
                .unwrap_or(self.vrange_count);
            self.insert_vrange(
                insert_at,
                VallocRange {
                    base,
                    pages,
                    state: if commit_now { VState::Committed } else { VState::Reserved },
                    prot: if commit_now { protect } else { 0 },
                },
            );
            return Ok(base);
        }

        // MEM_COMMIT only on an existing reservation.
        if addr == 0 {
            return Err(ERROR_INVALID_PARAMETER);
        }
        let (start, end) = Self::page_align_span(addr, size, ERROR_INVALID_PARAMETER, ERROR_INVALID_ADDRESS)?;
        self.find_reserve_idx(start, end).ok_or(ERROR_INVALID_ADDRESS)?;
        if self.vrange_count + self.count_splits_needed(start, end) > MAX_VRANGES {
            return Err(ERROR_NOT_ENOUGH_MEMORY);
        }

        // Verify any already-committed pages in [start, end) do not try to re-add WRITE or READ.
        for r in &self.vranges[..self.vrange_count] {
            if r.base >= end || r.end() <= start {
                continue;
            }
            if r.state == VState::Committed {
                let cur_k = Self::check_wx_and_prot(r.prot)?;
                if kprot & !cur_k != 0 {
                    return Err(ERROR_ACCESS_DENIED);
                }
            }
        }

        self.split_vranges_at(start);
        self.split_vranges_at(end);

        // Map any Reserved sub-ranges; roll back on OOM.
        let mut mapped_runs = [(0u64, 0u64); 16];
        let mut mapped_n = 0usize;
        for i in 0..self.vrange_count {
            let r = self.vranges[i];
            if r.base < start || r.end() > end {
                continue;
            }
            let len = r.pages as u64 * PAGE;
            if r.state == VState::Reserved {
                let map_prot = if kprot == PROT_R { PROT_R } else { PROT_RW };
                if m.map(r.base, len, map_prot).is_err()
                    || (kprot == PROT_NONE && m.protect(r.base, len, PROT_NONE).is_err())
                {
                    let _ = m.unmap(r.base, len);
                    for j in 0..mapped_n {
                        let _ = m.unmap(mapped_runs[j].0, mapped_runs[j].1);
                    }
                    self.coalesce_vranges();
                    return Err(ERROR_NOT_ENOUGH_MEMORY);
                }
                if mapped_n < mapped_runs.len() {
                    mapped_runs[mapped_n] = (r.base, len);
                    mapped_n += 1;
                }
            } else if r.state == VState::Committed && r.prot != protect {
                if m.protect(r.base, len, kprot).is_err() {
                    for j in 0..mapped_n {
                        let _ = m.unmap(mapped_runs[j].0, mapped_runs[j].1);
                    }
                    self.coalesce_vranges();
                    return Err(ERROR_NOT_ENOUGH_MEMORY);
                }
            }
        }

        for i in 0..self.vrange_count {
            if self.vranges[i].base >= start && self.vranges[i].end() <= end {
                self.vranges[i].state = VState::Committed;
                self.vranges[i].prot = protect;
            }
        }
        self.coalesce_vranges();
        Ok(start)
    }

    pub fn virtual_protect(&mut self, m: &mut dyn Mapper, addr: u64, size: usize, new_prot: u32) -> Result<u32, u32> {
        if size == 0 || addr == 0 {
            return Err(ERROR_INVALID_PARAMETER);
        }
        // Strict W^X: PAGE_EXECUTE* always returns ERROR_ACCESS_DENIED (5).
        let kprot = Self::check_wx_and_prot(new_prot)?;
        let (start, end) = Self::page_align_span(addr, size, ERROR_INVALID_PARAMETER, ERROR_INVALID_ADDRESS)?;
        self.find_reserve_idx(start, end).ok_or(ERROR_INVALID_ADDRESS)?;
        if self.vrange_count + self.count_splits_needed(start, end) > MAX_VRANGES {
            return Err(ERROR_NOT_ENOUGH_MEMORY);
        }

        let mut old_prot = None;
        for r in &self.vranges[..self.vrange_count] {
            if r.base >= end || r.end() <= start {
                continue;
            }
            if r.state != VState::Committed {
                return Err(ERROR_INVALID_ADDRESS);
            }
            if old_prot.is_none() {
                old_prot = Some(r.prot);
            }
            let cur_k = Self::check_wx_and_prot(r.prot)?;
            if kprot & !cur_k != 0 {
                return Err(ERROR_ACCESS_DENIED);
            }
        }
        let old = old_prot.ok_or(ERROR_INVALID_ADDRESS)?;

        self.split_vranges_at(start);
        self.split_vranges_at(end);

        for i in 0..self.vrange_count {
            let r = self.vranges[i];
            if r.base < start || r.end() > end {
                continue;
            }
            if r.prot != new_prot {
                let len = r.pages as u64 * PAGE;
                if m.protect(r.base, len, kprot).is_err() {
                    self.coalesce_vranges();
                    return Err(ERROR_NOT_ENOUGH_MEMORY);
                }
                self.vranges[i].prot = new_prot;
            }
        }
        self.coalesce_vranges();
        Ok(old)
    }

    pub fn virtual_free(&mut self, m: &mut dyn Mapper, addr: u64, size: usize, free_type: u32) -> Result<(), u32> {
        if addr == 0 {
            return Err(ERROR_INVALID_PARAMETER);
        }
        match free_type {
            MEM_RELEASE => {
                if size != 0 {
                    return Err(ERROR_INVALID_PARAMETER);
                }
                let res_idx = self
                    .reserves
                    .iter()
                    .position(|r| r.used && r.base == addr)
                    .ok_or(ERROR_INVALID_PARAMETER)?;
                let res = self.reserves[res_idx];
                let res_end = res.base + res.pages as u64 * PAGE;

                let mut i = 0usize;
                while i < self.vrange_count {
                    let r = self.vranges[i];
                    if r.base >= res.base && r.end() <= res_end {
                        if r.state == VState::Committed {
                            let _ = m.unmap(r.base, r.pages as u64 * PAGE);
                        }
                        self.remove_vrange(i);
                    } else {
                        i += 1;
                    }
                }
                self.reserves[res_idx] = VallocReserve::default();
                Ok(())
            }
            MEM_DECOMMIT => {
                let res_idx = self
                    .reserves
                    .iter()
                    .position(|r| r.used && addr >= r.base && addr < r.base + r.pages as u64 * PAGE)
                    .ok_or(ERROR_INVALID_PARAMETER)?;
                let res = self.reserves[res_idx];
                let (start, end) = if size == 0 {
                    if addr != res.base {
                        return Err(ERROR_INVALID_PARAMETER);
                    }
                    (res.base, res.base + res.pages as u64 * PAGE)
                } else {
                    let (s, e) = Self::page_align_span(addr, size, ERROR_INVALID_PARAMETER, ERROR_INVALID_PARAMETER)?;
                    if e > res.base + res.pages as u64 * PAGE {
                        return Err(ERROR_INVALID_PARAMETER);
                    }
                    (s, e)
                };
                if self.vrange_count + self.count_splits_needed(start, end) > MAX_VRANGES {
                    return Err(ERROR_NOT_ENOUGH_MEMORY);
                }
                self.split_vranges_at(start);
                self.split_vranges_at(end);
                for i in 0..self.vrange_count {
                    let r = self.vranges[i];
                    if r.base >= start && r.end() <= end && r.state == VState::Committed {
                        let _ = m.unmap(r.base, r.pages as u64 * PAGE);
                        self.vranges[i].state = VState::Reserved;
                        self.vranges[i].prot = 0;
                    }
                }
                self.coalesce_vranges();
                Ok(())
            }
            _ => Err(ERROR_INVALID_PARAMETER),
        }
    }

    pub fn query_va(&self, addr: u64, pe_sections: &[(u64, u64, u32)], pe_base: u64) -> (u64, u64, u32, u64, u32, u32, u32) {
        let page = addr & !(PAGE - 1);
        for r in &self.vranges[..self.vrange_count] {
            if page >= r.base && page < r.end() {
                let res = self.reserves.iter().find(|rv| rv.used && page >= rv.base && page < rv.base + rv.pages as u64 * PAGE);
                let (abase, aprot) = res.map_or((r.base, PAGE_READWRITE), |rv| (rv.base, rv.alloc_prot));
                return (
                    page,
                    abase,
                    aprot,
                    r.end() - page,
                    if r.state == VState::Committed { MEM_COMMIT } else { MEM_RESERVE },
                    if r.state == VState::Committed { r.prot } else { 0 },
                    MEM_PRIVATE,
                );
            }
        }
        if page >= HEAP_BASE && page < HEAP_BASE + self.heap_mapped as u64 {
            return (
                page,
                HEAP_BASE,
                PAGE_READWRITE,
                (HEAP_BASE + self.heap_mapped as u64) - page,
                MEM_COMMIT,
                PAGE_READWRITE,
                MEM_PRIVATE,
            );
        }
        for &(s_start, s_end, s_prot) in pe_sections {
            if page >= s_start && page < s_end {
                return (page, pe_base, PAGE_READONLY, s_end - page, MEM_COMMIT, s_prot, 0x100_0000);
            }
        }
        if pe_base != 0 && page >= pe_base && page < pe_base + PAGE {
            return (page, pe_base, PAGE_READONLY, PAGE, MEM_COMMIT, PAGE_READONLY, 0x100_0000);
        }
        let fixed = [
            (STUB_DLL_RANGE.start, STUB_DLL_RANGE.start + 0x1_0000, PAGE_EXECUTE_READ),
            (TEB_VA, TEB_VA + PAGE, PAGE_READWRITE),
            (PEB_VA, PEB_VA + PAGE, PAGE_READONLY),
            (ENV_VA, ENV_VA + ENV_LEN, PAGE_READONLY),
            (STACK_TOP - STACK_LEN, STACK_TOP, PAGE_READWRITE),
        ];
        for (a, b, p) in fixed {
            if page >= a && page < b {
                return (page, a, p, b - page, MEM_COMMIT, p, MEM_PRIVATE);
            }
        }
        let _ = PE_AREA;
        (page, 0, 0, PAGE, MEM_FREE, PAGE_NOACCESS, 0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    extern crate std;
    use std::collections::BTreeMap;

    struct FakeMapper {
        mapped: BTreeMap<u64, u64>, // page -> prot
        mem: BTreeMap<u64, u8>,
        max_bytes: usize,
        used_bytes: usize,
        ranges: std::vec::Vec<(u64, u64, u64)>, // merged kernel range simulation
    }

    impl FakeMapper {
        fn new(max_bytes: usize) -> Self {
            Self {
                mapped: BTreeMap::new(),
                mem: BTreeMap::new(),
                max_bytes,
                used_bytes: 0,
                ranges: std::vec::Vec::new(),
            }
        }
    }

    impl Mapper for FakeMapper {
        fn map(&mut self, addr: u64, len: u64, prot: u64) -> Result<(), i64> {
            if addr % PAGE != 0 || len == 0 || len % PAGE != 0 {
                return Err(-5);
            }
            if self.used_bytes + len as usize > self.max_bytes {
                return Err(-6);
            }
            let pages = len / PAGE;
            for i in 0..pages {
                if self.mapped.contains_key(&(addr + i * PAGE)) {
                    return Err(-5);
                }
            }
            for i in 0..pages {
                let p = addr + i * PAGE;
                self.mapped.insert(p, prot);
                for k in 0..PAGE {
                    self.mem.insert(p + k, 0);
                }
            }
            self.used_bytes += len as usize;
            if let Some(last) = self.ranges.last_mut() {
                if last.2 == prot && last.0 + last.1 == addr {
                    last.1 += len;
                    return Ok(());
                }
            }
            self.ranges.push((addr, len, prot));
            Ok(())
        }
        fn unmap(&mut self, addr: u64, len: u64) -> Result<(), i64> {
            for i in 0..(len / PAGE) {
                let p = addr + i * PAGE;
                if let Some(old_p) = self.mapped.remove(&p) {
                    if old_p != PROT_NONE {
                        self.used_bytes -= PAGE as usize;
                    }
                }
            }
            Ok(())
        }
        fn protect(&mut self, addr: u64, len: u64, prot: u64) -> Result<(), i64> {
            for i in 0..(len / PAGE) {
                let p = addr + i * PAGE;
                let cur = *self.mapped.get(&p).ok_or(-5i64)?;
                if prot & !cur != 0 {
                    return Err(-1);
                }
                if prot == PROT_NONE && cur != PROT_NONE {
                    self.used_bytes -= PAGE as usize;
                }
                self.mapped.insert(p, prot);
            }
            Ok(())
        }
        fn read(&mut self, addr: u64, buf: &mut [u8]) -> Result<(), ()> {
            for (i, dst) in buf.iter_mut().enumerate() {
                let a = addr + i as u64;
                let p = a & !(PAGE - 1);
                if self.mapped.get(&p).copied().unwrap_or(0) == 0 {
                    return Err(());
                }
                *dst = *self.mem.get(&a).unwrap_or(&0);
            }
            Ok(())
        }
        fn write(&mut self, addr: u64, buf: &[u8]) -> Result<(), ()> {
            for (i, &b) in buf.iter().enumerate() {
                let a = addr + i as u64;
                let p = a & !(PAGE - 1);
                if self.mapped.get(&p).copied().unwrap_or(0) & 2 == 0 {
                    return Err(());
                }
                self.mem.insert(a, b);
            }
            Ok(())
        }
    }

    #[test]
    fn process_heap_merges_to_one_range_and_handles_oom() {
        let mut fm = FakeMapper::new(512 * 1024);
        let mut mm = MemManager::new();
        let p1 = mm.heap_alloc(&mut fm, HEAP_ZERO_MEMORY, 100).unwrap();
        assert_eq!(mm.heap_size(p1).unwrap(), 100);
        fm.write(p1, b"hello").unwrap();
        let p2 = mm.heap_alloc(&mut fm, 0, 128 * 1024).unwrap();
        let p3 = mm.heap_alloc(&mut fm, 0, 128 * 1024).unwrap();
        // All contiguous ProcessHeap growth merged into 1 single range!
        assert_eq!(fm.ranges.len(), 1);
        assert_eq!(fm.ranges[0].0, HEAP_BASE);

        // Realloc preserves bytes and zero-fills tail
        let p1r = mm.heap_realloc(&mut fm, HEAP_ZERO_MEMORY, p1, 400).unwrap();
        let mut got = [0u8; 5];
        fm.read(p1r, &mut got).unwrap();
        assert_eq!(&got, b"hello");
        assert_eq!(mm.heap_size(p1r).unwrap(), 400);

        assert!(mm.heap_free(&mut fm, p1r).is_ok());
        assert!(mm.heap_free(&mut fm, p2).is_ok());
        assert!(mm.heap_free(&mut fm, p3).is_ok());
        // Double-free rejected
        assert_eq!(mm.heap_free(&mut fm, p2), Err(ERROR_INVALID_PARAMETER));
        // OOM cleanly returns ERROR_NOT_ENOUGH_MEMORY
        assert_eq!(mm.heap_alloc(&mut fm, 0, 2 * 1024 * 1024), Err(ERROR_NOT_ENOUGH_MEMORY));
    }

    #[test]
    fn virtual_alloc_wx_refused_and_reserve_commit_protect_free_work() {
        let mut fm = FakeMapper::new(1024 * 1024);
        let mut mm = MemManager::new();

        // Strict W^X: all PAGE_EXECUTE* refused with ERROR_ACCESS_DENIED (5)
        for bad in [PAGE_EXECUTE, PAGE_EXECUTE_READ, PAGE_EXECUTE_READWRITE, PAGE_EXECUTE_WRITECOPY] {
            assert_eq!(mm.virtual_alloc(&mut fm, 0, 4096, MEM_RESERVE | MEM_COMMIT, bad), Err(ERROR_ACCESS_DENIED));
        }
        assert_eq!(fm.used_bytes, 0);

        // MEM_RESERVE uses 0 physical frames
        let base = mm.virtual_alloc(&mut fm, 0, 65536, MEM_RESERVE, PAGE_READWRITE).unwrap();
        assert_eq!(fm.used_bytes, 0);

        // Commit 2 pages
        let c = mm.virtual_alloc(&mut fm, base + 4096, 8192, MEM_COMMIT, PAGE_READWRITE).unwrap();
        assert_eq!(c, base + 4096);
        assert_eq!(fm.used_bytes, 8192);
        fm.write(c, b"W1a").unwrap();

        // Protect middle page to READONLY, refuse EXECUTE and refuse re-adding READWRITE
        let old = mm.virtual_protect(&mut fm, c, 4096, PAGE_READONLY).unwrap();
        assert_eq!(old, PAGE_READWRITE);
        assert_eq!(mm.virtual_protect(&mut fm, c, 4096, PAGE_EXECUTE_READ), Err(ERROR_ACCESS_DENIED));
        assert_eq!(mm.virtual_protect(&mut fm, c, 4096, PAGE_READWRITE), Err(ERROR_ACCESS_DENIED));

        // MEM_DECOMMIT frees frames while preserving reservation
        mm.virtual_free(&mut fm, c, 4096, MEM_DECOMMIT).unwrap();
        assert_eq!(fm.used_bytes, 4096);
        let c2 = mm.virtual_alloc(&mut fm, c, 4096, MEM_COMMIT, PAGE_READWRITE).unwrap();
        assert_eq!(c2, c);
        assert_eq!(fm.used_bytes, 8192);

        // MEM_RELEASE requires size == 0 and exact base
        assert_eq!(mm.virtual_free(&mut fm, base, 4096, MEM_RELEASE), Err(ERROR_INVALID_PARAMETER));
        assert_eq!(mm.virtual_free(&mut fm, base + 4096, 0, MEM_RELEASE), Err(ERROR_INVALID_PARAMETER));
        mm.virtual_free(&mut fm, base, 0, MEM_RELEASE).unwrap();
        assert_eq!(fm.used_bytes, 0);
    }
}
