//! Dira's heap (M2, DIRA_M2_BUILD_PLAN.md question 1; the architect's three conditions, 22 Nov 2026): a first-fit
//! free list over one arena, in safe Rust over offsets into a byte slice, so dira-host tests and fuzzes it unchanged.
//! The process's GlobalAlloc (main.rs) maps one memory object at start and hands it here.
//!
//! Layout: the arena is a row of blocks, each `[size u32][state u32] payload [size u32][pad u32]`: an 8-byte header
//! and an 8-byte footer around the payload, `size` counting all of it, a multiple of 8, at least MIN. A free block's
//! payload is all zeros (freed memory is zeroed, so a forgotten key never reaches the next allocation), and no two
//! free blocks are ever next to each other (freeing coalesces both ways). The arena's start is aligned to MAX_ALIGN by
//! the caller, so an offset's alignment is the address's.
#![forbid(unsafe_code)]
#![allow(dead_code)]

/// The header and the footer, 8 bytes each.
const TAG: usize = 8;
/// The smallest block: both tags and 16 bytes of payload.
pub const MIN: usize = 32;
/// The largest alignment served (a page); a request above it gets nothing.
pub const MAX_ALIGN: usize = 4096;
const FREE: u32 = 0;
const USED: u32 = 0x5553_4544; // "USED"

pub struct Heap<'a> {
    mem: &'a mut [u8],
    /// payload bytes handed out now, and the most ever at once (Dira's diag line prints the high-water mark)
    pub in_use: usize,
    pub high: usize,
}

fn up(x: usize, a: usize) -> usize {
    (x + a - 1) & !(a - 1)
}

impl<'a> Heap<'a> {
    /// A heap over `mem` (its length is rounded down to a multiple of 8; too small gives a heap that never serves).
    pub fn new(mem: &'a mut [u8]) -> Heap<'a> {
        let len = mem.len() & !7;
        let mut h = Heap { mem: &mut mem[..len], in_use: 0, high: 0 };
        h.mem.fill(0);
        if len >= MIN {
            h.set_block(0, len, FREE);
        }
        h
    }

    fn rd(&self, at: usize) -> usize {
        u32::from_le_bytes([self.mem[at], self.mem[at + 1], self.mem[at + 2], self.mem[at + 3]]) as usize
    }

    fn wr(&mut self, at: usize, v: usize) {
        self.mem[at..at + 4].copy_from_slice(&(v as u32).to_le_bytes());
    }

    fn size(&self, b: usize) -> usize {
        self.rd(b)
    }

    fn is_free(&self, b: usize) -> bool {
        self.rd(b + 4) as u32 == FREE
    }

    fn set_block(&mut self, b: usize, size: usize, state: u32) {
        self.wr(b, size);
        self.wr(b + 4, state as usize);
        self.wr(b + size - TAG, size);
        self.wr(b + size - TAG + 4, 0);
    }

    /// A free block's payload (and any old tags inside it) becomes zeros.
    fn zero_payload(&mut self, b: usize, size: usize) {
        self.mem[b + TAG..b + size - TAG].fill(0);
    }

    /// `size` bytes aligned to `align` (a power of two up to MAX_ALIGN): the payload's offset, zeroed, or None.
    pub fn alloc(&mut self, size: usize, align: usize) -> Option<usize> {
        if !align.is_power_of_two() || align > MAX_ALIGN || size > self.mem.len() {
            return None;
        }
        let align = align.max(8);
        let need = up(size.max(16), 8) + 2 * TAG;
        let mut b = 0;
        while b < self.mem.len() {
            let bs = self.size(b);
            if bs < MIN {
                return None; // never with the invariants kept; a broken row is not walked forever
            }
            if self.is_free(b) {
                // the payload at the first aligned place, with any space before it a whole free block of its own
                let mut p = up(b + TAG, align);
                if p - TAG > b && p - TAG - b < MIN {
                    p = up(b + TAG + MIN, align);
                }
                let start = p - TAG;
                if start + need <= b + bs {
                    if start > b {
                        let front = start - b;
                        self.set_block(b, front, FREE);
                    }
                    let rem = b + bs - start;
                    let used = if rem - need >= MIN {
                        let tail = start + need;
                        self.set_block(tail, rem - need, FREE);
                        need
                    } else {
                        rem
                    };
                    self.set_block(start, used, USED);
                    self.in_use += used - 2 * TAG;
                    self.high = self.high.max(self.in_use);
                    return Some(p);
                }
            }
            b += bs;
        }
        None
    }

    /// The block holding payload `p`, if `p` is one this heap handed out and has not taken back.
    fn block_of(&self, p: usize) -> Option<usize> {
        if p < TAG || p > self.mem.len() || p % 8 != 0 {
            return None;
        }
        let b = p - TAG;
        let bs = self.size(b);
        if self.is_free(b) || bs < MIN || b + bs > self.mem.len() || self.rd(b + bs - TAG) != bs {
            return None;
        }
        Some(b)
    }

    /// Give back payload `p`: its bytes become zeros and it joins any free neighbour. A `p` this heap did not hand
    /// out (or already took back) is ignored.
    pub fn free(&mut self, p: usize) {
        let Some(mut b) = self.block_of(p) else { return };
        let mut size = self.size(b);
        self.in_use -= size - 2 * TAG;
        let next = b + size;
        if next < self.mem.len() && self.is_free(next) {
            size += self.size(next);
        }
        if b > 0 {
            let ps = self.rd(b - TAG);
            let prev = b - ps;
            if self.is_free(prev) {
                b = prev;
                size += ps;
            }
        }
        self.set_block(b, size, FREE);
        self.zero_payload(b, size);
    }

    /// Payload `p` resized to `size` (alignment `align` kept): the same offset when it fits where it is, else a new
    /// one with the old bytes copied and the old block freed (zeroed). None leaves `p` as it was.
    pub fn realloc(&mut self, p: usize, size: usize, align: usize) -> Option<usize> {
        let b = self.block_of(p)?;
        let have = self.size(b) - 2 * TAG;
        if size <= have {
            return Some(p);
        }
        let q = self.alloc(size, align)?;
        let n = have.min(size);
        self.mem.copy_within(p..p + n, q);
        self.free(p);
        Some(q)
    }

    /// The payload bytes of `p` (for the process's GlobalAlloc to turn into a pointer, and for the tests).
    pub fn bytes(&mut self, p: usize, len: usize) -> &mut [u8] {
        &mut self.mem[p..p + len]
    }

    /// The largest free block's payload: what one allocation could still get (fragmentation counted).
    pub fn largest_free(&self) -> usize {
        let (mut b, mut best) = (0usize, 0usize);
        while b < self.mem.len() {
            let bs = self.size(b);
            if bs < MIN {
                break;
            }
            if self.is_free(b) {
                best = best.max(bs - 2 * TAG);
            }
            b += bs;
        }
        best
    }

    /// Walk every block and check the invariants: sizes add up, tags agree, no two free blocks adjacent, free
    /// payloads all zero. The tests call it after every step; Err names the first broken one.
    pub fn check(&self) -> Result<(usize, usize), &'static str> {
        let (mut b, mut free_blocks, mut used_blocks) = (0usize, 0usize, 0usize);
        let mut prev_free = false;
        while b < self.mem.len() {
            let bs = self.size(b);
            if bs < MIN || bs % 8 != 0 || b + bs > self.mem.len() {
                return Err("a block's size is wrong");
            }
            if self.rd(b + bs - TAG) != bs {
                return Err("a footer does not match its header");
            }
            let free = self.is_free(b);
            if !free && self.rd(b + 4) as u32 != USED {
                return Err("a block is neither free nor used");
            }
            if free {
                if prev_free {
                    return Err("two free blocks next to each other");
                }
                if self.mem[b + TAG..b + bs - TAG].iter().any(|&c| c != 0) {
                    return Err("a free block holds bytes that are not zero");
                }
                free_blocks += 1;
            } else {
                used_blocks += 1;
            }
            prev_free = free;
            b += bs;
        }
        if b != self.mem.len() && self.mem.len() >= MIN {
            return Err("the blocks do not cover the arena");
        }
        Ok((free_blocks, used_blocks))
    }
}
