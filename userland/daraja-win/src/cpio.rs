//! Clean-room cpio "newc" bundle reader and path normaliser for `daraja-win`.
//! Written from GNU cpio "newc" format manual and Microsoft Learn Win32 path documentation (clean-room).

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Entry<'a> {
    File(&'a [u8]),
    Dir,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    BadHeader,
    BadNumber,
    Truncated,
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

struct Raw<'a> {
    name: &'a [u8],
    mode: u32,
    data: &'a [u8],
}

fn walk<'a, T>(ar: &'a [u8], mut f: impl FnMut(&Raw<'a>) -> Option<T>) -> Result<Option<T>, Error> {
    let mut at = 0usize;
    loop {
        let h = ar.get(at..at.checked_add(HDR).ok_or(Error::Truncated)?).ok_or(Error::BadHeader)?;
        if &h[0..6] != b"070701" {
            return Err(Error::BadHeader);
        }
        let mode = hex8(&h[14..22])?;
        let filesize = hex8(&h[54..62])? as usize;
        let namesize = hex8(&h[94..102])? as usize;
        if namesize == 0 {
            return Err(Error::Truncated);
        }
        let name_start = at + HDR;
        let name_end = name_start.checked_add(namesize).ok_or(Error::Truncated)?;
        let full = ar.get(name_start..name_end).ok_or(Error::Truncated)?;
        let name = &full[..namesize - 1];
        let data_start = pad4(name_end).ok_or(Error::Truncated)?;
        let data_end = data_start.checked_add(filesize).ok_or(Error::Truncated)?;
        let data = ar.get(data_start..data_end).ok_or(Error::Truncated)?;
        if name == b"TRAILER!!!" {
            return Ok(None);
        }
        if let Some(t) = f(&Raw { name, mode, data }) {
            return Ok(Some(t));
        }
        at = pad4(data_end).ok_or(Error::Truncated)?;
    }
}

pub fn check(ar: &[u8]) -> Result<(), Error> {
    let mut count = 0usize;
    match walk(ar, |_| -> Option<()> {
        count += 1;
        None
    }) {
        Ok(_) => Ok(()),
        Err(Error::BadHeader) if count > 0 => Err(Error::NoTrailer),
        Err(e) => Err(e),
    }
}

/// Normalise a `/` -separated path: no leading `/`, no empty parts, no `.`, and `..` returns `None`.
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
                _ => Some(None),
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
