//! Compact writable VMO-backed folder (`/tmp` and `/work`) for `daraja-win` (stage W0, AFR-0001 7.8).
//!
//! Backed by a lazily allocated `Arena` (one VMO handle allocated only on first mutation, zero frames for read-only
//! programs). Enforces the shared 8 MiB `DATA_CAP` atomically before mutating file bytes or length.
//! Written from Microsoft Learn Win32 File Management (`CreateFileW`, `ReadFile`, `WriteFile`) and AfriSovera VMO
//! specifications (clean-room).

pub const DATA_CAP: usize = 8 << 20;
pub const META_CAP: usize = 64 << 10;
pub const ARENA_BYTES: usize = META_CAP + DATA_CAP;

const MAX_NODES: usize = 512;
const NODE_BYTES: usize = 32;
const META_HDR: usize = 16;
const NAME_BASE: usize = META_HDR + MAX_NODES * NODE_BYTES; // 16,400
const NAME_CAP: usize = META_CAP - NAME_BASE; // 49,136

pub const TMP_ID: u16 = 0;
pub const WORK_ID: u16 = 1;
const ROOT_PARENT: u16 = u16::MAX;

const USED_FREE: u8 = 0;
const USED_FILE: u8 = 1;
const USED_DIR: u8 = 2;

const MAGIC: &[u8; 4] = b"DWFS";

/// Lazily allocated backing buffer for `/tmp` and `/work`.
pub trait Arena {
    fn get(&mut self) -> Option<&mut [u8]>;
    fn ensure(&mut self, min_bytes: usize) -> Option<&mut [u8]>;
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum FsErr {
    NotFound,
    PathNotFound,
    AccessDenied,
    AlreadyExists,
    DiskFull,
    NoArena,
}

#[derive(Clone, Copy, Default)]
struct Node {
    used: u8,
    unlinked: u8,
    parent: u16,
    name_off: u16,
    name_len: u16,
    data_off: u32,
    data_len: u32,
    data_cap: u32,
}

fn u16_at(b: &[u8], at: usize) -> u16 {
    u16::from_le_bytes([b[at], b[at + 1]])
}
fn u32_at(b: &[u8], at: usize) -> u32 {
    u32::from_le_bytes([b[at], b[at + 1], b[at + 2], b[at + 3]])
}

fn read_node(meta: &[u8], id: u16) -> Node {
    let at = META_HDR + id as usize * NODE_BYTES;
    let b = &meta[at..at + NODE_BYTES];
    Node {
        used: b[0],
        unlinked: b[1],
        parent: u16_at(b, 2),
        name_off: u16_at(b, 4),
        name_len: u16_at(b, 6),
        data_off: u32_at(b, 8),
        data_len: u32_at(b, 12),
        data_cap: u32_at(b, 16),
    }
}

fn write_node(meta: &mut [u8], id: u16, n: &Node) {
    let at = META_HDR + id as usize * NODE_BYTES;
    let b = &mut meta[at..at + NODE_BYTES];
    b[0] = n.used;
    b[1] = n.unlinked;
    b[2..4].copy_from_slice(&n.parent.to_le_bytes());
    b[4..6].copy_from_slice(&n.name_off.to_le_bytes());
    b[6..8].copy_from_slice(&n.name_len.to_le_bytes());
    b[8..12].copy_from_slice(&n.data_off.to_le_bytes());
    b[12..16].copy_from_slice(&n.data_len.to_le_bytes());
    b[16..20].copy_from_slice(&n.data_cap.to_le_bytes());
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

fn ensure_init<'a>(arena: &'a mut dyn Arena) -> Option<&'a mut [u8]> {
    let buf = arena.ensure(ARENA_BYTES)?;
    if buf.len() < ARENA_BYTES {
        return None;
    }
    if &buf[0..4] != MAGIC {
        buf[0..META_CAP].fill(0);
        buf[0..4].copy_from_slice(MAGIC);
        let mut bump_names = 0usize;
        for (id, name) in [(TMP_ID, &b"tmp"[..]), (WORK_ID, &b"work"[..])] {
            buf[NAME_BASE + bump_names..NAME_BASE + bump_names + name.len()].copy_from_slice(name);
            write_node(
                buf,
                id,
                &Node {
                    used: USED_DIR,
                    unlinked: 0,
                    parent: ROOT_PARENT,
                    name_off: bump_names as u16,
                    name_len: name.len() as u16,
                    data_off: 0,
                    data_len: 0,
                    data_cap: 0,
                },
            );
            bump_names += name.len();
        }
        hdr_set(buf, 0, 0, bump_names);
    }
    Some(buf)
}

pub fn is_mem_path(norm: &[u8]) -> bool {
    norm == b"tmp" || norm.starts_with(b"tmp/") || norm == b"work" || norm.starts_with(b"work/")
}

fn find_child(meta: &[u8], parent: u16, seg: &[u8]) -> Option<u16> {
    for id in 0..MAX_NODES as u16 {
        let n = read_node(meta, id);
        if n.used != USED_FREE && n.unlinked == 0 && n.parent == parent && node_name(meta, &n) == seg {
            return Some(id);
        }
    }
    None
}

fn resolve_parent_and_leaf<'a>(meta: &[u8], norm: &'a [u8]) -> Result<(u16, &'a [u8]), FsErr> {
    let (mut cur, rest) = if let Some(r) = norm.strip_prefix(b"tmp/") {
        (TMP_ID, r)
    } else if let Some(r) = norm.strip_prefix(b"work/") {
        (WORK_ID, r)
    } else {
        return Err(FsErr::AccessDenied);
    };
    if rest.is_empty() {
        return Err(FsErr::AccessDenied);
    }
    let mut parts = rest.split(|&c| c == b'/');
    let mut prev = parts.next().ok_or(FsErr::PathNotFound)?;
    for next in parts {
        let Some(id) = find_child(meta, cur, prev) else {
            return Err(FsErr::PathNotFound);
        };
        if read_node(meta, id).used != USED_DIR {
            return Err(FsErr::PathNotFound);
        }
        cur = id;
        prev = next;
    }
    if prev.is_empty() {
        return Err(FsErr::AccessDenied);
    }
    Ok((cur, prev))
}

fn compact_for_tail(buf: &mut [u8], skip_id: u16) -> usize {
    let mut order = [0u16; MAX_NODES];
    let mut count = 0usize;
    for id in 0..MAX_NODES as u16 {
        if id == skip_id {
            continue;
        }
        let n = read_node(buf, id);
        if n.used == USED_FILE && n.data_len > 0 {
            order[count] = id;
            count += 1;
        }
    }
    for i in 1..count {
        let mut j = i;
        while j > 0 && read_node(buf, order[j - 1]).data_off > read_node(buf, order[j]).data_off {
            order.swap(j - 1, j);
            j -= 1;
        }
    }
    let mut cursor = 0usize;
    for &id in &order[..count] {
        let mut n = read_node(buf, id);
        let len = n.data_len as usize;
        let old_off = n.data_off as usize;
        if old_off != cursor {
            let s = META_CAP + old_off;
            let d = META_CAP + cursor;
            buf.copy_within(s..s + len, d);
            n.data_off = cursor as u32;
        }
        n.data_cap = len as u32;
        write_node(buf, id, &n);
        cursor += len;
    }
    cursor
}

/// Disposition modes matching Win32 CreateFileW constants 1..=5.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Disp {
    CreateNew = 1,
    CreateAlways = 2,
    OpenExisting = 3,
    OpenAlways = 4,
    TruncateExisting = 5,
}

/// Open or create a file inside `/tmp` or `/work`. Returns `(node_id, existed_before)`.
pub fn open_file(arena: &mut dyn Arena, norm: &[u8], disp: Disp, wants_write: bool) -> Result<(u16, bool), FsErr> {
    if norm == b"tmp" || norm == b"work" {
        return Err(FsErr::AccessDenied);
    }
    // If no mutation has happened yet and caller only asks for OPEN_EXISTING / TRUNCATE_EXISTING, fail without allocating VMO.
    if arena.get().is_none() && matches!(disp, Disp::OpenExisting | Disp::TruncateExisting) {
        return Err(FsErr::NotFound);
    }
    let buf = ensure_init(arena).ok_or(FsErr::NoArena)?;
    let (parent, leaf) = resolve_parent_and_leaf(buf, norm)?;
    if let Some(id) = find_child(buf, parent, leaf) {
        let mut n = read_node(buf, id);
        if n.used != USED_FILE {
            return Err(FsErr::AccessDenied);
        }
        match disp {
            Disp::CreateNew => Err(FsErr::AlreadyExists),
            Disp::OpenExisting | Disp::OpenAlways => Ok((id, true)),
            Disp::CreateAlways | Disp::TruncateExisting => {
                if disp == Disp::TruncateExisting && !wants_write {
                    return Err(FsErr::AccessDenied);
                }
                let (bump_data, total_bytes, bump_names) = hdr_get(buf);
                let new_total = total_bytes.saturating_sub(n.data_len as usize);
                n.data_len = 0;
                write_node(buf, id, &n);
                hdr_set(buf, bump_data, new_total, bump_names);
                Ok((id, true))
            }
        }
    } else {
        match disp {
            Disp::OpenExisting | Disp::TruncateExisting => Err(FsErr::NotFound),
            Disp::CreateNew | Disp::CreateAlways | Disp::OpenAlways => {
                if leaf.is_empty() || leaf.len() > 255 {
                    return Err(FsErr::PathNotFound);
                }
                let free_id = (0..MAX_NODES as u16)
                    .find(|&id| read_node(buf, id).used == USED_FREE)
                    .ok_or(FsErr::DiskFull)?;
                let (bump_data, total_bytes, bump_names) = hdr_get(buf);
                if bump_names + leaf.len() > NAME_CAP {
                    return Err(FsErr::DiskFull);
                }
                buf[NAME_BASE + bump_names..NAME_BASE + bump_names + leaf.len()].copy_from_slice(leaf);
                write_node(
                    buf,
                    free_id,
                    &Node {
                        used: USED_FILE,
                        unlinked: 0,
                        parent,
                        name_off: bump_names as u16,
                        name_len: leaf.len() as u16,
                        data_off: 0,
                        data_len: 0,
                        data_cap: 0,
                    },
                );
                hdr_set(buf, bump_data, total_bytes, bump_names + leaf.len());
                Ok((free_id, false))
            }
        }
    }
}

pub fn read_at(arena: &mut dyn Arena, id: u16, pos: usize, out: &mut [u8]) -> usize {
    let Some(buf) = arena.get() else { return 0 };
    let n = read_node(buf, id);
    if n.used != USED_FILE || pos >= n.data_len as usize || out.is_empty() {
        return 0;
    }
    let avail = n.data_len as usize - pos;
    let take = avail.min(out.len());
    let s = META_CAP + n.data_off as usize + pos;
    out[..take].copy_from_slice(&buf[s..s + take]);
    take
}

pub fn check_write_room(arena: &mut dyn Arena, id: u16, pos: usize, count: usize) -> Result<(), FsErr> {
    if count == 0 {
        return Ok(());
    }
    let end = pos.checked_add(count).ok_or(FsErr::DiskFull)?;
    if end > DATA_CAP {
        return Err(FsErr::DiskFull);
    }
    let buf = arena.get().ok_or(FsErr::NoArena)?;
    if buf.len() < ARENA_BYTES || &buf[0..4] != MAGIC || (id as usize) >= MAX_NODES {
        return Err(FsErr::AccessDenied);
    }
    let n = read_node(buf, id);
    if n.used != USED_FILE {
        return Err(FsErr::AccessDenied);
    }
    let old_len = n.data_len as usize;
    let new_len = old_len.max(end);
    let delta = new_len - old_len;
    let (_, total_bytes, _) = hdr_get(buf);
    if total_bytes.checked_add(delta).is_none_or(|t| t > DATA_CAP) {
        return Err(FsErr::DiskFull);
    }
    Ok(())
}

pub fn write_at(arena: &mut dyn Arena, id: u16, pos: usize, data: &[u8]) -> Result<usize, FsErr> {
    let buf = arena.get().ok_or(FsErr::NoArena)?;
    let mut n = read_node(buf, id);
    if n.used != USED_FILE {
        return Err(FsErr::AccessDenied);
    }
    let end = pos.checked_add(data.len()).ok_or(FsErr::DiskFull)?;
    if data.is_empty() {
        return Ok(0);
    }
    let old_len = n.data_len as usize;
    let new_len = old_len.max(end);
    let delta = new_len - old_len;
    let (mut bump_data, total_bytes, bump_names) = hdr_get(buf);
    if total_bytes.checked_add(delta).is_none_or(|t| t > DATA_CAP) {
        return Err(FsErr::DiskFull);
    }
    if new_len > n.data_cap as usize {
        if bump_data + new_len > DATA_CAP {
            bump_data = compact_for_tail(buf, id);
        }
        if bump_data + new_len > DATA_CAP {
            return Err(FsErr::DiskFull);
        }
        let new_off = bump_data;
        if old_len > 0 {
            let old_s = META_CAP + n.data_off as usize;
            let new_s = META_CAP + new_off;
            buf.copy_within(old_s..old_s + old_len, new_s);
        }
        n.data_off = new_off as u32;
        n.data_cap = new_len as u32;
        bump_data += new_len;
    }
    if pos > old_len {
        let z_s = META_CAP + n.data_off as usize + old_len;
        let z_e = META_CAP + n.data_off as usize + pos;
        buf[z_s..z_e].fill(0);
    }
    let w_s = META_CAP + n.data_off as usize + pos;
    buf[w_s..w_s + data.len()].copy_from_slice(data);
    n.data_len = new_len as u32;
    write_node(buf, id, &n);
    hdr_set(buf, bump_data, total_bytes + delta, bump_names);
    Ok(data.len())
}

pub fn file_len(arena: &mut dyn Arena, id: u16) -> usize {
    let Some(buf) = arena.get() else { return 0 };
    let n = read_node(buf, id);
    if n.used == USED_FILE { n.data_len as usize } else { 0 }
}

pub fn stat_path(arena: &mut dyn Arena, norm: &[u8]) -> Option<(bool, usize)> {
    if norm == b"tmp" || norm == b"work" {
        return Some((true, 0));
    }
    let buf = arena.get()?;
    let (parent, leaf) = resolve_parent_and_leaf(buf, norm).ok()?;
    let id = find_child(buf, parent, leaf)?;
    let n = read_node(buf, id);
    match n.used {
        USED_DIR => Some((true, 0)),
        USED_FILE => Some((false, n.data_len as usize)),
        _ => None,
    }
}

/// Delete a file in `/tmp` or `/work`. Returns `Ok(Some(id))` if unlinked while still open, `Ok(None)` if freed.
pub fn delete_file(
    arena: &mut dyn Arena,
    norm: &[u8],
    is_open: impl Fn(u16) -> bool,
) -> Result<(), FsErr> {
    if norm == b"tmp" || norm == b"work" {
        return Err(FsErr::AccessDenied);
    }
    let buf = arena.get().ok_or(FsErr::NotFound)?;
    let (parent, leaf) = resolve_parent_and_leaf(buf, norm)?;
    let id = find_child(buf, parent, leaf).ok_or(FsErr::NotFound)?;
    let mut n = read_node(buf, id);
    if n.used != USED_FILE {
        return Err(FsErr::AccessDenied);
    }
    if is_open(id) {
        n.unlinked = 1;
        write_node(buf, id, &n);
    } else {
        let (bump_data, total_bytes, bump_names) = hdr_get(buf);
        let new_total = total_bytes.saturating_sub(n.data_len as usize);
        n.used = USED_FREE;
        n.unlinked = 0;
        n.data_len = 0;
        write_node(buf, id, &n);
        hdr_set(buf, bump_data, new_total, bump_names);
    }
    Ok(())
}

pub fn reclaim_if_unlinked(arena: &mut dyn Arena, id: u16) {
    let Some(buf) = arena.get() else { return };
    let mut n = read_node(buf, id);
    if n.used == USED_FILE && n.unlinked != 0 {
        let (bump_data, total_bytes, bump_names) = hdr_get(buf);
        let new_total = total_bytes.saturating_sub(n.data_len as usize);
        n.used = USED_FREE;
        n.unlinked = 0;
        n.data_len = 0;
        write_node(buf, id, &n);
        hdr_set(buf, bump_data, new_total, bump_names);
    }
}
