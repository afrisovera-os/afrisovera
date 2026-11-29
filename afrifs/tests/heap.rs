//! The architect's V3 condition 1: the peak heap use of one mounted volume, measured. A counting allocator wraps
//! the system one; each scenario starts from a mounted volume and reports the most bytes held at once while it runs
//! (the read cache, the transaction's maps at the dirty cap, and a commit's working sets). The numbers go into
//! AFR-0011's V3 section, and V3's mount checks for that much free heap first.
use afrifs::fuzzing::T0;
use afrifs::*;
use std::alloc::{GlobalAlloc, Layout, System};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Mutex;

struct Counting;
static NOW: AtomicUsize = AtomicUsize::new(0);
static PEAK: AtomicUsize = AtomicUsize::new(0);
/// The scenarios share the counters, so they run one at a time.
static ONE: Mutex<()> = Mutex::new(());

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

/// Runs `f` and returns the most heap held above the starting level while it ran.
fn peak_of(f: impl FnOnce()) -> usize {
    let base = NOW.load(Ordering::SeqCst);
    PEAK.store(base, Ordering::SeqCst);
    f();
    PEAK.load(Ordering::SeqCst) - base
}

/// A disk whose memory is taken in full before anything is measured, so only the file system's own heap counts.
struct FlatDisk(Vec<u8>);

impl Disk for FlatDisk {
    fn sectors(&self) -> u64 {
        (self.0.len() / SECTOR) as u64
    }
    fn read(&mut self, sector: u64, buf: &mut [u8]) -> bool {
        let at = sector as usize * SECTOR;
        if at + buf.len() > self.0.len() {
            return false;
        }
        buf.copy_from_slice(&self.0[at..at + buf.len()]);
        true
    }
    fn write(&mut self, sector: u64, buf: &[u8]) -> bool {
        let at = sector as usize * SECTOR;
        if at + buf.len() > self.0.len() {
            return false;
        }
        self.0[at..at + buf.len()].copy_from_slice(buf);
        true
    }
    fn flush(&mut self) -> bool {
        true
    }
}

fn volume(mib: u64) -> FlatDisk {
    let sectors = mib * 2048;
    Fs::format(FlatDisk(vec![0u8; sectors as usize * SECTOR]), [1; 16], T0).unwrap().into_disk()
}

fn report(what: &str, bytes: usize) {
    println!("[afrifs heap] {}: {} bytes ({} KiB)", what, bytes, bytes / 1024);
}

#[test]
fn peak_heap_of_one_mounted_volume() {
    let _one = ONE.lock().unwrap();
    let mut worst = 0usize;

    // 0. mount itself
    let d = volume(64);
    let mut slot = None;
    let p = peak_of(|| {
        slot = Some(Fs::mount(d).unwrap().0);
    });
    report("mount", p);
    let mut fs = slot.unwrap();
    // 1. a 16 MiB save at the default dirty cap (2 MiB), then its commit
    let home = fs.lookup(ROOT_INO, b"home").unwrap();
    let f = fs.create(home, b"big", KIND_FILE, true).unwrap();
    let chunk = vec![7u8; 1 << 20];
    let p = peak_of(|| {
        for k in 0..16u64 {
            fs.write_at(f, k << 20, &chunk).unwrap();
        }
        fs.sync().unwrap();
    });
    report("16 MiB save and commit (dirty cap 2 MiB)", p);
    worst = worst.max(p);

    // 2. reading the whole file back through the cache
    let mut buf = vec![0u8; 1 << 20];
    let p = peak_of(|| {
        for k in 0..16u64 {
            fs.read_at(f, k << 20, &mut buf).unwrap();
        }
    });
    report("16 MiB read", p);
    worst = worst.max(p);

    // 3. 2,000 creates in one folder and one commit (many inode and folder blocks dirty at once)
    let p = peak_of(|| {
        for i in 0..2000u32 {
            fs.create(home, format!("n{}", i).as_bytes(), KIND_FILE, true).unwrap();
        }
        fs.sync().unwrap();
    });
    report("2,000 creates and one commit", p);
    worst = worst.max(p);

    // 4. vfscheck walks everything
    let p = peak_of(|| {
        assert!(fs.check().clean());
    });
    report("vfscheck of the 64 MiB volume", p);

    report("the worst of 1 to 3 (what V3's mount must find free)", worst);
    // the plan's budget: 1 MiB cache + 2 MiB dirty + the commit's working sets. Over 8 MiB is a finding.
    assert!(worst < 8 << 20, "peak heap {} bytes is over the 8 MiB budget", worst);
}
