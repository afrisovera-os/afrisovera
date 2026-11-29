//! The Nia permission list: the names, their bits, and the reader of an `afri.permissions` section (AFR-0003 section
//! 6). One source for both interpreters (OS_REQUESTS item 9, the architect's Q1): the kernel's nia.rs has it as its
//! submodule `perms`, and userland/niavm includes this same file by `#[path]`. No allocation and no kernel calls, so
//! it builds in both. Every read is bounds-checked: a malformed section is refused, never a panic.

pub const CAP_PRINT: u32 = 1 << 0; // host "print"(i32)
pub const CAP_PUTC: u32 = 1 << 1; // host "putc"(i32)
pub const CAP_DRAW: u32 = 1 << 2; // host window/draw functions
pub const CAP_FILE: u32 = 1 << 3; // host filesystem functions
pub const CAP_TIME: u32 = 1 << 4; // host clock
pub const CAP_INPUT: u32 = 1 << 5; // host keyboard input
pub const CAP_AI: u32 = 1 << 6; // host on-device AI (Asili AI)
pub const CAP_VOICE: u32 = 1 << 7; // host voice / text-to-speech (Asili Voice)
pub const CAP_NET: u32 = 1 << 8; // host networking (virtio-net: ping / DNS)
pub const CAP_RANDOM: u32 = 1 << 9; // host random number generator
pub const CAP_AUDIO: u32 = 1 << 10; // host sound stream (N-A1a): bundled and manifest apps only, never CAP_SIDELOAD

/// Every permission name and its bit, exact bytes, in the order the ABI doc lists them.
pub const NAMES: [(&[u8], u32); 11] = [
    (b"print", CAP_PRINT),
    (b"putc", CAP_PUTC),
    (b"draw", CAP_DRAW),
    (b"file", CAP_FILE),
    (b"time", CAP_TIME),
    (b"input", CAP_INPUT),
    (b"ai", CAP_AI),
    (b"voice", CAP_VOICE),
    (b"net", CAP_NET),
    (b"random", CAP_RANDOM),
    (b"audio", CAP_AUDIO),
];

/// Most names an `afri.permissions` section may hold.
pub const MAX_PERMS: usize = 16;

/// The capability bit for one permission name, exact bytes. An unknown name gives None and the module is refused
/// (fail closed): a newer app asking for a permission this kernel does not know will not load here.
pub fn perm_bit(name: &[u8]) -> Option<u32> {
    NAMES.iter().find(|(n, _)| *n == name).map(|(_, b)| *b)
}

/// Why a section was refused (the caller prints its own line).
pub enum ListError<'a> {
    /// empty, a name running past the section, or bytes left over
    Bad,
    /// more than MAX_PERMS names
    TooMany,
    /// a name this kernel does not know (fail closed)
    Unknown(&'a [u8]),
}

/// A uleb at `*c` within `b`, bounds-checked; None when it runs off the end or is absurdly long.
fn uleb(b: &[u8], c: &mut usize) -> Option<usize> {
    let mut r = 0usize;
    let mut s = 0u32;
    loop {
        let byte = *b.get(*c)?;
        *c += 1;
        r |= ((byte & 0x7f) as usize).checked_shl(s)?;
        if byte & 0x80 == 0 {
            return Some(r);
        }
        s += 7;
        if s >= usize::BITS {
            return None;
        }
    }
}

/// One name (a uleb length, then that many bytes) at `*c`, which must end inside `b`.
fn name<'a>(b: &'a [u8], c: &mut usize) -> Option<&'a [u8]> {
    let n = uleb(b, c)?;
    let stop = c.checked_add(n)?;
    let s = b.get(*c..stop)?;
    *c = stop;
    Some(s)
}

/// The asked mask from an `afri.permissions` section's body: the bytes after the section's own name, to its end.
/// A count, then that many names, and nothing after them.
pub fn read_list(body: &[u8]) -> Result<u32, ListError<'_>> {
    let mut c = 0usize;
    let cnt = uleb(body, &mut c).ok_or(ListError::Bad)?;
    if cnt > MAX_PERMS {
        return Err(ListError::TooMany);
    }
    let mut asked = 0u32;
    for _ in 0..cnt {
        let pn = name(body, &mut c).ok_or(ListError::Bad)?;
        asked |= perm_bit(pn).ok_or(ListError::Unknown(pn))?;
    }
    if c != body.len() {
        return Err(ListError::Bad);
    }
    Ok(asked)
}

/// The smallest `afri.memory` cap and its step: 4 KiB (OS_REQUESTS item 12, Nia Strict step 2).
pub const MEM_CAP_STEP: usize = 4096;
/// The largest `afri.memory` cap: Nia's one 64 KiB page.
pub const MEM_CAP_MAX: usize = 65536;

/// Why an `afri.memory` section was refused (the caller prints its own line).
pub enum CapError {
    /// empty, a uleb longer than 5 bytes, or bytes after it
    Bad,
    /// not a multiple of 4 KiB, or outside 4 to 64 KiB
    OffGrid,
}

/// The cap in bytes from an `afri.memory` section's body: one uleb of at most 5 bytes and nothing after it, a
/// multiple of 4 KiB from 4 to 64 KiB. Bounds-checked: a malformed body is refused, never a panic.
pub fn read_memory_cap(body: &[u8]) -> Result<usize, CapError> {
    let mut v = 0u64;
    let mut i = 0usize;
    loop {
        let byte = *body.get(i).ok_or(CapError::Bad)?;
        v |= ((byte & 0x7f) as u64) << (7 * i);
        i += 1;
        if byte & 0x80 == 0 {
            break;
        }
        if i == 5 {
            return Err(CapError::Bad);
        }
    }
    if i != body.len() {
        return Err(CapError::Bad);
    }
    if v == 0 || v % MEM_CAP_STEP as u64 != 0 || v > MEM_CAP_MAX as u64 {
        return Err(CapError::OffGrid);
    }
    Ok(v as usize)
}
