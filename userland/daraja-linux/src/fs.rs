//! The writable in-memory folder (`/tmp` and `/work`) and unified path helpers for Daraja L1.2.
//!
//! Backed by a lazily allocated `Arena` (in the kernel bridge: a single VMO mapped via `vmo_create` + `vmo_map`
//! on first write, leaving non-writing programs with zero extra frames and using at most 1 VMO handle). Total stored
//! file bytes across `/tmp` and `/work` are capped at `DATA_CAP` (8 MiB), checked atomically before mutating any file
//! contents or length so overflow returns `-ENOSPC` and leaves prior file bytes and size untouched.
//!
//! Written from the Linux manual pages openat(2), mkdirat(2), unlinkat(2), renameat2(2), pread(2), pwrite(2),
//! ftruncate(2), fcntl(2), getdents64(2), stat(2), and errno(3). No Linux kernel or C library source was read.

pub const ENOENT: i64 = 2;
pub const EBADF: i64 = 9;
pub const EACCES: i64 = 13;
pub const EBUSY: i64 = 16;
pub const EEXIST: i64 = 17;
pub const ENOTDIR: i64 = 20;
pub const EISDIR: i64 = 21;
pub const EINVAL: i64 = 22;
pub const ENOSPC: i64 = 28;
pub const EROFS: i64 = 30;
pub const ERANGE: i64 = 34;
pub const ENAMETOOLONG: i64 = 36;
pub const ENOTEMPTY: i64 = 39;

pub const S_IFMT: u32 = 0o170000;
pub const S_IFDIR: u32 = 0o040000;
pub const S_IFREG: u32 = 0o100000;

/// Stored file data capacity across `/tmp` and `/work`: 8 MiB.
pub const DATA_CAP: usize = 8 << 20;
/// Metadata + name table capacity inside the same VMO: 64 KiB.
pub const META_CAP: usize = 64 << 10;
pub const ARENA_BYTES: usize = META_CAP + DATA_CAP;

const MAX_NODES: usize = 512;
const NODE_BYTES: usize = 48;
const META_HDR: usize = 64;
const NAME_BASE: usize = META_HDR + MAX_NODES * NODE_BYTES; // 24,640
const NAME_CAP: usize = META_CAP - NAME_BASE; // 40,896

pub const TMP_ID: u16 = 0;
pub const WORK_ID: u16 = 1;
const ROOT_PARENT: u16 = u16::MAX;

const USED_FREE: u8 = 0;
const USED_FILE: u8 = 1;
const USED_DIR: u8 = 2;

const MAGIC: &[u8; 4] = b"DMFS";

/// Lazily allocated backing buffer for `/tmp` and `/work`.
pub trait Arena {
    /// Return the already-allocated slice, or `None` if nothing has mutated `/tmp` or `/work` yet.
    fn get(&mut self) -> Option<&mut [u8]>;
    /// Allocate (if needed) and return a slice of at least `min_bytes`.
    fn ensure(&mut self, min_bytes: usize) -> Option<&mut [u8]>;
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MemStat {
    pub id: u16,
    pub ino: u64,
    pub mode: u32,
    pub uid: u32,
    pub gid: u32,
    pub size: usize,
    pub mtime: u64,
    pub is_dir: bool,
    pub unlinked: bool,
}

#[derive(Clone, Copy, Default)]
struct Node {
    used: u8,
    unlinked: u8,
    lock: u8,
    parent: u16,
    open_cnt: u16,
    mode: u32,
    name_off: u16,
    name_len: u16,
    data_off: u32,
    data_len: u32,
    data_cap: u32,
    mtime: u64,
    uid: u32,
    gid: u32,
}

fn u16_at(b: &[u8], at: usize) -> u16 {
    u16::from_le_bytes([b[at], b[at + 1]])
}
fn u32_at(b: &[u8], at: usize) -> u32 {
    u32::from_le_bytes([b[at], b[at + 1], b[at + 2], b[at + 3]])
}
fn u64_at(b: &[u8], at: usize) -> u64 {
    let mut x = [0u8; 8];
    x.copy_from_slice(&b[at..at + 8]);
    u64::from_le_bytes(x)
}

fn read_node(meta: &[u8], id: u16) -> Node {
    let at = META_HDR + id as usize * NODE_BYTES;
    let b = &meta[at..at + NODE_BYTES];
    Node {
        used: b[0],
        unlinked: b[1],
        lock: b[2],
        parent: u16_at(b, 4),
        open_cnt: u16_at(b, 6),
        mode: u32_at(b, 8),
        name_off: u16_at(b, 12),
        name_len: u16_at(b, 14),
        data_off: u32_at(b, 16),
        data_len: u32_at(b, 20),
        data_cap: u32_at(b, 24),
        mtime: u64_at(b, 32),
        uid: u32_at(b, 40),
        gid: u32_at(b, 44),
    }
}

fn write_node(meta: &mut [u8], id: u16, n: &Node) {
    let at = META_HDR + id as usize * NODE_BYTES;
    let b = &mut meta[at..at + NODE_BYTES];
    b[0] = n.used;
    b[1] = n.unlinked;
    b[2] = n.lock;
    b[3] = 0;
    b[4..6].copy_from_slice(&n.parent.to_le_bytes());
    b[6..8].copy_from_slice(&n.open_cnt.to_le_bytes());
    b[8..12].copy_from_slice(&n.mode.to_le_bytes());
    b[12..14].copy_from_slice(&n.name_off.to_le_bytes());
    b[14..16].copy_from_slice(&n.name_len.to_le_bytes());
    b[16..20].copy_from_slice(&n.data_off.to_le_bytes());
    b[20..24].copy_from_slice(&n.data_len.to_le_bytes());
    b[24..28].copy_from_slice(&n.data_cap.to_le_bytes());
    b[28..32].copy_from_slice(&0u32.to_le_bytes());
    b[32..40].copy_from_slice(&n.mtime.to_le_bytes());
    b[40..44].copy_from_slice(&n.uid.to_le_bytes());
    b[44..48].copy_from_slice(&n.gid.to_le_bytes());
}

fn hdr_get(meta: &[u8]) -> (usize, usize, usize) {
    (u32_at(meta, 4) as usize, u32_at(meta, 8) as usize, u32_at(meta, 12) as usize)
}

fn hdr_set(meta: &mut [u8], bump_data: usize, total_bytes: usize, bump_names: usize) {
    meta[4..8].copy_from_slice(&(bump_data as u32).to_le_bytes());
    meta[8..12].copy_from_slice(&(total_bytes as u32).to_le_bytes());
    meta[12..16].copy_from_slice(&(bump_names as u32).to_le_bytes());
}

fn node_name<'a>(meta: &'a [u8], n: &Node) -> &'a [u8] {
    let s = NAME_BASE + n.name_off as usize;
    let e = s + n.name_len as usize;
    meta.get(s..e).unwrap_or(b"")
}

fn alloc_name(meta: &mut [u8], name: &[u8]) -> Result<(u16, u16), i64> {
    if name.is_empty() || name.len() > 255 {
        return Err(-ENAMETOOLONG);
    }
    let (bump_data, total_bytes, mut bump_names) = hdr_get(meta);
    if bump_names + name.len() > NAME_CAP {
        // compact names of all active nodes
        let mut scratch = [0u8; 256];
        let mut new_bump = 0usize;
        // simple in-place compaction isn't safe if offsets shrink/grow arbitrarily; move backwards via copy?
        // Instead copy live names into a new order only works if we know old offsets don't overlap new ones;
        // since nodes allocate monotonically, earlier nodes have smaller offsets unless renamed.
        // To avoid any overlap cleanly, move names in ascending name_off order!
        let mut order = [0u16; MAX_NODES];
        let mut count = 0usize;
        for id in 0..MAX_NODES as u16 {
            let n = read_node(meta, id);
            if n.used != USED_FREE && n.name_len > 0 {
                order[count] = id;
                count += 1;
            }
        }
        for i in 1..count {
            let mut j = i;
            while j > 0 && read_node(meta, order[j - 1]).name_off > read_node(meta, order[j]).name_off {
                order.swap(j - 1, j);
                j -= 1;
            }
        }
        for &id in &order[..count] {
            let mut n = read_node(meta, id);
            let len = n.name_len as usize;
            let old_s = NAME_BASE + n.name_off as usize;
            scratch[..len].copy_from_slice(&meta[old_s..old_s + len]);
            meta[NAME_BASE + new_bump..NAME_BASE + new_bump + len].copy_from_slice(&scratch[..len]);
            n.name_off = new_bump as u16;
            write_node(meta, id, &n);
            new_bump += len;
        }
        bump_names = new_bump;
        hdr_set(meta, bump_data, total_bytes, bump_names);
    }
    if bump_names + name.len() > NAME_CAP {
        return Err(-ENOSPC);
    }
    let off = bump_names;
    meta[NAME_BASE + off..NAME_BASE + off + name.len()].copy_from_slice(name);
    hdr_set(meta, bump_data, total_bytes, bump_names + name.len());
    Ok((off as u16, name.len() as u16))
}

fn ensure_init<'a>(arena: &'a mut dyn Arena, uid: u32, gid: u32, mtime: u64) -> Option<&'a mut [u8]> {
    let buf = arena.ensure(ARENA_BYTES)?;
    if buf.len() < ARENA_BYTES {
        return None;
    }
    if &buf[0..4] != MAGIC {
        buf[0..META_CAP].fill(0);
        buf[0..4].copy_from_slice(MAGIC);
        hdr_set(buf, 0, 0, 0);
        for (id, name) in [(TMP_ID, &b"tmp"[..]), (WORK_ID, &b"work"[..])] {
            let (off, len) = alloc_name(buf, name).ok()?;
            write_node(
                buf,
                id,
                &Node {
                    used: USED_DIR,
                    unlinked: 0,
                    lock: 0,
                    parent: ROOT_PARENT,
                    open_cnt: 0,
                    mode: S_IFDIR | 0o755,
                    name_off: off,
                    name_len: len,
                    data_off: 0,
                    data_len: 0,
                    data_cap: 0,
                    mtime,
                    uid,
                    gid,
                },
            );
        }
    }
    Some(buf)
}

/// Whether `norm` belongs to `/tmp` or `/work`.
pub fn is_mem_path(norm: &[u8]) -> bool {
    norm == b"tmp" || norm.starts_with(b"tmp/") || norm == b"work" || norm.starts_with(b"work/")
}

fn find_child(meta: &[u8], parent: u16, name: &[u8]) -> Option<u16> {
    for id in 2..MAX_NODES as u16 {
        let n = read_node(meta, id);
        if n.used != USED_FREE && n.unlinked == 0 && n.parent == parent && node_name(meta, &n) == name {
            return Some(id);
        }
    }
    None
}

fn resolve_in_meta(meta: &[u8], norm: &[u8]) -> Result<u16, i64> {
    let mut parts = norm.split(|&c| c == b'/');
    let first = parts.next().ok_or(-ENOENT)?;
    let mut cur = match first {
        b"tmp" => TMP_ID,
        b"work" => WORK_ID,
        _ => return Err(-ENOENT),
    };
    for part in parts {
        let n = read_node(meta, cur);
        if n.used != USED_DIR {
            return Err(-ENOTDIR);
        }
        cur = find_child(meta, cur, part).ok_or(-ENOENT)?;
    }
    Ok(cur)
}

fn split_parent(norm: &[u8]) -> Option<(&[u8], &[u8])> {
    let i = norm.iter().rposition(|&c| c == b'/')?;
    Some((&norm[..i], &norm[i + 1..]))
}

fn stat_of(id: u16, n: &Node) -> MemStat {
    MemStat {
        id,
        ino: 0x10000 + id as u64,
        mode: n.mode,
        uid: n.uid,
        gid: n.gid,
        size: if n.used == USED_DIR { 0 } else { n.data_len as usize },
        mtime: n.mtime,
        is_dir: n.used == USED_DIR,
        unlinked: n.unlinked != 0,
    }
}

pub fn total_bytes(arena: &mut dyn Arena) -> usize {
    match arena.get() {
        Some(buf) if buf.len() >= META_CAP && &buf[0..4] == MAGIC => hdr_get(buf).1,
        _ => 0,
    }
}

pub fn stat_path(arena: &mut dyn Arena, norm: &[u8], uid: u32, gid: u32, mtime: u64) -> Result<MemStat, i64> {
    if !is_mem_path(norm) {
        return Err(-ENOENT);
    }
    match arena.get() {
        Some(buf) if buf.len() >= META_CAP && &buf[0..4] == MAGIC => {
            let id = resolve_in_meta(buf, norm)?;
            Ok(stat_of(id, &read_node(buf, id)))
        }
        _ => match norm {
            b"tmp" => Ok(MemStat { id: TMP_ID, ino: 0x10000, mode: S_IFDIR | 0o755, uid, gid, size: 0, mtime, is_dir: true, unlinked: false }),
            b"work" => Ok(MemStat { id: WORK_ID, ino: 0x10001, mode: S_IFDIR | 0o755, uid, gid, size: 0, mtime, is_dir: true, unlinked: false }),
            _ => Err(-ENOENT),
        },
    }
}

pub fn stat_id(arena: &mut dyn Arena, id: u16, uid: u32, gid: u32, mtime: u64) -> Option<MemStat> {
    match arena.get() {
        Some(buf) if buf.len() >= META_CAP && &buf[0..4] == MAGIC => {
            if (id as usize) >= MAX_NODES {
                return None;
            }
            let n = read_node(buf, id);
            if n.used == USED_FREE { None } else { Some(stat_of(id, &n)) }
        }
        _ => match id {
            TMP_ID => Some(MemStat { id: TMP_ID, ino: 0x10000, mode: S_IFDIR | 0o755, uid, gid, size: 0, mtime, is_dir: true, unlinked: false }),
            WORK_ID => Some(MemStat { id: WORK_ID, ino: 0x10001, mode: S_IFDIR | 0o755, uid, gid, size: 0, mtime, is_dir: true, unlinked: false }),
            _ => None,
        },
    }
}

pub fn open_inc(arena: &mut dyn Arena, id: u16, uid: u32, gid: u32, mtime: u64) {
    // Only need to track refcount in the arena if the arena exists; virtual tmp/work dirs cannot be unlinked.
    let Some(buf) = arena.get() else {
        let _ = (uid, gid, mtime);
        return;
    };
    if buf.len() < META_CAP || &buf[0..4] != MAGIC || (id as usize) >= MAX_NODES {
        return;
    }
    let mut n = read_node(buf, id);
    if n.used != USED_FREE {
        n.open_cnt = n.open_cnt.saturating_add(1);
        write_node(buf, id, &n);
    }
}

pub fn open_dec(arena: &mut dyn Arena, id: u16) {
    let Some(buf) = arena.get() else { return };
    if buf.len() < META_CAP || &buf[0..4] != MAGIC || (id as usize) >= MAX_NODES {
        return;
    }
    let mut n = read_node(buf, id);
    if n.used == USED_FREE {
        return;
    }
    n.open_cnt = n.open_cnt.saturating_sub(1);
    if n.open_cnt == 0 && n.unlinked != 0 {
        let (bump_data, total, bump_names) = hdr_get(buf);
        let new_total = total.saturating_sub(n.data_len as usize);
        hdr_set(buf, bump_data, new_total, bump_names);
        n = Node::default();
    }
    write_node(buf, id, &n);
}

/// Create a file (`is_dir == false`) or directory (`is_dir == true`) inside `/tmp` or `/work`, lazily allocating the
/// VMO on first mutation.
pub fn create(
    arena: &mut dyn Arena,
    norm: &[u8],
    is_dir: bool,
    mode: u32,
    uid: u32,
    gid: u32,
    mtime: u64,
) -> Result<MemStat, i64> {
    if !is_mem_path(norm) {
        return Err(-EROFS);
    }
    if norm == b"tmp" || norm == b"work" {
        return Err(-EEXIST);
    }
    let (parent_path, name) = split_parent(norm).ok_or(-ENOENT)?;
    if name.len() > 255 {
        return Err(-ENAMETOOLONG);
    }
    // Check parent before allocating the 8 MiB VMO if the arena does not exist yet.
    if arena.get().is_none() && parent_path != b"tmp" && parent_path != b"work" {
        return Err(-ENOENT);
    }
    let buf = ensure_init(arena, uid, gid, mtime).ok_or(-ENOSPC)?;
    let parent = resolve_in_meta(buf, parent_path)?;
    if read_node(buf, parent).used != USED_DIR {
        return Err(-ENOTDIR);
    }
    if find_child(buf, parent, name).is_some() {
        return Err(-EEXIST);
    }
    let free_id = (2..MAX_NODES as u16)
        .find(|&id| read_node(buf, id).used == USED_FREE)
        .ok_or(-ENOSPC)?;
    let (name_off, name_len) = alloc_name(buf, name)?;
    let ftype = if is_dir { S_IFDIR } else { S_IFREG };
    let node = Node {
        used: if is_dir { USED_DIR } else { USED_FILE },
        unlinked: 0,
        lock: 0,
        parent,
        open_cnt: 0,
        mode: ftype | (mode & 0o777),
        name_off,
        name_len,
        data_off: 0,
        data_len: 0,
        data_cap: 0,
        mtime,
        uid,
        gid,
    };
    write_node(buf, free_id, &node);
    Ok(stat_of(free_id, &node))
}

/// Compact all live files in `data[0..DATA_CAP]` toward 0 and place `target_id` last so it can grow up to `new_len`.
fn compact_for_tail(buf: &mut [u8], target_id: u16) {
    let (_, total_bytes, bump_names) = hdr_get(buf);
    let mut order = [0u16; MAX_NODES];
    let mut count = 0usize;
    for id in 2..MAX_NODES as u16 {
        let n = read_node(buf, id);
        if n.used == USED_FILE && n.data_len > 0 {
            order[count] = id;
            count += 1;
        } else if n.used == USED_FILE {
            let mut m = n;
            m.data_off = 0;
            m.data_cap = 0;
            write_node(buf, id, &m);
        }
    }
    for i in 1..count {
        let mut j = i;
        while j > 0 && read_node(buf, order[j - 1]).data_off > read_node(buf, order[j]).data_off {
            order.swap(j - 1, j);
            j -= 1;
        }
    }
    let mut dst = 0usize;
    for &id in &order[..count] {
        let mut n = read_node(buf, id);
        let old = n.data_off as usize;
        let len = n.data_len as usize;
        if old != dst {
            buf.copy_within(META_CAP + old..META_CAP + old + len, META_CAP + dst);
        }
        n.data_off = dst as u32;
        n.data_cap = len as u32;
        write_node(buf, id, &n);
        dst += len;
    }
    // Rotate `target_id` to the end `[dst - target_len .. dst]` if it is not already last.
    let mut t = read_node(buf, target_id);
    if t.used == USED_FILE && t.data_len > 0 {
        let a = t.data_off as usize;
        let b = a + t.data_len as usize;
        if b < dst {
            let data = &mut buf[META_CAP..META_CAP + dst];
            data[a..b].reverse();
            data[b..dst].reverse();
            data[a..dst].reverse();
            let shift = b - a;
            for &id in &order[..count] {
                if id == target_id {
                    continue;
                }
                let mut n = read_node(buf, id);
                if (n.data_off as usize) >= b {
                    n.data_off -= shift as u32;
                    write_node(buf, id, &n);
                }
            }
            t.data_off = (dst - shift) as u32;
            write_node(buf, target_id, &t);
        }
    } else if t.used == USED_FILE {
        t.data_off = dst as u32;
        t.data_cap = 0;
        write_node(buf, target_id, &t);
    }
    hdr_set(buf, dst, total_bytes, bump_names);
}

fn ensure_capacity(buf: &mut [u8], id: u16, new_len: usize) -> Result<(), i64> {
    let mut n = read_node(buf, id);
    if new_len <= n.data_cap as usize {
        return Ok(());
    }
    let (bump_data, total_bytes, bump_names) = hdr_get(buf);
    let old_len = n.data_len as usize;
    let new_total = total_bytes.checked_sub(old_len).and_then(|x| x.checked_add(new_len)).ok_or(-ENOSPC)?;
    if new_total > DATA_CAP {
        return Err(-ENOSPC);
    }
    // Fast path 1: already at bump_data tail and fits in remaining space.
    if n.data_off as usize + n.data_cap as usize == bump_data && n.data_off as usize + new_len <= DATA_CAP {
        let want_cap = ((new_len + 511) & !511).min(DATA_CAP - n.data_off as usize).max(new_len);
        n.data_cap = want_cap as u32;
        write_node(buf, id, &n);
        hdr_set(buf, n.data_off as usize + want_cap, total_bytes, bump_names);
        return Ok(());
    }
    // Fast path 2: copy to bump_data if enough tail room without compaction.
    let want_cap = ((new_len + 511) & !511).min(DATA_CAP.saturating_sub(bump_data)).max(new_len);
    if bump_data + want_cap <= DATA_CAP {
        if old_len > 0 {
            let old = n.data_off as usize;
            buf.copy_within(META_CAP + old..META_CAP + old + old_len, META_CAP + bump_data);
        }
        n.data_off = bump_data as u32;
        n.data_cap = want_cap as u32;
        write_node(buf, id, &n);
        hdr_set(buf, bump_data + want_cap, total_bytes, bump_names);
        return Ok(());
    }
    // Compaction path: guaranteed to leave DATA_CAP - (total_bytes - old_len) >= new_len at tail.
    compact_for_tail(buf, id);
    let (bump2, total2, names2) = hdr_get(buf);
    let mut n2 = read_node(buf, id);
    let tail_avail = DATA_CAP.saturating_sub(n2.data_off as usize);
    if tail_avail < new_len {
        return Err(-ENOSPC);
    }
    let cap2 = ((new_len + 511) & !511).min(tail_avail).max(new_len);
    n2.data_cap = cap2 as u32;
    write_node(buf, id, &n2);
    let new_bump = bump2.max(n2.data_off as usize + cap2);
    hdr_set(buf, new_bump, total2, names2);
    Ok(())
}

/// Check atomically whether extending `id` to `end` fits inside the 8 MiB stored-bytes limit.
pub fn check_write_room(arena: &mut dyn Arena, id: u16, offset: usize, count: usize) -> Result<(), i64> {
    if count == 0 {
        return Ok(());
    }
    let end = offset.checked_add(count).ok_or(-ENOSPC)?;
    if end > DATA_CAP {
        return Err(-ENOSPC);
    }
    let Some(buf) = arena.get() else {
        return Err(-EBADF);
    };
    if buf.len() < ARENA_BYTES || &buf[0..4] != MAGIC || (id as usize) >= MAX_NODES {
        return Err(-EBADF);
    }
    let n = read_node(buf, id);
    if n.used != USED_FILE {
        return Err(if n.used == USED_DIR { -EISDIR } else { -EBADF });
    }
    let old_len = n.data_len as usize;
    let new_len = old_len.max(end);
    let (_, total_bytes, _) = hdr_get(buf);
    let new_total = total_bytes.checked_sub(old_len).and_then(|x| x.checked_add(new_len)).ok_or(-ENOSPC)?;
    if new_total > DATA_CAP {
        return Err(-ENOSPC);
    }
    Ok(())
}

/// Read up to `out.len()` bytes starting at `offset` from file `id`.
pub fn read_at(arena: &mut dyn Arena, id: u16, offset: usize, out: &mut [u8]) -> Result<usize, i64> {
    let Some(buf) = arena.get() else {
        return if id == TMP_ID || id == WORK_ID { Err(-EISDIR) } else { Err(-EBADF) };
    };
    if buf.len() < ARENA_BYTES || &buf[0..4] != MAGIC || (id as usize) >= MAX_NODES {
        return Err(-EBADF);
    }
    let n = read_node(buf, id);
    match n.used {
        USED_DIR => return Err(-EISDIR),
        USED_FILE => {}
        _ => return Err(-EBADF),
    }
    let len = n.data_len as usize;
    if offset >= len || out.is_empty() {
        return Ok(0);
    }
    let take = out.len().min(len - offset);
    let s = META_CAP + n.data_off as usize + offset;
    out[..take].copy_from_slice(&buf[s..s + take]);
    Ok(take)
}

/// Write `src` at `offset` into file `id`. Atomic against the 8 MiB `ENOSPC` limit.
pub fn write_at(arena: &mut dyn Arena, id: u16, offset: usize, src: &[u8], mtime: u64) -> Result<(), i64> {
    if src.is_empty() {
        return Ok(());
    }
    let end = offset.checked_add(src.len()).ok_or(-ENOSPC)?;
    if end > DATA_CAP {
        return Err(-ENOSPC);
    }
    let buf = arena.get().ok_or(-EBADF)?;
    if buf.len() < ARENA_BYTES || &buf[0..4] != MAGIC || (id as usize) >= MAX_NODES {
        return Err(-EBADF);
    }
    let n = read_node(buf, id);
    if n.used != USED_FILE {
        return Err(if n.used == USED_DIR { -EISDIR } else { -EBADF });
    }
    let old_len = n.data_len as usize;
    let new_len = old_len.max(end);
    let (_, total_bytes, _) = hdr_get(buf);
    let new_total = total_bytes.checked_sub(old_len).and_then(|x| x.checked_add(new_len)).ok_or(-ENOSPC)?;
    if new_total > DATA_CAP {
        return Err(-ENOSPC);
    }
    if new_len > old_len {
        ensure_capacity(buf, id, new_len)?;
    }
    let mut n = read_node(buf, id);
    let base = META_CAP + n.data_off as usize;
    if offset > old_len {
        buf[base + old_len..base + offset].fill(0);
    }
    buf[base + offset..base + end].copy_from_slice(src);
    if new_len > old_len {
        n.data_len = new_len as u32;
    }
    n.mtime = mtime;
    write_node(buf, id, &n);
    let (bump, _, names) = hdr_get(buf);
    hdr_set(buf, bump, new_total, names);
    Ok(())
}

/// Resize file `id` to `new_len` bytes, zero-filling any extension. Atomic against the 8 MiB `ENOSPC` limit.
pub fn truncate(arena: &mut dyn Arena, id: u16, new_len: usize, mtime: u64) -> Result<(), i64> {
    if new_len > DATA_CAP {
        return Err(-ENOSPC);
    }
    let buf = arena.get().ok_or(-EBADF)?;
    if buf.len() < ARENA_BYTES || &buf[0..4] != MAGIC || (id as usize) >= MAX_NODES {
        return Err(-EBADF);
    }
    let mut n = read_node(buf, id);
    if n.used != USED_FILE {
        return Err(if n.used == USED_DIR { -EISDIR } else { -EBADF });
    }
    let old_len = n.data_len as usize;
    let (_, total_bytes, _) = hdr_get(buf);
    let new_total = total_bytes.checked_sub(old_len).and_then(|x| x.checked_add(new_len)).ok_or(-ENOSPC)?;
    if new_total > DATA_CAP {
        return Err(-ENOSPC);
    }
    if new_len > old_len {
        ensure_capacity(buf, id, new_len)?;
        n = read_node(buf, id);
        let base = META_CAP + n.data_off as usize;
        buf[base + old_len..base + new_len].fill(0);
    }
    n.data_len = new_len as u32;
    n.mtime = mtime;
    write_node(buf, id, &n);
    let (bump, _, names) = hdr_get(buf);
    hdr_set(buf, bump, new_total, names);
    Ok(())
}

/// Expose the contiguous slice of file `id` inside `arena` (for `MAP_PRIVATE` file `mmap`).
pub fn file_slice<'a>(buf: &'a [u8], id: u16) -> Option<&'a [u8]> {
    if buf.len() < ARENA_BYTES || &buf[0..4] != MAGIC || (id as usize) >= MAX_NODES {
        return None;
    }
    let n = read_node(buf, id);
    if n.used != USED_FILE {
        return None;
    }
    let s = META_CAP + n.data_off as usize;
    buf.get(s..s + n.data_len as usize)
}

fn dir_has_children(meta: &[u8], dir_id: u16) -> bool {
    (2..MAX_NODES as u16).any(|id| {
        let n = read_node(meta, id);
        n.used != USED_FREE && n.unlinked == 0 && n.parent == dir_id
    })
}

pub fn unlink(arena: &mut dyn Arena, norm: &[u8], remove_dir: bool) -> Result<(), i64> {
    if !is_mem_path(norm) {
        return Err(-EROFS);
    }
    if norm == b"tmp" || norm == b"work" {
        return Err(-EBUSY);
    }
    let buf = arena.get().ok_or(-ENOENT)?;
    if buf.len() < META_CAP || &buf[0..4] != MAGIC {
        return Err(-ENOENT);
    }
    let id = resolve_in_meta(buf, norm)?;
    let mut n = read_node(buf, id);
    if remove_dir {
        if n.used != USED_DIR {
            return Err(-ENOTDIR);
        }
        if dir_has_children(buf, id) {
            return Err(-ENOTEMPTY);
        }
        if n.open_cnt > 0 {
            n.unlinked = 1;
            write_node(buf, id, &n);
        } else {
            write_node(buf, id, &Node::default());
        }
    } else {
        if n.used == USED_DIR {
            return Err(-EISDIR);
        }
        if n.open_cnt > 0 {
            n.unlinked = 1;
            write_node(buf, id, &n);
        } else {
            let (bump, total, names) = hdr_get(buf);
            hdr_set(buf, bump, total.saturating_sub(n.data_len as usize), names);
            write_node(buf, id, &Node::default());
        }
    }
    Ok(())
}

pub fn rename(arena: &mut dyn Arena, old_norm: &[u8], new_norm: &[u8], mtime: u64) -> Result<(), i64> {
    if !is_mem_path(old_norm) || !is_mem_path(new_norm) {
        return Err(-EROFS);
    }
    if old_norm == b"tmp" || old_norm == b"work" || new_norm == b"tmp" || new_norm == b"work" {
        return Err(-EBUSY);
    }
    let buf = arena.get().ok_or(-ENOENT)?;
    if buf.len() < META_CAP || &buf[0..4] != MAGIC {
        return Err(-ENOENT);
    }
    let old_id = resolve_in_meta(buf, old_norm)?;
    let (new_parent_path, new_name) = split_parent(new_norm).ok_or(-ENOENT)?;
    if new_name.len() > 255 {
        return Err(-ENAMETOOLONG);
    }
    let new_parent = resolve_in_meta(buf, new_parent_path)?;
    if read_node(buf, new_parent).used != USED_DIR {
        return Err(-ENOTDIR);
    }
    let old_node = read_node(buf, old_id);
    // Prevent renaming a directory into its own subtree.
    if old_node.used == USED_DIR {
        let mut p = new_parent;
        while p != ROOT_PARENT && (p as usize) < MAX_NODES {
            if p == old_id {
                return Err(-EINVAL);
            }
            p = read_node(buf, p).parent;
        }
    }
    if let Some(target_id) = find_child(buf, new_parent, new_name) {
        if target_id == old_id {
            return Ok(());
        }
        let mut target = read_node(buf, target_id);
        if old_node.used == USED_DIR && target.used != USED_DIR {
            return Err(-ENOTDIR);
        }
        if old_node.used != USED_DIR && target.used == USED_DIR {
            return Err(-EISDIR);
        }
        if target.used == USED_DIR && dir_has_children(buf, target_id) {
            return Err(-ENOTEMPTY);
        }
        if target.open_cnt > 0 {
            target.unlinked = 1;
            write_node(buf, target_id, &target);
        } else {
            let (bump, total, names) = hdr_get(buf);
            hdr_set(buf, bump, total.saturating_sub(target.data_len as usize), names);
            write_node(buf, target_id, &Node::default());
        }
    }
    let (name_off, name_len) = alloc_name(buf, new_name)?;
    let mut moved = read_node(buf, old_id);
    moved.parent = new_parent;
    moved.name_off = name_off;
    moved.name_len = name_len;
    moved.mtime = mtime;
    write_node(buf, old_id, &moved);
    Ok(())
}

/// Return the `nth` linked child under `dir_id`: `(name_len, is_dir, ino)`, copying its name into `name_out`.
pub fn dir_nth(arena: &mut dyn Arena, dir_id: u16, nth: usize, name_out: &mut [u8; 256]) -> Option<(usize, bool, u64)> {
    let buf = arena.get()?;
    if buf.len() < META_CAP || &buf[0..4] != MAGIC {
        return None;
    }
    let mut seen = 0usize;
    for id in 2..MAX_NODES as u16 {
        let n = read_node(buf, id);
        if n.used != USED_FREE && n.unlinked == 0 && n.parent == dir_id {
            if seen == nth {
                let nm = node_name(buf, &n);
                let len = nm.len().min(255);
                name_out[..len].copy_from_slice(&nm[..len]);
                return Some((len, n.used == USED_DIR, 0x10000 + id as u64));
            }
            seen += 1;
        }
    }
    None
}

/// Copy node `id`'s path relative to `/` (e.g. `tmp/sub`) into `out`, returning its length.
pub fn path_of(arena: &mut dyn Arena, id: u16, out: &mut [u8]) -> Option<usize> {
    if id == TMP_ID {
        let s = b"tmp";
        out.get_mut(..s.len())?.copy_from_slice(s);
        return Some(s.len());
    }
    if id == WORK_ID {
        let s = b"work";
        out.get_mut(..s.len())?.copy_from_slice(s);
        return Some(s.len());
    }
    let buf = arena.get()?;
    if buf.len() < META_CAP || &buf[0..4] != MAGIC || (id as usize) >= MAX_NODES {
        return None;
    }
    let mut stack = [0u16; 32];
    let mut depth = 0usize;
    let mut cur = id;
    while cur != ROOT_PARENT {
        let n = read_node(buf, cur);
        if n.used == USED_FREE || n.unlinked != 0 || depth == stack.len() {
            return None;
        }
        stack[depth] = cur;
        depth += 1;
        cur = n.parent;
    }
    let mut pos = 0usize;
    for i in (0..depth).rev() {
        let n = read_node(buf, stack[i]);
        let nm = node_name(buf, &n);
        if pos > 0 {
            *out.get_mut(pos)? = b'/';
            pos += 1;
        }
        out.get_mut(pos..pos + nm.len())?.copy_from_slice(nm);
        pos += nm.len();
    }
    Some(pos)
}

#[cfg(test)]
mod tests {
    extern crate std;
    use super::*;
    use std::vec::Vec;

    struct VecArena {
        buf: Option<Vec<u8>>,
        allocs: usize,
    }
    impl VecArena {
        fn new() -> Self {
            VecArena { buf: None, allocs: 0 }
        }
    }
    impl Arena for VecArena {
        fn get(&mut self) -> Option<&mut [u8]> {
            self.buf.as_deref_mut()
        }
        fn ensure(&mut self, min_bytes: usize) -> Option<&mut [u8]> {
            if self.buf.is_none() {
                self.allocs += 1;
                self.buf = Some(std::vec![0u8; min_bytes]);
            }
            self.buf.as_deref_mut()
        }
    }

    #[test]
    fn lazy_allocation_stays_unallocated_for_reads() {
        let mut a = VecArena::new();
        assert_eq!(stat_path(&mut a, b"tmp", 1000, 1000, 10).unwrap().is_dir, true);
        assert_eq!(stat_path(&mut a, b"work", 1000, 1000, 10).unwrap().is_dir, true);
        assert_eq!(stat_path(&mut a, b"tmp/nope", 1000, 1000, 10), Err(-ENOENT));
        assert_eq!(unlink(&mut a, b"tmp/nope", false), Err(-ENOENT));
        assert_eq!(a.allocs, 0);
        // First create triggers the single arena allocation.
        let st = create(&mut a, b"tmp/a.txt", false, 0o644, 1000, 1000, 10).unwrap();
        assert_eq!(a.allocs, 1);
        write_at(&mut a, st.id, 0, b"hello", 11).unwrap();
        assert_eq!(a.allocs, 1);
    }

    #[test]
    fn enospc_is_atomic_and_preserves_prior_bytes_and_size() {
        let mut a = VecArena::new();
        let f1 = create(&mut a, b"tmp/f1", false, 0o644, 1000, 1000, 1).unwrap().id;
        let f2 = create(&mut a, b"work/f2", false, 0o644, 1000, 1000, 1).unwrap().id;
        let big = std::vec![0x5Au8; (8 << 20) - 10];
        write_at(&mut a, f1, 0, &big, 2).unwrap();
        write_at(&mut a, f2, 0, b"0123456789", 2).unwrap();
        assert_eq!(total_bytes(&mut a), DATA_CAP);

        // 1 byte over 8 MiB on f2: must fail with -ENOSPC and leave f2 untouched.
        assert_eq!(write_at(&mut a, f2, 10, b"X", 3), Err(-ENOSPC));
        assert_eq!(write_at(&mut a, f2, 5, b"ABCDEF", 3), Err(-ENOSPC));
        assert_eq!(truncate(&mut a, f2, 11, 3), Err(-ENOSPC));
        assert_eq!(total_bytes(&mut a), DATA_CAP);
        let mut check = [0u8; 16];
        assert_eq!(read_at(&mut a, f2, 0, &mut check), Ok(10));
        assert_eq!(&check[..10], b"0123456789");

        // Overwrite within existing size still succeeds even at 8 MiB cap.
        write_at(&mut a, f2, 2, b"ZZ", 4).unwrap();
        assert_eq!(read_at(&mut a, f2, 0, &mut check), Ok(10));
        assert_eq!(&check[..10], b"01ZZ456789");
    }

    #[test]
    fn compaction_reclaims_space_and_rotates_safely() {
        let mut a = VecArena::new();
        let f1 = create(&mut a, b"tmp/one", false, 0o644, 1000, 1000, 1).unwrap().id;
        let f2 = create(&mut a, b"tmp/two", false, 0o644, 1000, 1000, 1).unwrap().id;
        let f3 = create(&mut a, b"tmp/three", false, 0o644, 1000, 1000, 1).unwrap().id;
        let b4m = std::vec![0x11u8; 4 << 20];
        let b2m = std::vec![0x22u8; 2 << 20];
        let b1m = std::vec![0x33u8; 1 << 20];
        write_at(&mut a, f1, 0, &b4m, 1).unwrap();
        write_at(&mut a, f2, 0, &b2m, 1).unwrap();
        write_at(&mut a, f3, 0, &b1m, 1).unwrap();
        // Delete middle file f2 (2 MiB), then grow f1 (which sits BEFORE f3!) from 4 MiB to 7 MiB.
        unlink(&mut a, b"tmp/two", false).unwrap();
        assert_eq!(total_bytes(&mut a), 5 << 20);
        let b3m = std::vec![0x44u8; 3 << 20];
        write_at(&mut a, f1, 4 << 20, &b3m, 2).unwrap();
        assert_eq!(total_bytes(&mut a), 8 << 20);
        let mut head = [0u8; 4];
        let mut tail = [0u8; 4];
        assert_eq!(read_at(&mut a, f1, 0, &mut head), Ok(4));
        assert_eq!(read_at(&mut a, f1, (7 << 20) - 4, &mut tail), Ok(4));
        assert_eq!(&head, &[0x11; 4]);
        assert_eq!(&tail, &[0x44; 4]);
        assert_eq!(read_at(&mut a, f3, 0, &mut head), Ok(4));
        assert_eq!(&head, &[0x33; 4]);
    }

    #[test]
    fn rename_unlink_and_open_refcount() {
        let mut a = VecArena::new();
        create(&mut a, b"tmp/d", true, 0o755, 1000, 1000, 1).unwrap();
        let f = create(&mut a, b"tmp/d/x", false, 0o644, 1000, 1000, 1).unwrap().id;
        write_at(&mut a, f, 0, b"data", 1).unwrap();
        assert_eq!(unlink(&mut a, b"tmp/d", true), Err(-ENOTEMPTY));
        // Rename cross-dir and check subtree self-move refusal.
        assert_eq!(rename(&mut a, b"tmp/d", b"tmp/d/sub", 2), Err(-EINVAL));
        rename(&mut a, b"tmp/d/x", b"work/y", 2).unwrap();
        assert_eq!(stat_path(&mut a, b"tmp/d/x", 1000, 1000, 1), Err(-ENOENT));
        assert_eq!(stat_path(&mut a, b"work/y", 1000, 1000, 1).unwrap().size, 4);
        assert_eq!(unlink(&mut a, b"tmp/d", true), Ok(()));
        // Open-then-unlink keeps bytes until last close.
        let y_id = stat_path(&mut a, b"work/y", 1000, 1000, 1).unwrap().id;
        open_inc(&mut a, y_id, 1000, 1000, 1);
        unlink(&mut a, b"work/y", false).unwrap();
        assert_eq!(stat_path(&mut a, b"work/y", 1000, 1000, 1), Err(-ENOENT));
        assert_eq!(total_bytes(&mut a), 4);
        let mut buf = [0u8; 4];
        assert_eq!(read_at(&mut a, y_id, 0, &mut buf), Ok(4));
        assert_eq!(&buf, b"data");
        open_dec(&mut a, y_id);
        assert_eq!(total_bytes(&mut a), 0);
    }

    #[test]
    fn open_unlinked_survives_compaction_when_other_file_grows() {
        let mut a = VecArena::new();
        let f1 = create(&mut a, b"tmp/f1", false, 0o644, 1000, 1000, 1).unwrap().id;
        let f2 = create(&mut a, b"tmp/f2-journal", false, 0o644, 1000, 1000, 1).unwrap().id;
        let f3 = create(&mut a, b"tmp/f3", false, 0o644, 1000, 1000, 1).unwrap().id;
        let b2m = std::vec![0x22u8; 2 << 20];
        let b3m = std::vec![0x33u8; 3 << 20];
        write_at(&mut a, f1, 0, &b3m, 1).unwrap();
        write_at(&mut a, f2, 0, &b2m, 1).unwrap();
        write_at(&mut a, f3, 0, &b2m, 1).unwrap();
        // Open f2 twice, unlink it while open (nlink=0), then unlink f1 (frees 3 MiB at front).
        open_inc(&mut a, f2, 1000, 1000, 1);
        open_inc(&mut a, f2, 1000, 1000, 1);
        unlink(&mut a, b"tmp/f2-journal", false).unwrap();
        assert!(stat_id(&mut a, f2, 1000, 1000, 1).unwrap().unlinked);
        unlink(&mut a, b"tmp/f1", false).unwrap();
        assert_eq!(total_bytes(&mut a), 4 << 20);
        // Grow f3 past bump_data tail -> triggers compact_for_tail while f2 is open-unlinked.
        write_at(&mut a, f3, 2 << 20, &b3m, 2).unwrap();
        assert_eq!(total_bytes(&mut a), 7 << 20);
        let mut head = [0u8; 8];
        let mut tail = [0u8; 8];
        assert_eq!(read_at(&mut a, f2, 0, &mut head), Ok(8));
        assert_eq!(read_at(&mut a, f2, (2 << 20) - 8, &mut tail), Ok(8));
        assert_eq!((&head, &tail), (&[0x22; 8], &[0x22; 8]));
        // Closing one of two refs preserves bytes; closing final ref frees DATA_CAP immediately.
        open_dec(&mut a, f2);
        assert_eq!(total_bytes(&mut a), 7 << 20);
        open_dec(&mut a, f2);
        assert_eq!(total_bytes(&mut a), 5 << 20);
        assert_eq!(stat_id(&mut a, f2, 1000, 1000, 2), None);
    }

    #[test]
    fn open_unlinked_survives_own_compaction_growth_and_reclaims_cap() {
        let mut a = VecArena::new();
        let f1 = create(&mut a, b"tmp/gone", false, 0o644, 1000, 1000, 1).unwrap().id;
        let fj = create(&mut a, b"tmp/vacuum.db", false, 0o644, 1000, 1000, 1).unwrap().id;
        let f3 = create(&mut a, b"work/keep", false, 0o644, 1000, 1000, 1).unwrap().id;
        write_at(&mut a, f1, 0, &std::vec![0x11u8; 3 << 20], 1).unwrap();
        write_at(&mut a, fj, 0, &std::vec![0xAAu8; 2 << 20], 1).unwrap();
        write_at(&mut a, f3, 0, &std::vec![0xCCu8; 2 << 20], 1).unwrap();
        open_inc(&mut a, fj, 1000, 1000, 1);
        unlink(&mut a, b"tmp/vacuum.db", false).unwrap();
        unlink(&mut a, b"tmp/gone", false).unwrap();
        // Grow the open-unlinked file itself (sitting before f3!), triggering compact_for_tail + rotation.
        write_at(&mut a, fj, 2 << 20, &std::vec![0xBBu8; 4 << 20], 2).unwrap();
        assert_eq!(total_bytes(&mut a), 8 << 20);
        assert_eq!(write_at(&mut a, fj, 6 << 20, b"X", 2), Err(-ENOSPC));
        let mut chk = [0u8; 4];
        assert_eq!(read_at(&mut a, fj, 0, &mut chk), Ok(4));
        assert_eq!(&chk, &[0xAA; 4]);
        assert_eq!(read_at(&mut a, fj, (6 << 20) - 4, &mut chk), Ok(4));
        assert_eq!(&chk, &[0xBB; 4]);
        assert_eq!(read_at(&mut a, f3, (2 << 20) - 4, &mut chk), Ok(4));
        assert_eq!(&chk, &[0xCC; 4]);
        open_dec(&mut a, fj);
        assert_eq!(total_bytes(&mut a), 2 << 20);
        // Reclaimed space is immediately usable for new allocations up to 6 MiB.
        let f4 = create(&mut a, b"tmp/after", false, 0o644, 1000, 1000, 3).unwrap().id;
        write_at(&mut a, f4, 0, &std::vec![0x55u8; 6 << 20], 3).unwrap();
        assert_eq!(total_bytes(&mut a), DATA_CAP);
    }
}
