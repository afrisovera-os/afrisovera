//! The bundle: a cpio archive in the "newc" format (magic "070701"), read-only, no allocation.
//!
//! Each entry is a 110-byte header of ASCII hex fields, the name (with its NUL) padded to 4 bytes from the header's
//! start, then the data padded to 4 bytes; "TRAILER!!!" ends the archive. Only regular files and folders are used;
//! anything else (links, devices) is skipped, never followed. Every size is checked against the archive before use.
//!
//! Written from the GNU cpio "newc" format manual and Linux Documentation/driver-api/early-userspace/buffer-format.rst.
//! No Linux kernel or C library source was read (the clean-room rule).

/// What a lookup found.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Entry<'a> {
    File(&'a [u8]),
    Dir,
}

/// Metadata from one cpio header, for `stat` / `newfstatat` / `getdents64`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Stat {
    pub ino: u64,
    pub mode: u32,
    pub uid: u32,
    pub gid: u32,
    pub mtime: u64,
    pub size: usize,
    pub is_dir: bool,
}

/// Why an archive was refused.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    /// a header is cut short or its magic is not "070701"
    BadHeader,
    /// a header field is not 8 hex digits
    BadNumber,
    /// a name or data runs past the end
    Truncated,
    /// no "TRAILER!!!" entry
    NoTrailer,
}

const HDR: usize = 110;
const S_IFMT: u32 = 0o170000;
const S_IFREG: u32 = 0o100000;
const S_IFDIR: u32 = 0o040000;

fn hex8(b: &[u8]) -> Result<u32, Error> {
    let mut v: u32 = 0;
    for &c in b {
        let d = match c {
            b'0'..=b'9' => c - b'0',
            b'a'..=b'f' => c - b'a' + 10,
            b'A'..=b'F' => c - b'A' + 10,
            _ => return Err(Error::BadNumber),
        };
        v = (v << 4) | d as u32;
    }
    Ok(v)
}

fn pad4(n: usize) -> Option<usize> {
    n.checked_add(3).map(|x| x & !3)
}

/// One archive entry, as it lies in the bytes.
struct Raw<'a> {
    idx: usize,
    name: &'a [u8],
    mode: u32,
    uid: u32,
    gid: u32,
    mtime: u64,
    data: &'a [u8],
}

/// Walk the archive: calls `f` with each entry until it returns Some, or the trailer.
fn walk<'a, T>(ar: &'a [u8], mut f: impl FnMut(&Raw<'a>) -> Option<T>) -> Result<Option<T>, Error> {
    let mut at = 0usize;
    let mut idx = 0usize;
    loop {
        let h = ar.get(at..at.checked_add(HDR).ok_or(Error::Truncated)?).ok_or(Error::BadHeader)?;
        if &h[0..6] != b"070701" {
            return Err(Error::BadHeader);
        }
        let mode = hex8(&h[14..22])?;
        let uid = hex8(&h[22..30])?;
        let gid = hex8(&h[30..38])?;
        let mtime = hex8(&h[46..54])? as u64;
        let filesize = hex8(&h[54..62])? as usize;
        let namesize = hex8(&h[94..102])? as usize;
        if namesize == 0 {
            return Err(Error::Truncated);
        }
        let name_start = at + HDR;
        let name_end = name_start.checked_add(namesize).ok_or(Error::Truncated)?;
        let full = ar.get(name_start..name_end).ok_or(Error::Truncated)?;
        let name = &full[..namesize - 1]; // without the NUL
        let data_start = pad4(name_end).ok_or(Error::Truncated)?;
        let data_end = data_start.checked_add(filesize).ok_or(Error::Truncated)?;
        let data = ar.get(data_start..data_end).ok_or(Error::Truncated)?;
        if name == b"TRAILER!!!" {
            return Ok(None);
        }
        idx += 1;
        if let Some(t) = f(&Raw { idx, name, mode, uid, gid, mtime, data }) {
            return Ok(Some(t));
        }
        at = pad4(data_end).ok_or(Error::Truncated)?;
    }
}

/// Check the whole archive once (every header, the trailer), before anything is served from it.
pub fn check(ar: &[u8]) -> Result<usize, Error> {
    let mut n = 0usize;
    match walk(ar, |_| -> Option<()> {
        n += 1;
        None
    }) {
        Ok(None) => Ok(n),
        Ok(Some(())) => Ok(n),
        Err(Error::BadHeader) if n > 0 => Err(Error::NoTrailer),
        Err(e) => Err(e),
    }
}

/// The archive's own name for `path`: no leading "/" or "./", no empty parts, never "..". None if the path tries to
/// leave the bundle or is not a plain path.
pub fn normalise<'o>(path: &[u8], out: &'o mut [u8; 4096]) -> Option<&'o [u8]> {
    let mut n = 0usize;
    for part in path.split(|&c| c == b'/') {
        match part {
            b"" | b"." => continue,
            b".." => return None,
            _ => {
                if part.contains(&0) {
                    return None;
                }
                if n > 0 {
                    *out.get_mut(n)? = b'/';
                    n += 1;
                }
                out.get_mut(n..n + part.len())?.copy_from_slice(part);
                n += part.len();
            }
        }
    }
    Some(&out[..n])
}

/// Look up `path` (already normalised; "" is the bundle's root folder).
pub fn find<'a>(ar: &'a [u8], path: &[u8]) -> Option<Entry<'a>> {
    if path.is_empty() {
        return Some(Entry::Dir);
    }
    let mut implied_dir = false;
    let found = walk(ar, |r| {
        let name = r.name.strip_prefix(b"./").unwrap_or(r.name);
        if name == path {
            return match r.mode & S_IFMT {
                S_IFREG => Some(Some(Entry::File(r.data))),
                S_IFDIR => Some(Some(Entry::Dir)),
                _ => Some(None), // links and devices: present, but never served
            };
        }
        if matches!(r.mode & S_IFMT, S_IFREG | S_IFDIR)
            && name.len() > path.len()
            && name.starts_with(path)
            && name[path.len()] == b'/'
        {
            implied_dir = true;
        }
        None
    })
    .ok()
    .flatten()
    .flatten();
    if found.is_some() {
        found
    } else if implied_dir {
        Some(Entry::Dir)
    } else {
        None
    }
}

/// Look up metadata for `path` (already normalised; "" is the bundle's root folder).
pub fn find_stat(ar: &[u8], path: &[u8]) -> Option<Stat> {
    if path.is_empty() {
        let root_meta = walk(ar, |r| {
            let name = r.name.strip_prefix(b"./").unwrap_or(r.name);
            if name == b"." || name.is_empty() {
                Some((r.uid, r.gid, r.mtime))
            } else {
                None
            }
        })
        .ok()
        .flatten();
        let (uid, gid, mtime) = root_meta.unwrap_or((1000, 1000, 0));
        return Some(Stat { ino: 1, mode: S_IFDIR | 0o755, uid, gid, mtime, size: 0, is_dir: true });
    }
    let mut implied: Option<(u32, u32, u64, usize)> = None;
    let found = walk(ar, |r| {
        let name = r.name.strip_prefix(b"./").unwrap_or(r.name);
        if name == path {
            let kind = r.mode & S_IFMT;
            return match kind {
                S_IFREG => Some(Some(Stat {
                    ino: 100 + r.idx as u64,
                    mode: r.mode,
                    uid: r.uid,
                    gid: r.gid,
                    mtime: r.mtime,
                    size: r.data.len(),
                    is_dir: false,
                })),
                S_IFDIR => Some(Some(Stat {
                    ino: 100 + r.idx as u64,
                    mode: r.mode,
                    uid: r.uid,
                    gid: r.gid,
                    mtime: r.mtime,
                    size: 0,
                    is_dir: true,
                })),
                _ => Some(None),
            };
        }
        if implied.is_none()
            && matches!(r.mode & S_IFMT, S_IFREG | S_IFDIR)
            && name.len() > path.len()
            && name.starts_with(path)
            && name[path.len()] == b'/'
        {
            implied = Some((r.uid, r.gid, r.mtime, r.idx));
        }
        None
    })
    .ok()
    .flatten()
    .flatten();
    if found.is_some() {
        found
    } else if let Some((uid, gid, mtime, idx)) = implied {
        Some(Stat { ino: 100 + idx as u64, mode: S_IFDIR | 0o755, uid, gid, mtime, size: 0, is_dir: true })
    } else {
        None
    }
}

/// Extract the direct child segment under `dir` from an archive entry name, plus whether it is a directory.
fn child_of<'a>(entry_name: &'a [u8], mode: u32, dir: &[u8]) -> Option<(&'a [u8], bool)> {
    if !matches!(mode & S_IFMT, S_IFREG | S_IFDIR) {
        return None;
    }
    let name = entry_name.strip_prefix(b"./").unwrap_or(entry_name);
    if name.is_empty() || name == b"." {
        return None;
    }
    let rest = if dir.is_empty() {
        name
    } else {
        name.strip_prefix(dir)?.strip_prefix(b"/")?
    };
    if rest.is_empty() {
        return None;
    }
    let (child, has_slash) = match rest.iter().position(|&c| c == b'/') {
        Some(i) => (&rest[..i], true),
        None => (rest, false),
    };
    if dir.is_empty() && matches!(child, b"tmp" | b"work" | b"daraja") {
        return None;
    }
    let is_dir = has_slash || (mode & S_IFMT) == S_IFDIR;
    Some((child, is_dir))
}

/// Return the `nth` unique direct child under `dir`: `(name, is_dir, inode)`.
pub fn dir_nth<'a>(ar: &'a [u8], dir: &[u8], nth: usize) -> Option<(&'a [u8], bool, u64)> {
    let mut seen = 0usize;
    walk(ar, |r| {
        let (child, is_dir) = child_of(r.name, r.mode, dir)?;
        // check if an earlier entry already emitted this child name
        let dup = walk(ar, |prev| {
            if prev.idx >= r.idx {
                return Some(false);
            }
            match child_of(prev.name, prev.mode, dir) {
                Some((c, _)) if c == child => Some(true),
                _ => None,
            }
        })
        .ok()
        .flatten()
        .unwrap_or(false);
        if dup {
            return None;
        }
        if seen == nth {
            return Some((child, is_dir, 100 + r.idx as u64));
        }
        seen += 1;
        None
    })
    .ok()
    .flatten()
}

#[cfg(test)]
mod tests {
    extern crate std;
    use super::*;
    use std::vec::Vec;

    fn entry(out: &mut Vec<u8>, name: &str, mode: u32, data: &[u8]) {
        let namesize = name.len() + 1;
        let h = std::format!(
            "070701{:08x}{:08x}{:08x}{:08x}{:08x}{:08x}{:08x}{:08x}{:08x}{:08x}{:08x}{:08x}{:08x}",
            1, mode, 0, 0, 1, 0, data.len(), 0, 0, 0, 0, namesize, 0
        );
        out.extend_from_slice(h.as_bytes());
        out.extend_from_slice(name.as_bytes());
        out.push(0);
        while out.len() % 4 != 0 {
            out.push(0);
        }
        out.extend_from_slice(data);
        while out.len() % 4 != 0 {
            out.push(0);
        }
    }
    fn bundle() -> Vec<u8> {
        let mut a = Vec::new();
        entry(&mut a, ".", 0o040755, b"");
        entry(&mut a, "data", 0o040755, b"");
        entry(&mut a, "data/greeting.txt", 0o100644, b"Habari\n");
        entry(&mut a, "hello0", 0o100755, b"\x7fELF...");
        entry(&mut a, "link", 0o120777, b"data/greeting.txt");
        entry(&mut a, "TRAILER!!!", 0, b"");
        a
    }
    fn norm(p: &str) -> Option<Vec<u8>> {
        let mut b = [0u8; 4096];
        normalise(p.as_bytes(), &mut b).map(|s| s.to_vec())
    }

    #[test]
    fn reads_files_and_folders() {
        let a = bundle();
        assert_eq!(check(&a), Ok(5));
        assert_eq!(find(&a, b"data/greeting.txt"), Some(Entry::File(b"Habari\n")));
        assert_eq!(find(&a, b"data"), Some(Entry::Dir));
        assert_eq!(find(&a, b""), Some(Entry::Dir));
        assert_eq!(find(&a, b"missing"), None);
        assert_eq!(find(&a, b"link"), None); // a symbolic link is never followed or served
    }

    #[test]
    fn paths_never_leave_the_bundle() {
        assert_eq!(norm("/data//./greeting.txt").as_deref(), Some(&b"data/greeting.txt"[..]));
        assert_eq!(norm("./hello0").as_deref(), Some(&b"hello0"[..]));
        assert_eq!(norm("/").as_deref(), Some(&b""[..]));
        assert_eq!(norm("data/../../etc/passwd"), None);
        assert_eq!(norm(".."), None);
    }

    #[test]
    fn refuses_broken_archives() {
        let a = bundle();
        assert_eq!(check(&a[..50]), Err(Error::BadHeader));
        let mut b = a.clone();
        b[0] = b'1';
        assert_eq!(check(&b), Err(Error::BadHeader));
        let mut c = a.clone();
        c[60] = b'z'; // inside the first header's filesize field
        assert_eq!(check(&c), Err(Error::BadNumber));
        let cut = a.len() - 120; // the trailer gone
        assert!(check(&a[..cut]).is_err());
    }

    #[test]
    fn mutations_never_panic() {
        let a = bundle();
        let mut x: u64 = 0x2545_F491_4F6C_DD1D;
        for _ in 0..100_000 {
            let mut b = a.clone();
            for _ in 0..3 {
                x ^= x << 13;
                x ^= x >> 7;
                x ^= x << 17;
                let i = (x % b.len() as u64) as usize;
                b[i] = (x >> 32) as u8;
            }
            let _ = check(&b);
            let _ = find(&b, b"data/greeting.txt");
        }
    }
}
