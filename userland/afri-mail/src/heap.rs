//! First-fit zeroing heap arena shared with Dira M2 / AfriHttpd (ADR 0007 / Condition 1.2).
//! Every `free()` immediately zeroes the payload so decrypted mail headers, credentials, and TLS secrets never linger.
#![forbid(unsafe_code)]
#![allow(dead_code)]

const TAG: usize = 8;
pub const MIN: usize = 32;
pub const MAX_ALIGN: usize = 4096;
const FREE: u32 = 0;
const USED: u32 = 0x5553_4544;

pub struct Heap<'a> {
    mem: &'a mut [u8],
    pub in_use: usize,
    pub high: usize,
}

fn up(x: usize, a: usize) -> usize {
    (x + a - 1) & !(a - 1)
}

impl<'a> Heap<'a> {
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

    fn zero_payload(&mut self, b: usize, size: usize) {
        self.mem[b + TAG..b + size - TAG].fill(0);
    }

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
                return None;
            }
            if self.is_free(b) {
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
}
