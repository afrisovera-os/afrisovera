//! Clean-room `malloc`/`calloc`/`realloc`/`free` heap and `mmap`/`mprotect`/`munmap` manager for `daraja-mac`.
//! Enforces strict post-start `W^X`: any `PROT_EXEC` allocation or transition fails with `EACCES` (13).

use crate::{HEAP_BASE, HEAP_LIMIT, MMAP_BASE, MMAP_LIMIT};

pub const PAGE: u64 = 4096;
pub const PROT_NONE: u64 = 0;
pub const PROT_READ: u64 = 1;
pub const PROT_WRITE: u64 = 2;
pub const PROT_EXEC: u64 = 4;

pub const EACCES: i64 = 13;
pub const ENOMEM: i64 = 12;
pub const EINVAL: i64 = 22;

const HEAP_ALIGN: usize = 16;
const HEAP_CHUNK: u64 = 64 * 1024;
const MAX_BLOCKS: usize = 256;
const MAX_MMAPS: usize = 64;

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
    req_used: u32,
}

impl HeapBlock {
    const USED: u32 = 0x8000_0000;
    fn new(off: u32, span: u32, req: u32, used: bool) -> Self {
        Self { off, span, req_used: (req & !Self::USED) | if used { Self::USED } else { 0 } }
    }
    fn is_used(&self) -> bool { (self.req_used & Self::USED) != 0 }
    fn req_len(&self) -> u32 { self.req_used & !Self::USED }
}

#[derive(Clone, Copy, Default)]
struct MmapRegion {
    used: bool,
    base: u64,
    len: u64,
}

pub struct MemManager {
    heap_mapped: u64,
    blocks: [HeapBlock; MAX_BLOCKS],
    n_blocks: usize,
    mmaps: [MmapRegion; MAX_MMAPS],
    next_mmap: u64,
}

impl MemManager {
    pub const fn new() -> Self {
        Self {
            heap_mapped: 0,
            blocks: [HeapBlock { off: 0, span: 0, req_used: 0 }; MAX_BLOCKS],
            n_blocks: 0,
            mmaps: [MmapRegion { used: false, base: 0, len: 0 }; MAX_MMAPS],
            next_mmap: MMAP_BASE,
        }
    }

    pub fn malloc(&mut self, m: &mut dyn Mapper, size: usize, zero: bool) -> u64 {
        let req = size.max(1);
        let max_heap = (HEAP_LIMIT - HEAP_BASE) as usize;
        if req > max_heap {
            return 0;
        }
        let Some(aligned) = req.checked_add(HEAP_ALIGN - 1).map(|v| v & !(HEAP_ALIGN - 1)) else {
            return 0;
        };
        if aligned > max_heap {
            return 0;
        }
        let span = aligned as u32;
        for i in 0..self.n_blocks {
            if !self.blocks[i].is_used() && self.blocks[i].span >= span {
                let off = self.blocks[i].off;
                let extra = self.blocks[i].span - span;
                self.blocks[i] = HeapBlock::new(off, span, req as u32, true);
                if extra >= HEAP_ALIGN as u32 && self.n_blocks < MAX_BLOCKS {
                    for j in (i + 1..self.n_blocks).rev() {
                        self.blocks[j + 1] = self.blocks[j];
                    }
                    self.blocks[i + 1] = HeapBlock::new(off + span, extra, 0, false);
                    self.n_blocks += 1;
                }
                let va = HEAP_BASE + off as u64;
                if zero { zero_guest(m, va, span as usize); }
                return va;
            }
        }
        if self.n_blocks >= MAX_BLOCKS {
            return 0;
        }
        let end_off = if self.n_blocks == 0 {
            0u64
        } else {
            let last = self.blocks[self.n_blocks - 1];
            last.off as u64 + last.span as u64
        };
        let need_end = end_off + span as u64;
        if HEAP_BASE + need_end > HEAP_LIMIT {
            return 0;
        }
        while self.heap_mapped < need_end {
            let map_at = HEAP_BASE + self.heap_mapped;
            let grow = HEAP_CHUNK.min(HEAP_LIMIT - map_at);
            if grow == 0 || m.map(map_at, grow, 3).is_err() {
                return 0;
            }
            self.heap_mapped += grow;
        }
        self.blocks[self.n_blocks] = HeapBlock::new(end_off as u32, span, req as u32, true);
        self.n_blocks += 1;
        HEAP_BASE + end_off
    }

    pub fn free(&mut self, ptr: u64) {
        if ptr < HEAP_BASE || ptr >= HEAP_LIMIT {
            return;
        }
        let off = (ptr - HEAP_BASE) as u32;
        for i in 0..self.n_blocks {
            if self.blocks[i].is_used() && self.blocks[i].off == off {
                self.blocks[i].req_used &= !HeapBlock::USED;
                if i + 1 < self.n_blocks && !self.blocks[i + 1].is_used() {
                    self.blocks[i].span += self.blocks[i + 1].span;
                    for j in i + 1..self.n_blocks - 1 {
                        self.blocks[j] = self.blocks[j + 1];
                    }
                    self.n_blocks -= 1;
                }
                if i > 0 && !self.blocks[i - 1].is_used() {
                    self.blocks[i - 1].span += self.blocks[i].span;
                    for j in i..self.n_blocks - 1 {
                        self.blocks[j] = self.blocks[j + 1];
                    }
                    self.n_blocks -= 1;
                }
                return;
            }
        }
    }

    pub fn realloc(&mut self, m: &mut dyn Mapper, ptr: u64, new_size: usize) -> u64 {
        if ptr == 0 {
            return self.malloc(m, new_size, false);
        }
        if new_size == 0 {
            self.free(ptr);
            return 0;
        }
        if ptr < HEAP_BASE || ptr >= HEAP_LIMIT {
            return 0;
        }
        let off = (ptr - HEAP_BASE) as u32;
        let mut old_req = 0usize;
        let mut found = false;
        for i in 0..self.n_blocks {
            if self.blocks[i].is_used() && self.blocks[i].off == off {
                old_req = self.blocks[i].req_len() as usize;
                found = true;
                break;
            }
        }
        if !found {
            return 0;
        }
        let new_ptr = self.malloc(m, new_size, false);
        if new_ptr == 0 {
            return 0;
        }
        let copy_n = old_req.min(new_size);
        let mut tmp = [0u8; 256];
        let mut done = 0usize;
        while done < copy_n {
            let k = (copy_n - done).min(tmp.len());
            if m.read(ptr + done as u64, &mut tmp[..k]).is_err() || m.write(new_ptr + done as u64, &tmp[..k]).is_err() {
                self.free(new_ptr);
                return 0;
            }
            done += k;
        }
        self.free(ptr);
        new_ptr
    }

    pub fn mmap_anon(&mut self, m: &mut dyn Mapper, len: u64, prot: u64) -> Result<u64, i64> {
        if len == 0 {
            return Err(EINVAL);
        }
        if (prot & PROT_EXEC) != 0 {
            return Err(EACCES);
        }
        let aligned = len.checked_add(PAGE - 1).ok_or(ENOMEM)? & !(PAGE - 1);
        let addr = self.next_mmap;
        if addr.checked_add(aligned).map_or(true, |e| e > MMAP_LIMIT) {
            return Err(ENOMEM);
        }
        let slot = self.mmaps.iter().position(|r| !r.used).ok_or(ENOMEM)?;
        let fprot = match prot & 3 {
            0 => 0,
            1 => 1,
            _ => 3,
        };
        m.map(addr, aligned, fprot).map_err(|_| ENOMEM)?;
        self.next_mmap = addr.checked_add(aligned).and_then(|e| e.checked_add(0xFFFF)).unwrap_or(MMAP_LIMIT) & !0xFFFF;
        self.mmaps[slot] = MmapRegion { used: true, base: addr, len: aligned };
        Ok(addr)
    }

    pub fn mprotect(&mut self, m: &mut dyn Mapper, addr: u64, len: u64, prot: u64) -> Result<(), i64> {
        if len == 0 || addr % PAGE != 0 {
            return Err(EINVAL);
        }
        if (prot & PROT_EXEC) != 0 {
            return Err(EACCES);
        }
        let aligned = len.checked_add(PAGE - 1).ok_or(EINVAL)? & !(PAGE - 1);
        let end = addr.checked_add(aligned).ok_or(EINVAL)?;
        let owned = self.mmaps.iter().any(|r| {
            r.used && addr >= r.base && r.base.checked_add(r.len).map_or(false, |re| end <= re)
        });
        if !owned {
            return Err(ENOMEM);
        }
        let fprot = match prot & 3 {
            0 => 0,
            1 => 1,
            _ => 3,
        };
        m.protect(addr, aligned, fprot).map_err(|_| EACCES)
    }

    pub fn munmap(&mut self, m: &mut dyn Mapper, addr: u64, len: u64) -> Result<(), i64> {
        if len == 0 || addr % PAGE != 0 {
            return Err(EINVAL);
        }
        let aligned = len.checked_add(PAGE - 1).ok_or(EINVAL)? & !(PAGE - 1);
        for r in &mut self.mmaps {
            if r.used && r.base == addr && aligned == r.len {
                let _ = m.unmap(r.base, r.len);
                r.used = false;
                return Ok(());
            }
        }
        Err(EINVAL)
    }
}

fn zero_guest(m: &mut dyn Mapper, va: u64, len: usize) {
    let z = [0u8; 256];
    let mut done = 0usize;
    while done < len {
        let k = (len - done).min(z.len());
        let _ = m.write(va + done as u64, &z[..k]);
        done += k;
    }
}
