//! afri-macho: strict clean-room reader for relocatable 64-bit x86-64 and Universal Mach-O binaries.
//!
//! Written strictly from published Mach-O structure documentation (fat_header, mach_header_64,
//! load_command, segment_command_64, entry_point_command, dylib_command, symtab_command,
//! dyld_info_command, chained fixups header) and the System V AMD64 ABI.
//! Zero Darling, GNUstep, XNU, APSL, or disassembled Apple binary code.
//!
//! Enforces strict W^X, bounded load commands, bounded imports/rebases, non-overlapping mapped
//! page ranges strictly inside the allowed user area, and overflow-checked slice arithmetic.

#![no_std]
#![forbid(unsafe_code)]

use core::ops::Range;

/// Hardware page size (`4 KiB` on Mansa x86-64).
pub const PAGE: u64 = 4096;
/// Alignment used when choosing a base VA for PIE/ET_EXEC Mach-O slices.
pub const SLICE_ALIGN: u64 = 0x1_0000;

pub const MAX_FAT_ARCHS: usize = 16;
pub const MAX_LOAD_CMDS: usize = 64;
pub const MAX_SEGMENTS: usize = 16;
pub const MAX_DYLIBS: usize = 16;
pub const MAX_IMPORTS: usize = 128;
pub const MAX_REBASES: usize = 512;
pub const MAX_SYM_NAME: usize = 96;

pub const FAT_MAGIC: u32 = 0xCAFE_BABE;
pub const FAT_CIGAM: u32 = 0xBEBA_FECA;
pub const MH_MAGIC_64: u32 = 0xFEED_FACF;

pub const CPU_TYPE_X86_64: u32 = 0x0100_0007;
pub const MH_EXECUTE: u32 = 2;
pub const MH_PIE: u32 = 0x0020_0000;

pub const LC_REQ_DYLD: u32 = 0x8000_0000;
pub const LC_SYMTAB: u32 = 0x02;
pub const LC_UNIXTHREAD: u32 = 0x05;
pub const LC_DYSYMTAB: u32 = 0x0B;
pub const LC_LOAD_DYLIB: u32 = 0x0C;
pub const LC_LOAD_WEAK_DYLIB: u32 = 0x18 | LC_REQ_DYLD;
pub const LC_SEGMENT_64: u32 = 0x19;
pub const LC_DYLD_INFO: u32 = 0x22;
pub const LC_DYLD_INFO_ONLY: u32 = 0x22 | LC_REQ_DYLD;
pub const LC_MAIN: u32 = 0x28 | LC_REQ_DYLD;
pub const LC_DYLD_CHAINED_FIXUPS: u32 = 0x34 | LC_REQ_DYLD;

pub const VM_PROT_READ: u8 = 0x01;
pub const VM_PROT_WRITE: u8 = 0x02;
pub const VM_PROT_EXECUTE: u8 = 0x04;

const REBASE_OPCODE_MASK: u8 = 0xF0;
const REBASE_IMM_MASK: u8 = 0x0F;
const BIND_OPCODE_MASK: u8 = 0xF0;
const BIND_IMM_MASK: u8 = 0x0F;

/// Reason a Mach-O or Universal archive was refused.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Error {
    TooShort,
    BadMagic,
    NoX86_64Slice,
    BadFatSlice,
    TooManyFatArchs,
    NotX86_64,
    NotExecutable,
    TooManyLoadCmds,
    BadLoadCmd,
    BadSegment,
    TooManySegments,
    WriteAndExecute,
    OverlappingSegments,
    OutsideArea,
    NoTextSegment,
    NoEntry,
    EntryNotExecutable,
    UnsupportedDylib,
    TooManyDylibs,
    BadFixups,
    TooManyImports,
    TooManyRebases,
    Overflow,
}

/// Segment flags bit matching Mach-O `SG_READ_ONLY` (relro `__DATA_CONST` after dyld binding).
pub const SG_READ_ONLY: u32 = 0x10;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct SegmentPlan {
    pub name: [u8; 16],
    pub vmaddr: u64,
    pub vmsize: u64,
    pub map_va: u64,
    pub map_end: u64,
    pub fileoff: u64,
    pub filesize: u64,
    pub flags: u32,
    pub prot: u8,
}

impl SegmentPlan {
    pub const fn empty() -> Self {
        Self { name: [0; 16], vmaddr: 0, vmsize: 0, map_va: 0, map_end: 0, fileoff: 0, filesize: 0, flags: 0, prot: 0 }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct ImportSpec {
    pub name: [u8; MAX_SYM_NAME],
    pub name_len: u8,
    pub target_va: u64,
    pub addend: i64,
}

impl ImportSpec {
    pub const fn empty() -> Self {
        Self { name: [0; MAX_SYM_NAME], name_len: 0, target_va: 0, addend: 0 }
    }

    pub fn symbol_name(&self) -> &[u8] {
        &self.name[..self.name_len as usize]
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct MachOImage {
    pub slice_off: usize,
    pub slice_len: usize,
    pub is_pie: bool,
    pub text_vmaddr: u64,
    pub slide: i64,
    pub entry_va: u64,
    pub segments: [SegmentPlan; MAX_SEGMENTS],
    pub n_segments: usize,
    pub rebase_vas: [u64; MAX_REBASES],
    pub n_rebases: usize,
    pub imports: [ImportSpec; MAX_IMPORTS],
    pub n_imports: usize,
    pub n_dylibs: usize,
}

impl MachOImage {
    pub const fn empty() -> Self {
        Self {
            slice_off: 0,
            slice_len: 0,
            is_pie: false,
            text_vmaddr: 0,
            slide: 0,
            entry_va: 0,
            segments: [SegmentPlan::empty(); MAX_SEGMENTS],
            n_segments: 0,
            rebase_vas: [0; MAX_REBASES],
            n_rebases: 0,
            imports: [ImportSpec::empty(); MAX_IMPORTS],
            n_imports: 0,
            n_dylibs: 0,
        }
    }
}

fn le16(b: &[u8], o: usize) -> Result<u16, Error> {
    let s = b.get(o..o + 2).ok_or(Error::TooShort)?;
    Ok(u16::from_le_bytes([s[0], s[1]]))
}

fn le32(b: &[u8], o: usize) -> Result<u32, Error> {
    let s = b.get(o..o + 4).ok_or(Error::TooShort)?;
    Ok(u32::from_le_bytes([s[0], s[1], s[2], s[3]]))
}

fn le64(b: &[u8], o: usize) -> Result<u64, Error> {
    let s = b.get(o..o + 8).ok_or(Error::TooShort)?;
    Ok(u64::from_le_bytes([s[0], s[1], s[2], s[3], s[4], s[5], s[6], s[7]]))
}

fn be32(b: &[u8], o: usize) -> Result<u32, Error> {
    let s = b.get(o..o + 4).ok_or(Error::TooShort)?;
    Ok(u32::from_be_bytes([s[0], s[1], s[2], s[3]]))
}

fn page_down(v: u64) -> u64 {
    v & !(PAGE - 1)
}

fn page_up(v: u64) -> Result<u64, Error> {
    v.checked_add(PAGE - 1).map(|x| x & !(PAGE - 1)).ok_or(Error::Overflow)
}

fn align_up_val(v: u64, a: u64) -> Result<u64, Error> {
    v.checked_add(a - 1).map(|x| x & !(a - 1)).ok_or(Error::Overflow)
}

fn extract_x86_64_slice(file: &[u8]) -> Result<(usize, usize), Error> {
    if file.len() < 8 {
        return Err(Error::TooShort);
    }
    let m_be = be32(file, 0)?;
    if m_be == FAT_MAGIC {
        let nfat = be32(file, 4)? as usize;
        if nfat == 0 {
            return Err(Error::NoX86_64Slice);
        }
        if nfat > MAX_FAT_ARCHS {
            return Err(Error::TooManyFatArchs);
        }
        let table_end = 8usize.checked_add(nfat.checked_mul(20).ok_or(Error::Overflow)?).ok_or(Error::Overflow)?;
        if table_end > file.len() {
            return Err(Error::TooShort);
        }
        for k in 0..nfat {
            let e = 8 + k * 20;
            let cputype = be32(file, e)?;
            let offset = be32(file, e + 8)? as usize;
            let size = be32(file, e + 12)? as usize;
            if cputype == CPU_TYPE_X86_64 {
                let end = offset.checked_add(size).ok_or(Error::BadFatSlice)?;
                if end > file.len() || size < 32 {
                    return Err(Error::BadFatSlice);
                }
                return Ok((offset, size));
            }
        }
        return Err(Error::NoX86_64Slice);
    }
    Ok((0, file.len()))
}

fn allowed_dylib(path: &[u8]) -> bool {
    path == b"/usr/lib/libSystem.B.dylib"
        || path == b"/usr/lib/libSystem.dylib"
        || path == b"/usr/lib/libc++.1.dylib"
}

fn read_uleb128(buf: &[u8], pos: &mut usize) -> Result<u64, Error> {
    let mut res = 0u64;
    let mut shift = 0u32;
    for _ in 0..10 {
        let b = *buf.get(*pos).ok_or(Error::BadFixups)?;
        *pos += 1;
        let low = (b & 0x7F) as u64;
        if shift >= 64 {
            return Err(Error::BadFixups);
        }
        let part = low.checked_shl(shift).ok_or(Error::BadFixups)?;
        res |= part;
        if (b & 0x80) == 0 {
            return Ok(res);
        }
        shift += 7;
    }
    Err(Error::BadFixups)
}

fn read_sleb128(buf: &[u8], pos: &mut usize) -> Result<i64, Error> {
    let mut res = 0i64;
    let mut shift = 0u32;
    for _ in 0..10 {
        let b = *buf.get(*pos).ok_or(Error::BadFixups)?;
        *pos += 1;
        if shift >= 64 {
            return Err(Error::BadFixups);
        }
        res |= ((b & 0x7F) as i64).wrapping_shl(shift);
        shift += 7;
        if (b & 0x80) == 0 {
            if shift < 64 && (b & 0x40) != 0 {
                res |= (!0i64).wrapping_shl(shift);
            }
            return Ok(res);
        }
    }
    Err(Error::BadFixups)
}

fn seg_addr(
    segs: &[SegmentPlan],
    orig_map: &[Option<usize>; MAX_LOAD_CMDS],
    idx: u8,
    off: u64,
) -> Result<u64, Error> {
    let mapped = orig_map.get(idx as usize).and_then(|&m| m).ok_or(Error::BadFixups)?;
    let s = segs.get(mapped).ok_or(Error::BadFixups)?;
    if (s.prot & VM_PROT_WRITE) == 0 || (s.prot & VM_PROT_EXECUTE) != 0 {
        return Err(Error::BadFixups);
    }
    let va = s.map_va.checked_add(off).ok_or(Error::Overflow)?;
    let va_end = va.checked_add(8).ok_or(Error::Overflow)?;
    if va_end > s.map_end {
        return Err(Error::BadFixups);
    }
    Ok(va)
}

fn parse_rebase_opcodes(
    ops: &[u8],
    segs: &[SegmentPlan],
    orig_map: &[Option<usize>; MAX_LOAD_CMDS],
    out: &mut [u64; MAX_REBASES],
    count: &mut usize,
) -> Result<(), Error> {
    let mut p = 0usize;
    let mut seg_idx = 0u8;
    let mut seg_off = 0u64;
    let mut rtype = 0u8;
    let mut steps = 0usize;
    while p < ops.len() {
        steps += 1;
        if steps > 4096 {
            return Err(Error::TooManyRebases);
        }
        let op = ops[p];
        p += 1;
        let code = op & REBASE_OPCODE_MASK;
        let imm = op & REBASE_IMM_MASK;
        match code {
            0x00 => break, // REBASE_OPCODE_DONE
            0x10 => rtype = imm, // SET_TYPE_IMM
            0x20 => {
                // SET_SEGMENT_AND_OFFSET_ULEB
                seg_idx = imm;
                seg_off = read_uleb128(ops, &mut p)?;
            }
            0x30 => seg_off = seg_off.checked_add(read_uleb128(ops, &mut p)?).ok_or(Error::Overflow)?,
            0x40 => seg_off = seg_off.checked_add((imm as u64) * 8).ok_or(Error::Overflow)?,
            0x50 | 0x60 | 0x70 | 0x80 => {
                let n = match code {
                    0x50 => imm as u64,
                    0x60 => read_uleb128(ops, &mut p)?,
                    0x70 => {
                        if *count >= MAX_REBASES {
                            return Err(Error::TooManyRebases);
                        }
                        if rtype == 1 {
                            out[*count] = seg_addr(segs, orig_map, seg_idx, seg_off)?;
                            *count += 1;
                        }
                        seg_off = seg_off.checked_add(8).ok_or(Error::Overflow)?;
                        seg_off = seg_off.checked_add(read_uleb128(ops, &mut p)?).ok_or(Error::Overflow)?;
                        continue;
                    }
                    _ => {
                        let c = read_uleb128(ops, &mut p)?;
                        let skip = read_uleb128(ops, &mut p)?;
                        let stride = 8u64.checked_add(skip).ok_or(Error::Overflow)?;
                        if c > MAX_REBASES as u64 {
                            return Err(Error::TooManyRebases);
                        }
                        for _ in 0..c {
                            if *count >= MAX_REBASES {
                                return Err(Error::TooManyRebases);
                            }
                            if rtype == 1 {
                                out[*count] = seg_addr(segs, orig_map, seg_idx, seg_off)?;
                                *count += 1;
                            }
                            seg_off = seg_off.checked_add(stride).ok_or(Error::Overflow)?;
                        }
                        continue;
                    }
                };
                if n > MAX_REBASES as u64 {
                    return Err(Error::TooManyRebases);
                }
                for _ in 0..n {
                    if *count >= MAX_REBASES {
                        return Err(Error::TooManyRebases);
                    }
                    if rtype == 1 {
                        out[*count] = seg_addr(segs, orig_map, seg_idx, seg_off)?;
                        *count += 1;
                    }
                    seg_off = seg_off.checked_add(8).ok_or(Error::Overflow)?;
                }
            }
            _ => return Err(Error::BadFixups),
        }
    }
    Ok(())
}

fn push_import(
    out: &mut [ImportSpec; MAX_IMPORTS],
    count: &mut usize,
    sym: &[u8],
    target_va: u64,
    addend: i64,
) -> Result<(), Error> {
    if *count >= MAX_IMPORTS {
        return Err(Error::TooManyImports);
    }
    if sym.is_empty() || sym.len() > MAX_SYM_NAME {
        return Err(Error::BadFixups);
    }
    let mut item = ImportSpec::empty();
    item.name[..sym.len()].copy_from_slice(sym);
    item.name_len = sym.len() as u8;
    item.target_va = target_va;
    item.addend = addend;
    out[*count] = item;
    *count += 1;
    Ok(())
}

fn parse_bind_opcodes(
    ops: &[u8],
    segs: &[SegmentPlan],
    orig_map: &[Option<usize>; MAX_LOAD_CMDS],
    out: &mut [ImportSpec; MAX_IMPORTS],
    count: &mut usize,
) -> Result<(), Error> {
    let mut p = 0usize;
    let mut seg_idx = 0u8;
    let mut seg_off = 0u64;
    let mut btype = 1u8;
    let mut addend = 0i64;
    let mut sym: &[u8] = &[];
    let mut steps = 0usize;
    while p < ops.len() {
        steps += 1;
        if steps > 4096 {
            return Err(Error::TooManyImports);
        }
        let op = ops[p];
        p += 1;
        let code = op & BIND_OPCODE_MASK;
        let imm = op & BIND_IMM_MASK;
        match code {
            0x00 => break, // BIND_OPCODE_DONE
            0x10 => {
                let _ = imm; // SET_DYLIB_ORDINAL_IMM
            }
            0x20 => {
                let _ = read_uleb128(ops, &mut p)?;
            }
            0x30 => {
                let _ = imm; // SET_DYLIB_SPECIAL_IMM
            }
            0x40 => {
                // SET_SYMBOL_TRAILING_FLAGS_IMM
                let end = ops[p..].iter().position(|&c| c == 0).ok_or(Error::BadFixups)?;
                sym = &ops[p..p + end];
                p += end + 1;
            }
            0x50 => btype = imm, // SET_TYPE_IMM
            0x60 => addend = read_sleb128(ops, &mut p)?,
            0x70 => {
                seg_idx = imm;
                seg_off = read_uleb128(ops, &mut p)?;
            }
            0x80 => {
                let delta = read_uleb128(ops, &mut p)?;
                seg_off = seg_off.wrapping_add(delta);
            }
            0x90 | 0xA0 | 0xB0 | 0xC0 => {
                if btype != 1 && btype != 0 {
                    // Pointer bind type 1 is expected.
                    return Err(Error::BadFixups);
                }
                match code {
                    0x90 => {
                        let va = seg_addr(segs, orig_map, seg_idx, seg_off)?;
                        push_import(out, count, sym, va, addend)?;
                        seg_off = seg_off.checked_add(8).ok_or(Error::Overflow)?;
                    }
                    0xA0 => {
                        let va = seg_addr(segs, orig_map, seg_idx, seg_off)?;
                        push_import(out, count, sym, va, addend)?;
                        seg_off = seg_off.checked_add(8).ok_or(Error::Overflow)?;
                        let skip = read_uleb128(ops, &mut p)?;
                        seg_off = seg_off.checked_add(skip).ok_or(Error::Overflow)?;
                    }
                    0xB0 => {
                        let va = seg_addr(segs, orig_map, seg_idx, seg_off)?;
                        push_import(out, count, sym, va, addend)?;
                        seg_off = seg_off.checked_add(8 + (imm as u64) * 8).ok_or(Error::Overflow)?;
                    }
                    _ => {
                        let n = read_uleb128(ops, &mut p)?;
                        let skip = read_uleb128(ops, &mut p)?;
                        let stride = 8u64.checked_add(skip).ok_or(Error::Overflow)?;
                        if n > MAX_IMPORTS as u64 {
                            return Err(Error::TooManyImports);
                        }
                        for _ in 0..n {
                            let va = seg_addr(segs, orig_map, seg_idx, seg_off)?;
                            push_import(out, count, sym, va, addend)?;
                            seg_off = seg_off.checked_add(stride).ok_or(Error::Overflow)?;
                        }
                    }
                }
            }
            _ => return Err(Error::BadFixups),
        }
    }
    Ok(())
}

/// Parse and validate either a standalone 64-bit x86-64 Mach-O or a Universal Fat archive inside `area`.
pub fn parse(file: &[u8], area: Range<u64>) -> Result<MachOImage, Error> {
    let mut out = MachOImage::empty();
    parse_into(file, area, &mut out)?;
    Ok(out)
}

/// Parse and validate either a standalone 64-bit x86-64 Mach-O or a Universal Fat archive into `out`.
#[inline(never)]
pub fn parse_into(file: &[u8], area: Range<u64>, out: &mut MachOImage) -> Result<(), Error> {
    *out = MachOImage::empty();
    if area.start >= area.end || area.start % PAGE != 0 || area.end % PAGE != 0 {
        return Err(Error::OutsideArea);
    }
    let (slice_off, slice_len) = extract_x86_64_slice(file)?;
    let slice_end = slice_off.checked_add(slice_len).ok_or(Error::Overflow)?;
    let slice = file.get(slice_off..slice_end).ok_or(Error::BadFatSlice)?;
    if slice.len() < 32 {
        return Err(Error::TooShort);
    }
    if le32(slice, 0)? != MH_MAGIC_64 {
        return Err(Error::BadMagic);
    }
    if le32(slice, 4)? != CPU_TYPE_X86_64 {
        return Err(Error::NotX86_64);
    }
    if le32(slice, 12)? != MH_EXECUTE {
        return Err(Error::NotExecutable);
    }
    let ncmds = le32(slice, 16)? as usize;
    let sizeofcmds = le32(slice, 20)? as usize;
    let flags = le32(slice, 24)?;
    let is_pie = (flags & MH_PIE) != 0;
    if ncmds > MAX_LOAD_CMDS {
        return Err(Error::TooManyLoadCmds);
    }
    let cmds_end = 32usize.checked_add(sizeofcmds).ok_or(Error::Overflow)?;
    if cmds_end > slice.len() {
        return Err(Error::BadLoadCmd);
    }

    let mut orig_seg_map: [Option<usize>; MAX_LOAD_CMDS] = [None; MAX_LOAD_CMDS];
    let mut n_orig_segs = 0usize;
    let mut n_segs = 0usize;
    let mut n_dylibs = 0usize;
    let mut entry_off: Option<u64> = None;
    let mut unix_rip: Option<u64> = None;
    let mut rebase_range: Option<(usize, usize)> = None;
    let mut bind_range: Option<(usize, usize)> = None;
    let mut lazy_range: Option<(usize, usize)> = None;
    let mut chained_range: Option<(usize, usize)> = None;
    let mut text_vmaddr: Option<u64> = None;

    let mut off = 32usize;
    for _ in 0..ncmds {
        if off.checked_add(8).map_or(true, |v| v > cmds_end) {
            return Err(Error::BadLoadCmd);
        }
        let cmd = le32(slice, off)?;
        let cmdsize = le32(slice, off + 4)? as usize;
        if cmdsize < 8 || cmdsize % 4 != 0 || off.checked_add(cmdsize).map_or(true, |v| v > cmds_end) {
            return Err(Error::BadLoadCmd);
        }
        match cmd {
            LC_SEGMENT_64 => {
                if cmdsize < 72 {
                    return Err(Error::BadSegment);
                }
                let orig_idx = n_orig_segs;
                n_orig_segs += 1;
                let mut name = [0u8; 16];
                name.copy_from_slice(&slice[off + 8..off + 24]);
                let vmaddr = le64(slice, off + 24)?;
                let vmsize = le64(slice, off + 32)?;
                let fileoff = le64(slice, off + 40)?;
                let filesize = le64(slice, off + 48)?;
                let initprot = le32(slice, off + 60)?;
                let seg_flags = le32(slice, off + 64)?;

                // File bytes must sit inside this Mach-O slice.
                let fend = fileoff.checked_add(filesize).ok_or(Error::Overflow)?;
                if fend > slice.len() as u64 || filesize > vmsize {
                    return Err(Error::BadSegment);
                }

                // Skip __PAGEZERO cleanly: zero file size and zero prot.
                if name.starts_with(b"__PAGEZERO") {
                    if vmaddr != 0 || filesize != 0 || initprot != 0 {
                        return Err(Error::BadSegment);
                    }
                    off += cmdsize;
                    continue;
                }
                if vmsize == 0 {
                    off += cmdsize;
                    continue;
                }
                let prot = (initprot & 0x07) as u8;
                if prot == 0 {
                    return Err(Error::BadSegment);
                }
                // Strict W^X check.
                if (prot & VM_PROT_WRITE) != 0 && (prot & VM_PROT_EXECUTE) != 0 {
                    return Err(Error::WriteAndExecute);
                }
                if n_segs >= MAX_SEGMENTS {
                    return Err(Error::TooManySegments);
                }
                if name.starts_with(b"__TEXT") && text_vmaddr.is_none() {
                    text_vmaddr = Some(vmaddr);
                }
                out.segments[n_segs] = SegmentPlan {
                    name,
                    vmaddr,
                    vmsize,
                    map_va: 0,
                    map_end: 0,
                    fileoff,
                    filesize,
                    flags: seg_flags,
                    prot,
                };
                if let Some(slot) = orig_seg_map.get_mut(orig_idx) {
                    *slot = Some(n_segs);
                }
                n_segs += 1;
            }
            LC_LOAD_DYLIB | LC_LOAD_WEAK_DYLIB => {
                if cmdsize < 24 {
                    return Err(Error::BadLoadCmd);
                }
                if n_dylibs >= MAX_DYLIBS {
                    return Err(Error::TooManyDylibs);
                }
                let name_off = le32(slice, off + 8)? as usize;
                if name_off >= cmdsize || name_off < 24 {
                    return Err(Error::BadLoadCmd);
                }
                let raw = &slice[off + name_off..off + cmdsize];
                let end = raw.iter().position(|&c| c == 0).ok_or(Error::BadLoadCmd)?;
                let path = &raw[..end];
                if cmd == LC_LOAD_DYLIB && !allowed_dylib(path) {
                    return Err(Error::UnsupportedDylib);
                }
                n_dylibs += 1;
            }
            LC_MAIN => {
                if cmdsize < 24 {
                    return Err(Error::BadLoadCmd);
                }
                entry_off = Some(le64(slice, off + 8)?);
            }
            LC_UNIXTHREAD => {
                // x86_thread_state64_t header (flavor=4, count=42) + rsp/rip at offset 8+8+16*8 = 144.
                if cmdsize < 16 + 17 * 8 {
                    return Err(Error::BadLoadCmd);
                }
                let flavor = le32(slice, off + 8)?;
                if flavor == 4 {
                    unix_rip = Some(le64(slice, off + 16 + 16 * 8)?);
                }
            }
            LC_DYLD_INFO | LC_DYLD_INFO_ONLY => {
                if cmdsize < 48 {
                    return Err(Error::BadFixups);
                }
                let roff = le32(slice, off + 8)? as usize;
                let rsz = le32(slice, off + 12)? as usize;
                let boff = le32(slice, off + 16)? as usize;
                let bsz = le32(slice, off + 20)? as usize;
                let loff = le32(slice, off + 32)? as usize;
                let lsz = le32(slice, off + 36)? as usize;
                if rsz > 0 {
                    let e = roff.checked_add(rsz).ok_or(Error::Overflow)?;
                    if e > slice.len() {
                        return Err(Error::BadFixups);
                    }
                    rebase_range = Some((roff, e));
                }
                if bsz > 0 {
                    let e = boff.checked_add(bsz).ok_or(Error::Overflow)?;
                    if e > slice.len() {
                        return Err(Error::BadFixups);
                    }
                    bind_range = Some((boff, e));
                }
                if lsz > 0 {
                    let e = loff.checked_add(lsz).ok_or(Error::Overflow)?;
                    if e > slice.len() {
                        return Err(Error::BadFixups);
                    }
                    lazy_range = Some((loff, e));
                }
            }
            LC_DYLD_CHAINED_FIXUPS => {
                if cmdsize < 16 {
                    return Err(Error::BadFixups);
                }
                let doff = le32(slice, off + 8)? as usize;
                let dsz = le32(slice, off + 12)? as usize;
                let e = doff.checked_add(dsz).ok_or(Error::Overflow)?;
                if e > slice.len() || dsz < 28 {
                    return Err(Error::BadFixups);
                }
                chained_range = Some((doff, e));
            }
            LC_SYMTAB => {
                if cmdsize < 24 {
                    return Err(Error::BadLoadCmd);
                }
                let symtab_off = le32(slice, off + 8)? as usize;
                let symtab_n = le32(slice, off + 12)? as usize;
                let strtab_off = le32(slice, off + 16)? as usize;
                let strtab_sz = le32(slice, off + 20)? as usize;
                let se = symtab_off.checked_add(symtab_n.saturating_mul(16)).ok_or(Error::Overflow)?;
                let te = strtab_off.checked_add(strtab_sz).ok_or(Error::Overflow)?;
                if se > slice.len() || te > slice.len() {
                    return Err(Error::BadLoadCmd);
                }
            }
            LC_DYSYMTAB => {
                // Accepted for structural validation.
            }
            _ => {}
        }
        off += cmdsize;
    }

    let text_orig = text_vmaddr.ok_or(Error::NoTextSegment)?;
    // Determine target base VA in `area`.
    let base_target = align_up_val(area.start, SLICE_ALIGN)?;
    let slide: i64 = if is_pie || text_orig < area.start || text_orig >= area.end {
        (base_target as i128 - text_orig as i128).try_into().map_err(|_| Error::Overflow)?
    } else {
        0
    };

    for i in 0..n_segs {
        let s = &mut out.segments[i];
        let new_va = (s.vmaddr as i128 + slide as i128).try_into().map_err(|_| Error::OutsideArea)?;
        let raw_end = u64::checked_add(new_va, s.vmsize).ok_or(Error::Overflow)?;
        let mva = page_down(new_va);
        let mend = page_up(raw_end)?;
        if mva < area.start || mend > area.end || mva >= mend {
            return Err(Error::OutsideArea);
        }
        s.vmaddr = new_va;
        s.map_va = mva;
        s.map_end = mend;
    }

    // Reject overlapping mapped page ranges between any two segments.
    for i in 0..n_segs {
        for j in (i + 1)..n_segs {
            let a = &out.segments[i];
            let b = &out.segments[j];
            if a.map_va < b.map_end && b.map_va < a.map_end {
                return Err(Error::OverlappingSegments);
            }
        }
    }

    let final_text_va: u64 = (text_orig as i128 + slide as i128).try_into().map_err(|_| Error::Overflow)?;
    let entry_va = if let Some(eo) = entry_off {
        final_text_va.checked_add(eo).ok_or(Error::Overflow)?
    } else if let Some(rip) = unix_rip {
        (rip as i128 + slide as i128).try_into().map_err(|_| Error::OutsideArea)?
    } else {
        return Err(Error::NoEntry);
    };

    let entry_exec = out.segments[..n_segs]
        .iter()
        .any(|s| (s.prot & VM_PROT_EXECUTE) != 0 && entry_va >= s.map_va && entry_va < s.map_end);
    if !entry_exec {
        return Err(Error::EntryNotExecutable);
    }

    let mut n_rebases = 0usize;
    if let Some((a, b)) = rebase_range {
        parse_rebase_opcodes(&slice[a..b], &out.segments[..n_segs], &orig_seg_map, &mut out.rebase_vas, &mut n_rebases)?;
    }

    let mut n_imports = 0usize;
    if let Some((a, b)) = bind_range {
        parse_bind_opcodes(&slice[a..b], &out.segments[..n_segs], &orig_seg_map, &mut out.imports, &mut n_imports)?;
    }
    if let Some((a, b)) = lazy_range {
        parse_bind_opcodes(&slice[a..b], &out.segments[..n_segs], &orig_seg_map, &mut out.imports, &mut n_imports)?;
    }

    // Clean-room parser for dyld chained fixups header, starts table, pointer chains, and external imports (macOS 12+ clang).
    if let Some((a, b)) = chained_range {
        let cf = &slice[a..b];
        if cf.len() >= 28 {
            let starts_off = le32(cf, 4)? as usize;
            let imports_off = le32(cf, 8)? as usize;
            let syms_off = le32(cf, 12)? as usize;
            let imports_cnt = le32(cf, 16)? as usize;
            let imports_fmt = le32(cf, 20)?;
            if imports_fmt != 1 || imports_cnt > MAX_IMPORTS || syms_off > cf.len() || starts_off >= cf.len() {
                return Err(Error::BadFixups);
            }
            let imp_need = imports_off.checked_add(imports_cnt.checked_mul(4).ok_or(Error::Overflow)?).ok_or(Error::Overflow)?;
            if imp_need > cf.len() {
                return Err(Error::BadFixups);
            }
            let syms = &cf[syms_off..];
            // Validate all import names up front.
            let mut imp_names = [(&[][..]); MAX_IMPORTS];
            for idx in 0..imports_cnt {
                let w = le32(cf, imports_off + idx * 4)?;
                let name_off = (w >> 9) as usize;
                let rem = syms.get(name_off..).ok_or(Error::BadFixups)?;
                let z = rem.iter().position(|&c| c == 0).ok_or(Error::BadFixups)?;
                let sym = &rem[..z];
                if sym.is_empty() || sym.len() > MAX_SYM_NAME {
                    return Err(Error::BadFixups);
                }
                imp_names[idx] = sym;
            }
            // Walk dyld_chained_starts_in_image (seg_count u32 followed by seg_info_offset[seg_count] u32).
            if starts_off.checked_add(4).map_or(true, |v| v > cf.len()) {
                return Err(Error::BadFixups);
            }
            let seg_cnt = (le32(cf, starts_off)? as usize).min(MAX_LOAD_CMDS);
            let table_end = starts_off
                .checked_add(4)
                .and_then(|v| v.checked_add(seg_cnt.saturating_mul(4)))
                .ok_or(Error::Overflow)?;
            if table_end > cf.len() {
                return Err(Error::BadFixups);
            }
            for s_idx in 0..seg_cnt {
                let rel = le32(cf, starts_off + 4 + s_idx * 4)? as usize;
                if rel == 0 {
                    continue;
                }
                let s_off = starts_off.checked_add(rel).ok_or(Error::Overflow)?;
                if s_off.checked_add(24).map_or(true, |v| v > cf.len()) {
                    return Err(Error::BadFixups);
                }
                let Some(mapped_idx) = orig_seg_map.get(s_idx).and_then(|&m| m) else {
                    return Err(Error::BadFixups);
                };
                let page_size = le16(cf, s_off + 4)? as u64;
                let ptr_fmt = le16(cf, s_off + 6)?;
                let seg_offset = le64(cf, s_off + 8)?;
                let page_cnt = le16(cf, s_off + 20)? as usize;
                if page_size == 0 || (ptr_fmt != 2 && ptr_fmt != 6) {
                    continue;
                }
                let ps_end = (s_off + 22).checked_add(page_cnt.saturating_mul(2)).ok_or(Error::Overflow)?;
                if ps_end > cf.len() {
                    return Err(Error::BadFixups);
                }
                let seg = &out.segments[mapped_idx];
                if (seg.prot & VM_PROT_WRITE) == 0 || (seg.prot & VM_PROT_EXECUTE) != 0 {
                    return Err(Error::BadFixups);
                }
                let _ = seg_offset;
                for p_idx in 0..page_cnt.min(256) {
                    let first_off = le16(cf, s_off + 22 + p_idx * 2)?;
                    if first_off == 0xFFFF {
                        continue;
                    }
                    let mut cur_file = seg.fileoff
                        .checked_add((p_idx as u64).checked_mul(page_size).ok_or(Error::Overflow)?)
                        .and_then(|v| v.checked_add(first_off as u64))
                        .ok_or(Error::Overflow)?;
                    let mut chain_steps = 0usize;
                    while chain_steps < 512 {
                        chain_steps += 1;
                        let f_pos: usize = cur_file.try_into().map_err(|_| Error::Overflow)?;
                        if f_pos.checked_add(8).ok_or(Error::Overflow)? > slice.len() {
                            return Err(Error::BadFixups);
                        }
                        let raw = le64(slice, f_pos)?;
                        let page_rel = cur_file.checked_sub(seg.fileoff).ok_or(Error::BadFixups)?;
                        let va = seg.vmaddr.checked_add(page_rel).ok_or(Error::Overflow)?;
                        let va_end = va.checked_add(8).ok_or(Error::Overflow)?;
                        if va < seg.map_va || va_end > seg.map_end {
                            return Err(Error::BadFixups);
                        }
                        let is_bind = (raw >> 63) != 0;
                        let next = ((raw >> 51) & 0x0FFF) * 4;
                        if is_bind {
                            let ord = (raw & 0x00FF_FFFF) as usize;
                            let add = ((raw >> 24) as u8 as i8) as i64;
                            if ord >= imports_cnt {
                                return Err(Error::BadFixups);
                            }
                            push_import(&mut out.imports, &mut n_imports, imp_names[ord], va, add)?;
                        } else {
                            if n_rebases >= MAX_REBASES {
                                return Err(Error::TooManyRebases);
                            }
                            out.rebase_vas[n_rebases] = va;
                            n_rebases += 1;
                        }
                        if next == 0 {
                            break;
                        }
                        cur_file = cur_file.checked_add(next).ok_or(Error::Overflow)?;
                    }
                }
            }
        }
    }

    out.slice_off = slice_off;
    out.slice_len = slice_len;
    out.is_pie = is_pie;
    out.text_vmaddr = final_text_va;
    out.slide = slide;
    out.entry_va = entry_va;
    out.n_segments = n_segs;
    out.n_rebases = n_rebases;
    out.n_imports = n_imports;
    out.n_dylibs = n_dylibs;
    Ok(())
}
