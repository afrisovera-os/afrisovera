//! Clean-room sandboxed VMO-backed filesystem (`/tmp`, `/work`, read-only `data/`) for `daraja-mac`.
//! Enforces strict POSIX path confinement (`ENOENT` / `EACCES`), lazy VMO allocation, and atomic `8 MiB` cap.

pub const DATA_CAP: usize = 8 << 20;
pub const META_CAP: usize = 64 << 10;
pub const ARENA_BYTES: usize = META_CAP + DATA_CAP;

const MAX_NODES: usize = 512;
const NODE_BYTES: usize = 32;
const META_HDR: usize = 16;
const NAME_BASE: usize = META_HDR + MAX_NODES * NODE_BYTES;
const NAME_CAP: usize = META_CAP - NAME_BASE;

pub const TMP_ID: u16 = 0;
pub const WORK_ID: u16 = 1;
const ROOT_PARENT: u16 = u16::MAX;
const USED_FREE: u8 = 0;
const USED_FILE: u8 = 1;
const USED_DIR: u8 = 2;
const USED_ZOMBIE: u8 = 3;
const MAGIC: &[u8; 4] = b"DMFS";

pub trait Arena {
    fn get(&mut self) -> Option<&mut [u8]>;
    fn ensure(&mut self, min_bytes: usize) -> Option<&mut [u8]>;
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum FsErr {
    NotFound,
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

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ScopedPath {
    BundleData,
    Tmp,
    Work,
    Forbidden,
    Invalid,
}

/// Normalise a guest POSIX path (`data/...`, `tmp/...`, `work/...`, `/tmp/...`, `/work/...`) while blocking escapes.
pub fn normalise_posix(raw: &[u8], out: &mut [u8; 512]) -> (ScopedPath, usize) {
    if raw.is_empty() || raw.len() >= 512 || raw.contains(&0) {
        return (ScopedPath::Invalid, 0);
    }
    let mut parts: [&[u8]; 32] = [&[]; 32];
    let mut depth = 0usize;
    let abs = raw[0] == b'/';
    for p in raw.split(|&b| b == b'/') {
        match p {
            b"" | b"." => continue,
            b".." => {
                if depth == 0 {
                    return (ScopedPath::Invalid, 0);
                }
                depth -= 1;
            }
            _ => {
                if depth >= parts.len() {
                    return (ScopedPath::Invalid, 0);
                }
                parts[depth] = p;
                depth += 1;
            }
        }
    }
    if depth == 0 {
        return (ScopedPath::Forbidden, 0);
    }
    // Strip leading virtual cwd prefix if caller passed `/work/...`
    if parts[0] == b"work" && depth >= 2 && (parts[1] == b"data" || parts[1] == b"tmp" || parts[1] == b"work") {
        let mut n = 0usize;
        for i in 1..depth {
            if n > 0 {
                if n >= out.len() { return (ScopedPath::Invalid, 0); }
                out[n] = b'/';
                n += 1;
            }
            if n + parts[i].len() > out.len() { return (ScopedPath::Invalid, 0); }
            out[n..n + parts[i].len()].copy_from_slice(parts[i]);
            n += parts[i].len();
        }
        let scope = match parts[1] {
            b"data" => ScopedPath::BundleData,
            b"tmp" => ScopedPath::Tmp,
            b"work" => ScopedPath::Work,
            _ => ScopedPath::Forbidden,
        };
        return (scope, n);
    }
    let mut n = 0usize;
    for i in 0..depth {
        if n > 0 {
            if n >= out.len() { return (ScopedPath::Invalid, 0); }
            out[n] = b'/';
            n += 1;
        }
        if n + parts[i].len() > out.len() { return (ScopedPath::Invalid, 0); }
        out[n..n + parts[i].len()].copy_from_slice(parts[i]);
        n += parts[i].len();
    }
    let scope = match parts[0] {
        b"data" if !abs || raw.starts_with(b"/data") => ScopedPath::BundleData,
        b"tmp" => ScopedPath::Tmp,
        b"work" => ScopedPath::Work,
        _ => ScopedPath::Forbidden,
    };
    (scope, n)
}

fn u16_at(b: &[u8], at: usize) -> u16 { u16::from_le_bytes([b[at], b[at + 1]]) }
fn u32_at(b: &[u8], at: usize) -> u32 { u32::from_le_bytes([b[at], b[at + 1], b[at + 2], b[at + 3]]) }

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

fn ensure_init(arena: &mut dyn Arena) -> Result<(), FsErr> {
    if let Some(m) = arena.get() {
        if m.len() >= META_CAP && &m[0..4] == MAGIC {
            return Ok(());
        }
    }
    let m = arena.ensure(ARENA_BYTES).ok_or(FsErr::NoArena)?;
    if m.len() < ARENA_BYTES {
        return Err(FsErr::NoArena);
    }
    if &m[0..4] != MAGIC {
        m[..META_CAP].fill(0);
        m[0..4].copy_from_slice(MAGIC);
        m[NAME_BASE..NAME_BASE + 3].copy_from_slice(b"tmp");
        m[NAME_BASE + 3..NAME_BASE + 7].copy_from_slice(b"work");
        hdr_set(m, 0, 0, 7);
        write_node(m, TMP_ID, &Node { used: USED_DIR, parent: ROOT_PARENT, name_off: 0, name_len: 3, ..Default::default() });
        write_node(m, WORK_ID, &Node { used: USED_DIR, parent: ROOT_PARENT, name_off: 3, name_len: 4, ..Default::default() });
    }
    Ok(())
}

fn lookup_node(meta: &[u8], path: &[u8]) -> Option<u16> {
    if path.len() < 4 || &meta[0..4] != MAGIC {
        return None;
    }
    let (mut cur, tail) = if path == b"tmp" {
        return Some(TMP_ID);
    } else if path == b"work" {
        return Some(WORK_ID);
    } else if let Some(t) = path.strip_prefix(b"tmp/") {
        (TMP_ID, t)
    } else if let Some(t) = path.strip_prefix(b"work/") {
        (WORK_ID, t)
    } else {
        return None;
    };
    let mut it = tail.split(|&b| b == b'/').filter(|p| !p.is_empty()).peekable();
    while let Some(seg) = it.next() {
        let mut next = None;
        for id in 2..MAX_NODES as u16 {
            let n = read_node(meta, id);
            if n.used == USED_FREE || n.used == USED_ZOMBIE || n.unlinked != 0 || n.parent != cur || n.name_len as usize != seg.len() {
                continue;
            }
            let noff = NAME_BASE + n.name_off as usize;
            if &meta[noff..noff + seg.len()] == seg {
                next = Some((id, n.used));
                break;
            }
        }
        let (nid, kind) = next?;
        if it.peek().is_some() && kind != USED_DIR {
            return None;
        }
        cur = nid;
    }
    Some(cur)
}

fn alloc_entry(meta: &mut [u8], parent: u16, seg: &[u8], kind: u8) -> Result<u16, FsErr> {
    let mut free_id = None;
    for id in 2..MAX_NODES as u16 {
        let n = read_node(meta, id);
        if n.used == USED_FREE {
            free_id = Some(id);
            break;
        }
    }
    let id = free_id.ok_or(FsErr::DiskFull)?;
    let (bump_data, total_bytes, bump_names) = hdr_get(meta);
    let next_names = bump_names.checked_add(seg.len()).ok_or(FsErr::DiskFull)?;
    if next_names > NAME_CAP {
        return Err(FsErr::DiskFull);
    }
    meta[NAME_BASE + bump_names..NAME_BASE + next_names].copy_from_slice(seg);
    hdr_set(meta, bump_data, total_bytes, next_names);
    write_node(meta, id, &Node {
        used: kind,
        unlinked: 0,
        parent,
        name_off: bump_names as u16,
        name_len: seg.len() as u16,
        ..Default::default()
    });
    Ok(id)
}

pub fn stat_existing(arena: &mut dyn Arena, norm_path: &[u8]) -> Option<usize> {
    let m = arena.get()?;
    let id = lookup_node(m, norm_path)?;
    let n = read_node(m, id);
    if n.used == USED_FILE { Some(n.data_len as usize) } else { None }
}

pub fn file_size(arena: &mut dyn Arena, id: u16) -> usize {
    let Some(m) = arena.get() else { return 0 };
    if id as usize >= MAX_NODES || &m[0..4] != MAGIC { return 0; }
    let n = read_node(m, id);
    if n.used == USED_FILE || n.used == USED_ZOMBIE { n.data_len as usize } else { 0 }
}

pub fn open_or_create(arena: &mut dyn Arena, norm_path: &[u8], create: bool, trunc: bool) -> Result<u16, FsErr> {
    ensure_init(arena)?;
    let m = arena.get().ok_or(FsErr::NoArena)?;
    if let Some(id) = lookup_node(m, norm_path) {
        let mut n = read_node(m, id);
        if n.used != USED_FILE {
            return Err(FsErr::AccessDenied);
        }
        if trunc {
            if n.data_len > 0 {
                let (bump_data, total_bytes, bump_names) = hdr_get(m);
                hdr_set(m, bump_data, total_bytes.saturating_sub(n.data_len as usize), bump_names);
            }
            n.data_len = 0;
            n.data_cap = 0;
            n.data_off = 0;
            write_node(m, id, &n);
        }
        return Ok(id);
    }
    if !create {
        return Err(FsErr::NotFound);
    }
    let (mut parent, tail) = if let Some(t) = norm_path.strip_prefix(b"tmp/") {
        (TMP_ID, t)
    } else if let Some(t) = norm_path.strip_prefix(b"work/") {
        (WORK_ID, t)
    } else {
        return Err(FsErr::AccessDenied);
    };
    let mut parts: [&[u8]; 16] = [&[]; 16];
    let mut cnt = 0usize;
    for s in tail.split(|&b| b == b'/').filter(|x| !x.is_empty()) {
        if cnt >= parts.len() { return Err(FsErr::DiskFull); }
        parts[cnt] = s;
        cnt += 1;
    }
    if cnt == 0 {
        return Err(FsErr::AccessDenied);
    }
    for i in 0..cnt - 1 {
        let mut found = None;
        for id in 2..MAX_NODES as u16 {
            let n = read_node(m, id);
            if n.used != USED_FREE && n.unlinked == 0 && n.parent == parent && n.name_len as usize == parts[i].len() {
                let off = NAME_BASE + n.name_off as usize;
                if &m[off..off + parts[i].len()] == parts[i] {
                    found = Some((id, n.used));
                    break;
                }
            }
        }
        parent = match found {
            Some((id, USED_DIR)) => id,
            Some(_) => return Err(FsErr::AccessDenied),
            None => alloc_entry(m, parent, parts[i], USED_DIR)?,
        };
    }
    alloc_entry(m, parent, parts[cnt - 1], USED_FILE)
}

fn compact_all_data(meta: &mut [u8]) -> usize {
    let mut order = [0u16; MAX_NODES];
    let mut cnt = 0usize;
    for nid in 2..MAX_NODES as u16 {
        let mut n = read_node(meta, nid);
        if (n.used == USED_FILE || n.used == USED_ZOMBIE) && n.data_len > 0 {
            order[cnt] = nid;
            cnt += 1;
        } else if (n.used == USED_FILE || n.used == USED_ZOMBIE) && (n.data_cap != 0 || n.data_off != 0) {
            n.data_off = 0;
            n.data_cap = 0;
            write_node(meta, nid, &n);
        }
    }
    for i in 0..cnt {
        for j in (i + 1)..cnt {
            if read_node(meta, order[j]).data_off < read_node(meta, order[i]).data_off {
                order.swap(i, j);
            }
        }
    }
    let mut cursor = 0usize;
    for i in 0..cnt {
        let nid = order[i];
        let mut n = read_node(meta, nid);
        let len = n.data_len as usize;
        let cap = (len + 255) & !255;
        let old = n.data_off as usize;
        if old != cursor && cursor + len <= DATA_CAP && old + len <= DATA_CAP {
            meta.copy_within(META_CAP + old..META_CAP + old + len, META_CAP + cursor);
        }
        if cap > len && cursor + cap <= DATA_CAP {
            meta[META_CAP + cursor + len..META_CAP + cursor + cap].fill(0);
        }
        n.data_off = cursor as u32;
        n.data_cap = cap as u32;
        write_node(meta, nid, &n);
        cursor += cap;
    }
    cursor
}

pub fn read_at(arena: &mut dyn Arena, id: u16, pos: usize, out: &mut [u8]) -> Result<usize, FsErr> {
    let m = arena.get().ok_or(FsErr::NotFound)?;
    let n = read_node(m, id);
    if (n.used != USED_FILE && n.used != USED_ZOMBIE) || pos >= n.data_len as usize {
        return Ok(0);
    }
    let k = (n.data_len as usize - pos).min(out.len());
    let src = META_CAP + n.data_off as usize + pos;
    out[..k].copy_from_slice(&m[src..src + k]);
    Ok(k)
}

pub fn write_at(arena: &mut dyn Arena, id: u16, pos: usize, data: &[u8]) -> Result<usize, FsErr> {
    let m = arena.get().ok_or(FsErr::NoArena)?;
    let mut n = read_node(m, id);
    if n.used != USED_FILE && n.used != USED_ZOMBIE {
        return Err(FsErr::AccessDenied);
    }
    let need_len = pos.checked_add(data.len()).ok_or(FsErr::DiskFull)?;
    let (mut bump_data, total_bytes, bump_names) = hdr_get(m);
    let old_len = n.data_len as usize;
    let new_len = old_len.max(need_len);
    let delta = new_len - old_len;
    let new_total = total_bytes.checked_add(delta).ok_or(FsErr::DiskFull)?;
    if new_total > DATA_CAP {
        return Err(FsErr::DiskFull);
    }
    if new_len > n.data_cap as usize {
        let new_cap = new_len.checked_add(255).ok_or(FsErr::DiskFull)? & !255;
        if bump_data.checked_add(new_cap).map_or(true, |v| v > DATA_CAP) {
            bump_data = compact_all_data(m);
            hdr_set(m, bump_data, total_bytes, bump_names);
            n = read_node(m, id);
        }
        let at_tail = old_len > 0 && (n.data_off as usize).saturating_add(n.data_cap as usize) == bump_data;
        if at_tail {
            let tail_bump = (n.data_off as usize).checked_add(new_cap).ok_or(FsErr::DiskFull)?;
            if tail_bump > DATA_CAP {
                return Err(FsErr::DiskFull);
            }
            if new_cap > old_len {
                m[META_CAP + n.data_off as usize + old_len..META_CAP + tail_bump].fill(0);
            }
            n.data_cap = new_cap as u32;
            hdr_set(m, tail_bump, new_total, bump_names);
        } else {
            let next_bump = bump_data.checked_add(new_cap).ok_or(FsErr::DiskFull)?;
            if next_bump > DATA_CAP {
                return Err(FsErr::DiskFull);
            }
            let dst = META_CAP + bump_data;
            if old_len > 0 {
                m.copy_within(META_CAP + n.data_off as usize..META_CAP + n.data_off as usize + old_len, dst);
            }
            if new_cap > old_len {
                m[dst + old_len..dst + new_cap].fill(0);
            }
            n.data_off = bump_data as u32;
            n.data_cap = new_cap as u32;
            hdr_set(m, next_bump, new_total, bump_names);
        }
    } else {
        hdr_set(m, bump_data, new_total, bump_names);
    }
    let dst = META_CAP + n.data_off as usize + pos;
    m[dst..dst + data.len()].copy_from_slice(data);
    n.data_len = new_len as u32;
    write_node(m, id, &n);
    Ok(data.len())
}

pub fn unlink<F: FnMut(u16) -> bool>(arena: &mut dyn Arena, norm_path: &[u8], mut is_open: F) -> Result<(), FsErr> {
    let m = arena.get().ok_or(FsErr::NotFound)?;
    let id = lookup_node(m, norm_path).ok_or(FsErr::NotFound)?;
    let mut n = read_node(m, id);
    if n.used != USED_FILE {
        return Err(FsErr::AccessDenied);
    }
    n.unlinked = 1;
    if is_open(id) {
        n.used = USED_ZOMBIE;
    } else {
        let (bump_data, total_bytes, bump_names) = hdr_get(m);
        hdr_set(m, bump_data, total_bytes.saturating_sub(n.data_len as usize), bump_names);
        n.data_len = 0;
        n.data_cap = 0;
        n.used = USED_FREE;
    }
    write_node(m, id, &n);
    Ok(())
}

pub fn release_unlinked(arena: &mut dyn Arena, id: u16) {
    let Some(m) = arena.get() else { return };
    if (id as usize) < 2 || (id as usize) >= MAX_NODES || &m[0..4] != MAGIC {
        return;
    }
    let mut n = read_node(m, id);
    if n.used == USED_ZOMBIE {
        let (bump_data, total_bytes, bump_names) = hdr_get(m);
        hdr_set(m, bump_data, total_bytes.saturating_sub(n.data_len as usize), bump_names);
        n.data_len = 0;
        n.data_cap = 0;
        n.used = USED_FREE;
        write_node(m, id, &n);
    }
}
