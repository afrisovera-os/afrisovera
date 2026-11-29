//! `vfscheck` (spec 7.3): walks every block the last commit reaches, checks every pointer, every inode and every
//! folder record, and compares the blocks reached with the free map. It never writes.
//!
//! Its memory is bounded by the volume, not by how full it is (the architect's V3 condition): one bit per area block
//! for the blocks reached, and two bits per inode number (in use, named by a folder). Inodes are read again on demand
//! instead of kept, and the free map's leaves are compared one at a time. [`check_heap_needed`] gives the bound,
//! which the caller checks before the walk.

use crate::*;
use alloc::format;
use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;

#[derive(Clone, Debug, Default)]
pub struct Report {
    pub files: u64,
    pub folders: u64,
    pub blocks_reached: u64,
    /// Blocks the free map marks used that nothing reaches (space lost, not damage).
    pub leaked: u64,
    /// Every problem found, in words. Empty: the volume is clean.
    pub problems: Vec<String>,
}

impl Report {
    pub fn clean(&self) -> bool {
        self.problems.is_empty() && self.leaked == 0
    }
}

/// A fixed set of bits, one per number below its size.
struct Bits(Vec<u64>);

impl Bits {
    fn new(n: u64) -> Bits {
        Bits(vec![0u64; n.div_ceil(64) as usize])
    }
    /// Sets bit `i`; returns whether it was already set.
    fn set(&mut self, i: u64) -> bool {
        let (w, b) = ((i / 64) as usize, i % 64);
        let was = self.0[w] & (1 << b) != 0;
        self.0[w] |= 1 << b;
        was
    }
    fn get(&self, i: u64) -> bool {
        self.0[(i / 64) as usize] & (1 << (i % 64)) != 0
    }
    fn count(&self) -> u64 {
        self.0.iter().map(|w| w.count_ones() as u64).sum()
    }
}

/// The most heap `check` needs on this volume, before its own 25% margin: the read cache (1 MiB), one bit per area
/// block, two bits per inode number, and a fixed allowance for one folder's names and the walk's stack.
pub fn check_heap_needed<D: Disk>(fs: &Fs<D>) -> u64 {
    (1 << 20) + fs.label.area_blocks.div_ceil(8) + 2 * fs.root.next_ino.div_ceil(8) + (512 << 10)
}

struct Walk<'a, D: Disk> {
    fs: &'a mut Fs<D>,
    reached: Bits,
    r: Report,
}

impl<'a, D: Disk> Walk<'a, D> {
    fn problem(&mut self, s: String) {
        if self.r.problems.len() < 1000 {
            self.r.problems.push(s);
        }
    }

    /// Marks a block reached and reads it; a second reach or a bad checksum is a problem.
    fn reach(&mut self, p: Ptr, what: &str) -> Option<Blk> {
        if p.blk < 2 || p.blk >= self.fs.label.area_blocks {
            self.problem(format!("{}: pointer to block {} outside the area", what, p.blk));
            return None;
        }
        if self.reached.set(p.blk) {
            self.problem(format!("{}: block {} is reached twice", what, p.blk));
            return None;
        }
        match self.fs.read_ptr(p) {
            Ok(b) => Some(b),
            Err(e) => {
                self.problem(format!("{}: block {} {:?}", what, p.blk, e));
                None
            }
        }
    }

    /// Walks a radix tree, checking every block. `leaf(index, block)` is called for each leaf that reads, one at a
    /// time, so nothing but the path is held.
    fn tree(&mut self, p: Ptr, h: u32, base: u64, what: &str, leaf: &mut dyn FnMut(&mut Self, u64, Blk)) {
        if p.is_null() {
            return;
        }
        let b = match self.reach(p, what) {
            Some(b) => b,
            None => return,
        };
        if h == 0 {
            leaf(self, base, b);
            return;
        }
        for slot in 0..PTRS {
            let c = Ptr::decode(&b, 16 * slot);
            self.tree(c, h - 1, base + slot as u64 * span(h - 1), what, leaf);
        }
    }

    /// Checks a file's or folder's data blocks. A folder's blocks are handed to `folder_block` one at a time; a
    /// file's are only checked and dropped.
    fn data(&mut self, n: &Inode, what: &str, folder_block: &mut dyn FnMut(&mut Self, Blk)) {
        let nb = blocks_for(n.size);
        let is_folder = n.kind == KIND_FOLDER;
        let mut past = false;
        for s in 0..8usize {
            let p = n.ptrs[s];
            if !p.is_null() {
                if s as u64 >= nb {
                    past = true;
                }
                if let Some(b) = self.reach(p, what) {
                    if is_folder {
                        folder_block(self, b);
                    }
                }
            }
        }
        for (slot, h, lo) in [(8usize, 1u32, DIRECT), (9, 2, SINGLE_END), (10, 3, DOUBLE_END)] {
            let mut leaf = |w: &mut Self, i: u64, b: Blk| {
                if lo + i >= nb {
                    past = true;
                }
                if is_folder {
                    folder_block(w, b);
                }
            };
            self.tree(n.ptrs[slot], h, 0, what, &mut leaf);
        }
        if past {
            self.problem(format!("{}: a block past its size", what));
        }
    }

    /// Inode `ino` of the last commit, read again (not marked: the inode tree's blocks were marked once).
    fn inode_at(&mut self, ino: u64) -> Option<Inode> {
        let root = self.fs.root;
        if ino == 0 || ino >= root.next_ino {
            return None;
        }
        let p = self.fs.tree_get(root.inode_root, root.inode_height as u32, ino / INODES_PER_BLOCK).ok()??;
        let b = self.fs.read_ptr(p).ok()?;
        let o = (ino % INODES_PER_BLOCK) as usize * 256;
        let n = Inode::decode(&b[o..o + 256]);
        if n.kind == KIND_FREE || n.ino != ino {
            None
        } else {
            Some(n)
        }
    }
}

/// Checks the last commit (the open transaction is not looked at).
pub fn check<D: Disk>(fs: &mut Fs<D>) -> Report {
    let root = fs.root;
    let area = fs.label.area_blocks;
    let mut w = Walk { fs, reached: Bits::new(area), r: Report::default() };
    w.reached.set(0);
    w.reached.set(1);
    // the free map's blocks (its bits are compared at the end, a leaf at a time)
    let mut leaves_read = 0u64;
    w.tree(root.map_root, root.map_height as u32, 0, "free map", &mut |_, _, _| leaves_read += 1);
    if leaves_read != map_leaves(area) {
        w.problem(format!("free map: {} of {} leaves read", leaves_read, map_leaves(area)));
    }
    // the inode tree: which numbers are in use (two bits per number, nothing kept)
    let mut in_use = Bits::new(root.next_ino);
    let mut bad = Vec::new();
    w.tree(root.inode_root, root.inode_height as u32, 0, "inode tree", &mut |_, leaf, b| {
        for k in 0..INODES_PER_BLOCK {
            let ino = leaf * INODES_PER_BLOCK + k;
            let o = k as usize * 256;
            let n = Inode::decode(&b[o..o + 256]);
            if n.kind == KIND_FREE {
                if b[o..o + 256].iter().any(|&x| x != 0) {
                    bad.push(format!("inode {}: free but not zero", ino));
                }
                continue;
            }
            if ino == 0 || n.ino != ino || (n.kind != KIND_FILE && n.kind != KIND_FOLDER) || ino >= root.next_ino {
                bad.push(format!("inode {}: bad inode", ino));
                continue;
            }
            if n.size > MAX_FILE {
                bad.push(format!("inode {}: size past 4 GiB", ino));
            }
            in_use.set(ino);
        }
    });
    for p in bad {
        w.problem(p);
    }
    let used_inodes = in_use.count();
    if used_inodes != root.inodes {
        w.problem(format!("{} inodes in use, the root record says {}", used_inodes, root.inodes));
    }
    // the folders from the top: every inode in use named exactly once
    let mut named = Bits::new(root.next_ino);
    match w.inode_at(ROOT_INO) {
        Some(n) if n.kind == KIND_FOLDER => {}
        _ => w.problem(String::from("the top folder is missing")),
    }
    named.set(ROOT_INO);
    let mut stack: Vec<(u64, usize)> = vec![(ROOT_INO, 0)];
    while let Some((ino, depth)) = stack.pop() {
        let Some(n) = w.inode_at(ino) else { continue };
        let what = format!("inode {}", ino);
        if n.kind == KIND_FILE {
            w.r.files += 1;
            w.data(&n, &what, &mut |_, _| {});
            continue;
        }
        w.r.folders += 1;
        if n.size % BLOCK as u64 != 0 {
            w.problem(format!("folder {}: size not whole blocks", ino));
        }
        // this folder's names, to find a name twice; one folder's at a time
        // sorted after the walk, then each name that equals its neighbour is a second copy (a Vec, not another BTree
        // type in the kernel; n = one folder's names, inside check_heap_needed's allowance)
        let mut names: Vec<Vec<u8>> = Vec::new();
        let mut children: Vec<(u64, u8)> = Vec::new();
        let mut problems: Vec<String> = Vec::new();
        w.data(&n, &what, &mut |_, b| {
            let mut found: Vec<(u64, u8, Vec<u8>)> = Vec::new();
            if scan_records(&b, |_, i, k, nm, _| {
                if i != 0 {
                    found.push((i, k, nm.to_vec()));
                }
                true
            })
            .is_err()
            {
                problems.push(format!("folder {}: a bad record", ino));
                return;
            }
            for (child, kind, name) in found {
                names.push(name);
                children.push((child, kind));
            }
        });
        names.sort_unstable();
        for pair in names.windows(2) {
            if pair[0] == pair[1] {
                problems.push(format!("folder {}: a name appears twice", ino));
            }
        }
        drop(names);
        for p in problems {
            w.problem(p);
        }
        for (child, kind) in children {
            if child >= root.next_ino || !in_use.get(child) {
                w.problem(format!("folder {}: names inode {}, which is not in use", ino, child));
                continue;
            }
            match w.inode_at(child) {
                Some(c) if c.kind == kind => {}
                _ => w.problem(format!("folder {}: record kind differs from inode {}", ino, child)),
            }
            if named.set(child) {
                w.problem(format!("inode {} is named twice", child));
                continue;
            }
            if depth + 1 > MAX_DEPTH + 1 {
                w.problem(format!("folder {}: deeper than 64", ino));
                continue;
            }
            stack.push((child, depth + 1));
        }
    }
    let mut unnamed = 0u64;
    for ino in 1..root.next_ino {
        if in_use.get(ino) && !named.get(ino) {
            unnamed += 1;
            if unnamed <= 20 {
                w.problem(format!("inode {} is in use but no folder names it", ino));
            }
        }
    }
    // the blocks reached against the free map, a leaf at a time (read again; their blocks were marked above)
    let mut marked = 0u64;
    let mut reached_free = 0u64;
    let mut past_end_ok = true;
    for l in 0..map_leaves(area) {
        let leaf = match w.fs.tree_get(root.map_root, root.map_height as u32, l) {
            Ok(Some(p)) => w.fs.read_ptr(p).ok(),
            _ => None,
        };
        let Some(leaf) = leaf else { continue };
        for i in 0..BITS_PER_LEAF {
            let blk = l * BITS_PER_LEAF + i;
            let used = leaf[(i >> 3) as usize] & (1 << (i & 7)) != 0;
            if blk >= area {
                if !used {
                    past_end_ok = false;
                }
                continue;
            }
            let reached = w.reached.get(blk);
            if used {
                marked += 1;
                if !reached {
                    w.r.leaked += 1;
                }
            } else if reached {
                reached_free += 1;
            }
        }
    }
    if reached_free > 0 {
        w.problem(format!("{} blocks in use are marked free", reached_free));
    }
    if marked != root.used {
        w.problem(format!("the free map marks {} blocks used, the root record says {}", marked, root.used));
    }
    if !past_end_ok {
        w.problem(String::from("free map: a bit past the area's end is 0"));
    }
    w.r.blocks_reached = w.reached.count();
    w.r
}

impl<D: Disk> Fs<D> {
    /// `vfscheck`: see [`check`].
    pub fn check(&mut self) -> Report {
        check(self)
    }

    /// The heap `check` needs on this volume: see [`check_heap_needed`].
    pub fn check_heap_needed(&self) -> u64 {
        check_heap_needed(self)
    }
}
