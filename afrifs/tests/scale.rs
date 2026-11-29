//! The architect's V3 condition 4: the costs on a large volume, measured on a sparse 64 GiB image (only written
//! sectors take memory). Folder lookup in a 10,000-name folder, the free-block search after commits, mount and
//! vfscheck. Over 5 ms per lookup puts a folder index on the V4 list (measured here on the host; the PC is graded in
//! V3's suite). Runs when AFRIFS_BIG=1 (the cloud job sets it).
mod common;

use afrifs::fuzzing::T0;
use afrifs::ramdisk::RamDisk;
use afrifs::*;
use common::env_num;
use std::time::Instant;

fn ms(t: Instant) -> f64 {
    t.elapsed().as_secs_f64() * 1000.0
}

#[test]
fn a_64_gib_volume() {
    if env_num("AFRIFS_BIG", 0) != 1 {
        return;
    }
    let sectors = 64u64 << 21; // 64 GiB
    let t = Instant::now();
    let mut fs = Fs::format(RamDisk::new(sectors), [6; 16], T0).expect("format 64 GiB");
    println!("[afrifs scale] format 64 GiB ({} blocks): {:.1} ms", fs.fs_info().area_blocks, ms(t));

    // 10,000 names in one folder, committed in steps
    let home = fs.lookup(ROOT_INO, b"home").unwrap();
    let t = Instant::now();
    for i in 0..10_000u32 {
        fs.create(home, format!("object-{:05}", i).as_bytes(), KIND_FILE, true).unwrap();
        if i % 2500 == 2499 {
            fs.sync().unwrap();
        }
    }
    println!("[afrifs scale] 10,000 creates in one folder, 4 commits: {:.1} ms", ms(t));

    // some data far into the volume: the free-block search must walk past used blocks
    let f = fs.create(home, b"data", KIND_FILE, true).unwrap();
    let chunk = vec![3u8; 1 << 20];
    let t = Instant::now();
    for k in 0..64u64 {
        fs.write_at(f, k << 20, &chunk).unwrap();
    }
    fs.sync().unwrap();
    println!("[afrifs scale] 64 MiB written and committed: {:.1} ms", ms(t));

    // the free-block search after a commit starts again from block 2: time a small commit
    let g = fs.create(home, b"small", KIND_FILE, true).unwrap();
    let t = Instant::now();
    fs.write_at(g, 0, b"x").unwrap();
    fs.sync().unwrap();
    println!("[afrifs scale] a one-byte save and its commit, after 64 MiB used: {:.1} ms", ms(t));

    // mount
    let d = fs.into_disk();
    let t = Instant::now();
    let (mut fs, _) = Fs::mount(d).expect("mount 64 GiB");
    println!("[afrifs scale] mount: {:.1} ms", ms(t));

    // lookup in the 10,000-name folder, from a cold cache
    let t = Instant::now();
    let n = 200u32;
    for i in 0..n {
        fs.lookup(home, format!("object-{:05}", i * 49).as_bytes()).unwrap();
    }
    let per = ms(t) / n as f64;
    println!("[afrifs scale] lookup in a folder of 10,000 names: {:.3} ms each (host)", per);
    if per > 5.0 {
        println!("[afrifs scale] over 5 ms: a folder index goes on the V4 list (the architect's rule)");
    }

    // vfscheck walks every block of the area
    let t = Instant::now();
    let r = fs.check();
    println!("[afrifs scale] vfscheck of 64 GiB: {:.1} ms, {} blocks reached, clean {}", ms(t), r.blocks_reached, r.clean());
    assert!(r.clean(), "{:?}", r.problems);
}

// --- the architect's V3 change: vfscheck's memory bounded by the volume, measured on a 75%-full 64 GiB image ---

use std::alloc::{GlobalAlloc, Layout, System};
use std::sync::atomic::{AtomicUsize, Ordering};

struct Counting;
static NOW: AtomicUsize = AtomicUsize::new(0);
static PEAK: AtomicUsize = AtomicUsize::new(0);

unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, l: Layout) -> *mut u8 {
        let p = unsafe { System.alloc(l) };
        if !p.is_null() {
            let n = NOW.fetch_add(l.size(), Ordering::SeqCst) + l.size();
            PEAK.fetch_max(n, Ordering::SeqCst);
        }
        p
    }
    unsafe fn dealloc(&self, p: *mut u8, l: Layout) {
        unsafe { System.dealloc(p, l) };
        NOW.fetch_sub(l.size(), Ordering::SeqCst);
    }
}

#[global_allocator]
static A: Counting = Counting;

#[test]
fn vfscheck_on_a_75_percent_full_64_gib_volume() {
    if env_num("AFRIFS_BIG", 0) != 1 {
        return;
    }
    let sectors = 64u64 << 21;
    let mut fs = Fs::format(RamDisk::new(sectors), [8; 16], T0).expect("format 64 GiB");
    let area = fs.fs_info().area_blocks;
    let home = fs.lookup(ROOT_INO, b"home").unwrap();
    // zeros: the sparse disk keeps no zero sector, so 48 GiB of data costs only its pointer blocks in RAM
    let zero = vec![0u8; 4 << 20];
    let t = Instant::now();
    let target = area * 3 / 4;
    let mut n = 0u32;
    'fill: loop {
        let f = fs.create(home, format!("fill-{:02}", n).as_bytes(), KIND_FILE, true).unwrap();
        n += 1;
        let mut off = 0u64;
        while off < MAX_FILE {
            if fs.write_at(f, off, &zero).is_err() {
                break 'fill;
            }
            off += zero.len() as u64;
            if (area - fs.fs_info().free_blocks) >= target {
                break 'fill;
            }
        }
        fs.sync().unwrap();
    }
    fs.sync().unwrap();
    let info = fs.fs_info();
    let used = area - info.free_blocks;
    println!(
        "[afrifs scale] filled 64 GiB to {} of {} blocks ({}%) in {} files: {:.1} s",
        used,
        area,
        used * 100 / area,
        n,
        t.elapsed().as_secs_f64()
    );
    let need = fs.check_heap_needed();
    let base = NOW.load(Ordering::SeqCst);
    PEAK.store(base, Ordering::SeqCst);
    let t = Instant::now();
    let r = fs.check();
    let peak = PEAK.load(Ordering::SeqCst) - base;
    println!(
        "[afrifs scale] vfscheck of the 75%-full 64 GiB volume: {:.1} s, peak heap {} KiB, the estimate {} KiB, {} blocks reached, clean {}",
        t.elapsed().as_secs_f64(),
        peak / 1024,
        need / 1024,
        r.blocks_reached,
        r.clean()
    );
    assert!(r.clean(), "{:?}", r.problems);
    assert!(peak as u64 <= need, "vfscheck used {} bytes, over its own estimate of {}", peak, need);
}
