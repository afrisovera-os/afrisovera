//! afri-elf: a strict reader for static, static-PIE, and dynamic x86-64 ELF executables, for the Daraja Linux bridge.
//!
//! The bridge (userland/daraja-linux) loads a Linux program into its foreign process; the kernel never reads the file
//! (AFR-0001 7.7). This crate turns the file's bytes into a plan: which file bytes go to which addresses with which
//! permissions, where to start, what the program's start-up needs to be told (its program headers and its
//! thread-local storage template), and an optional program interpreter path (`PT_INTERP`) for stage L2a. Anything it
//! does not understand, or that would break a rule of ours, is refused with a named reason; it never guesses.
//!
//! Scope (stage 0 through L2a): 64-bit, little-endian, x86-64, `ET_EXEC` (linked at fixed addresses, bias 0) and
//! `ET_DYN` (rebased at a caller-chosen page-aligned bias, static-PIE or dynamic with `PT_INTERP`).
//!
//! Our rules on top of the format:
//! - every segment lies inside the caller's area and below the x86-64 canonical user VA limit (`1 << 47`);
//! - write and execute never together (W^X), on a segment and on the stack (`PT_GNU_STACK`);
//! - two loadable segments never share a page, since one page cannot carry two sets of permissions;
//! - the entry point is inside an executable segment;
//! - at most one `PT_INTERP` header, strictly NUL-terminated, no control bytes or traversal (`..`) or backslash;
//! - all arithmetic is checked: a size or offset that would overflow is refused, never wrapped.
//!
//! Written from:
//! - System V Application Binary Interface (gABI), chapter 4 "Object Files" (ELF header, e_ident) and chapter 5
//!   "Program Loading and Dynamic Linking" (program header, segment types, p_align, the PT_LOAD rules);
//! - System V AMD64 ABI (psABI), section 3.4 "Process Initialization" (auxiliary vector, AT_PHDR, AT_BASE) and
//!   chapter 5 (EM_X86_64, the 4 KiB page);
//! - the GNU extensions' published values (PT_GNU_STACK 0x6474e551, PT_GNU_RELRO 0x6474e552, PT_GNU_PROPERTY
//!   0x6474e553) from the gABI's OS-specific range documentation.
//!
//! No Linux kernel or C library source was read (the clean-room rule, ARCHITECT_REVIEWS 14 Nov 2026).

#![no_std]
#![forbid(unsafe_code)]

use core::ops::Range;

/// The page size of x86-64 (psABI): mappings are made in whole pages.
pub const PAGE: u64 = 4096;
/// At most this many loadable segments (static and dynamic programs have two to six).
pub const MAX_LOAD: usize = 8;
/// At most this many program headers are read.
pub const MAX_PHNUM: u16 = 32;
/// Maximum byte length of `PT_INTERP` (including trailing NUL).
pub const MAX_INTERP: usize = 128;
/// Maximum number of `Elf64_Dyn` entries inspected in `PT_DYNAMIC` (Stage L2b).
pub const MAX_DYN_ENTRIES: usize = 256;
/// Maximum number of `DT_NEEDED` shared library entries per ELF (Stage L2b).
pub const MAX_NEEDED: usize = 16;
/// Canonical lower-half user virtual address limit on x86-64 (4-level paging, `1 << 47`).
pub const CANONICAL_USER_END: u64 = 0x0000_8000_0000_0000;

const EHDR_SIZE: usize = 64;
const PHDR_SIZE: usize = 56;

const ET_EXEC: u16 = 2;
const ET_DYN: u16 = 3;
const EM_X86_64: u16 = 62;

const PT_LOAD: u32 = 1;
const PT_DYNAMIC: u32 = 2;
const PT_INTERP: u32 = 3;
const PT_PHDR: u32 = 6;
const PT_TLS: u32 = 7;
const PT_GNU_STACK: u32 = 0x6474_e551;

const DT_NULL: i64 = 0;
const DT_NEEDED: i64 = 1;
const DT_STRTAB: i64 = 5;
const DT_STRSZ: i64 = 10;

/// Segment permission bits (p_flags).
pub const PF_X: u32 = 1;
pub const PF_W: u32 = 2;
pub const PF_R: u32 = 4;

/// Executable ELF kind accepted by `afri-elf`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ElfType {
    Exec,
    Dyn,
}

/// Why a file was refused. Each names one rule.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    /// shorter than an ELF header
    TooShort,
    /// not starting with 0x7F 'E' 'L' 'F'
    BadMagic,
    /// not ELFCLASS64
    Not64Bit,
    /// not ELFDATA2LSB
    NotLittleEndian,
    /// e_ident[EI_VERSION] or e_version is not 1
    BadVersion,
    /// an OS ABI other than System V (0) or GNU/Linux (3)
    BadOsAbi,
    /// e_machine is not EM_X86_64
    NotX86_64,
    /// ET_DYN: position-independent, needs relocation (`parse` requires static ET_EXEC)
    PositionIndependent,
    /// neither ET_EXEC nor ET_DYN (an object file, a core file)
    NotExecutable,
    /// e_ehsize or e_phentsize is not the 64-bit size
    BadHeaderSize,
    /// no program headers, or more than MAX_PHNUM
    BadPhnum,
    /// the program header table is not inside the file
    PhdrsOutsideFile,
    /// PT_INTERP: the program needs a dynamic loader (`parse` requires static ET_EXEC)
    NeedsInterpreter,
    /// PT_DYNAMIC: dynamic linking information (`parse` requires static ET_EXEC)
    Dynamic,
    /// invalid rebase bias (non-zero for ET_EXEC, or zero/unaligned for ET_DYN, or invalid area)
    BadBias,
    /// malformed or unsafe PT_INTERP header (duplicate, missing NUL, control chars, traversal, empty segment)
    BadInterp,
    /// more than MAX_LOAD loadable segments
    TooManySegments,
    /// no loadable segment at all
    NoSegments,
    /// p_filesz is larger than p_memsz
    FileSizeOverMemSize,
    /// a segment's bytes are not inside the file
    SegmentOutsideFile,
    /// p_align is not 0, 1 or a power of two at least the page size, or p_vaddr and p_offset disagree modulo it
    BadAlignment,
    /// a segment, the TLS template or the header table would wrap around the address space
    Overflow,
    /// a segment starts below the allowed area (a program linked at fixed low addresses, such as Linux's 0x400000)
    OutsideArea,
    /// a segment ends above the allowed area
    AboveArea,
    /// a loadable segment of no size (p_memsz 0)
    EmptySegment,
    /// a segment both writable and executable (W^X)
    WriteAndExecute,
    /// an executable stack was asked for (PT_GNU_STACK with PF_X)
    ExecutableStack,
    /// loadable segments not in ascending address order (the gABI requires it)
    Unordered,
    /// two loadable segments touch the same page
    SharedPage,
    /// the entry point is not inside an executable segment
    EntryNotExecutable,
    /// the program headers are not in any loaded segment and there is no PT_PHDR (AT_PHDR cannot be given)
    PhdrsNotLoaded,
    /// more than one PT_TLS, or a TLS template outside the loaded segments, or a bad TLS alignment
    BadTls,
    /// malformed, overflowing, or unsafe PT_DYNAMIC / DT_STRTAB / DT_NEEDED table (Stage L2b)
    BadDynamic,
}

/// One loadable segment, as the bridge maps it: `memsz` bytes from `vaddr`, the first `filesz` of them copied from
/// the file at `offset`, the rest zero.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub struct Segment {
    pub vaddr: u64,
    pub memsz: u64,
    pub offset: u64,
    pub filesz: u64,
    /// PF_R, PF_W, PF_X
    pub flags: u32,
}

impl Segment {
    /// The whole pages the segment touches.
    pub fn pages(&self) -> Range<u64> {
        let start = self.vaddr & !(PAGE - 1);
        // checked when parsed: vaddr + memsz does not overflow, and rounding up stays inside the area
        let end = (self.vaddr + self.memsz + PAGE - 1) & !(PAGE - 1);
        start..end
    }
}

/// The thread-local storage template (PT_TLS): what the C library copies into each thread's block.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Tls {
    pub vaddr: u64,
    pub filesz: u64,
    pub memsz: u64,
    pub align: u64,
}

/// What the bridge needs to load and start the program.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Image {
    pub etype: ElfType,
    pub entry: u64,
    pub load_bias: u64,
    segments: [Segment; MAX_LOAD],
    count: usize,
    /// for the auxiliary vector: AT_PHDR (where the program headers are in memory), AT_PHENT, AT_PHNUM
    pub phdr_vaddr: u64,
    pub phent: u64,
    pub phnum: u64,
    pub tls: Option<Tls>,
    pub has_dynamic: bool,
    pub dynamic_vaddr: u64,
    pub dynamic_offset: u64,
    pub dynamic_filesz: u64,
    interp: [u8; MAX_INTERP],
    interp_len: usize,
}

impl Image {
    /// The loadable segments, in ascending address order.
    pub fn segments(&self) -> &[Segment] {
        &self.segments[..self.count]
    }

    /// Normalised `PT_INTERP` path (without leading `/` or trailing NUL), if present.
    pub fn interp(&self) -> Option<&[u8]> {
        if self.interp_len == 0 {
            None
        } else {
            Some(&self.interp[..self.interp_len])
        }
    }
}

/// Returns `true` when `file` has an ELF64 header with `e_type == ET_DYN`.
pub fn is_dyn(file: &[u8]) -> bool {
    file.len() >= 18 && u16_at(file, 16) == ET_DYN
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
fn i64_at(b: &[u8], at: usize) -> i64 {
    let mut x = [0u8; 8];
    x.copy_from_slice(&b[at..at + 8]);
    i64::from_le_bytes(x)
}

fn parse_interp(raw: &[u8], out: &mut [u8; MAX_INTERP]) -> Result<usize, Error> {
    let Some(&0) = raw.last() else {
        return Err(Error::BadInterp);
    };
    let body = &raw[..raw.len() - 1];
    if body.is_empty() {
        return Err(Error::BadInterp);
    }
    if body.iter().any(|&b| b == 0 || b == b'\\' || b < 0x20 || b == 0x7F) {
        return Err(Error::BadInterp);
    }
    if core::str::from_utf8(body).is_err() {
        return Err(Error::BadInterp);
    }
    let trimmed = body.strip_prefix(b"/").unwrap_or(body);
    if trimmed.is_empty() {
        return Err(Error::BadInterp);
    }
    for seg in trimmed.split(|&b| b == b'/') {
        if seg.is_empty() || seg == b"." || seg == b".." {
            return Err(Error::BadInterp);
        }
    }
    out[..trimmed.len()].copy_from_slice(trimmed);
    Ok(trimmed.len())
}

/// Read `file` as a static x86-64 executable whose segments must all lie inside `area`.
pub fn parse(file: &[u8], area: Range<u64>) -> Result<Image, Error> {
    parse_inner(file, area, 0, false, true)
}

/// Read `file` as a static `ET_EXEC` (`bias == 0`) or rebased `ET_DYN` (`bias > 0`, page-aligned) executable
/// whose rebased segments must all lie inside `area` and below `CANONICAL_USER_END`.
pub fn parse_rebased(file: &[u8], area: Range<u64>, bias: u64) -> Result<Image, Error> {
    parse_inner(file, area, bias, true, true)
}

/// Read `file` as a rebased `ET_DYN` shared object (`bias > 0`, page-aligned), permitting `e_entry == 0`
/// emitted by `-shared -z separate-code` (`--rosegment`) toolchains when `PT_LOAD[0]` is non-executable.
pub fn parse_rebased_shared(file: &[u8], area: Range<u64>, bias: u64) -> Result<Image, Error> {
    if bias == 0 {
        return Err(Error::BadBias);
    }
    parse_inner(file, area, bias, true, false)
}

fn parse_inner(file: &[u8], area: Range<u64>, bias: u64, allow_dyn: bool, require_exec_entry: bool) -> Result<Image, Error> {
    if area.start >= area.end || area.end > CANONICAL_USER_END {
        return Err(if area.end > CANONICAL_USER_END { Error::AboveArea } else { Error::BadBias });
    }
    if file.len() < EHDR_SIZE {
        return Err(Error::TooShort);
    }
    if file[0..4] != [0x7F, b'E', b'L', b'F'] {
        return Err(Error::BadMagic);
    }
    if file[4] != 2 {
        return Err(Error::Not64Bit);
    }
    if file[5] != 1 {
        return Err(Error::NotLittleEndian);
    }
    if file[6] != 1 {
        return Err(Error::BadVersion);
    }
    if file[7] != 0 && file[7] != 3 {
        return Err(Error::BadOsAbi);
    }
    let etype = match u16_at(file, 16) {
        ET_EXEC => {
            if allow_dyn && bias != 0 {
                return Err(Error::BadBias);
            }
            ElfType::Exec
        }
        ET_DYN => {
            if !allow_dyn {
                return Err(Error::PositionIndependent);
            }
            if bias == 0 || bias % PAGE != 0 || bias >= area.end {
                return Err(Error::BadBias);
            }
            ElfType::Dyn
        }
        _ => return Err(Error::NotExecutable),
    };
    if u16_at(file, 18) != EM_X86_64 {
        return Err(Error::NotX86_64);
    }
    if u32_at(file, 20) != 1 {
        return Err(Error::BadVersion);
    }
    let raw_entry = u64_at(file, 24);
    let entry = raw_entry.checked_add(bias).ok_or(Error::Overflow)?;
    let phoff = u64_at(file, 32);
    if u16_at(file, 52) as usize != EHDR_SIZE || u16_at(file, 54) as usize != PHDR_SIZE {
        return Err(Error::BadHeaderSize);
    }
    let phnum = u16_at(file, 56);
    if phnum == 0 || phnum > MAX_PHNUM {
        return Err(Error::BadPhnum);
    }
    let table_len = phnum as u64 * PHDR_SIZE as u64;
    let table_end = phoff.checked_add(table_len).ok_or(Error::Overflow)?;
    if table_end > file.len() as u64 {
        return Err(Error::PhdrsOutsideFile);
    }

    let mut img = Image {
        etype,
        entry,
        load_bias: bias,
        segments: [Segment::default(); MAX_LOAD],
        count: 0,
        phdr_vaddr: 0,
        phent: PHDR_SIZE as u64,
        phnum: phnum as u64,
        tls: None,
        has_dynamic: false,
        dynamic_vaddr: 0,
        dynamic_offset: 0,
        dynamic_filesz: 0,
        interp: [0u8; MAX_INTERP],
        interp_len: 0,
    };
    let mut pt_phdr: Option<u64> = None;
    for i in 0..phnum as usize {
        let at = phoff as usize + i * PHDR_SIZE;
        let p_type = u32_at(file, at);
        let p_flags = u32_at(file, at + 4);
        let p_offset = u64_at(file, at + 8);
        let p_vaddr = u64_at(file, at + 16);
        let p_filesz = u64_at(file, at + 32);
        let p_memsz = u64_at(file, at + 40);
        let p_align = u64_at(file, at + 48);
        match p_type {
            PT_INTERP => {
                if !allow_dyn {
                    return Err(Error::NeedsInterpreter);
                }
                if img.interp_len != 0 || p_filesz < 2 || p_filesz > MAX_INTERP as u64 {
                    return Err(Error::BadInterp);
                }
                let end = p_offset.checked_add(p_filesz).ok_or(Error::Overflow)?;
                if end > file.len() as u64 {
                    return Err(Error::SegmentOutsideFile);
                }
                img.interp_len = parse_interp(&file[p_offset as usize..end as usize], &mut img.interp)?;
            }
            PT_DYNAMIC => {
                if !allow_dyn {
                    return Err(Error::Dynamic);
                }
                if img.has_dynamic {
                    return Err(Error::BadDynamic);
                }
                if p_filesz > p_memsz {
                    return Err(Error::FileSizeOverMemSize);
                }
                let end = p_offset.checked_add(p_filesz).ok_or(Error::Overflow)?;
                if end > file.len() as u64 {
                    return Err(Error::SegmentOutsideFile);
                }
                let va = p_vaddr.checked_add(bias).ok_or(Error::Overflow)?;
                img.has_dynamic = true;
                img.dynamic_vaddr = va;
                img.dynamic_offset = p_offset;
                img.dynamic_filesz = p_filesz;
            }
            PT_GNU_STACK => {
                if p_flags & PF_X != 0 {
                    return Err(Error::ExecutableStack);
                }
            }
            PT_PHDR => {
                let va = p_vaddr.checked_add(bias).ok_or(Error::Overflow)?;
                pt_phdr = Some(va);
            }
            PT_TLS => {
                if img.tls.is_some() || p_filesz > p_memsz || (p_align > 1 && !p_align.is_power_of_two()) {
                    return Err(Error::BadTls);
                }
                let va = p_vaddr.checked_add(bias).ok_or(Error::Overflow)?;
                va.checked_add(p_memsz).ok_or(Error::Overflow)?;
                img.tls = Some(Tls { vaddr: va, filesz: p_filesz, memsz: p_memsz, align: p_align.max(1) });
            }
            PT_LOAD => {
                if img.count == MAX_LOAD {
                    return Err(Error::TooManySegments);
                }
                if p_filesz > p_memsz {
                    return Err(Error::FileSizeOverMemSize);
                }
                let file_end = p_offset.checked_add(p_filesz).ok_or(Error::Overflow)?;
                if file_end > file.len() as u64 {
                    return Err(Error::SegmentOutsideFile);
                }
                if p_align > 1 && (!p_align.is_power_of_two() || p_align < PAGE) {
                    return Err(Error::BadAlignment);
                }
                // the gABI: p_vaddr and p_offset agree modulo the alignment; we need it modulo the page at least
                if p_vaddr % PAGE != p_offset % PAGE || (p_align > 1 && p_vaddr % p_align != p_offset % p_align) {
                    return Err(Error::BadAlignment);
                }
                if p_flags & PF_W != 0 && p_flags & PF_X != 0 {
                    return Err(Error::WriteAndExecute);
                }
                let va = p_vaddr.checked_add(bias).ok_or(Error::Overflow)?;
                let end = va.checked_add(p_memsz).ok_or(Error::Overflow)?;
                let end_page = end.checked_add(PAGE - 1).ok_or(Error::Overflow)? & !(PAGE - 1);
                if p_memsz == 0 {
                    return Err(Error::EmptySegment);
                }
                if va < area.start {
                    return Err(Error::OutsideArea);
                }
                if end_page > area.end || end_page > CANONICAL_USER_END {
                    return Err(Error::AboveArea);
                }
                let seg = Segment { vaddr: va, memsz: p_memsz, offset: p_offset, filesz: p_filesz, flags: p_flags };
                if let Some(prev) = img.segments[..img.count].last() {
                    if seg.vaddr < prev.vaddr {
                        return Err(Error::Unordered);
                    }
                    if seg.pages().start < prev.pages().end {
                        return Err(Error::SharedPage);
                    }
                }
                img.segments[img.count] = seg;
                img.count += 1;
            }
            _ => {} // the gABI: a loader ignores segment types it does not use (notes, GNU_RELRO, GNU_PROPERTY)
        }
    }
    if img.count == 0 {
        return Err(Error::NoSegments);
    }
    // a copy of the segment table, so `img` can still be written below
    let table = img.segments;
    let segs = &table[..img.count];
    if (require_exec_entry || raw_entry != 0 || etype != ElfType::Dyn)
        && !segs.iter().any(|s| s.flags & PF_X != 0 && entry >= s.vaddr && entry < s.vaddr + s.memsz)
    {
        return Err(Error::EntryNotExecutable);
    }
    // AT_PHDR: PT_PHDR if present (it must lie in a loaded segment), else the table found through the file offsets
    let in_loaded = |va: u64, len: u64| {
        segs.iter().any(|s| va >= s.vaddr && va.checked_add(len).is_some_and(|e| e <= s.vaddr + s.filesz.min(s.memsz)))
    };
    img.phdr_vaddr = match pt_phdr {
        Some(va) if in_loaded(va, table_len) => va,
        Some(_) => return Err(Error::PhdrsNotLoaded),
        None => segs
            .iter()
            .find(|s| phoff >= s.offset && table_end <= s.offset + s.filesz)
            .map(|s| s.vaddr + (phoff - s.offset))
            .ok_or(Error::PhdrsNotLoaded)?,
    };
    if img.has_dynamic {
        let dyn_ok = segs.iter().any(|s| {
            img.dynamic_vaddr >= s.vaddr
                && img
                    .dynamic_vaddr
                    .checked_add(img.dynamic_filesz)
                    .is_some_and(|e| e <= s.vaddr + s.filesz.min(s.memsz))
                && s.offset + (img.dynamic_vaddr - s.vaddr) == img.dynamic_offset
        });
        if !dyn_ok {
            return Err(Error::BadDynamic);
        }
    }
    if let Some(t) = img.tls {
        if !in_loaded(t.vaddr, t.filesz) {
            return Err(Error::BadTls);
        }
    }
    Ok(img)
}

fn validate_soname(soname: &[u8]) -> Result<(), Error> {
    if soname.is_empty()
        || soname == b"."
        || soname.iter().any(|&b| b == b'/' || b == b'\\' || b < 0x20 || b >= 0x7F)
        || soname.windows(2).any(|w| w == b"..")
    {
        return Err(Error::BadDynamic);
    }
    Ok(())
}

/// Extract validated bare `DT_NEEDED` sonames from `PT_DYNAMIC` into `out` (Stage L2b).
///
/// Enforces `<= MAX_DYN_ENTRIES` (`256`) `Elf64_Dyn` slots, `<= MAX_NEEDED` (`16`) `DT_NEEDED` entries,
/// `DT_STRTAB` + `DT_STRSZ` strictly inside a file-backed `PT_LOAD` segment, NUL termination within `DT_STRSZ`,
/// and bare ASCII sonames (rejecting empty, `/`, `\`, `..`, NUL, control, and non-ASCII bytes).
pub fn dynamic_needed<'a>(file: &'a [u8], img: &Image, out: &mut [&'a [u8]; MAX_NEEDED]) -> Result<usize, Error> {
    if !img.has_dynamic {
        return Ok(0);
    }
    if img.dynamic_filesz % 16 != 0 {
        return Err(Error::BadDynamic);
    }
    let dyn_slots = img.dynamic_filesz / 16;
    if dyn_slots > MAX_DYN_ENTRIES as u64 {
        return Err(Error::BadDynamic);
    }
    let dyn_end = img.dynamic_offset.checked_add(img.dynamic_filesz).ok_or(Error::BadDynamic)?;
    let dyn_bytes = file.get(img.dynamic_offset as usize..dyn_end as usize).ok_or(Error::BadDynamic)?;

    let mut strtab: Option<u64> = None;
    let mut strsz: Option<u64> = None;
    let mut needed_count = 0usize;
    let n_slots = dyn_slots as usize;

    for idx in 0..n_slots {
        let off = idx * 16;
        let tag = i64_at(dyn_bytes, off);
        let val = u64_at(dyn_bytes, off + 8);
        if tag == DT_NULL {
            break;
        }
        match tag {
            DT_NEEDED => {
                needed_count += 1;
                if needed_count > MAX_NEEDED {
                    return Err(Error::BadDynamic);
                }
            }
            DT_STRTAB => {
                if strtab.is_some() {
                    return Err(Error::BadDynamic);
                }
                strtab = Some(val);
            }
            DT_STRSZ => {
                if strsz.is_some() {
                    return Err(Error::BadDynamic);
                }
                strsz = Some(val);
            }
            _ => {}
        }
    }

    if needed_count == 0 {
        return Ok(0);
    }

    let (Some(raw_strtab), Some(raw_strsz)) = (strtab, strsz) else {
        return Err(Error::BadDynamic);
    };
    if raw_strsz == 0 {
        return Err(Error::BadDynamic);
    }
    let strsz_usize = usize::try_from(raw_strsz).map_err(|_| Error::BadDynamic)?;
    let tab_va = raw_strtab.checked_add(img.load_bias).ok_or(Error::BadDynamic)?;
    let tab_end = tab_va.checked_add(raw_strsz).ok_or(Error::BadDynamic)?;

    let seg = img
        .segments()
        .iter()
        .find(|s| tab_va >= s.vaddr && tab_end <= s.vaddr + s.filesz)
        .ok_or(Error::BadDynamic)?;
    let seg_off = (tab_va - seg.vaddr) as usize;
    let file_off = usize::try_from(seg.offset)
        .ok()
        .and_then(|o| o.checked_add(seg_off))
        .ok_or(Error::BadDynamic)?;
    let file_end = file_off.checked_add(strsz_usize).ok_or(Error::BadDynamic)?;
    let strtab_bytes = file.get(file_off..file_end).ok_or(Error::BadDynamic)?;

    let mut out_len = 0usize;
    for idx in 0..n_slots {
        let off = idx * 16;
        let tag = i64_at(dyn_bytes, off);
        let val = u64_at(dyn_bytes, off + 8);
        if tag == DT_NULL {
            break;
        }
        if tag == DT_NEEDED {
            let str_off = usize::try_from(val).map_err(|_| Error::BadDynamic)?;
            let tail = strtab_bytes.get(str_off..).ok_or(Error::BadDynamic)?;
            let nul = tail.iter().position(|&b| b == 0).ok_or(Error::BadDynamic)?;
            let soname = &tail[..nul];
            validate_soname(soname)?;
            out[out_len] = soname;
            out_len += 1;
        }
    }
    Ok(out_len)
}

#[cfg(test)]
mod tests {
    extern crate std;
    use super::*;
    use std::vec::Vec;

    const AREA: Range<u64> = 0x100_0000_0000..0x200_0000_0000;
    const BASE: u64 = 0x100_0040_0000;

    struct Ph {
        ty: u32,
        flags: u32,
        offset: u64,
        vaddr: u64,
        filesz: u64,
        memsz: u64,
        align: u64,
    }

    /// A file: header, program headers right after it (at 64), then `body` bytes up to `len`.
    fn build(etype: u16, entry: u64, phs: &[Ph], len: usize) -> Vec<u8> {
        let mut f = std::vec![0u8; len.max(64 + phs.len() * 56)];
        f[0..4].copy_from_slice(&[0x7F, b'E', b'L', b'F']);
        f[4] = 2;
        f[5] = 1;
        f[6] = 1;
        f[16..18].copy_from_slice(&etype.to_le_bytes());
        f[18..20].copy_from_slice(&EM_X86_64.to_le_bytes());
        f[20..24].copy_from_slice(&1u32.to_le_bytes());
        f[24..32].copy_from_slice(&entry.to_le_bytes());
        f[32..40].copy_from_slice(&64u64.to_le_bytes());
        f[52..54].copy_from_slice(&64u16.to_le_bytes());
        f[54..56].copy_from_slice(&56u16.to_le_bytes());
        f[56..58].copy_from_slice(&(phs.len() as u16).to_le_bytes());
        for (i, p) in phs.iter().enumerate() {
            let a = 64 + i * 56;
            f[a..a + 4].copy_from_slice(&p.ty.to_le_bytes());
            f[a + 4..a + 8].copy_from_slice(&p.flags.to_le_bytes());
            f[a + 8..a + 16].copy_from_slice(&p.offset.to_le_bytes());
            f[a + 16..a + 24].copy_from_slice(&p.vaddr.to_le_bytes());
            f[a + 24..a + 32].copy_from_slice(&p.vaddr.to_le_bytes());
            f[a + 32..a + 40].copy_from_slice(&p.filesz.to_le_bytes());
            f[a + 40..a + 48].copy_from_slice(&p.memsz.to_le_bytes());
            f[a + 48..a + 56].copy_from_slice(&p.align.to_le_bytes());
        }
        f
    }

    /// The shape of a small static musl program: a read-only first segment holding the headers, code, read-only
    /// data, and data plus bss, each on its own pages; a TLS template in the data; a non-executable stack.
    fn good_phs() -> Vec<Ph> {
        std::vec![
            Ph { ty: PT_LOAD, flags: PF_R, offset: 0, vaddr: BASE, filesz: 0x200, memsz: 0x200, align: 0x1000 },
            Ph { ty: PT_LOAD, flags: PF_R | PF_X, offset: 0x1000, vaddr: BASE + 0x1000, filesz: 0x800, memsz: 0x800, align: 0x1000 },
            Ph { ty: PT_LOAD, flags: PF_R, offset: 0x2000, vaddr: BASE + 0x2000, filesz: 0x100, memsz: 0x100, align: 0x1000 },
            Ph { ty: PT_LOAD, flags: PF_R | PF_W, offset: 0x3000, vaddr: BASE + 0x3000, filesz: 0x80, memsz: 0x2400, align: 0x1000 },
            Ph { ty: PT_TLS, flags: PF_R, offset: 0x3000, vaddr: BASE + 0x3000, filesz: 0x10, memsz: 0x20, align: 8 },
            Ph { ty: PT_GNU_STACK, flags: PF_R | PF_W, offset: 0, vaddr: 0, filesz: 0, memsz: 0, align: 16 },
        ]
    }
    fn good() -> Vec<u8> {
        build(ET_EXEC, BASE + 0x1010, &good_phs(), 0x3080)
    }
    fn with(f: impl FnOnce(&mut Vec<Ph>)) -> Result<Image, Error> {
        let mut phs = good_phs();
        f(&mut phs);
        parse(&build(ET_EXEC, BASE + 0x1010, &phs, 0x3080), AREA)
    }

    #[test]
    fn a_good_static_program() {
        let img = parse(&good(), AREA).unwrap();
        assert_eq!(img.entry, BASE + 0x1010);
        assert_eq!(img.segments().len(), 4);
        assert_eq!(img.segments()[3].pages(), BASE + 0x3000..BASE + 0x6000);
        assert_eq!(img.phdr_vaddr, BASE + 64); // the table at file offset 64, inside the first segment
        assert_eq!((img.phent, img.phnum), (56, 6));
        assert_eq!(img.tls, Some(Tls { vaddr: BASE + 0x3000, filesz: 0x10, memsz: 0x20, align: 8 }));
    }

    #[test]
    fn header_refusals() {
        let g = good();
        assert_eq!(parse(&g[..63], AREA), Err(Error::TooShort));
        let m = |i: usize, v: u8| {
            let mut f = g.clone();
            f[i] = v;
            parse(&f, AREA)
        };
        assert_eq!(m(1, b'X'), Err(Error::BadMagic));
        assert_eq!(m(4, 1), Err(Error::Not64Bit));
        assert_eq!(m(5, 2), Err(Error::NotLittleEndian));
        assert_eq!(m(6, 0), Err(Error::BadVersion));
        assert_eq!(m(7, 9), Err(Error::BadOsAbi));
        assert!(m(7, 3).is_ok()); // GNU/Linux OS ABI is fine
        assert_eq!(m(16, 3), Err(Error::PositionIndependent));
        assert_eq!(m(16, 1), Err(Error::NotExecutable));
        assert_eq!(m(18, 183), Err(Error::NotX86_64)); // EM_AARCH64
        assert_eq!(m(20, 2), Err(Error::BadVersion));
        assert_eq!(m(54, 32), Err(Error::BadHeaderSize));
        assert_eq!(m(56, 0), Err(Error::BadPhnum));
        assert_eq!(m(56, 200), Err(Error::BadPhnum));
        let mut f = g.clone();
        f[32..40].copy_from_slice(&(g.len() as u64 - 10).to_le_bytes());
        assert_eq!(parse(&f, AREA), Err(Error::PhdrsOutsideFile));
        f[32..40].copy_from_slice(&u64::MAX.to_le_bytes());
        assert_eq!(parse(&f, AREA), Err(Error::Overflow));
    }

    #[test]
    fn segment_refusals() {
        assert_eq!(with(|p| p[1].flags = PF_R | PF_W | PF_X), Err(Error::WriteAndExecute));
        assert_eq!(with(|p| p[5].flags = PF_R | PF_W | PF_X), Err(Error::ExecutableStack));
        assert_eq!(with(|p| p[3].filesz = 0x3000), Err(Error::FileSizeOverMemSize));
        assert_eq!(with(|p| p[3].offset = 0x4000), Err(Error::SegmentOutsideFile));
        assert_eq!(with(|p| p[2].vaddr = BASE + 0x2008), Err(Error::BadAlignment));
        assert_eq!(with(|p| p[2].align = 0x800), Err(Error::BadAlignment));
        assert_eq!(with(|p| p[2].align = 0x3000), Err(Error::BadAlignment));
        assert_eq!(with(|p| { p[3].vaddr = u64::MAX - 0xFFF; p[3].offset = 0x3000 }), Err(Error::Overflow));
        // below and above the area are told apart, so the bridge names the right cause (the architect, 21 Nov)
        assert_eq!(with(|p| p[3].vaddr = 0x200_0000_0000), Err(Error::AboveArea)); // past the area's end
        assert_eq!(with(|p| { p[3].vaddr = 0x1FF_FFFF_F000; p[3].offset = 0x3000 }), Err(Error::AboveArea)); // ends past it
        assert_eq!(with(|p| p[0].vaddr = 0x40_0000), Err(Error::OutsideArea)); // the usual Linux address: below ours
        assert_eq!(with(|p| { p[2].filesz = 0; p[2].memsz = 0 }), Err(Error::EmptySegment));
        assert_eq!(with(|p| p[2].vaddr = BASE + 0x1000), Err(Error::SharedPage));
        assert_eq!(with(|p| p[2].vaddr = BASE), Err(Error::Unordered));
        assert_eq!(with(|p| p[0].ty = PT_INTERP), Err(Error::NeedsInterpreter));
        assert_eq!(with(|p| p[5].ty = PT_DYNAMIC), Err(Error::Dynamic));
        assert_eq!(with(|p| p[1].flags = PF_R), Err(Error::EntryNotExecutable));
        assert_eq!(with(|p| p[3].memsz = 0), Err(Error::FileSizeOverMemSize));
        assert_eq!(with(|p| for x in p.iter_mut() { x.ty = 0x7000_0000 }), Err(Error::NoSegments));
    }

    #[test]
    fn program_headers_and_tls() {
        // the table not inside any loaded segment, and no PT_PHDR
        assert_eq!(with(|p| { p[0].offset = 0x1000; p[0].vaddr = BASE; p[1].offset = 0x1000 }), Err(Error::PhdrsNotLoaded));
        // an explicit PT_PHDR wins, and must lie in a loaded segment
        let ok = with(|p| p.push(Ph { ty: PT_PHDR, flags: PF_R, offset: 64, vaddr: BASE + 64, filesz: 0, memsz: 0, align: 8 }));
        assert_eq!(ok.unwrap().phdr_vaddr, BASE + 64);
        let bad = with(|p| p.push(Ph { ty: PT_PHDR, flags: PF_R, offset: 64, vaddr: BASE + 0x5000, filesz: 0, memsz: 0, align: 8 }));
        assert_eq!(bad, Err(Error::PhdrsNotLoaded));
        assert_eq!(with(|p| p[4].align = 12), Err(Error::BadTls));
        assert_eq!(with(|p| p[4].vaddr = BASE + 0x5000), Err(Error::BadTls));
        assert_eq!(
            with(|p| p.push(Ph { ty: PT_TLS, flags: PF_R, offset: 0x3000, vaddr: BASE + 0x3000, filesz: 0, memsz: 0, align: 8 })),
            Err(Error::BadTls)
        );
    }

    #[test]
    fn more_than_max_load_segments() {
        let phs: Vec<Ph> = (0..9u64)
            .map(|i| Ph { ty: PT_LOAD, flags: PF_R | PF_X, offset: i * 0x1000, vaddr: BASE + i * 0x1000, filesz: 0x10, memsz: 0x10, align: 0x1000 })
            .collect();
        assert_eq!(parse(&build(ET_EXEC, BASE, &phs, 0x9000), AREA), Err(Error::TooManySegments));
    }

    /// A small fuzz in the unit tests: random byte changes to a good file never panic, and whatever is accepted
    /// keeps every rule (inside the area, W^X, no shared pages, entry executable, segment bytes inside the file).
    #[test]
    fn mutations_never_panic_and_accepted_files_keep_the_rules() {
        let g = good();
        let mut x: u64 = 0x9E37_79B9_7F4A_7C15;
        let mut next = || {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            x
        };
        let mut accepted = 0;
        for _ in 0..200_000 {
            let mut f = g.clone();
            for _ in 0..(next() % 4 + 1) {
                let i = (next() % 400) as usize; // the headers, where the rules live
                f[i] = next() as u8;
            }
            if next() % 16 == 0 {
                let n = (next() % f.len() as u64) as usize;
                f.truncate(n);
            }
            if let Ok(img) = parse(&f, AREA) {
                accepted += 1;
                let segs = img.segments();
                for (k, s) in segs.iter().enumerate() {
                    assert!(s.pages().start >= AREA.start && s.pages().end <= AREA.end);
                    assert!(!(s.flags & PF_W != 0 && s.flags & PF_X != 0));
                    assert!(s.offset + s.filesz <= f.len() as u64);
                    if k > 0 {
                        assert!(segs[k - 1].pages().end <= s.pages().start);
                    }
                }
                assert!(segs.iter().any(|s| s.flags & PF_X != 0 && img.entry >= s.vaddr && img.entry < s.vaddr + s.memsz));
            }
        }
        assert!(accepted > 0, "the mutations should leave some files valid");
    }

    fn dyn_elf(interp: Option<&[u8]>) -> Vec<u8> {
        let mut phs = std::vec![
            Ph { ty: PT_PHDR, flags: PF_R, offset: 64, vaddr: 64, filesz: 56 * 7, memsz: 56 * 7, align: 8 },
            Ph { ty: PT_LOAD, flags: PF_R, offset: 0, vaddr: 0, filesz: 0x400, memsz: 0x400, align: 0x1000 },
            Ph { ty: PT_LOAD, flags: PF_R | PF_X, offset: 0x1000, vaddr: 0x1000, filesz: 0x800, memsz: 0x800, align: 0x1000 },
            Ph { ty: PT_LOAD, flags: PF_R | PF_W, offset: 0x2000, vaddr: 0x2000, filesz: 0x200, memsz: 0x1000, align: 0x1000 },
            Ph { ty: PT_DYNAMIC, flags: PF_R | PF_W, offset: 0x2000, vaddr: 0x2000, filesz: 0x80, memsz: 0x80, align: 8 },
            Ph { ty: PT_GNU_STACK, flags: PF_R | PF_W, offset: 0, vaddr: 0, filesz: 0, memsz: 0, align: 16 },
        ];
        if let Some(ip) = interp {
            phs.insert(
                1,
                Ph { ty: PT_INTERP, flags: PF_R, offset: 0x300, vaddr: 0x300, filesz: ip.len() as u64, memsz: ip.len() as u64, align: 1 },
            );
        }
        let mut f = build(ET_DYN, 0x1020, &phs, 0x2400);
        if let Some(ip) = interp {
            f[0x300..0x300 + ip.len()].copy_from_slice(ip);
        }
        f
    }

    #[test]
    fn rebased_static_pie_and_dynamic_interp() {
        let bias = BASE;
        let spie = dyn_elf(None);
        assert!(is_dyn(&spie));
        assert_eq!(parse(&spie, AREA), Err(Error::PositionIndependent));
        let img = parse_rebased(&spie, AREA, bias).unwrap();
        assert_eq!(img.etype, ElfType::Dyn);
        assert_eq!(img.load_bias, bias);
        assert_eq!(img.entry, bias + 0x1020);
        assert_eq!(img.phdr_vaddr, bias + 64);
        assert!(img.has_dynamic);
        assert_eq!(img.interp(), None);

        let dyn_img = dyn_elf(Some(b"/lib/ld-musl-x86_64.so.1\0"));
        let dimg = parse_rebased(&dyn_img, AREA, bias).unwrap();
        assert_eq!(dimg.etype, ElfType::Dyn);
        assert_eq!(dimg.interp(), Some(&b"lib/ld-musl-x86_64.so.1"[..]));

        // Static ET_EXEC works through parse_rebased with bias == 0.
        let stat = good();
        assert!(!is_dyn(&stat));
        let simg = parse_rebased(&stat, AREA, 0).unwrap();
        assert_eq!(simg.etype, ElfType::Exec);
        assert_eq!(simg.entry, BASE + 0x1010);
        assert_eq!(simg.interp(), None);
    }

    #[test]
    fn interp_and_bias_refusals() {
        let bias = BASE;
        // Bias rules
        assert_eq!(parse_rebased(&good(), AREA, bias), Err(Error::BadBias));
        assert_eq!(parse_rebased(&dyn_elf(None), AREA, 0), Err(Error::BadBias));
        assert_eq!(parse_rebased(&dyn_elf(None), AREA, bias + 1), Err(Error::BadBias));
        assert_eq!(parse_rebased(&dyn_elf(None), 0..CANONICAL_USER_END + 0x1000, bias), Err(Error::AboveArea));

        // Bad PT_INTERP cases
        for bad in [
            &b"\0"[..],
            &b"/\0"[..],
            &b"//lib/ld.so\0"[..],
            &b"/lib//ld.so\0"[..],
            &b"/lib/\0"[..],
            &b"/lib/./ld.so\0"[..],
            &b"/lib/../etc/ld.so\0"[..],
            &b"/lib\\ld.so\0"[..],
            &b"/lib/ld.so"[..],
            &b"/lib/ld\0extra\0"[..],
            &b"/lib/ld\x07.so\0"[..],
            &b"/lib/ld\x7f.so\0"[..],
        ] {
            let f = dyn_elf(Some(bad));
            assert_eq!(parse_rebased(&f, AREA, bias), Err(Error::BadInterp), "bad interp {:?}", bad);
        }

        // Duplicate PT_INTERP refused
        let mut f = dyn_elf(Some(b"/lib/ld-musl-x86_64.so.1\0"));
        let phoff = 64usize;
        let phnum = u16_at(&f, 56) as usize;
        // Overwrite PT_GNU_STACK (last phdr) with a second PT_INTERP
        let last = phoff + (phnum - 1) * PHDR_SIZE;
        let second = phoff + PHDR_SIZE;
        let copy: Vec<u8> = f[second..second + PHDR_SIZE].to_vec();
        f[last..last + PHDR_SIZE].copy_from_slice(&copy);
        assert_eq!(parse_rebased(&f, AREA, bias), Err(Error::BadInterp));
    }

    #[test]
    fn dyn_mutations_never_panic_and_keep_rules() {
        let g = dyn_elf(Some(b"/lib/ld-musl-x86_64.so.1\0"));
        let mut x: u64 = 0x517C_C1B7_2722_0A95;
        let mut next = || {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            x
        };
        let mut accepted = 0;
        for _ in 0..100_000 {
            let mut f = g.clone();
            for _ in 0..(next() % 4 + 1) {
                let i = (next() % 0x340) as usize;
                f[i] = next() as u8;
            }
            if next() % 16 == 0 {
                let n = (next() % f.len() as u64) as usize;
                f.truncate(n);
            }
            if let Ok(img) = parse_rebased(&f, AREA, BASE) {
                accepted += 1;
                if let Some(ip) = img.interp() {
                    assert!(!ip.is_empty() && ip.len() <= MAX_INTERP);
                    assert!(!ip.contains(&0) && !ip.contains(&b'\\'));
                    assert!(!ip.split(|&b| b == b'/').any(|s| s.is_empty() || s == b"." || s == b".."));
                }
                for s in img.segments() {
                    assert!(s.pages().start >= AREA.start && s.pages().end <= AREA.end);
                    assert!(s.pages().end <= CANONICAL_USER_END);
                    assert!(!(s.flags & PF_W != 0 && s.flags & PF_X != 0));
                }
            }
        }
        assert!(accepted > 0, "the dyn mutations should leave some files valid");
    }

    fn dyn_with_entries(entries: &[(i64, u64)], strtab_vaddr: u64, strtab: &[u8]) -> Vec<u8> {
        let dyn_bytes_len = (entries.len() * 16).max(16);
        let dyn_pages = (dyn_bytes_len + 0xFFF) & !0xFFF;
        let str_off = 0x1000usize;
        let str_pages = (strtab.len().max(1) + 0xFFF) & !0xFFF;
        let dyn_off = str_off + str_pages;
        let total = dyn_off + dyn_pages;
        let phs = std::vec![
            Ph { ty: PT_PHDR, flags: PF_R, offset: 64, vaddr: 64, filesz: 56 * 6, memsz: 56 * 6, align: 8 },
            Ph { ty: PT_LOAD, flags: PF_R, offset: 0, vaddr: 0, filesz: 0x400, memsz: 0x400, align: 0x1000 },
            Ph { ty: PT_LOAD, flags: PF_R | PF_X, offset: str_off as u64, vaddr: str_off as u64, filesz: strtab.len().max(0x100) as u64, memsz: strtab.len().max(0x100) as u64, align: 0x1000 },
            Ph { ty: PT_LOAD, flags: PF_R | PF_W, offset: dyn_off as u64, vaddr: dyn_off as u64, filesz: dyn_bytes_len as u64, memsz: dyn_bytes_len as u64, align: 0x1000 },
            Ph { ty: PT_DYNAMIC, flags: PF_R | PF_W, offset: dyn_off as u64, vaddr: dyn_off as u64, filesz: dyn_bytes_len as u64, memsz: dyn_bytes_len as u64, align: 8 },
            Ph { ty: PT_GNU_STACK, flags: PF_R | PF_W, offset: 0, vaddr: 0, filesz: 0, memsz: 0, align: 16 },
        ];
        let mut f = build(ET_DYN, str_off as u64 + 0x10, &phs, total);
        f[str_off..str_off + strtab.len()].copy_from_slice(strtab);
        for (i, &(tag, val)) in entries.iter().enumerate() {
            let at = dyn_off + i * 16;
            f[at..at + 8].copy_from_slice(&tag.to_le_bytes());
            f[at + 8..at + 16].copy_from_slice(&val.to_le_bytes());
        }
        let _ = strtab_vaddr;
        f
    }

    #[test]
    fn dynamic_needed_accepts_valid_sonames_and_empty_needed() {
        let strtab = b"\0liblua.so\0libhelper.so.1\0libc.musl-x86_64.so.1\0";
        let entries = [
            (DT_NEEDED, 1),
            (DT_NEEDED, 11),
            (DT_NEEDED, 26),
            (DT_STRTAB, 0x1000),
            (DT_STRSZ, strtab.len() as u64),
            (DT_NULL, 0),
        ];
        let f = dyn_with_entries(&entries, 0x1000, strtab);
        let img = parse_rebased(&f, AREA, BASE).unwrap();
        let mut out = [&[][..]; MAX_NEEDED];
        let n = dynamic_needed(&f, &img, &mut out).unwrap();
        assert_eq!(n, 3);
        assert_eq!(out[0], b"liblua.so");
        assert_eq!(out[1], b"libhelper.so.1");
        assert_eq!(out[2], b"libc.musl-x86_64.so.1");

        // PT_DYNAMIC with 0 DT_NEEDED entries returns Ok(0) even without DT_STRTAB.
        let empty = dyn_with_entries(&[(DT_NULL, 0)], 0x1000, b"");
        let eimg = parse_rebased(&empty, AREA, BASE).unwrap();
        let mut out_empty = [&[][..]; MAX_NEEDED];
        assert_eq!(dynamic_needed(&empty, &eimg, &mut out_empty), Ok(0));

        // Static ET_EXEC without PT_DYNAMIC returns Ok(0).
        let stat = good();
        let simg = parse(&stat, AREA).unwrap();
        let mut out_stat = [&[][..]; MAX_NEEDED];
        assert_eq!(dynamic_needed(&stat, &simg, &mut out_stat), Ok(0));
    }

    #[test]
    fn dynamic_needed_refuses_bad_strtab_and_out_of_bounds_d_val() {
        let strtab = b"\0libfoo.so\0";

        // Missing DT_STRTAB when DT_NEEDED is present
        let f_no_tab = dyn_with_entries(&[(DT_NEEDED, 1), (DT_STRSZ, 11), (DT_NULL, 0)], 0x1000, strtab);
        let img = parse_rebased(&f_no_tab, AREA, BASE).unwrap();
        let mut out = [&[][..]; MAX_NEEDED];
        assert_eq!(dynamic_needed(&f_no_tab, &img, &mut out), Err(Error::BadDynamic));

        // Missing DT_STRSZ when DT_NEEDED is present
        let f_no_sz = dyn_with_entries(&[(DT_NEEDED, 1), (DT_STRTAB, 0x1000), (DT_NULL, 0)], 0x1000, strtab);
        let img = parse_rebased(&f_no_sz, AREA, BASE).unwrap();
        let mut out = [&[][..]; MAX_NEEDED];
        assert_eq!(dynamic_needed(&f_no_sz, &img, &mut out), Err(Error::BadDynamic));

        // Out-of-file / outside PT_LOAD DT_STRTAB
        let f_oob_tab = dyn_with_entries(
            &[(DT_NEEDED, 1), (DT_STRTAB, 0x9000), (DT_STRSZ, 11), (DT_NULL, 0)],
            0x9000,
            strtab,
        );
        let img = parse_rebased(&f_oob_tab, AREA, BASE).unwrap();
        let mut out = [&[][..]; MAX_NEEDED];
        assert_eq!(dynamic_needed(&f_oob_tab, &img, &mut out), Err(Error::BadDynamic));

        // DT_STRTAB + DT_STRSZ past PT_LOAD filesz
        let f_past_seg = dyn_with_entries(
            &[(DT_NEEDED, 1), (DT_STRTAB, 0x1000), (DT_STRSZ, 0x500), (DT_NULL, 0)],
            0x1000,
            strtab,
        );
        let img = parse_rebased(&f_past_seg, AREA, BASE).unwrap();
        let mut out = [&[][..]; MAX_NEEDED];
        assert_eq!(dynamic_needed(&f_past_seg, &img, &mut out), Err(Error::BadDynamic));

        // Out-of-bounds d_val into DT_STRTAB
        let f_oob_val = dyn_with_entries(
            &[(DT_NEEDED, 100), (DT_STRTAB, 0x1000), (DT_STRSZ, strtab.len() as u64), (DT_NULL, 0)],
            0x1000,
            strtab,
        );
        let img = parse_rebased(&f_oob_val, AREA, BASE).unwrap();
        let mut out = [&[][..]; MAX_NEEDED];
        assert_eq!(dynamic_needed(&f_oob_val, &img, &mut out), Err(Error::BadDynamic));

        // Unterminated soname within DT_STRSZ
        let unterminated = b"\0libfoo.so";
        let f_unterm = dyn_with_entries(
            &[(DT_NEEDED, 1), (DT_STRTAB, 0x1000), (DT_STRSZ, unterminated.len() as u64), (DT_NULL, 0)],
            0x1000,
            unterminated,
        );
        let img = parse_rebased(&f_unterm, AREA, BASE).unwrap();
        let mut out = [&[][..]; MAX_NEEDED];
        assert_eq!(dynamic_needed(&f_unterm, &img, &mut out), Err(Error::BadDynamic));
    }

    #[test]
    fn dynamic_needed_refuses_unsafe_sonames_and_bounds() {
        for bad in [
            &b""[..],
            &b"."[..],
            &b"sub/x.so"[..],
            &b"/lib/x.so"[..],
            &b"lib\\x.so"[..],
            &b".."[..],
            &b"a..b.so"[..],
            &b"lib\x07.so"[..],
            &b"lib\x7f.so"[..],
            &b"lib\x80.so"[..],
        ] {
            let mut st = std::vec![0u8];
            st.extend_from_slice(bad);
            st.push(0);
            let f = dyn_with_entries(
                &[(DT_NEEDED, 1), (DT_STRTAB, 0x1000), (DT_STRSZ, st.len() as u64), (DT_NULL, 0)],
                0x1000,
                &st,
            );
            let img = parse_rebased(&f, AREA, BASE).unwrap();
            let mut out = [&[][..]; MAX_NEEDED];
            assert_eq!(dynamic_needed(&f, &img, &mut out), Err(Error::BadDynamic), "bad soname {:?}", bad);
        }

        // > MAX_NEEDED (17 entries)
        let st = b"\0liba.so\0";
        let mut too_many_needed = std::vec![(DT_NEEDED, 1); MAX_NEEDED + 1];
        too_many_needed.push((DT_STRTAB, 0x1000));
        too_many_needed.push((DT_STRSZ, st.len() as u64));
        too_many_needed.push((DT_NULL, 0));
        let f17 = dyn_with_entries(&too_many_needed, 0x1000, st);
        let img17 = parse_rebased(&f17, AREA, BASE).unwrap();
        let mut out17 = [&[][..]; MAX_NEEDED];
        assert_eq!(dynamic_needed(&f17, &img17, &mut out17), Err(Error::BadDynamic));

        // > MAX_DYN_ENTRIES (257 entries)
        let mut too_many_dyn = std::vec![(1234, 0); MAX_DYN_ENTRIES + 1];
        too_many_dyn[0] = (DT_NEEDED, 1);
        too_many_dyn[1] = (DT_STRTAB, 0x1000);
        too_many_dyn[2] = (DT_STRSZ, st.len() as u64);
        let f257 = dyn_with_entries(&too_many_dyn, 0x1000, st);
        let img257 = parse_rebased(&f257, AREA, BASE).unwrap();
        let mut out257 = [&[][..]; MAX_NEEDED];
        assert_eq!(dynamic_needed(&f257, &img257, &mut out257), Err(Error::BadDynamic));
    }

    #[test]
    fn parse_rebased_shared_accepts_rosegment_zero_entry_and_rejects_bad_entry() {
        let mut f = dyn_with_entries(
            &[(DT_NEEDED, 1), (DT_STRTAB, 0x1000), (DT_STRSZ, 10), (DT_NULL, 0)],
            0x1000,
            b"\0libb.so\0\0",
        );
        // Set e_entry = 0 (lies in PF_R PT_LOAD[0] after rebase, matching gcc -shared -z separate-code).
        f[24..32].copy_from_slice(&0u64.to_le_bytes());
        assert_eq!(parse_rebased(&f, AREA, BASE), Err(Error::EntryNotExecutable));
        let so_img = parse_rebased_shared(&f, AREA, BASE).expect("shared .so with e_entry=0 accepted");
        assert_eq!(so_img.etype, ElfType::Dyn);
        assert_eq!(parse_rebased_shared(&f, AREA, 0), Err(Error::BadBias));

        // Non-zero non-executable entry is still rejected.
        f[24..32].copy_from_slice(&0x100u64.to_le_bytes());
        assert_eq!(parse_rebased_shared(&f, AREA, BASE), Err(Error::EntryNotExecutable));
    }

    #[test]
    fn dynamic_offset_vaddr_mismatch_refused() {
        // Mismatch PT_DYNAMIC offset vs its containing PT_LOAD segment's translated file offset.
        let mut f = dyn_with_entries(&[(DT_NULL, 0)], 0x1000, b"");
        let dyn_ph = 64 + 4 * PHDR_SIZE;
        // Shift p_offset by 16 bytes while leaving p_vaddr unchanged -> Err(Error::BadDynamic).
        let old_off = u64_at(&f, dyn_ph + 8);
        f[dyn_ph + 8..dyn_ph + 16].copy_from_slice(&(old_off + 16).to_le_bytes());
        assert_eq!(parse_rebased(&f, AREA, BASE), Err(Error::BadDynamic));

        // Point PT_DYNAMIC p_vaddr outside any file-backed PT_LOAD -> Err(Error::BadDynamic).
        let mut f2 = dyn_with_entries(&[(DT_NULL, 0)], 0x1000, b"");
        f2[dyn_ph + 16..dyn_ph + 24].copy_from_slice(&0x9000u64.to_le_bytes());
        assert_eq!(parse_rebased(&f2, AREA, BASE), Err(Error::BadDynamic));
    }
}
