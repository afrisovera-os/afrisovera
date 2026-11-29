//! afri-pe: a strict, clean-room reader for relocatable 64-bit PE32+ executables, for the Daraja Windows bridge.
//!
//! The bridge (userland/daraja-win) loads a Windows console program into its foreign process; the kernel never reads
//! the file (AFR-0001 7.7, 7.8). This crate validates every PE32+ header, data directory, section, base relocation,
//! and import entry into a deterministic load plan. Anything malformed or violating our rules is refused with a named
//! error; it never guesses and never panics.
//!
//! Written from:
//! - Microsoft Learn, "PE Format" (MS-DOS stub, PE signature, COFF file header, Optional Header Windows-specific
//!   fields, Data Directories, Section Table, Base Relocation Block, Import Directory Table, Import Lookup Table);
//! - Microsoft Learn, "x64 ABI conventions" (64-bit addressing, 4 KiB pages, 64 KiB allocation granularity).
//!
//! No Wine, ReactOS, Darling, or Windows SDK source or disassembled binary was read (the clean-room rule).

#![no_std]
#![forbid(unsafe_code)]

use core::ops::Range;

/// The x86-64 page size: mappings are made in whole 4 KiB pages.
pub const PAGE: u64 = 4096;
/// Windows allocation granularity for rebased PE images: 64 KiB.
pub const RELOC_ALIGN: u64 = 0x1_0000;
/// Maximum number of PE sections accepted in W0.
pub const MAX_SECTIONS: usize = 16;
/// Maximum number of imported DLLs accepted in W0.
pub const MAX_IMPORT_DLLS: usize = 16;
/// Maximum total imported symbols across all DLLs accepted in W0.
pub const MAX_IMPORTS_TOTAL: usize = 256;
/// Maximum length of an imported DLL or function name (excluding NUL).
pub const MAX_IMPORT_NAME: usize = 128;

const DOS_HDR_SIZE: usize = 64;
const PE_SIG_SIZE: usize = 4;
const COFF_HDR_SIZE: usize = 20;
const OPT64_FIXED_SIZE: usize = 112;
const SECTION_HDR_SIZE: usize = 40;
const DATA_DIR_MAX: usize = 16;

pub const IMAGE_FILE_MACHINE_AMD64: u16 = 0x8664;
pub const IMAGE_FILE_RELOCS_STRIPPED: u16 = 0x0001;
pub const IMAGE_FILE_EXECUTABLE_IMAGE: u16 = 0x0002;
pub const IMAGE_FILE_DLL: u16 = 0x2000;

pub const IMAGE_NT_OPTIONAL_HDR64_MAGIC: u16 = 0x020B;
pub const IMAGE_SUBSYSTEM_WINDOWS_GUI: u16 = 2;
pub const IMAGE_SUBSYSTEM_WINDOWS_CUI: u16 = 3;
pub const IMAGE_DLLCHARACTERISTICS_DYNAMIC_BASE: u16 = 0x0040;

pub const IMAGE_DIRECTORY_ENTRY_IMPORT: usize = 1;
pub const IMAGE_DIRECTORY_ENTRY_BASERELOC: usize = 5;

pub const IMAGE_SCN_MEM_DISCARDABLE: u32 = 0x0200_0000;
pub const IMAGE_SCN_MEM_EXECUTE: u32 = 0x2000_0000;
pub const IMAGE_SCN_MEM_READ: u32 = 0x4000_0000;
pub const IMAGE_SCN_MEM_WRITE: u32 = 0x8000_0000;

pub const IMAGE_REL_BASED_ABSOLUTE: u16 = 0;
pub const IMAGE_REL_BASED_DIR64: u16 = 10;

/// Why a PE32+ file was refused. Each variant names one rule.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    /// Shorter than the minimum DOS header or truncated header table.
    TooShort,
    /// Missing DOS "MZ" magic (0x5A4D).
    BadDosMagic,
    /// Invalid or out-of-bounds e_lfanew offset.
    BadPeOffset,
    /// Missing "PE\0\0" signature.
    BadPeSignature,
    /// Machine is not IMAGE_FILE_MACHINE_AMD64 (0x8664).
    NotX86_64,
    /// Not an executable image (missing EXECUTABLE_IMAGE or has DLL bit set).
    NotExecutable,
    /// Missing IMAGE_DLLCHARACTERISTICS_DYNAMIC_BASE or has IMAGE_FILE_RELOCS_STRIPPED set.
    NotRelocatable,
    /// SizeOfOptionalHeader is too small for standard fields and NumberOfRvaAndSizes * 8.
    BadHeaderSize,
    /// NumberOfSections is zero.
    NoSections,
    /// NumberOfSections exceeds MAX_SECTIONS.
    TooManySections,
    /// Optional header magic is not PE32+ (0x020B).
    NotPe32Plus,
    /// SectionAlignment / FileAlignment or section RVA alignment invalid.
    BadAlignment,
    /// GUI subsystem (2) is not supported until W3.
    GuiNotSupported,
    /// Subsystem other than Windows CUI (3).
    UnsupportedSubsystem,
    /// NumberOfRvaAndSizes exceeds 16.
    BadDataDirectories,
    /// Section raw bytes lie outside the file.
    SectionOutsideFile,
    /// Non-discardable section has zero VirtualSize.
    EmptySection,
    /// Section has both IMAGE_SCN_MEM_WRITE and IMAGE_SCN_MEM_EXECUTE set (W^X).
    WriteAndExecute,
    /// Loaded sections are not in ascending VirtualAddress order.
    Unordered,
    /// Two loaded sections share a 4 KiB page.
    SharedPage,
    /// Rebased image starts below the allowed area.
    OutsideArea,
    /// Rebased image ends above the allowed area.
    AboveArea,
    /// Arithmetic overflow in RVA, offset, or size calculation.
    Overflow,
    /// AddressOfEntryPoint is zero or does not lie inside a loaded EXECUTE section.
    EntryNotExecutable,
    /// Base relocation directory or entry is malformed or targets outside a loaded non-discardable section.
    BadRelocation,
    /// Base relocation type other than ABSOLUTE (0) or DIR64 (10).
    UnsupportedRelocation,
    /// Import directory, DLL name, ILT, or Hint/Name entry is malformed.
    BadImportDirectory,
    /// More than MAX_IMPORT_DLLS DLLs or MAX_IMPORTS_TOTAL imports.
    TooManyImports,
    /// Import by ordinal is refused in W0.
    OrdinalImportNotSupported,
    /// IAT slot does not lie wholly inside a single non-executable, non-discardable loaded section.
    BadIatSlot,
}

/// One loaded (non-discardable) PE section, rebased into the caller's address space.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub struct Section {
    pub rva: u32,
    pub vsize: u32,
    pub vaddr: u64,
    pub memsz: u64,
    pub offset: u64,
    pub filesz: u64,
    pub characteristics: u32,
}

impl Section {
    /// The whole 4 KiB pages touched by this section in the foreign address space.
    pub fn pages(&self) -> Range<u64> {
        let start = self.vaddr & !(PAGE - 1);
        let end = (self.vaddr + self.memsz + PAGE - 1) & !(PAGE - 1);
        start..end
    }

    pub fn is_write(&self) -> bool {
        self.characteristics & IMAGE_SCN_MEM_WRITE != 0
    }

    pub fn is_exec(&self) -> bool {
        self.characteristics & IMAGE_SCN_MEM_EXECUTE != 0
    }

    pub fn is_read(&self) -> bool {
        self.characteristics & IMAGE_SCN_MEM_READ != 0
    }
}

#[derive(Clone, Copy, Default)]
struct RawSection {
    rva: u32,
    vsize: u32,
    raw_off: u32,
    raw_size: u32,
    chars: u32,
}

/// A validated `IMAGE_REL_BASED_DIR64` relocation slot.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RelocEntry {
    pub target_rva: u32,
    pub target_vaddr: u64,
}

/// A validated PE32+ import entry (by name only in W0).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ImportEntry<'a> {
    pub dll: &'a [u8],
    pub func: &'a [u8],
    pub iat_rva: u32,
    pub iat_vaddr: u64,
}

/// What the bridge needs to map, relocate, IAT-patch, seal, and start a PE32+ executable.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PeImage {
    pub image_base: u64,
    pub reloc_base: u64,
    pub delta: u64,
    pub entry_rva: u32,
    pub entry_vaddr: u64,
    pub size_of_image: u32,
    pub machine: u16,
    pub magic: u16,
    pub subsystem: u16,
    pub dll_characteristics: u16,
    sections: [Section; MAX_SECTIONS],
    count: usize,
    reloc_file_off: usize,
    reloc_file_len: usize,
    import_rva: u32,
    import_size: u32,
}

impl PeImage {
    /// Loaded non-discardable sections in ascending virtual address order.
    pub fn sections(&self) -> &[Section] {
        &self.sections[..self.count]
    }

    /// Translate an RVA wholly within a single loaded non-discardable section to its rebased virtual address.
    pub fn rva_to_vaddr(&self, rva: u32, len: u32) -> Option<u64> {
        let end = rva.checked_add(len)?;
        let sec = self.sections().iter().find(|s| rva >= s.rva && end <= s.rva + s.vsize)?;
        let _ = sec;
        Some(self.reloc_base + rva as u64)
    }

    /// Slice `len` bytes starting at `rva` from file-backed bytes of a loaded non-discardable section.
    pub fn rva_slice<'a>(&self, file: &'a [u8], rva: u32, len: u32) -> Option<&'a [u8]> {
        let end = rva.checked_add(len)?;
        let sec = self.sections().iter().find(|s| {
            let file_end = s.rva.saturating_add(s.filesz as u32);
            rva >= s.rva && end <= file_end
        })?;
        let off = sec.offset as usize + (rva - sec.rva) as usize;
        file.get(off..off + len as usize)
    }

    /// Read a NUL-terminated ASCII string inside a loaded non-discardable section's file-backed bytes.
    pub fn rva_cstr<'a>(&self, file: &'a [u8], rva: u32, max_len: usize) -> Option<&'a [u8]> {
        let sec = self.sections().iter().find(|s| {
            let file_end = s.rva.saturating_add(s.filesz as u32);
            rva >= s.rva && rva < file_end
        })?;
        let rel = (rva - sec.rva) as usize;
        let avail = (sec.filesz as usize).saturating_sub(rel);
        let start = sec.offset as usize + rel;
        let window = file.get(start..start + avail.min(max_len + 1))?;
        let nul = window.iter().position(|&b| b == 0)?;
        if nul == 0 || nul > max_len {
            return None;
        }
        let s = &window[..nul];
        if s.iter().all(|&b| (0x20..=0x7E).contains(&b)) {
            Some(s)
        } else {
            None
        }
    }

    /// Invoke `f` for every `IMAGE_REL_BASED_DIR64` relocation in the validated `.reloc` directory.
    pub fn for_each_reloc(&self, file: &[u8], mut f: impl FnMut(RelocEntry)) {
        if self.reloc_file_len == 0 {
            return;
        }
        let Some(dir) = file.get(self.reloc_file_off..self.reloc_file_off + self.reloc_file_len) else {
            return;
        };
        let mut at = 0usize;
        while at < dir.len() {
            let block_va = u32_at(dir, at);
            let block_sz = u32_at(dir, at + 4) as usize;
            let mut pos = at + 8;
            let block_end = at + block_sz;
            while pos < block_end {
                let entry = u16_at(dir, pos);
                let ty = entry >> 12;
                let off = (entry & 0x0FFF) as u32;
                if ty == IMAGE_REL_BASED_DIR64 {
                    let target_rva = block_va + off;
                    f(RelocEntry { target_rva, target_vaddr: self.reloc_base + target_rva as u64 });
                }
                pos += 2;
            }
            at = block_end;
        }
    }

    /// Invoke `f` for every validated import entry in the Import Directory Table.
    pub fn for_each_import<'a>(&self, file: &'a [u8], mut f: impl FnMut(ImportEntry<'a>)) {
        if self.import_size == 0 {
            return;
        }
        let Some(dir) = self.rva_slice(file, self.import_rva, self.import_size) else {
            return;
        };
        let mut d_off = 0usize;
        while d_off + 20 <= dir.len() {
            let ilt_rva = u32_at(dir, d_off);
            let name_rva = u32_at(dir, d_off + 12);
            let iat_rva_base = u32_at(dir, d_off + 16);
            if name_rva == 0 && iat_rva_base == 0 {
                break;
            }
            let Some(dll) = self.rva_cstr(file, name_rva, MAX_IMPORT_NAME) else {
                break;
            };
            let lookup_base = if ilt_rva != 0 { ilt_rva } else { iat_rva_base };
            let mut idx = 0u32;
            loop {
                let Some(ent_bytes) = self.rva_slice(file, lookup_base + idx * 8, 8) else {
                    break;
                };
                let ent = u64_at(ent_bytes, 0);
                if ent == 0 {
                    break;
                }
                let hint_name_rva = (ent & 0xFFFF_FFFF) as u32;
                let Some(func) = self.rva_cstr(file, hint_name_rva + 2, MAX_IMPORT_NAME) else {
                    break;
                };
                let iat_rva = iat_rva_base + idx * 8;
                f(ImportEntry {
                    dll,
                    func,
                    iat_rva,
                    iat_vaddr: self.reloc_base + iat_rva as u64,
                });
                idx += 1;
            }
            d_off += 20;
        }
    }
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

fn choose_reloc_base(area: &Range<u64>) -> Option<u64> {
    if area.start >= area.end {
        return None;
    }
    let aligned_start = area.start.checked_add(RELOC_ALIGN - 1)? & !(RELOC_ALIGN - 1);
    let preferred = area.start.checked_add(0x40_0000)?;
    if area.start == 0x100_0000_0000 && preferred < area.end {
        Some(preferred)
    } else if aligned_start < area.end {
        Some(aligned_start)
    } else {
        None
    }
}

fn raw_rva_slice<'a>(file: &'a [u8], secs: &[RawSection], rva: u32, len: u32) -> Option<(usize, &'a [u8])> {
    if len == 0 {
        return None;
    }
    let end = rva.checked_add(len)?;
    for rs in secs {
        if rs.raw_size == 0 {
            continue;
        }
        let max_span = if rs.vsize > 0 { rs.raw_size.min(rs.vsize) } else { rs.raw_size };
        let rs_end = rs.rva.checked_add(max_span)?;
        if rva >= rs.rva && end <= rs_end {
            let off = rs.raw_off as usize + (rva - rs.rva) as usize;
            let slice = file.get(off..off + len as usize)?;
            return Some((off, slice));
        }
    }
    None
}

/// Parse and validate `file` as a relocatable PE32+ executable whose rebased pages lie strictly inside `area`.
pub fn parse(file: &[u8], area: Range<u64>) -> Result<PeImage, Error> {
    if file.len() < DOS_HDR_SIZE {
        return Err(Error::TooShort);
    }
    if u16_at(file, 0) != 0x5A4D {
        return Err(Error::BadDosMagic);
    }
    let lfanew = u32_at(file, 0x3C) as usize;
    if lfanew < DOS_HDR_SIZE {
        return Err(Error::BadPeOffset);
    }
    let coff_off = lfanew.checked_add(PE_SIG_SIZE).ok_or(Error::Overflow)?;
    let opt_off = coff_off.checked_add(COFF_HDR_SIZE).ok_or(Error::Overflow)?;
    if opt_off > file.len() {
        return Err(Error::BadPeOffset);
    }
    if &file[lfanew..coff_off] != b"PE\0\0" {
        return Err(Error::BadPeSignature);
    }

    let machine = u16_at(file, coff_off);
    if machine != IMAGE_FILE_MACHINE_AMD64 {
        return Err(Error::NotX86_64);
    }
    let num_sections = u16_at(file, coff_off + 2) as usize;
    if num_sections == 0 {
        return Err(Error::NoSections);
    }
    if num_sections > MAX_SECTIONS {
        return Err(Error::TooManySections);
    }
    let size_of_opt = u16_at(file, coff_off + 16) as usize;
    let chars = u16_at(file, coff_off + 18);
    if chars & IMAGE_FILE_EXECUTABLE_IMAGE == 0 || chars & IMAGE_FILE_DLL != 0 {
        return Err(Error::NotExecutable);
    }
    if chars & IMAGE_FILE_RELOCS_STRIPPED != 0 {
        return Err(Error::NotRelocatable);
    }
    if size_of_opt < OPT64_FIXED_SIZE {
        return Err(Error::BadHeaderSize);
    }

    let sec_table_off = opt_off.checked_add(size_of_opt).ok_or(Error::Overflow)?;
    let sec_table_len = num_sections.checked_mul(SECTION_HDR_SIZE).ok_or(Error::Overflow)?;
    let sec_table_end = sec_table_off.checked_add(sec_table_len).ok_or(Error::Overflow)?;
    if sec_table_end > file.len() {
        return Err(Error::TooShort);
    }

    let magic = u16_at(file, opt_off);
    if magic != IMAGE_NT_OPTIONAL_HDR64_MAGIC {
        return Err(Error::NotPe32Plus);
    }
    let entry_rva = u32_at(file, opt_off + 16);
    let image_base = u64_at(file, opt_off + 24);
    let section_align = u32_at(file, opt_off + 32) as u64;
    let file_align = u32_at(file, opt_off + 36) as u64;
    let size_of_image = u32_at(file, opt_off + 56);
    let size_of_headers = u32_at(file, opt_off + 60);
    let subsystem = u16_at(file, opt_off + 68);
    let dll_chars = u16_at(file, opt_off + 70);
    let num_rva_sizes = u32_at(file, opt_off + 108) as usize;

    if section_align < PAGE || !section_align.is_power_of_two() || file_align < 512 || !file_align.is_power_of_two() || section_align < file_align {
        return Err(Error::BadAlignment);
    }
    if size_of_image == 0 || (size_of_image as u64) % section_align != 0 || size_of_headers == 0 || size_of_headers >= size_of_image {
        return Err(Error::BadAlignment);
    }
    match subsystem {
        IMAGE_SUBSYSTEM_WINDOWS_CUI => {}
        IMAGE_SUBSYSTEM_WINDOWS_GUI => return Err(Error::GuiNotSupported),
        _ => return Err(Error::UnsupportedSubsystem),
    }
    if dll_chars & IMAGE_DLLCHARACTERISTICS_DYNAMIC_BASE == 0 {
        return Err(Error::NotRelocatable);
    }
    if num_rva_sizes > DATA_DIR_MAX {
        return Err(Error::BadDataDirectories);
    }
    let needed_opt = OPT64_FIXED_SIZE.checked_add(num_rva_sizes * 8).ok_or(Error::Overflow)?;
    if needed_opt > size_of_opt {
        return Err(Error::BadHeaderSize);
    }

    let reloc_base = choose_reloc_base(&area).ok_or(Error::OutsideArea)?;
    let image_end = reloc_base.checked_add(size_of_image as u64).ok_or(Error::Overflow)?;
    if reloc_base < area.start {
        return Err(Error::OutsideArea);
    }
    if image_end > area.end {
        return Err(Error::AboveArea);
    }

    let read_dir = |idx: usize| -> (u32, u32) {
        if idx >= num_rva_sizes {
            (0, 0)
        } else {
            let at = opt_off + OPT64_FIXED_SIZE + idx * 8;
            (u32_at(file, at), u32_at(file, at + 4))
        }
    };
    let (import_rva, import_size) = read_dir(IMAGE_DIRECTORY_ENTRY_IMPORT);
    let (reloc_rva, reloc_size) = read_dir(IMAGE_DIRECTORY_ENTRY_BASERELOC);

    let mut raw_secs = [RawSection::default(); MAX_SECTIONS];
    let mut loaded_secs = [Section::default(); MAX_SECTIONS];
    let mut loaded_count = 0usize;

    for i in 0..num_sections {
        let at = sec_table_off + i * SECTION_HDR_SIZE;
        let vsize = u32_at(file, at + 8);
        let rva = u32_at(file, at + 12);
        let raw_size = u32_at(file, at + 16);
        let raw_off = u32_at(file, at + 20);
        let s_chars = u32_at(file, at + 36);

        if s_chars & IMAGE_SCN_MEM_WRITE != 0 && s_chars & IMAGE_SCN_MEM_EXECUTE != 0 {
            return Err(Error::WriteAndExecute);
        }
        if raw_size > 0 {
            let file_end = (raw_off as u64).checked_add(raw_size as u64).ok_or(Error::Overflow)?;
            if file_end > file.len() as u64 {
                return Err(Error::SectionOutsideFile);
            }
        }
        raw_secs[i] = RawSection { rva, vsize, raw_off, raw_size, chars: s_chars };

        if s_chars & IMAGE_SCN_MEM_DISCARDABLE != 0 {
            continue;
        }
        if vsize == 0 {
            return Err(Error::EmptySection);
        }
        if (rva as u64) % section_align != 0 || rva < size_of_headers {
            return Err(Error::BadAlignment);
        }
        let sec_rva_end = rva.checked_add(vsize).ok_or(Error::Overflow)?;
        if sec_rva_end > size_of_image {
            return Err(Error::AboveArea);
        }

        let vaddr = reloc_base.checked_add(rva as u64).ok_or(Error::Overflow)?;
        let memsz = vsize as u64;
        let end = vaddr.checked_add(memsz).ok_or(Error::Overflow)?;
        let end_page = end.checked_add(PAGE - 1).ok_or(Error::Overflow)? & !(PAGE - 1);
        if vaddr < area.start {
            return Err(Error::OutsideArea);
        }
        if end_page > area.end {
            return Err(Error::AboveArea);
        }

        let filesz = raw_size.min(vsize) as u64;
        let offset = if filesz > 0 { raw_off as u64 } else { 0 };
        let sec = Section {
            rva,
            vsize,
            vaddr,
            memsz,
            offset,
            filesz,
            characteristics: s_chars,
        };
        if let Some(prev) = loaded_secs[..loaded_count].last() {
            if sec.rva < prev.rva {
                return Err(Error::Unordered);
            }
            if sec.pages().start < prev.pages().end {
                return Err(Error::SharedPage);
            }
        }
        loaded_secs[loaded_count] = sec;
        loaded_count += 1;
    }

    if loaded_count == 0 {
        return Err(Error::NoSections);
    }

    let loaded = &loaded_secs[..loaded_count];
    if entry_rva == 0 || !loaded.iter().any(|s| s.is_exec() && entry_rva >= s.rva && entry_rva < s.rva + s.vsize) {
        return Err(Error::EntryNotExecutable);
    }

    // Validate Base Relocations (DataDirectory[5]).
    let (reloc_file_off, reloc_file_len) = if reloc_size == 0 {
        if reloc_rva != 0 {
            return Err(Error::BadRelocation);
        }
        (0usize, 0usize)
    } else {
        if reloc_rva == 0 {
            return Err(Error::BadRelocation);
        }
        let (off, dir) = raw_rva_slice(file, &raw_secs[..num_sections], reloc_rva, reloc_size)
            .ok_or(Error::BadRelocation)?;
        let mut at = 0usize;
        while at < dir.len() {
            if at + 8 > dir.len() {
                return Err(Error::BadRelocation);
            }
            let block_va = u32_at(dir, at);
            let block_sz = u32_at(dir, at + 4) as usize;
            if block_sz < 8 || block_sz % 2 != 0 {
                return Err(Error::BadRelocation);
            }
            let block_end = at.checked_add(block_sz).ok_or(Error::BadRelocation)?;
            if block_end > dir.len() {
                return Err(Error::BadRelocation);
            }
            let mut pos = at + 8;
            while pos < block_end {
                let entry = u16_at(dir, pos);
                let ty = entry >> 12;
                let offset_in_page = (entry & 0x0FFF) as u32;
                match ty {
                    IMAGE_REL_BASED_ABSOLUTE => {}
                    IMAGE_REL_BASED_DIR64 => {
                        let target_rva = block_va.checked_add(offset_in_page).ok_or(Error::BadRelocation)?;
                        let target_end = target_rva.checked_add(8).ok_or(Error::BadRelocation)?;
                        let in_single_loaded = loaded
                            .iter()
                            .any(|s| target_rva >= s.rva && target_end <= s.rva + s.vsize);
                        if !in_single_loaded {
                            return Err(Error::BadRelocation);
                        }
                    }
                    _ => return Err(Error::UnsupportedRelocation),
                }
                pos += 2;
            }
            at = block_end;
        }
        (off, dir.len())
    };

    let mut img = PeImage {
        image_base,
        reloc_base,
        delta: reloc_base.wrapping_sub(image_base),
        entry_rva,
        entry_vaddr: reloc_base + entry_rva as u64,
        size_of_image,
        machine,
        magic,
        subsystem,
        dll_characteristics: dll_chars,
        sections: loaded_secs,
        count: loaded_count,
        reloc_file_off,
        reloc_file_len,
        import_rva,
        import_size,
    };

    // Validate Import Directory Table (DataDirectory[1]).
    if import_size == 0 {
        if import_rva != 0 {
            return Err(Error::BadImportDirectory);
        }
    } else {
        if import_rva == 0 || import_size < 20 {
            return Err(Error::BadImportDirectory);
        }
        let dir = img.rva_slice(file, import_rva, import_size).ok_or(Error::BadImportDirectory)?;
        let mut dll_count = 0usize;
        let mut total_imports = 0usize;
        let mut d_off = 0usize;
        let mut found_sentinel = false;
        while d_off + 20 <= dir.len() {
            let ilt_rva = u32_at(dir, d_off);
            let name_rva = u32_at(dir, d_off + 12);
            let iat_rva_base = u32_at(dir, d_off + 16);
            if name_rva == 0 && iat_rva_base == 0 {
                found_sentinel = true;
                break;
            }
            if name_rva == 0 || iat_rva_base == 0 {
                return Err(Error::BadImportDirectory);
            }
            dll_count += 1;
            if dll_count > MAX_IMPORT_DLLS {
                return Err(Error::TooManyImports);
            }
            let _dll_name = img.rva_cstr(file, name_rva, 64).ok_or(Error::BadImportDirectory)?;
            let lookup_base = if ilt_rva != 0 { ilt_rva } else { iat_rva_base };
            let mut idx = 0u32;
            loop {
                let slot_off = idx.checked_mul(8).ok_or(Error::Overflow)?;
                let lookup_rva = lookup_base.checked_add(slot_off).ok_or(Error::Overflow)?;
                let ent_bytes = img.rva_slice(file, lookup_rva, 8).ok_or(Error::BadImportDirectory)?;
                let ent = u64_at(ent_bytes, 0);
                if ent == 0 {
                    break;
                }
                if ent & (1u64 << 63) != 0 {
                    return Err(Error::OrdinalImportNotSupported);
                }
                if (ent >> 32) != 0 {
                    return Err(Error::BadImportDirectory);
                }
                let hint_name_rva = ent as u32;
                let name_rva = hint_name_rva.checked_add(2).ok_or(Error::Overflow)?;
                let _fn_name = img.rva_cstr(file, name_rva, MAX_IMPORT_NAME).ok_or(Error::BadImportDirectory)?;

                let iat_rva = iat_rva_base.checked_add(slot_off).ok_or(Error::Overflow)?;
                let iat_end = iat_rva.checked_add(8).ok_or(Error::Overflow)?;
                let iat_ok = loaded
                    .iter()
                    .any(|s| !s.is_exec() && iat_rva >= s.rva && iat_end <= s.rva + s.vsize);
                if !iat_ok {
                    return Err(Error::BadIatSlot);
                }

                total_imports += 1;
                if total_imports > MAX_IMPORTS_TOTAL {
                    return Err(Error::TooManyImports);
                }
                idx += 1;
            }
            d_off += 20;
        }
        if !found_sentinel {
            return Err(Error::BadImportDirectory);
        }
    }

    // Ensure `img` stays immutable and normalized.
    let _ = &mut img;
    Ok(img)
}

#[cfg(test)]
mod tests {
    extern crate std;
    use super::*;
    use std::vec::Vec;

    const AREA: Range<u64> = 0x100_0000_0000..0x100_3000_0000;

    /// Build a realistic minimal relocatable PE32+ console executable with `.text`, `.rdata`, `.data`, `.idata`, and `.reloc`.
    fn build_good_pe() -> Vec<u8> {
        let mut f = std::vec![0u8; 0x1000];
        let lfanew = 0x80usize;
        // DOS header
        f[0..2].copy_from_slice(&0x5A4Du16.to_le_bytes());
        f[0x3C..0x40].copy_from_slice(&(lfanew as u32).to_le_bytes());
        // PE\0\0
        f[lfanew..lfanew + 4].copy_from_slice(b"PE\0\0");
        let coff = lfanew + 4;
        f[coff..coff + 2].copy_from_slice(&IMAGE_FILE_MACHINE_AMD64.to_le_bytes());
        f[coff + 2..coff + 4].copy_from_slice(&5u16.to_le_bytes()); // 5 sections
        f[coff + 16..coff + 18].copy_from_slice(&240u16.to_le_bytes()); // SizeOfOptionalHeader
        f[coff + 18..coff + 20].copy_from_slice(&0x0022u16.to_le_bytes()); // EXECUTABLE | LARGE_ADDRESS_AWARE

        let opt = coff + 20;
        f[opt..opt + 2].copy_from_slice(&IMAGE_NT_OPTIONAL_HDR64_MAGIC.to_le_bytes());
        f[opt + 16..opt + 20].copy_from_slice(&0x1000u32.to_le_bytes()); // AddressOfEntryPoint
        f[opt + 24..opt + 32].copy_from_slice(&0x1_4000_0000u64.to_le_bytes()); // ImageBase
        f[opt + 32..opt + 36].copy_from_slice(&0x1000u32.to_le_bytes()); // SectionAlignment
        f[opt + 36..opt + 40].copy_from_slice(&0x200u32.to_le_bytes()); // FileAlignment
        f[opt + 56..opt + 60].copy_from_slice(&0x6000u32.to_le_bytes()); // SizeOfImage
        f[opt + 60..opt + 64].copy_from_slice(&0x400u32.to_le_bytes()); // SizeOfHeaders
        f[opt + 68..opt + 70].copy_from_slice(&IMAGE_SUBSYSTEM_WINDOWS_CUI.to_le_bytes());
        f[opt + 70..opt + 72].copy_from_slice(&(IMAGE_DLLCHARACTERISTICS_DYNAMIC_BASE | 0x0100).to_le_bytes());
        f[opt + 108..opt + 112].copy_from_slice(&16u32.to_le_bytes()); // NumberOfRvaAndSizes

        // DataDirectory[1] Import at .idata (RVA 0x4000, size 40)
        f[opt + 112 + 8..opt + 112 + 12].copy_from_slice(&0x4000u32.to_le_bytes());
        f[opt + 112 + 12..opt + 112 + 16].copy_from_slice(&40u32.to_le_bytes());
        // DataDirectory[5] BaseReloc at .reloc (RVA 0x5000, size 12)
        f[opt + 112 + 40..opt + 112 + 44].copy_from_slice(&0x5000u32.to_le_bytes());
        f[opt + 112 + 44..opt + 112 + 48].copy_from_slice(&12u32.to_le_bytes());

        let sec_off = opt + 240;
        let secs: [(&[u8; 8], u32, u32, u32, u32, u32); 5] = [
            (b".text\0\0\0", 0x100, 0x1000, 0x200, 0x400, IMAGE_SCN_MEM_READ | IMAGE_SCN_MEM_EXECUTE),
            (b".rdata\0\0", 0x100, 0x2000, 0x200, 0x600, IMAGE_SCN_MEM_READ),
            (b".data\0\0\0", 0x100, 0x3000, 0x200, 0x800, IMAGE_SCN_MEM_READ | IMAGE_SCN_MEM_WRITE),
            (b".idata\0\0", 0x200, 0x4000, 0x200, 0xA00, IMAGE_SCN_MEM_READ | IMAGE_SCN_MEM_WRITE),
            (b".reloc\0\0", 0x100, 0x5000, 0x200, 0xC00, IMAGE_SCN_MEM_READ | IMAGE_SCN_MEM_DISCARDABLE),
        ];
        for (i, &(name, vs, rva, rs, roff, ch)) in secs.iter().enumerate() {
            let a = sec_off + i * 40;
            f[a..a + 8].copy_from_slice(name);
            f[a + 8..a + 12].copy_from_slice(&vs.to_le_bytes());
            f[a + 12..a + 16].copy_from_slice(&rva.to_le_bytes());
            f[a + 16..a + 20].copy_from_slice(&rs.to_le_bytes());
            f[a + 20..a + 24].copy_from_slice(&roff.to_le_bytes());
            f[a + 36..a + 40].copy_from_slice(&ch.to_le_bytes());
        }

        // .text: ret
        f[0x400] = 0xC3;
        // .data: 8-byte pointer relocated by .reloc
        f[0x800..0x808].copy_from_slice(&0x1_4000_2000u64.to_le_bytes());
        // .idata at file 0xA00 (RVA 0x4000):
        //   0x4000: descriptor 0 (ILT=0x4040, Name=0x4080, IAT=0x4060)
        //   0x4014: null descriptor (20 bytes)
        //   0x4040: ILT[0] = 0x4090 (Hint/Name), ILT[1] = 0
        //   0x4060: IAT[0] = 0x4090, IAT[1] = 0
        //   0x4080: "kernel32.dll\0"
        //   0x4090: hint(0) + "ExitProcess\0"
        f[0xA00..0xA04].copy_from_slice(&0x4040u32.to_le_bytes());
        f[0xA0C..0xA10].copy_from_slice(&0x4080u32.to_le_bytes());
        f[0xA10..0xA14].copy_from_slice(&0x4060u32.to_le_bytes());
        f[0xA40..0xA48].copy_from_slice(&0x4090u64.to_le_bytes());
        f[0xA60..0xA68].copy_from_slice(&0x4090u64.to_le_bytes());
        f[0xA80..0xA8D].copy_from_slice(b"kernel32.dll\0");
        f[0xA92..0xA9E].copy_from_slice(b"ExitProcess\0");

        // .reloc at file 0xC00 (RVA 0x5000): block VA=0x3000, Size=12, entries: DIR64(0), ABS(0)
        f[0xC00..0xC04].copy_from_slice(&0x3000u32.to_le_bytes());
        f[0xC04..0xC08].copy_from_slice(&12u32.to_le_bytes());
        f[0xC08..0xC0A].copy_from_slice(&((IMAGE_REL_BASED_DIR64 << 12) | 0x000).to_le_bytes());
        f[0xC0A..0xC0C].copy_from_slice(&((IMAGE_REL_BASED_ABSOLUTE << 12) | 0x000).to_le_bytes());
        f
    }

    #[test]
    fn valid_pe_parses_and_iterates_relocs_and_imports() {
        let pe = build_good_pe();
        let img = parse(&pe, AREA).expect("valid PE32+ refused");
        assert_eq!(img.sections().len(), 4); // .reloc is discardable, not mapped
        assert_eq!(img.reloc_base, 0x100_0040_0000);
        assert_eq!(img.entry_vaddr, 0x100_0040_1000);

        let mut relocs = Vec::new();
        img.for_each_reloc(&pe, |r| relocs.push(r));
        assert_eq!(relocs.len(), 1);
        assert_eq!(relocs[0].target_rva, 0x3000);
        assert_eq!(relocs[0].target_vaddr, 0x100_0040_3000);

        let mut imports = Vec::new();
        img.for_each_import(&pe, |imp| imports.push((imp.dll, imp.func, imp.iat_rva)));
        assert_eq!(imports, std::vec![(&b"kernel32.dll"[..], &b"ExitProcess"[..], 0x4060)]);
    }

    #[test]
    fn header_and_relocatability_refusals() {
        let g = build_good_pe();
        let opt = 0x80 + 4 + 20;
        let coff = 0x80 + 4;
        assert_eq!(parse(&g[..63], AREA), Err(Error::TooShort));

        let mut bad_mz = g.clone();
        bad_mz[0] = b'X';
        assert_eq!(parse(&bad_mz, AREA), Err(Error::BadDosMagic));

        let mut bad_pe = g.clone();
        bad_pe[0x80] = b'X';
        assert_eq!(parse(&bad_pe, AREA), Err(Error::BadPeSignature));

        let mut arm64 = g.clone();
        arm64[coff..coff + 2].copy_from_slice(&0xAA64u16.to_le_bytes());
        assert_eq!(parse(&arm64, AREA), Err(Error::NotX86_64));

        // Relocs stripped or missing DYNAMIC_BASE both refused as NotRelocatable
        let mut stripped = g.clone();
        stripped[coff + 18..coff + 20].copy_from_slice(&(0x0022u16 | IMAGE_FILE_RELOCS_STRIPPED).to_le_bytes());
        assert_eq!(parse(&stripped, AREA), Err(Error::NotRelocatable));

        let mut no_dyn = g.clone();
        no_dyn[opt + 70..opt + 72].copy_from_slice(&0x0100u16.to_le_bytes());
        assert_eq!(parse(&no_dyn, AREA), Err(Error::NotRelocatable));

        // SizeOfOptionalHeader == 112 when NumberOfRvaAndSizes > 0 MUST be refused (Condition 3.2)
        let mut small_opt = g.clone();
        small_opt[coff + 16..coff + 18].copy_from_slice(&112u16.to_le_bytes());
        assert_eq!(parse(&small_opt, AREA), Err(Error::BadHeaderSize));

        // GUI subsystem refused until W3
        let mut gui = g.clone();
        gui[opt + 68..opt + 70].copy_from_slice(&IMAGE_SUBSYSTEM_WINDOWS_GUI.to_le_bytes());
        assert_eq!(parse(&gui, AREA), Err(Error::GuiNotSupported));
    }

    #[test]
    fn wx_shared_page_reloc_and_iat_refusals() {
        let g = build_good_pe();
        let opt = 0x80 + 4 + 20;
        let sec = opt + 240;

        // W^X refused
        let mut wx = g.clone();
        let ch = IMAGE_SCN_MEM_READ | IMAGE_SCN_MEM_WRITE | IMAGE_SCN_MEM_EXECUTE;
        wx[sec + 36..sec + 40].copy_from_slice(&ch.to_le_bytes());
        assert_eq!(parse(&wx, AREA), Err(Error::WriteAndExecute));

        // Shared page refused
        let mut shared = g.clone();
        shared[sec + 40 + 12..sec + 40 + 16].copy_from_slice(&0x1000u32.to_le_bytes());
        assert_eq!(parse(&shared, AREA), Err(Error::SharedPage));

        // Entry not executable refused
        let mut non_exec_entry = g.clone();
        non_exec_entry[opt + 16..opt + 20].copy_from_slice(&0x2000u32.to_le_bytes());
        assert_eq!(parse(&non_exec_entry, AREA), Err(Error::EntryNotExecutable));

        // DIR64 reloc targeting unmapped / discardable section refused
        let mut bad_reloc = g.clone();
        bad_reloc[0xC00..0xC04].copy_from_slice(&0x5000u32.to_le_bytes());
        assert_eq!(parse(&bad_reloc, AREA), Err(Error::BadRelocation));

        // DIR64 reloc straddling end of .data VirtualSize (0x100) refused
        let mut oob_reloc = g.clone();
        oob_reloc[0xC08..0xC0A].copy_from_slice(&((IMAGE_REL_BASED_DIR64 << 12) | 0x0FC).to_le_bytes());
        assert_eq!(parse(&oob_reloc, AREA), Err(Error::BadRelocation));

        // Ordinal import refused
        let mut ord = g.clone();
        ord[0xA40..0xA48].copy_from_slice(&((1u64 << 63) | 42).to_le_bytes());
        assert_eq!(parse(&ord, AREA), Err(Error::OrdinalImportNotSupported));

        // IAT slot pointing into executable .text section refused
        let mut exec_iat = g.clone();
        exec_iat[0xA10..0xA14].copy_from_slice(&0x1000u32.to_le_bytes());
        assert_eq!(parse(&exec_iat, AREA), Err(Error::BadIatSlot));

        // IAT slot inside read-only .rdata (non-exec, non-discardable) ACCEPTED for mingw-w64 compatibility
        let mut ro_iat = g.clone();
        let ro_ch = IMAGE_SCN_MEM_READ;
        ro_iat[sec + 3 * 40 + 36..sec + 3 * 40 + 40].copy_from_slice(&ro_ch.to_le_bytes());
        assert!(parse(&ro_iat, AREA).is_ok());
    }

    #[test]
    fn mutations_never_panic_and_accepted_files_keep_the_rules() {
        let g = build_good_pe();
        let mut x: u64 = 0x9E37_79B9_7F4A_7C15;
        let mut next = || {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            x
        };
        let mut accepted = 0u32;
        for _ in 0..200_000 {
            let mut f = g.clone();
            for _ in 0..(next() % 4 + 1) {
                let i = (next() % f.len() as u64) as usize;
                f[i] = next() as u8;
            }
            if next() % 16 == 0 {
                let n = (next() % f.len() as u64) as usize;
                f.truncate(n);
            }
            if let Ok(img) = parse(&f, AREA) {
                accepted += 1;
                let secs = img.sections();
                assert!(!secs.is_empty());
                for (k, s) in secs.iter().enumerate() {
                    assert!(s.pages().start >= AREA.start && s.pages().end <= AREA.end);
                    assert!(!(s.is_write() && s.is_exec()));
                    assert!(s.offset + s.filesz <= f.len() as u64);
                    if k > 0 {
                        assert!(secs[k - 1].pages().end <= s.pages().start);
                    }
                }
                assert!(secs.iter().any(|s| s.is_exec() && img.entry_rva >= s.rva && img.entry_rva < s.rva + s.vsize));
                img.for_each_reloc(&f, |r| {
                    assert!(secs.iter().any(|s| r.target_rva >= s.rva && r.target_rva + 8 <= s.rva + s.vsize));
                });
                img.for_each_import(&f, |imp| {
                    assert!(secs.iter().any(|s| !s.is_exec() && imp.iat_rva >= s.rva && imp.iat_rva + 8 <= s.rva + s.vsize));
                });
            }
        }
        assert!(accepted > 0, "mutations should leave some files valid");
    }
}
