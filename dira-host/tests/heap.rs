//! Dira's heap (userland/dira/src/heap.rs, unchanged by #[path]) against a model, the architect's conditions
//! (22 Nov 2026): random alloc, realloc and free; every live allocation in bounds, aligned, not overlapping another,
//! its bytes kept; new memory zero; freed memory zero; free neighbours joined; all of it free again at the end.

use dira_host::heap::{Heap, MIN};

struct Live {
    p: usize,
    len: usize,
    align: usize,
    tag: u8,
}

fn xorshift(s: &mut u64) -> u64 {
    *s ^= *s << 13;
    *s ^= *s >> 7;
    *s ^= *s << 17;
    *s
}

fn run(seed: u64, arena: usize, steps: usize) {
    let mut mem = vec![0u8; arena];
    let mut h = Heap::new(&mut mem);
    let mut live: Vec<Live> = Vec::new();
    let mut s = seed;
    let mut tag = 1u8;
    for step in 0..steps {
        let r = xorshift(&mut s);
        let op = r % 10;
        if op < 5 || live.is_empty() {
            let len = match (r >> 8) % 4 {
                0 => 1 + (r >> 16) as usize % 16,
                1 => 1 + (r >> 16) as usize % 300,
                2 => 1 + (r >> 16) as usize % 5000,
                _ => 16384 + (r >> 16) as usize % 2048,
            };
            let align = 1usize << ((r >> 40) % 13); // 1 to 4096
            if let Some(p) = h.alloc(len, align) {
                assert_eq!(p % align.max(8), 0, "step {}: {} not aligned to {}", step, p, align);
                assert!(p + len <= arena, "step {}: past the arena", step);
                assert!(h.bytes(p, len).iter().all(|&c| c == 0), "step {}: new memory not zero", step);
                for l in &live {
                    assert!(p + len <= l.p || l.p + l.len <= p, "step {}: overlaps a live allocation", step);
                }
                h.bytes(p, len).fill(tag);
                live.push(Live { p, len, align, tag });
                tag = tag.wrapping_add(1).max(1);
            }
        } else if op < 8 {
            let k = (r >> 8) as usize % live.len();
            let l = live.swap_remove(k);
            assert!(h.bytes(l.p, l.len).iter().all(|&c| c == l.tag), "step {}: an allocation's bytes changed", step);
            h.free(l.p);
        } else {
            let k = (r >> 8) as usize % live.len();
            let new_len = 1 + (r >> 20) as usize % 6000;
            let (p, len, align, t) = (live[k].p, live[k].len, live[k].align, live[k].tag);
            if let Some(q) = h.realloc(p, new_len, align) {
                let keep = len.min(new_len);
                assert_eq!(q % align.max(8), 0, "step {}: realloc lost the alignment", step);
                assert!(h.bytes(q, keep).iter().all(|&c| c == t), "step {}: realloc lost bytes", step);
                live[k].p = q;
                live[k].len = new_len;
                h.bytes(q, new_len).fill(t);
                for (j, l) in live.iter().enumerate() {
                    if j != k {
                        assert!(q + new_len <= l.p || l.p + l.len <= q, "step {}: realloc overlaps", step);
                    }
                }
            } else {
                assert!(h.bytes(p, len).iter().all(|&c| c == t), "step {}: a failed realloc changed bytes", step);
            }
        }
        if let Err(e) = h.check() {
            panic!("step {}: {}", step, e);
        }
    }
    for l in live.drain(..) {
        h.free(l.p);
    }
    assert_eq!(h.check(), Ok((1, 0)), "everything freed must be one free block");
    assert_eq!(h.in_use, 0);
    assert!(h.high > 0);
}

#[test]
fn heap_against_a_model() {
    for seed in 1..=40u64 {
        run(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15), 512 * 1024, 5_000);
    }
    run(7, 4096, 20_000); // a small arena: full often, the out-of-memory path taken
}

#[test]
fn freed_memory_is_zero_and_reused_zero() {
    let mut mem = vec![0u8; 4096];
    let mut h = Heap::new(&mut mem);
    let a = h.alloc(64, 8).unwrap();
    h.bytes(a, 64).fill(0xA5); // a key
    h.free(a);
    let b = h.alloc(64, 8).unwrap();
    assert!(h.bytes(b, 64).iter().all(|&c| c == 0));
    assert_eq!(h.check(), Ok((1, 1)));
}

#[test]
fn edges() {
    let mut tiny = vec![0u8; MIN - 1];
    let mut h = Heap::new(&mut tiny);
    assert_eq!(h.alloc(1, 1), None); // too small to hold one block
    let mut mem = vec![0u8; 1 << 16];
    let mut h = Heap::new(&mut mem);
    assert_eq!(h.alloc(8, 8192), None); // above MAX_ALIGN
    assert_eq!(h.alloc(8, 3), None); // not a power of two
    assert_eq!(h.alloc(1 << 17, 8), None); // bigger than the arena
    h.free(12345); // not ours: ignored
    h.free(8);
    assert_eq!(h.check(), Ok((1, 0)));
}
