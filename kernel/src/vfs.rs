//! A minimal in-RAM filesystem (VFS v0).
//!
//! A flat namespace of small files held in a fixed static table — no heap churn,
//! no allocator pressure, bounded and leak-free. It backs the shell's file
//! commands (`ls/cat/write/rm/touch`) and stands up the "VFS core service"
//! concept from [`docs/02`]. A real copy-on-write on-disk filesystem (with
//! directories, snapshots, atomic updates) is a later Phase 1/2 build; this is
//! the interface and behavior, in memory.

use core::ptr::addr_of_mut;

pub const MAX_FILES: usize = 24;
const NAME_LEN: usize = 24;
/// Bytes a slot holds in RAM (big files, claude/vfs-big): a Nia app up to 16 KiB.
const DATA_LEN: usize = 16384;
/// What every classic caller sees of a file: `read_raw`, `read_str` and `write`
/// keep today's 512-byte view, so the shell commands, config and the editor are
/// unchanged. Only `read_full` / `write_full` (used by `nia::run_file`) and the
/// disk save and load see the whole file.
pub const MAX_FILE_BYTES: usize = 512;
/// The most a file can hold (whole-file API and disk).
pub const MAX_BIG_FILE_BYTES: usize = DATA_LEN;

#[derive(Clone, Copy)]
struct File {
    name: [u8; NAME_LEN],
    nlen: usize,
    data: [u8; DATA_LEN],
    dlen: usize,
    used: bool,
}

const EMPTY: File = File {
    name: [0; NAME_LEN],
    nlen: 0,
    data: [0; DATA_LEN],
    dlen: 0,
    used: false,
};

static mut FILES: [File; MAX_FILES] = [EMPTY; MAX_FILES];

// Last-modified time (Unix epoch seconds) per slot, parallel to FILES. Kept in a
// separate array so the on-disk File format (sync_to_disk) is unchanged. 0 = not
// written at runtime (e.g. a boot-seeded or disk-loaded file). In-RAM only.
static mut FILE_MTIME: [u32; MAX_FILES] = [0; MAX_FILES];

// A2 (the architect's change 3): a file whose checksum did not match at load (a save cut part way). Its bytes are
// kept and it is named on the console, in `ls`, and to an app that reads it; a fresh write clears the mark.
static mut FILE_DAMAGED: [bool; MAX_FILES] = [false; MAX_FILES];

/// Whether `name` was found damaged at load (a cut during a save) and has not been written since.
pub fn is_damaged(name: &str) -> bool {
    // SAFETY: a scalar read; find gives a valid index.
    find(name).map_or(false, |i| unsafe { addr_of_mut!(FILE_DAMAGED).cast::<bool>().add(i).read() })
}

fn set_damaged(i: usize, v: bool) {
    // SAFETY: i < MAX_FILES (callers index the table).
    unsafe { addr_of_mut!(FILE_DAMAGED).cast::<bool>().add(i).write(v) }
}

/// CRC-32 (IEEE, reflected, 0xEDB88320), continued from `crc` (start with 0xFFFF_FFFF, finish with `!`).
fn crc32_more(mut crc: u32, data: &[u8]) -> u32 {
    for &b in data {
        crc ^= b as u32;
        for _ in 0..8 {
            let mask = (crc & 1).wrapping_neg();
            crc = (crc >> 1) ^ (0xEDB8_8320 & mask);
        }
    }
    crc
}

/// A file's checksum on disk: its name, its length and every byte of it.
fn file_crc(name: &[u8], data: &[u8]) -> u32 {
    let c = crc32_more(0xFFFF_FFFF, name);
    let c = crc32_more(c, &(data.len() as u32).to_le_bytes());
    !crc32_more(c, data)
}

/// Current wall-clock epoch seconds from the PL031 RTC (for stamping writes).
fn rtc_now() -> u32 {
    // The *resolved* base: identical to the compile-time constant unless a live
    // device tree corrected it (milestone 2.726).
    let base = crate::board::resolved().rtc;
    if base == 0 {
        return 0; // no clock word (fuzz-host's board stub, as wall_secs): "not written at runtime"
    }
    // SAFETY: valid RTC MMIO on the active board (non-zero: checked above).
    unsafe { core::ptr::read_volatile(base as *const u32) }
}

#[inline]
unsafe fn file(i: usize) -> *mut File {
    (addr_of_mut!(FILES) as *mut File).add(i)
}

fn name_matches(f: *const File, name: &str) -> bool {
    // SAFETY: f is a valid table entry pointer.
    unsafe {
        let nb = name.as_bytes();
        if (*f).nlen != nb.len() {
            return false;
        }
        for i in 0..(*f).nlen {
            if (*f).name[i] != nb[i] {
                return false;
            }
        }
        true
    }
}

fn find(name: &str) -> Option<usize> {
    // SAFETY: single-threaded shell context.
    unsafe {
        for i in 0..MAX_FILES {
            if (*file(i)).used && name_matches(file(i), name) {
                return Some(i);
            }
        }
        None
    }
}

/// Why a NEW file's name is refused (the architect, 22 Nov: a name is plain text, so an app that types a name into an
/// engine as keys can never type a command). A file that already has such a name (an older kernel or tool made it)
/// keeps it: it stays readable, writable and removable; only new names are checked.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NameRefusal {
    Empty,
    TooLong,
    /// A byte below 0x20 or 0x7F (DEL): the first one found.
    ControlByte(u8),
    NotUtf8,
}

impl NameRefusal {
    /// The plain words a refusal line uses after "refused: ".
    pub fn text(self) -> &'static str {
        match self {
            NameRefusal::Empty => "a file needs a name",
            NameRefusal::TooLong => "a file name is at most 24 bytes",
            NameRefusal::ControlByte(_) => "a file name may not hold a control character",
            NameRefusal::NotUtf8 => "a file name must be text (UTF-8)",
        }
    }
}

/// The rule for a new name: 1 to 24 bytes, none below 0x20 or equal to 0x7F, valid UTF-8 (checked in that order).
pub fn check_new_name(name: &[u8]) -> Result<(), NameRefusal> {
    if name.is_empty() {
        return Err(NameRefusal::Empty);
    }
    if name.len() > NAME_LEN {
        return Err(NameRefusal::TooLong);
    }
    if let Some(&b) = name.iter().find(|&&b| b < 0x20 || b == 0x7F) {
        return Err(NameRefusal::ControlByte(b));
    }
    if core::str::from_utf8(name).is_err() {
        return Err(NameRefusal::NotUtf8);
    }
    Ok(())
}

/// Some(why) when writing `name` would have to create a new file and its name is refused; None when the file exists
/// already or the name is fine (a write can then still fail only because the table is full).
pub fn new_name_refusal(name: &str) -> Option<NameRefusal> {
    if find(name).is_some() {
        return None;
    }
    check_new_name(name.as_bytes()).err()
}

/// Create an empty file (or return the existing one). None if the table is full
/// or the name is refused for a new file (`check_new_name`).
pub fn create(name: &str) -> Option<usize> {
    if name.is_empty() || name.len() > NAME_LEN {
        return None;
    }
    if let Some(i) = find(name) {
        return Some(i);
    }
    if check_new_name(name.as_bytes()).is_err() {
        return None;
    }
    take_slot(name)
}

/// A free slot named `name`, with no name rule: for a file that already exists on a disk (the new file system's
/// flat files at mount, as the format 1 and 2 loader fills slots directly). None when the table is full.
fn take_slot(name: &str) -> Option<usize> {
    if name.is_empty() || name.len() > NAME_LEN {
        return None;
    }
    // SAFETY: single-threaded.
    unsafe {
        for i in 0..MAX_FILES {
            if !(*file(i)).used {
                let f = file(i);
                (*f).used = true;
                (*f).nlen = name.len();
                (*f).dlen = 0;
                (&mut (*f).name)[..name.len()].copy_from_slice(name.as_bytes());
                return Some(i);
            }
        }
        None
    }
}

/// Write bytes to `name` (creating it if needed), truncating to MAX_FILE_BYTES
/// (512), as every classic caller expects.
pub fn write(name: &str, data: &[u8]) -> bool {
    write_capped(name, data, MAX_FILE_BYTES)
}

/// Write up to MAX_BIG_FILE_BYTES (16 KiB). Only for whole-file users.
#[allow(dead_code)]
pub fn write_full(name: &str, data: &[u8]) -> bool {
    write_capped(name, data, MAX_BIG_FILE_BYTES)
}

fn write_capped(name: &str, data: &[u8], cap: usize) -> bool {
    let i = match create(name) {
        Some(i) => i,
        None => return false,
    };
    // SAFETY: valid index from create().
    unsafe {
        let f = file(i);
        let n = data.len().min(cap).min(DATA_LEN);
        (&mut (*f).data)[..n].copy_from_slice(&data[..n]);
        (*f).dlen = n;
        set_damaged(i, false); // a fresh write: whatever a cut save left is replaced
        // Stamp the last-modified time from the RTC (parallel array).
        addr_of_mut!(FILE_MTIME).cast::<u32>().add(i).write(rtc_now());
        // AFR-0011 V3: write-through into the new file system's open transaction (`sync` commits it)
        let n = (*f).dlen;
        v1_write(name, &(&(*f).data)[..n])
    }
}

/// Create `name` as an empty file if it does not exist, or (re)stamp its
/// last-modified time from the RTC if it does -- without touching its content.
/// Returns false only if the name is too long or the table is full.
pub fn touch(name: &str) -> bool {
    let i = match create(name) {
        Some(i) => i,
        None => return false,
    };
    // SAFETY: valid slot index from create(); parallel mtime array.
    unsafe { addr_of_mut!(FILE_MTIME).cast::<u32>().add(i).write(rtc_now()) };
    v1_touch(name);
    true
}

/// Last-modified time (Unix epoch seconds) of `name`, or None if it doesn't
/// exist. 0 means the file has not been written at runtime (seeded/loaded).
pub fn mtime_of(name: &str) -> Option<u32> {
    let i = find(name)?;
    // SAFETY: valid index into the parallel mtime array.
    Some(unsafe { addr_of_mut!(FILE_MTIME).cast::<u32>().add(i).read() })
}

/// Up to `cap` bytes of slot `i` (never past the slot: dlen is clamped).
fn slice_of(i: usize, cap: usize) -> &'static [u8] {
    // SAFETY: valid index; the length is clamped to DATA_LEN, so the slice stays
    // inside the 'static FILES table.
    unsafe {
        let f = file(i);
        let n = (*f).dlen.min(cap).min(DATA_LEN);
        core::slice::from_raw_parts((*f).data.as_ptr(), n)
    }
}

/// Read a file's raw bytes (files live in static storage → 'static): at most
/// the first MAX_FILE_BYTES (512), the classic view.
pub fn read_raw(name: &str) -> Option<&'static [u8]> {
    Some(slice_of(find(name)?, MAX_FILE_BYTES))
}

/// The whole file, up to MAX_BIG_FILE_BYTES. Only for whole-file users
/// (`nia::run_file`); every other caller keeps `read_raw`'s 512-byte view.
pub fn read_full(name: &str) -> Option<&'static [u8]> {
    Some(slice_of(find(name)?, MAX_BIG_FILE_BYTES))
}

/// Read a file's contents as a &str (at most the first 512 bytes).
pub fn read_str(name: &str) -> Option<&'static str> {
    core::str::from_utf8(slice_of(find(name)?, MAX_FILE_BYTES)).ok()
}

/// Delete a file. Returns false if it didn't exist.
pub fn remove(name: &str) -> bool {
    match find(name) {
        Some(i) => {
            // SAFETY: valid index.
            unsafe {
                (*file(i)).used = false;
            }
            set_damaged(i, false);
            v1_remove(name);
            true
        }
        None => v1_remove_unslotted(name),
    }
}

/// Delete slot `i`, whatever bytes its name holds (Files' Delete: a name `remove` cannot be given). Returns false if
/// the slot is not in use.
pub fn remove_at(i: usize) -> bool {
    if !is_used(i) {
        return false;
    }
    // SAFETY: is_used checked i < MAX_FILES.
    unsafe {
        (*file(i)).used = false;
    }
    set_damaged(i, false);
    true
}

pub fn is_used(i: usize) -> bool {
    // SAFETY: bounds-checked read.
    unsafe { i < MAX_FILES && (*file(i)).used }
}

/// The true size of slot `i` (can be over 512 for a big file).
pub fn size_of(i: usize) -> usize {
    // SAFETY: bounds-checked read.
    unsafe {
        if i < MAX_FILES {
            (*file(i)).dlen.min(DATA_LEN)
        } else {
            0
        }
    }
}

/// The name of slot `i` exactly as the file system holds it: any bytes (`name_of` shows "?" for a name that is not
/// UTF-8). Files checks these bytes before it opens a file (OPEN_WITH_PLAN.md section 4).
pub fn name_bytes(i: usize) -> &'static [u8] {
    if i >= MAX_FILES {
        return &[];
    }
    // SAFETY: i < MAX_FILES; the name points into the 'static FILES table.
    unsafe {
        let f = file(i);
        core::slice::from_raw_parts((*f).name.as_ptr(), (*f).nlen.min(NAME_LEN))
    }
}

pub fn name_of(i: usize) -> &'static str {
    // SAFETY: name points into the 'static FILES table.
    unsafe {
        let f = file(i);
        core::str::from_utf8(core::slice::from_raw_parts((*f).name.as_ptr(), (*f).nlen)).unwrap_or("?")
    }
}

/// Seed a couple of files so a fresh boot has something to `ls`/`cat`.
pub fn seed() {
    write("motd", SEED_MOTD);
    write("about.txt", SEED_ABOUT);
}

/// The first boot's seeds, as shipped in this image (AFR-0011 V3: `vfsformat` treats a seed as the system's only
/// while its bytes are exactly these; an edited motd is the person's).
const SEED_MOTD: &[u8] = b"Welcome to AfriSovera OS -- a sovereign, capability-secured OS.";
const SEED_ABOUT: &[u8] =
    b"AfriSovera: one codebase, WASM-native apps, no gatekeeper store,\nAI as an OS service. You own the device and the software on it.";

/// A seed whose bytes are still the shipped ones: the first boot's motd and about.txt, and the two samples every
/// boot writes (main.rs: sample.webapp and sample.apkmeta).
fn is_untouched_seed(name: &str, data: &[u8]) -> bool {
    (name == "motd" && data == SEED_MOTD)
        || (name == "about.txt" && data == SEED_ABOUT)
        || (name == "sample.webapp" && data == crate::web::sample())
        || (name == "sample.apkmeta" && data == crate::daraja::sample())
}

// --- Persistence: back the VFS with a virtio-blk disk (VFS-on-disk v0). ---
// On-disk layout (512-byte sectors): sector 0 = superblock (magic + file count);
// slot i uses two sectors: metadata (used flag + name + nlen + dlen) then data.
// Minimal flat format, not a journaling FS.
//
// Big files (claude/vfs-big). The magic stays AFRIVFS1 (the PC drivers claim a
// disk by it) and sectors 0-48 keep their layout. A file over 512 bytes keeps
// dlen = 512 in its meta sector (an old kernel reads a safe 512-byte prefix) and
// its true length at meta offset 37 (META_TRUE); superblock byte 12 = 2 says the
// extension is in use. Slot i's bytes 512.. live in sectors 128 + 31*i to
// 128 + 31*i + 30 (EXT_FIRST, EXT_PER): past the disk self-test at sector 100,
// ending at 871, below the USB table backup at 2048. A disk or partition under
// 872 sectors saves big files as their first 512 bytes, with a line. With no big
// file the image is byte-identical to the old format (no flag, no length, no
// extension). Downgrade: an old kernel shows the 512-byte prefix and its next
// sync clears the flag, so big files are then cut to 512 bytes on disk.
const DISK_MAGIC: &[u8; 8] = b"AFRIVFS1";
const SB_FLAGS: usize = 12;
const SB_BIG: u8 = 2;
const META_TRUE: usize = 1 + NAME_LEN + 12;
// A2 (the architect's change 3, 14 Nov 2026): format version 2 adds checksums. Each file's meta sector holds the
// CRC-32 of its name, length and bytes at META_CRC, and META_SUM_MARK there says the CRC is present; the
// superblock holds the version at SB_VER and a CRC-32 of its first 16 bytes at SB_CRC. An older image has zeros
// there: it loads as before, unchecked. An older kernel ignores these bytes, and its next save writes none.
const META_CRC: usize = META_TRUE + 4; // 41
const META_SUM: usize = META_CRC + 4; // 45
const META_SUM_MARK: u8 = 0xC1;
/// A file found damaged keeps this mark through later saves (every boot's full sync included), so the damage is
/// never written over with a fresh checksum of the mixed bytes; a fresh write of the file clears it.
const META_DAMAGED_MARK: u8 = 0xDA;
const SB_VER: usize = 13;
const SB_VERSION: u8 = 2;
const SB_CRC: usize = 16;
const EXT_FIRST: u64 = 128;
const EXT_PER: u64 = 31;
const EXT_END: u64 = EXT_FIRST + EXT_PER * MAX_FILES as u64; // 872: sectors needed for big files

fn ext_sector(i: usize, k: usize) -> u64 {
    EXT_FIRST + EXT_PER * i as u64 + k as u64
}

/// Sectors of extension a file of `len` bytes uses (0 for 512 bytes or less).
fn ext_sectors(len: usize) -> usize {
    len.saturating_sub(512).div_ceil(512)
}

/// Whether any file needs the extension (a file over 512 bytes) and the disk has room for it.
unsafe fn big_in_use(room: bool) -> bool {
    room && (0..MAX_FILES).any(|i| (*file(i)).used && (*file(i)).dlen.min(DATA_LEN) > 512)
}

/// Write slot `i`'s extension sectors (a file over 512 bytes, when there is room), then its first 512 bytes, then
/// its meta sector with the checksum last, so a cut before the meta leaves the old checksum and the file is found
/// damaged at load, never silently mixed. Returns false when a sector write failed.
unsafe fn write_slot(i: usize, big: bool) -> bool {
    let fp = file(i);
    let len = (*fp).dlen.min(DATA_LEN);
    let mut ok = true;
    if (*fp).used && big && len > 512 {
        for k in 0..ext_sectors(len) {
            let mut sec = [0u8; 512];
            let from = 512 + k * 512;
            let to = (from + 512).min(len);
            sec[..to - from].copy_from_slice(&(&(*fp).data)[from..to]);
            ok &= crate::virtio::write_sector(ext_sector(i, k), &sec);
        }
    }
    ok &= write_first(i);
    ok &= write_meta(i, big);
    ok
}

/// Slot i's first 512 bytes (sector 2 + 2i).
unsafe fn write_first(i: usize) -> bool {
    let fp = file(i);
    let mut data = [0u8; 512];
    data.copy_from_slice(&(&(*fp).data)[..512]);
    crate::virtio::write_sector(1 + (i as u64) * 2 + 1, &data)
}

/// The full sync's order for slot i, sector by sector as before: meta (1 + 2i), then the first 512 bytes (2 + 2i).
unsafe fn write_meta_and_first(i: usize, big: bool) -> bool {
    write_meta(i, big) & write_first(i)
}

/// Slot i's meta sector, with the file's checksum (format version 2).
unsafe fn write_meta(i: usize, big: bool) -> bool {
    let fp = file(i);
    let len = (*fp).dlen.min(DATA_LEN);
    let mut meta = [0u8; 512];
    if (*fp).used {
        meta[0] = 1;
        meta[1..1 + NAME_LEN].copy_from_slice(&(*fp).name);
        let o = 1 + NAME_LEN;
        let kept = if big { len } else { len.min(512) };
        meta[o..o + 4].copy_from_slice(&((*fp).nlen as u32).to_le_bytes());
        meta[o + 4..o + 8].copy_from_slice(&(len.min(512) as u32).to_le_bytes());
        if big && len > 512 {
            meta[META_TRUE..META_TRUE + 4].copy_from_slice(&(len as u32).to_le_bytes());
        }
        // mtime lives in the free space of this slot's meta sector, past the existing fields, so no offsets shift
        // and an old image (zero there) loads back as mtime 0 = "unknown".
        let mt = addr_of_mut!(FILE_MTIME).cast::<u32>().add(i).read();
        meta[o + 8..o + 12].copy_from_slice(&mt.to_le_bytes());
        let nm = &(&(*fp).name)[..(*fp).nlen.min(NAME_LEN)];
        meta[META_CRC..META_CRC + 4].copy_from_slice(&file_crc(nm, &(&(*fp).data)[..kept]).to_le_bytes());
        let damaged = addr_of_mut!(FILE_DAMAGED).cast::<bool>().add(i).read();
        meta[META_SUM] = if damaged { META_DAMAGED_MARK } else { META_SUM_MARK };
    }
    crate::virtio::write_sector(1 + (i as u64) * 2, &meta)
}

/// The superblock: magic, file count, the big flag, the format version and its own checksum.
unsafe fn write_superblock(big: bool) -> bool {
    let mut sb = [0u8; 512];
    sb[..8].copy_from_slice(DISK_MAGIC);
    let count = (0..MAX_FILES).filter(|&i| (*file(i)).used).count() as u32;
    sb[8..12].copy_from_slice(&count.to_le_bytes());
    if big {
        sb[SB_FLAGS] = SB_BIG;
    }
    sb[SB_VER] = SB_VERSION;
    let c = !crc32_more(0xFFFF_FFFF, &sb[..SB_CRC]);
    sb[SB_CRC..SB_CRC + 4].copy_from_slice(&c.to_le_bytes());
    crate::virtio::write_sector(0, &sb)
}

/// Save one file (A2: an app's file_write), not the whole VFS: its extension, its first sector, its meta (with the
/// checksum), then the superblock, then an explicit `blk_flush` (AFR-0011 V2), so the save is on the medium before
/// the app hears it saved. Until V2 this read and rewrote the VFS's last sector so the PC drivers' flush ran (the
/// architect's A2 follow-up replaced that). Returns false with no disk, no such file, a failed sector write, or a
/// flush that could not confirm the save (a write error, a flush that failed or got no answer, a trial boot), so
/// file_write's -2 says the truth. A disk too small for big files gets the full sync's rule (the first 512 bytes, a
/// line).
pub fn sync_file(name: &str) -> bool {
    if !crate::virtio::blk_present() {
        return false;
    }
    // AFR-0011 V3: on the new file system a save is one commit of everything written so far
    if v1_mounted() {
        return find(name).is_some() && v1_sync();
    }
    // SAFETY: scalar read.
    if unsafe { V1_HELD } {
        return false; // a v1 volume not mounted here: never write the old format over it
    }
    let Some(i) = find(name) else { return false };
    // SAFETY: single-threaded shell or interpreter context.
    unsafe {
        let room = crate::virtio::blk_capacity() >= EXT_END;
        if !room && (*file(i)).dlen > 512 {
            crate::kprintln!("[vfs] disk too small for files over 512 bytes: {} saved as 512 bytes", name);
        }
        let big = big_in_use(room);
        let ok = write_slot(i, big) && write_superblock(big);
        // the flush runs even after a failed write, so the disk's cache is never left holding half a save
        crate::virtio::blk_flush() && ok
    }
}

/// Serialize the current VFS to the disk. Returns true if written.
pub fn sync_to_disk() -> bool {
    if !crate::virtio::blk_present() {
        crate::kprintln!("[vfs] no disk attached — nothing to sync");
        return false;
    }
    // AFR-0011 V3: the new file system commits its open transaction
    if v1_mounted() {
        return v1_sync();
    }
    // SAFETY: scalar read.
    if unsafe { V1_HELD } {
        crate::kprintln!("[vfs] this disk holds the new file system, which is not mounted here: nothing written, the files stay in memory");
        return false;
    }
    // SAFETY: single-threaded shell/boot context.
    unsafe {
        // Big files first: their extension sectors go out BEFORE sectors 0-48, so the PC drivers' flush at the end
        // of the VFS area still ends the save, and a cut mid-save leaves the old metadata (and, since A2, the old
        // checksum, so the file is found damaged rather than silently mixed).
        let room = crate::virtio::blk_capacity() >= EXT_END;
        for i in 0..MAX_FILES {
            if (*file(i)).used && (*file(i)).dlen.min(DATA_LEN) > 512 && !room {
                crate::kprintln!(
                    "[vfs] disk too small for files over 512 bytes ({} sectors, {} needed): {} saved as 512 bytes",
                    crate::virtio::blk_capacity(),
                    EXT_END,
                    name_of(i)
                );
            }
        }
        let big = big_in_use(room);
        // the extensions first (write_slot writes a slot's extension, then its sectors 1 + 2i and 2 + 2i: here the
        // extensions of every slot go out before sector 0, as before)
        for i in 0..MAX_FILES {
            let fp = file(i);
            let len = (*fp).dlen.min(DATA_LEN);
            if (*fp).used && big && len > 512 {
                for k in 0..ext_sectors(len) {
                    let mut sec = [0u8; 512];
                    let from = 512 + k * 512;
                    let to = (from + 512).min(len);
                    sec[..to - from].copy_from_slice(&(&(*fp).data)[from..to]);
                    crate::virtio::write_sector(ext_sector(i, k), &sec);
                }
            }
        }
        write_superblock(big);
        let count = (0..MAX_FILES).filter(|&i| (*file(i)).used).count();
        for i in 0..MAX_FILES {
            write_meta_and_first(i, big);
        }
        crate::kprintln!("[vfs] synced {} files to disk", count);
        true
    }
}

/// Restore the VFS from disk if a valid filesystem is present. Returns true if
/// restored (replacing the in-RAM contents).
pub fn load_from_disk() -> bool {
    if !crate::virtio::blk_present() {
        return false;
    }
    // SAFETY: single-threaded boot context.
    unsafe {
        let mut sb = [0u8; 512];
        if !crate::virtio::read_sector(0, &mut sb) {
            return false;
        }
        // AFR-0011 V3: format 3 (the new file system) is mounted through afrifs, behind its gate
        if &sb[..8] == b"AFRIVFS2" {
            return v1_mount();
        }
        if &sb[..8] != DISK_MAGIC {
            return false; // blank/foreign disk — keep the in-RAM VFS
        }
        let flagged = sb[SB_FLAGS] == SB_BIG;
        let room = crate::virtio::blk_capacity() >= EXT_END;
        if sb[SB_VER] == SB_VERSION {
            let c = !crc32_more(0xFFFF_FFFF, &sb[..SB_CRC]);
            if sb[SB_CRC..SB_CRC + 4] != c.to_le_bytes() {
                crate::kprintln!("[vfs] the disk's superblock checksum does not match; each file is still checked by its own");
            }
        }
        let mut restored = 0u32;
        for i in 0..MAX_FILES {
            let mut meta = [0u8; 512];
            crate::virtio::read_sector(1 + (i as u64) * 2, &mut meta);
            let fp = file(i);
            if meta[0] == 1 {
                (*fp).used = true;
                (*fp).name.copy_from_slice(&meta[1..1 + NAME_LEN]);
                let o = 1 + NAME_LEN;
                // Clamp everything read from the disk: a damaged image must
                // never give a slice past the slot.
                (*fp).nlen = (u32::from_le_bytes([meta[o], meta[o + 1], meta[o + 2], meta[o + 3]]) as usize)
                    .min(NAME_LEN);
                (*fp).dlen = (u32::from_le_bytes([meta[o + 4], meta[o + 5], meta[o + 6], meta[o + 7]]) as usize)
                    .min(512);
                let t = &meta[META_TRUE..META_TRUE + 4];
                let truelen = (u32::from_le_bytes([t[0], t[1], t[2], t[3]]) as usize).min(DATA_LEN);
                let mt = u32::from_le_bytes([meta[o + 8], meta[o + 9], meta[o + 10], meta[o + 11]]);
                addr_of_mut!(FILE_MTIME).cast::<u32>().add(i).write(mt);
                let mut data = [0u8; 512];
                crate::virtio::read_sector(1 + (i as u64) * 2 + 1, &mut data);
                (&mut (*fp).data)[..512].copy_from_slice(&data);
                if flagged && truelen > 512 {
                    // The extension: only with the flag, only within the disk.
                    let mut whole = room;
                    for k in 0..ext_sectors(truelen) {
                        if !whole {
                            break;
                        }
                        let mut sec = [0u8; 512];
                        whole = crate::virtio::read_sector(ext_sector(i, k), &mut sec);
                        let from = 512 + k * 512;
                        let to = (from + 512).min(truelen);
                        (&mut (*fp).data)[from..to].copy_from_slice(&sec[..to - from]);
                    }
                    if whole {
                        (*fp).dlen = truelen;
                    } else {
                        crate::kprintln!(
                            "[vfs] {}: the part past 512 bytes could not be read; keeping the first 512 bytes",
                            name_of(i)
                        );
                    }
                }
                // A2: a file saved with a checksum must match it, else a save was cut part way. Keep its bytes, name
                // it, and mark it damaged (ls, file_read); never pass a mix of old and new off as the file.
                let marked = meta[META_SUM] == META_DAMAGED_MARK;
                let damaged = marked || meta[META_SUM] == META_SUM_MARK && {
                    let want = u32::from_le_bytes([meta[META_CRC], meta[META_CRC + 1], meta[META_CRC + 2], meta[META_CRC + 3]]);
                    let nm = &(&(*fp).name)[..(*fp).nlen];
                    file_crc(nm, &(&(*fp).data)[..(*fp).dlen]) != want
                };
                set_damaged(i, damaged);
                if marked {
                    crate::kprintln!("[vfs] {} is still marked damaged (a cut during an earlier save)", name_of(i));
                } else if damaged {
                    crate::kprintln!(
                        "[vfs] {} was damaged by a cut during a save; its bytes are kept as {} and marked damaged",
                        name_of(i),
                        name_of(i)
                    );
                }
                restored += 1;
            } else {
                set_damaged(i, false);
                (*fp).used = false;
                addr_of_mut!(FILE_MTIME).cast::<u32>().add(i).write(0);
            }
        }
        crate::kprintln!("[vfs] VFS restored from disk: {} files", restored);
        true
    }
}

// =====================================================================================================================
// AFR-0011 V3: the new file system (format 3, AFRIVFS2) under the flat names.
//
// The crate `afrifs` does the format, the copy-on-write commit and the checks; this part connects it to the kernel:
// - the block layer (`KernelDisk`, over crate::virtio's sector calls and V2's blk_flush);
// - the flat names: write-through into afrifs's open transaction, `sync` commits (the architect's V3 rulings).
//   A name without `/` means /system/<name> for the system's own files (A2's rule, nia::is_system_file) and
//   /home/<name> for the rest; the 24-slot table keeps today's limit and its 512-byte and 16 KiB views;
// - the gate: v1 mounts only from an internal disk (NVMe, SATA, IDE, eMMC, virtio) until the fuzz campaign's clean
//   day; never from a USB stick or an SD card, and then nothing is ever written to that disk;
// - the heap check: mount and every commit need the measured peak plus 25% free (VFS_V3_PLAN.md section 3);
// - read-only on a U4 trial boot (`v1_set_trial`, and the PC rig's `vfs1-trial` switch).
// =====================================================================================================================

/// The block layer as afrifs sees it: the disk the VFS uses, in 512-byte sectors.
pub struct KernelDisk;

impl afrifs::Disk for KernelDisk {
    fn sectors(&self) -> u64 {
        crate::virtio::blk_capacity()
    }
    fn read(&mut self, sector: u64, buf: &mut [u8]) -> bool {
        for (i, c) in buf.chunks_mut(512).enumerate() {
            let mut s = [0u8; 512];
            if !crate::virtio::read_sector(sector + i as u64, &mut s) {
                return false;
            }
            c.copy_from_slice(&s);
        }
        true
    }
    fn write(&mut self, sector: u64, buf: &[u8]) -> bool {
        for (i, c) in buf.chunks(512).enumerate() {
            let mut s = [0u8; 512];
            s.copy_from_slice(c);
            if !crate::virtio::write_sector(sector + i as u64, &s) {
                return false;
            }
        }
        true
    }
    fn flush(&mut self) -> bool {
        crate::virtio::blk_flush()
    }
}

static mut V1: Option<afrifs::Fs<KernelDisk>> = None;
/// The disk holds a v1 volume this kernel did not mount (a removable disk, too little heap, or damage). Format 1 and
/// 2's saves must never write over it.
static mut V1_HELD: bool = false;
/// Set by U4 before the boot's load on a trial boot: v1 mounts read-only.
static mut V1_TRIAL: bool = false;

/// The heap peak afrifs/tests/heap.rs measured for mount, a 16 MiB save at the dirty cap and its commit, a read and
/// 2,000 creates (VFS_V3_PLAN.md section 3). Mount and each commit need this plus 25% free.
const V1_HEAP_PEAK: u64 = 2_355_624;

pub fn is_trial_ro() -> bool {
    #[cfg(target_arch = "x86_64")]
    {
        if crate::trial::on_trial() {
            return true;
        }
    }
    // SAFETY: scalar read, boot or shell context.
    (unsafe { V1_TRIAL }) || crate::virtio::vfs1_trial_test() || crate::virtio::disk_read_only()
}

fn v1() -> Option<&'static mut afrifs::Fs<KernelDisk>> {
    // SAFETY: single core, shell or boot context; no other reference to V1 lives across calls.
    let fs = unsafe { (*addr_of_mut!(V1)).as_mut() }?;
    // U4's trial boot turns the disks read only in trial::at_boot, after the mount: from then on the volume
    // refuses every change before anything is written (and a sync says nothing was saved)
    if is_trial_ro() && !fs.is_read_only() {
        fs.set_read_only();
    }
    Some(fs)
}

/// Whether the new file system is mounted.
pub fn v1_mounted() -> bool {
    v1().is_some()
}

/// U4: a trial boot mounts the new file system read-only (call before `load_from_disk`).
#[allow(dead_code)]
pub fn v1_set_trial() {
    // SAFETY: scalar write, boot context.
    unsafe { V1_TRIAL = true };
}

/// Sector 0 says the disk is AfriSovera's: format 1 or 2 (`AFRIVFS1`) or format 3 (`AFRIVFS2`).
pub fn is_ours(s0: &[u8]) -> bool {
    s0.len() >= 8 && (&s0[..8] == b"AFRIVFS1" || &s0[..8] == b"AFRIVFS2")
}

fn now_ns() -> u64 {
    rtc_now() as u64 * 1_000_000_000
}

#[cfg(target_arch = "x86_64")]
fn vmo_reserved() -> usize {
    crate::proc::vmo_reserved_pages()
}
#[cfg(not(target_arch = "x86_64"))]
fn vmo_reserved() -> usize {
    crate::process::vmo_reserved_pages()
}

/// The heap the kernel can still give: the arena's free bytes, plus the free frames the heap may grow into less the
/// pages memory objects have reserved (the architect's V3 rule).
fn heap_room() -> u64 {
    if crate::virtio::vfs1_heapshort_test() {
        return 1 << 20; // the rig's vfs1-heapshort switch
    }
    let frames = crate::frame::total_frames().saturating_sub(crate::frame::used_frames());
    crate::heap::free_bytes() as u64 + frames.saturating_sub(vmo_reserved()) as u64 * 4096
}

/// `need` plus 25% is free.
fn heap_ok(need: u64) -> bool {
    heap_room() >= need + need / 4
}

/// The disks v1 mounts from until the fuzz campaign's clean day: built in, never removable.
fn internal_disk() -> bool {
    matches!(crate::virtio::blk_name(), "virtio" | "nvme" | "ahci" | "ide" | "emmc")
}

fn flat_folder(name: &str) -> &'static [u8] {
    if crate::nia::is_system_file(name) {
        b"system"
    } else {
        b"home"
    }
}

/// The folder a flat name lives in, on the mounted volume.
fn v1_dir(fs: &mut afrifs::Fs<KernelDisk>, name: &str) -> Option<u64> {
    fs.lookup(afrifs::ROOT_INO, flat_folder(name)).ok()
}

/// Write-through: the flat file's whole contents into the open transaction. False (with a line) when the volume
/// refuses; true when no v1 volume is mounted.
fn v1_write(name: &str, data: &[u8]) -> bool {
    let Some(fs) = v1() else { return true };
    fs.now_ns = now_ns();
    let r = v1_dir(fs, name)
        .ok_or(afrifs::Error::Damaged)
        .and_then(|d| fs.create(d, name.as_bytes(), afrifs::KIND_FILE, false))
        .and_then(|ino| fs.write_all(ino, data));
    if let Err(e) = r {
        crate::kprintln!("[vfs] {} could not be written to the new file system ({:?}); it is kept in memory", name, e);
        return false;
    }
    true
}

fn v1_touch(name: &str) {
    let Some(fs) = v1() else { return };
    let now = now_ns();
    fs.now_ns = now;
    let r = v1_dir(fs, name)
        .ok_or(afrifs::Error::Damaged)
        .and_then(|d| fs.create(d, name.as_bytes(), afrifs::KIND_FILE, false))
        .and_then(|ino| fs.set_times(ino, now));
    if let Err(e) = r {
        crate::kprintln!("[vfs] {} could not be touched in the new file system ({:?})", name, e);
    }
}

fn v1_remove(name: &str) {
    let Some(fs) = v1() else { return };
    if let Some(d) = v1_dir(fs, name) {
        match fs.remove(d, name.as_bytes()) {
            Ok(()) | Err(afrifs::Error::NotFound) => {}
            Err(e) => crate::kprintln!("[vfs] {} could not be removed from the new file system ({:?})", name, e),
        }
    }
}

/// Remove a file that lives only on the mounted `afrifs` volume (for example a `> 16 KiB` streamed blob
/// intentionally kept out of the 24-slot `FILES` table).
fn v1_remove_unslotted(name: &str) -> bool {
    let Some(fs) = v1() else { return false };
    if is_trial_ro() || fs.is_read_only() {
        return false;
    }
    let Some(d) = v1_dir(fs, name) else { return false };
    if fs.lookup(d, name.as_bytes()).is_err() {
        return false;
    }
    match fs.remove(d, name.as_bytes()) {
        Ok(()) => true,
        Err(e) => {
            crate::kprintln!("[vfs] {} could not be removed from the new file system ({:?})", name, e);
            false
        }
    }
}

/// Visit every regular file on the mounted `afrifs` volume that is not in the 24-slot `FILES` table
/// (i.e. `> 16 KiB` streamed blobs), passing `(name, true_size, mtime_secs)`.
pub fn v1_for_each_large(mut f: impl FnMut(&str, u64, u32)) {
    let Some(fs) = v1() else { return };
    for folder in [&b"system"[..], &b"home"[..]] {
        let Ok(d) = fs.lookup(afrifs::ROOT_INO, folder) else { continue };
        let Ok(list) = fs.list(d) else { continue };
        for e in list {
            if e.kind != afrifs::KIND_FILE {
                continue;
            }
            let Ok(name) = core::str::from_utf8(&e.name) else { continue };
            if name.starts_with(".tmp.") || find(name).is_some() {
                continue;
            }
            let Ok(st) = fs.stat(e.ino) else { continue };
            f(name, st.size, (st.modified / 1_000_000_000) as u32);
        }
    }
}

/// The flat files of the mounted volume into the 24-slot table: /system's, then /home's (the table is cleared
/// first). Files over 16 KiB (`DATA_LEN`) stay out of `FILES` so they are never truncated to 16 KiB and never
/// consume the 24 flat slots; `stream_size`, `stream_read_at`, `ls`, and `rm` serve them directly from `v1()`.
fn v1_load_flat(fs: &mut afrifs::Fs<KernelDisk>) -> usize {
    // SAFETY: single-threaded boot context; indices below MAX_FILES.
    unsafe {
        for i in 0..MAX_FILES {
            (*file(i)).used = false;
            set_damaged(i, false);
            addr_of_mut!(FILE_MTIME).cast::<u32>().add(i).write(0);
        }
    }
    let mut n = 0usize;
    for folder in [&b"system"[..], &b"home"[..]] {
        let Ok(d) = fs.lookup(afrifs::ROOT_INO, folder) else { continue };
        let Ok(list) = fs.list(d) else {
            crate::kprintln!("[vfs] the new file system's /{} could not be read", core::str::from_utf8(folder).unwrap_or("?"));
            continue;
        };
        for e in list {
            if e.kind != afrifs::KIND_FILE {
                continue;
            }
            let Ok(name) = core::str::from_utf8(&e.name) else { continue };
            if name.len() > NAME_LEN || name.starts_with(".tmp.") || find(name).is_some() {
                continue;
            }
            let Ok(st) = fs.stat(e.ino) else { continue };
            if st.size > DATA_LEN as u64 {
                continue;
            }
            let Some(i) = take_slot(name) else { // an existing file: no new-name rule
                crate::kprintln!("[vfs] more than {} files: {} is not shown under the flat names", MAX_FILES, name);
                continue;
            };
            // SAFETY: valid slot from create(); the read fills at most DATA_LEN bytes of it.
            unsafe {
                let f = file(i);
                let got = fs.read_at(e.ino, 0, &mut (&mut (*f).data)[..]).unwrap_or(0);
                (*f).dlen = got.min(DATA_LEN);
                addr_of_mut!(FILE_MTIME).cast::<u32>().add(i).write((st.modified / 1_000_000_000) as u32);
            }
            n += 1;
        }
    }
    n
}

/// Boot: sector 0 says AFRIVFS2. Mount it, when the gate and the heap allow, and load the flat files; else keep the
/// in-memory files and never write to this disk.
fn v1_mount() -> bool {
    // SAFETY: scalar write, boot context.
    unsafe { V1_HELD = true };
    let disk = crate::virtio::blk_name();
    if !internal_disk() {
        crate::kprintln!(
            "[vfs] {} holds the new file system (AFRIVFS2); it is not mounted from a removable disk yet: the files stay in memory and nothing is written to it",
            disk
        );
        return false;
    }
    if !heap_ok(V1_HEAP_PEAK) {
        crate::kprintln!(
            "[vfs] not enough memory to mount the new file system ({} KiB free, {} KiB needed): the files stay in memory and nothing is written to the disk",
            heap_room() / 1024,
            (V1_HEAP_PEAK + V1_HEAP_PEAK / 4) / 1024
        );
        return false;
    }
    let (mut fs, m) = match afrifs::Fs::mount(KernelDisk) {
        Ok(x) => x,
        Err(e) => {
            crate::kprintln!("[vfs] the new file system on {} did not mount ({:?}): the disk is left untouched, the files stay in memory", disk, e);
            return false;
        }
    };
    // SAFETY: scalar read, boot context.
    let trial = unsafe { V1_TRIAL } || crate::virtio::vfs1_trial_test();
    if trial {
        fs.set_read_only();
    }
    if m.fell_back {
        crate::kprintln!("[vfs] the last save was cut part way; the one before it is in use (generation {})", m.generation);
    }
    if m.read_only && !trial {
        crate::kprintln!("[vfs] the new file system's free map is damaged: mounted read-only, nothing is written");
    }
    fs.now_ns = now_ns();
    let n = v1_load_flat(&mut fs);
    let ro = trial || m.read_only;
    // SAFETY: boot context, single core; nothing else holds V1.
    unsafe {
        *addr_of_mut!(V1) = Some(fs);
        V1_HELD = false;
    }
    crate::kprintln!(
        "[vfs] the new file system (AFRIVFS2) mounted on {}: generation {}, {} files{}",
        disk,
        m.generation,
        n,
        if trial { ", read-only on this trial boot (nothing is saved until the update is kept)" } else if ro { ", read-only" } else { "" }
    );
    true
}

/// `sync` with v1 mounted: commit the open transaction (after the heap check).
fn v1_sync() -> bool {
    let Some(fs) = v1() else { return false };
    let count = (0..MAX_FILES).filter(|&i| is_used(i)).count();
    if fs.is_read_only() {
        // before the "nothing changed" line: the writes refused on a read-only volume left nothing dirty
        crate::kprintln!("[vfs] the new file system is read-only here: nothing saved, the changes stay in memory");
        return false;
    }
    if !fs.dirty() {
        crate::kprintln!("[vfs] synced {} files to disk (the new file system: nothing changed since generation {})", count, fs.generation());
        return true;
    }
    if !heap_ok(V1_HEAP_PEAK) {
        crate::kprintln!(
            "[vfs] not enough memory to save now ({} KiB free, {} KiB needed): the changes stay in memory; save again once memory is freed",
            heap_room() / 1024,
            (V1_HEAP_PEAK + V1_HEAP_PEAK / 4) / 1024
        );
        return false;
    }
    fs.now_ns = now_ns();
    match fs.sync() {
        Ok(()) => {
            crate::kprintln!("[vfs] synced {} files to disk (the new file system, generation {})", count, fs.generation());
            true
        }
        Err(afrifs::Error::ReadOnly) => {
            crate::kprintln!("[vfs] the new file system is read-only here: nothing saved, the changes stay in memory");
            false
        }
        Err(e) => {
            crate::kprintln!(
                "[vfs] the save did not complete ({:?}): the disk still holds generation {}; the changes stay in memory until the next start",
                e,
                fs.generation()
            );
            false
        }
    }
}

/// `vfsformat v1 [yes <code>]`: the disk in use made a new file system, on the owner's code. Only an internal disk;
/// only a blank one or an AFRIVFS1 one holding none of the person's own files (the architect's V3 rule). The flat
/// files in memory go onto it and are saved.
pub fn cmd_vfsformat(rest: &str) {
    let mut it = rest.split_whitespace();
    if it.next() != Some("v1") {
        crate::kprintln!("vfsformat: say vfsformat v1 (the new file system, AFRIVFS2); nothing written");
        return;
    }
    let given = match (it.next(), it.next()) {
        (Some("yes"), Some(c)) => c.parse::<u32>().ok(),
        _ => None,
    };
    if !crate::virtio::blk_present() {
        crate::kprintln!("vfsformat: no disk is in use (claimdisk first); nothing written");
        return;
    }
    let disk = crate::virtio::blk_name();
    if v1_mounted() {
        crate::kprintln!("vfsformat: {} already holds the new file system; nothing written", disk);
        return;
    }
    if !internal_disk() {
        crate::kprintln!("vfsformat: {} is removable; the new file system goes only on a built-in disk for now; nothing written", disk);
        return;
    }
    // SAFETY: scalar read, shell context.
    if unsafe { V1_TRIAL } || crate::virtio::vfs1_trial_test() || crate::virtio::disk_read_only() {
        // a rollback would hand the disk to an older kernel that cannot read the new file system
        crate::kprintln!("vfsformat: this is a trial boot of an update; format once the update is kept; nothing written");
        return;
    }
    let cap = crate::virtio::blk_capacity();
    if cap < afrifs::MIN_SECTORS {
        crate::kprintln!("vfsformat: {} has {} MiB; the new file system needs 8 MiB; nothing written", disk, cap / 2048);
        return;
    }
    let mut s0 = [0u8; 512];
    if !crate::virtio::read_sector(0, &mut s0) {
        crate::kprintln!("vfsformat: {}'s first sector could not be read; nothing written", disk);
        return;
    }
    let blank = s0.iter().all(|&b| b == 0);
    if !blank && &s0[..8] != b"AFRIVFS1" {
        crate::kprintln!("vfsformat: {} holds other data; nothing written", disk);
        return;
    }
    // the person's own files (the architect's V3 rule): every file but the system's and the first boot's seeds whose
    // bytes are still the shipped ones. Not by mtime: files from older kernels, restored or tool-copied files carry
    // mtime 0 too, and they are the person's. Every boot with a disk saves the config, so a "blank" disk already holds
    // AFRIVFS1 with the config and the seeds by the time anyone can type this.
    let mine = (0..MAX_FILES)
        .filter(|&i| {
            is_used(i)
                && !crate::nia::is_system_file(name_of(i))
                && !is_untouched_seed(name_of(i), slice_of(i, MAX_BIG_FILE_BYTES))
        })
        .count();
    if !blank && mine > 0 {
        crate::kprintln!(
            "vfsformat: {} holds {} of your own files; moving them to the new file system is migration (step V4); nothing written",
            disk,
            mine
        );
        return;
    }
    let mut b = [0u8; 524];
    b[..512].copy_from_slice(&s0);
    b[512..520].copy_from_slice(&cap.to_le_bytes());
    b[520..524].copy_from_slice(b"v1fm");
    let code = !crc32_more(0xFFFF_FFFF, &b) & 0xFFFF;
    if given != Some(code) {
        crate::kprintln!(
            "vfsformat: {} ({} MiB, {}) would get the new file system (AFRIVFS2). Everything on it is replaced; the files in memory are saved onto it.",
            disk,
            cap / 2048,
            if blank { "blank" } else { "AfriSovera's old format, none of your own files (only the system's and the first boot's)" }
        );
        // the architect's ruling (16 Nov): the confirmation names the rollback floor U4's guard enforces
        #[cfg(target_arch = "x86_64")]
        crate::kprintln!(
            "vfsformat: after this, versions before {} cannot use this disk: updateback to them is refused, and an older AfriSovera booted by hand would hide these files",
            crate::update::RELEASE
        );
        #[cfg(not(target_arch = "x86_64"))]
        crate::kprintln!("vfsformat: after this, older AfriSovera builds cannot use this disk: booting one would hide these files");
        crate::kprintln!("vfsformat: to go ahead, type: vfsformat v1 yes {}", code);
        return;
    }
    if !heap_ok(V1_HEAP_PEAK) {
        crate::kprintln!("vfsformat: not enough memory for the new file system ({} KiB free); nothing written", heap_room() / 1024);
        return;
    }
    let mut vol = [0u8; 16];
    crate::rng::fill(&mut vol);
    let mut fs = match afrifs::Fs::format(KernelDisk, vol, now_ns()) {
        Ok(fs) => fs,
        Err(e) => {
            crate::kprintln!("vfsformat: the format did not complete ({:?}); the disk's label was not written, so it is as before", e);
            return;
        }
    };
    fs.now_ns = now_ns();
    // SAFETY: shell context, single core.
    unsafe {
        *addr_of_mut!(V1) = Some(fs);
        V1_HELD = false;
    }
    let mut n = 0;
    for i in 0..MAX_FILES {
        if is_used(i) {
            let name = name_of(i);
            if v1_write(name, slice_of(i, MAX_BIG_FILE_BYTES)) {
                n += 1;
            }
        }
    }
    if v1_sync() {
        crate::kprintln!("vfsformat: {} now holds the new file system (AFRIVFS2); {} files saved onto it", disk, n);
    }
}

/// `vfscheck`: the read-only walk of the mounted volume, after its own heap check.
pub fn cmd_vfscheck() {
    let Some(fs) = v1() else {
        crate::kprintln!("vfscheck: the new file system is not mounted here");
        return;
    };
    let need = fs.check_heap_needed();
    if !heap_ok(need) {
        crate::kprintln!(
            "vfscheck: not enough memory to check this volume ({} KiB free, {} KiB needed); nothing was checked",
            heap_room() / 1024,
            (need + need / 4) / 1024
        );
        return;
    }
    let r = fs.check();
    crate::kprintln!(
        "vfscheck: {} files, {} folders, {} blocks reached, {} blocks lost (marked used, reached by nothing), {} problem(s)",
        r.files,
        r.folders,
        r.blocks_reached,
        r.leaked,
        r.problems.len()
    );
    for p in r.problems.iter().take(10) {
        crate::kprintln!("vfscheck: {}", p);
    }
    if r.clean() {
        crate::kprintln!("vfscheck: clean");
    }
}

/// For `df`: the new file system's numbers, when mounted.
pub fn v1_df() {
    let Some(fs) = v1() else { return };
    let i = fs.fs_info();
    let used_pct = if i.area_blocks > 0 { 100 - i.free_blocks * 100 / i.area_blocks } else { 0 };
    crate::kprintln!(
        "new file system (AFRIVFS2): {} of {} MiB free ({}% used), generation {}, {} inode numbers left{}",
        i.free_blocks * 4 / 1024,
        i.area_blocks * 4 / 1024,
        used_pct,
        i.generation,
        i.inode_numbers_left,
        if i.read_only { ", read-only" } else { "" }
    );
    if i.inode_numbers_left < (afrifs::MAX_INODE / 10) {
        crate::kprintln!("new file system: 90% of its inode numbers are used; it will need compacting (vfscompact, later)");
    }
}

// =====================================================================================================================
// B1 (Wave 9 W9-1): Streamed Multi-MiB Neural Weight Ingress & SHA-256 Verification over afrifs V3.
//
// - Preserves the 24-slot 16 KiB `FILES` table (`DATA_LEN = 16,384`) unchanged for classic/flat callers and unmounted
//   `AFRIVFS1` volumes (`wasm-stream`, `persist-big`, `hesabu`).
// - When `v1_mounted()` is true, multi-MiB streams write through a staging inode `.tmp.<name>` with `fs.dirty_cap = 16`
//   (64 KiB dirty buffer cap), enforce a true volume-wide 25% free-space floor, compute incremental FIPS 180-4 SHA-256,
//   and commit atomically via `fs.rename` + `fs.sync()` (committing `afrifs`'s single open transaction).
// - Reads stream directly through `Fs::read_at_uncached` without polluting `Fs::cache` or truncating to 16 KiB.
// =====================================================================================================================

/// Maximum size of a single streamed file on `AFRIVFS2` (16 MiB).
pub const MAX_STREAM_BYTES: u64 = 16 * 1024 * 1024;
/// `.afriw` neural weight container header magic and fixed length.
pub const AFRIW_MAGIC: &[u8; 8] = b"AFRIW001";
pub const AFRIW_HDR_LEN: usize = 64;
/// `dirty_cap` used during a streamed write (`16 * 4 KiB = 64 KiB` dirty data ceiling).
const STREAM_DIRTY_CAP: usize = 16;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StreamErr {
    NotMounted,
    ReadOnly,
    BadName,
    SystemFile,
    NoStream,
    NotFound,
    NoSpace,
    TooBig,
    NoMemory,
    DigestMismatch,
    Damaged,
    Io,
}

impl StreamErr {
    pub fn as_str(self) -> &'static str {
        match self {
            StreamErr::NotMounted => "NotMounted",
            StreamErr::ReadOnly => "ReadOnly",
            StreamErr::BadName => "BadName",
            StreamErr::SystemFile => "SystemFile",
            StreamErr::NoStream => "NoStream",
            StreamErr::NotFound => "NotFound",
            StreamErr::NoSpace => "NoSpace",
            StreamErr::TooBig => "TooBig",
            StreamErr::NoMemory => "NoMemory",
            StreamErr::DigestMismatch => "DigestMismatch",
            StreamErr::Damaged => "Damaged",
            StreamErr::Io => "Io",
        }
    }
}

fn map_fs_err(e: afrifs::Error) -> StreamErr {
    match e {
        afrifs::Error::ReadOnly => StreamErr::ReadOnly,
        afrifs::Error::NoSpace | afrifs::Error::Quota => StreamErr::NoSpace,
        afrifs::Error::TooBig => StreamErr::TooBig,
        afrifs::Error::NotFound => StreamErr::NotFound,
        afrifs::Error::Damaged => StreamErr::Damaged,
        afrifs::Error::Invalid | afrifs::Error::NameTooLong | afrifs::Error::IsFolder | afrifs::Error::NotFolder => {
            StreamErr::BadName
        }
        _ => StreamErr::Io,
    }
}

struct V1Stream {
    active: bool,
    ino: u64,
    dir: u64,
    name: [u8; NAME_LEN],
    nlen: usize,
    tmp_name: [u8; NAME_LEN + 5],
    tmp_len: usize,
    written: u64,
    block_buf: [u8; afrifs::BLOCK],
    block_fill: usize,
    heap_base: usize,
    heap_peak_delta: usize,
}

static mut V1_STREAM: V1Stream = V1Stream {
    active: false,
    ino: 0,
    dir: 0,
    name: [0; NAME_LEN],
    nlen: 0,
    tmp_name: [0; NAME_LEN + 5],
    tmp_len: 0,
    written: 0,
    block_buf: [0; afrifs::BLOCK],
    block_fill: 0,
    heap_base: 0,
    heap_peak_delta: 0,
};

static mut V1_STREAM_HASH: crate::sha256::Sha256 = crate::sha256::Sha256::new();

fn stream_usable_blocks(fs: &afrifs::Fs<KernelDisk>, extra_blocks: u64) -> u64 {
    let info = fs.fs_info();
    let extra_meta = 4 * (extra_blocks / 256 + 1) + 2 * (extra_blocks / 32768 + 1);
    let floor = info.area_blocks / 4 + fs.meta_slack() + extra_meta;
    info.free_blocks.saturating_sub(floor)
}

fn v1_lookup_file(fs: &mut afrifs::Fs<KernelDisk>, name: &str) -> Option<(u64, afrifs::Stat)> {
    if name.is_empty() || name.len() > NAME_LEN || name.starts_with(".tmp.") {
        return None;
    }
    let dir = v1_dir(fs, name)?;
    let ino = fs.lookup(dir, name.as_bytes()).ok()?;
    let st = fs.stat(ino).ok()?;
    if st.kind != afrifs::KIND_FILE {
        return None;
    }
    Some((ino, st))
}

/// Current `dirty_cap` on the mounted `afrifs` volume (for diagnostics/tests).
pub fn v1_dirty_cap() -> Option<usize> {
    v1().map(|fs| fs.dirty_cap)
}

/// Maximum additional bytes streamable right now under the true 25% volume free-space floor.
pub fn stream_max_bytes() -> u64 {
    let Some(fs) = v1() else {
        return DATA_LEN as u64;
    };
    if !heap_ok(V1_HEAP_PEAK) || is_trial_ro() || fs.is_read_only() {
        return 0;
    }
    (stream_usable_blocks(fs, 0) * afrifs::BLOCK as u64).min(MAX_STREAM_BYTES)
}

/// Authoritative byte length of `name` (`v1()` `stat(ino).size` when mounted, else flat `FILES` table).
pub fn stream_size(name: &str) -> Option<u64> {
    if is_damaged(name) {
        return None;
    }
    if let Some(fs) = v1() {
        return v1_lookup_file(fs, name).map(|(_, st)| st.size);
    }
    read_full(name).map(|b| b.len() as u64)
}

/// Read up to `dst.len()` bytes of `name` from `off` using uncached `afrifs` extents when `v1()` is mounted.
pub fn stream_read_at(name: &str, off: u64, dst: &mut [u8]) -> Result<usize, StreamErr> {
    if is_damaged(name) {
        return Err(StreamErr::Damaged);
    }
    if let Some(fs) = v1() {
        let (ino, _) = v1_lookup_file(fs, name).ok_or(StreamErr::NotFound)?;
        return fs.read_at_uncached(ino, off, dst).map_err(map_fs_err);
    }
    let bytes = read_full(name).ok_or(StreamErr::NotFound)?;
    let off = usize::try_from(off).unwrap_or(usize::MAX);
    if off >= bytes.len() || dst.is_empty() {
        return Ok(0);
    }
    let n = (bytes.len() - off).min(dst.len());
    dst[..n].copy_from_slice(&bytes[off..off + n]);
    Ok(n)
}

/// Open a streamed write to `.tmp.<name>` on `v1()` with `dirty_cap = 16` (64 KiB) and incremental SHA-256.
pub fn stream_open_write(name: &str) -> Result<(), StreamErr> {
    if check_new_name(name.as_bytes()).is_err() || name.starts_with(".tmp.") {
        return Err(StreamErr::BadName);
    }
    if crate::nia::is_system_file(name) {
        return Err(StreamErr::SystemFile);
    }
    let Some(fs) = v1() else {
        return Err(StreamErr::NotMounted);
    };
    if is_trial_ro() || fs.is_read_only() {
        return Err(StreamErr::ReadOnly);
    }
    // Abort any dangling stream first so `.tmp.*` is unlinked and `dirty_cap` is clean.
    stream_abort();
    let Some(fs) = v1() else {
        return Err(StreamErr::NotMounted);
    };
    if !heap_ok(V1_HEAP_PEAK) {
        return Err(StreamErr::NoMemory);
    }
    if stream_usable_blocks(fs, 2) < 2 {
        return Err(StreamErr::NoSpace);
    }
    let heap_base = crate::heap::used();
    let dir = v1_dir(fs, name).ok_or(StreamErr::Io)?;
    if let Ok(existing) = fs.lookup(dir, name.as_bytes()) {
        if let Ok(st) = fs.stat(existing) {
            if st.kind != afrifs::KIND_FILE {
                return Err(StreamErr::BadName);
            }
            if st.flags & afrifs::FLAG_READ_ONLY != 0 {
                return Err(StreamErr::ReadOnly);
            }
        }
    }
    let mut tmp = [0u8; NAME_LEN + 5];
    tmp[..5].copy_from_slice(b".tmp.");
    tmp[5..5 + name.len()].copy_from_slice(name.as_bytes());
    let tlen = 5 + name.len();
    let _ = fs.remove(dir, &tmp[..tlen]);
    fs.now_ns = now_ns();
    let ino = fs.create(dir, &tmp[..tlen], afrifs::KIND_FILE, true).map_err(map_fs_err)?;
    fs.dirty_cap = STREAM_DIRTY_CAP;
    // SAFETY: single-threaded kernel/shell/interpreter context.
    unsafe {
        let st = &mut *addr_of_mut!(V1_STREAM);
        st.active = true;
        st.ino = ino;
        st.dir = dir;
        st.name[..name.len()].copy_from_slice(name.as_bytes());
        st.nlen = name.len();
        st.tmp_name[..tlen].copy_from_slice(&tmp[..tlen]);
        st.tmp_len = tlen;
        st.written = 0;
        st.block_fill = 0;
        st.heap_base = heap_base;
        st.heap_peak_delta = crate::heap::used().saturating_sub(heap_base);
        *addr_of_mut!(V1_STREAM_HASH) = crate::sha256::Sha256::new();
    }
    Ok(())
}

/// Append a chunk to the active `v1()` write stream, spilling 4 KiB blocks into `afrifs` at `dirty_cap = 16`.
pub fn stream_append(data: &[u8]) -> Result<u64, StreamErr> {
    // SAFETY: single-threaded kernel/shell/interpreter context.
    let active = unsafe { (*addr_of_mut!(V1_STREAM)).active };
    if !active {
        return Err(StreamErr::NoStream);
    }
    let Some(fs) = v1() else {
        stream_abort();
        return Err(StreamErr::NotMounted);
    };
    if is_trial_ro() || fs.is_read_only() {
        stream_abort();
        return Err(StreamErr::ReadOnly);
    }
    // SAFETY: single-threaded kernel/shell/interpreter context.
    unsafe {
        let st = &mut *addr_of_mut!(V1_STREAM);
        let Some(new_total) = st.written.checked_add(data.len() as u64) else {
            stream_abort();
            return Err(StreamErr::TooBig);
        };
        if new_total > MAX_STREAM_BYTES {
            stream_abort();
            return Err(StreamErr::TooBig);
        }
        let flushed_blocks = (st.written - st.block_fill as u64) / afrifs::BLOCK as u64;
        let needed_blocks = new_total.div_ceil(afrifs::BLOCK as u64);
        let add_blocks = needed_blocks.saturating_sub(flushed_blocks);
        if add_blocks > 0 && add_blocks > stream_usable_blocks(fs, add_blocks) {
            stream_abort();
            return Err(StreamErr::NoSpace);
        }
        (*addr_of_mut!(V1_STREAM_HASH)).update(data);
        fs.now_ns = now_ns();
        let mut pos = 0usize;
        while pos < data.len() {
            let space = afrifs::BLOCK - st.block_fill;
            let take = space.min(data.len() - pos);
            st.block_buf[st.block_fill..st.block_fill + take].copy_from_slice(&data[pos..pos + take]);
            st.block_fill += take;
            pos += take;
            if st.block_fill == afrifs::BLOCK {
                let flush_off = st.written + pos as u64 - afrifs::BLOCK as u64;
                if let Err(e) = fs.write_at(st.ino, flush_off, &st.block_buf) {
                    stream_abort();
                    return Err(map_fs_err(e));
                }
                st.block_fill = 0;
                let delta = crate::heap::used().saturating_sub(st.heap_base);
                if delta > st.heap_peak_delta {
                    st.heap_peak_delta = delta;
                }
            }
        }
        st.written = new_total;
        let delta = crate::heap::used().saturating_sub(st.heap_base);
        if delta > st.heap_peak_delta {
            st.heap_peak_delta = delta;
        }
        Ok(new_total)
    }
}

/// Commit the active `v1()` write stream: flushes tail bytes, checks optional SHA-256 digest, atomically renames
/// `.tmp.<name>` over `<name>`, calls `fs.sync()` (committing `afrifs`'s single open transaction), updates or clears
/// the 24-slot `FILES` table (`Condition 1.1`), and restores `fs.dirty_cap = afrifs::DEFAULT_DIRTY_CAP`.
pub fn stream_commit(expected_sha256: Option<&[u8; 32]>) -> Result<(u64, [u8; 32]), StreamErr> {
    // SAFETY: single-threaded kernel/shell/interpreter context.
    let active = unsafe { (*addr_of_mut!(V1_STREAM)).active };
    if !active {
        return Err(StreamErr::NoStream);
    }
    let Some(fs) = v1() else {
        stream_abort();
        return Err(StreamErr::NotMounted);
    };
    if is_trial_ro() || fs.is_read_only() {
        stream_abort();
        return Err(StreamErr::ReadOnly);
    }
    // SAFETY: single-threaded kernel/shell/interpreter context.
    unsafe {
        let st = &mut *addr_of_mut!(V1_STREAM);
        let mut name_buf = [0u8; NAME_LEN];
        let nlen = st.nlen;
        name_buf[..nlen].copy_from_slice(&st.name[..nlen]);
        let name = core::str::from_utf8(&name_buf[..nlen]).unwrap_or("");
        if crate::nia::is_system_file(name) {
            stream_abort();
            return Err(StreamErr::SystemFile);
        }
        if !heap_ok(V1_HEAP_PEAK) {
            stream_abort();
            return Err(StreamErr::NoMemory);
        }
        if st.block_fill > 0 {
            if stream_usable_blocks(fs, 1) < 1 {
                stream_abort();
                return Err(StreamErr::NoSpace);
            }
            let flush_off = st.written - st.block_fill as u64;
            let fill = st.block_fill;
            fs.now_ns = now_ns();
            if let Err(e) = fs.write_at(st.ino, flush_off, &st.block_buf[..fill]) {
                stream_abort();
                return Err(map_fs_err(e));
            }
            st.block_fill = 0;
        }
        let h = core::mem::replace(&mut *addr_of_mut!(V1_STREAM_HASH), crate::sha256::Sha256::new());
        let digest = h.finish();
        if let Some(want) = expected_sha256 {
            if digest != *want {
                stream_abort();
                return Err(StreamErr::DigestMismatch);
            }
        }
        let info = fs.fs_info();
        if info.free_blocks < info.area_blocks / 4 {
            stream_abort();
            return Err(StreamErr::NoSpace);
        }
        let delta = crate::heap::used().saturating_sub(st.heap_base);
        if delta > st.heap_peak_delta {
            st.heap_peak_delta = delta;
        }
        let dir = st.dir;
        let ino = st.ino;
        let total = st.written;
        let tlen = st.tmp_len;
        let mut tmp_buf = [0u8; NAME_LEN + 5];
        tmp_buf[..tlen].copy_from_slice(&st.tmp_name[..tlen]);
        fs.now_ns = now_ns();
        if let Err(e) = fs.rename(dir, &tmp_buf[..tlen], dir, &name_buf[..nlen]) {
            stream_abort();
            return Err(map_fs_err(e));
        }
        let sync_res = fs.sync();
        st.active = false;
        st.written = 0;
        st.block_fill = 0;
        fs.dirty_cap = afrifs::DEFAULT_DIRTY_CAP;
        if let Err(e) = sync_res {
            return Err(map_fs_err(e));
        }
        // Condition 1.1: keep 24-slot flat table coherent with AFRIVFS2.
        if total > DATA_LEN as u64 {
            if let Some(i) = find(name) {
                (*file(i)).used = false;
                set_damaged(i, false);
                addr_of_mut!(FILE_MTIME).cast::<u32>().add(i).write(0);
            }
        } else if let Some(i) = find(name).or_else(|| take_slot(name)) {
            let len = total as usize;
            let got = fs.read_at_uncached(ino, 0, &mut (&mut (*file(i)).data)[..len]).unwrap_or(0);
            (*file(i)).dlen = got.min(DATA_LEN);
            set_damaged(i, false);
            addr_of_mut!(FILE_MTIME).cast::<u32>().add(i).write(rtc_now());
        }
        let net_delta = crate::heap::used().saturating_sub(st.heap_base);
        let peak_delta = st.heap_peak_delta.max(net_delta);
        crate::kprintln!(
            "[vfs] stream_commit('{}', {} bytes): heap peak +{} B, net +{} B",
            name,
            total,
            peak_delta,
            net_delta
        );
        Ok((total, digest))
    }
}

/// Abort the active `v1()` write stream (if any): unlinks `.tmp.<name>`, frees uncommitted blocks, wipes SHA-256
/// state, and always restores `fs.dirty_cap = afrifs::DEFAULT_DIRTY_CAP`.
pub fn stream_abort() {
    // SAFETY: single-threaded kernel/shell/interpreter context.
    unsafe {
        let st = &mut *addr_of_mut!(V1_STREAM);
        let was_active = st.active;
        let dir = st.dir;
        let tlen = st.tmp_len;
        let mut tmp = [0u8; NAME_LEN + 5];
        if was_active {
            tmp[..tlen].copy_from_slice(&st.tmp_name[..tlen]);
        }
        st.active = false;
        st.written = 0;
        st.block_fill = 0;
        *addr_of_mut!(V1_STREAM_HASH) = crate::sha256::Sha256::new();
        if let Some(fs) = v1() {
            if was_active && !fs.is_read_only() {
                let _ = fs.remove(dir, &tmp[..tlen]);
            }
            fs.dirty_cap = afrifs::DEFAULT_DIRTY_CAP;
        }
    }
}

fn stream_hash_range(name: &str, start: u64, limit: Option<u64>) -> Result<(u64, [u8; 32]), StreamErr> {
    let mut h = crate::sha256::Sha256::new();
    let mut off = start;
    let mut total = 0u64;
    let mut stack_buf = [0u8; 1024];
    // SAFETY: single-threaded; when V1_STREAM is idle we reuse its 4 KiB buffer, else the 1 KiB stack buffer.
    let active = unsafe { (*addr_of_mut!(V1_STREAM)).active };
    loop {
        let left = limit.map(|l| l.saturating_sub(total)).unwrap_or(u64::MAX);
        if left == 0 {
            break;
        }
        let n = if !active {
            let cap = (afrifs::BLOCK as u64).min(left) as usize;
            let buf = unsafe { &mut (&mut (*addr_of_mut!(V1_STREAM)).block_buf)[..cap] };
            let got = stream_read_at(name, off, buf)?;
            if got == 0 {
                break;
            }
            h.update(&buf[..got]);
            got
        } else {
            let cap = (stack_buf.len() as u64).min(left) as usize;
            let got = stream_read_at(name, off, &mut stack_buf[..cap])?;
            if got == 0 {
                break;
            }
            h.update(&stack_buf[..got]);
            got
        };
        off += n as u64;
        total += n as u64;
    }
    Ok((total, h.finish()))
}

/// Incrementally compute (and optionally verify) the FIPS 180-4 SHA-256 digest of a file using uncached streaming.
pub fn verify_file_sha256(name: &str, expected: Option<&[u8; 32]>) -> Result<(u64, [u8; 32]), StreamErr> {
    let total = stream_size(name).ok_or_else(|| if is_damaged(name) { StreamErr::Damaged } else { StreamErr::NotFound })?;
    let (read_bytes, got) = stream_hash_range(name, 0, Some(total))?;
    if read_bytes != total {
        return Err(StreamErr::Damaged);
    }
    if let Some(want) = expected {
        if got != *want {
            return Err(StreamErr::DigestMismatch);
        }
    }
    Ok((total, got))
}

/// Verify an `.afriw` neural weight container (`AFRIW001` 64-byte header + incremental SHA-256 of payload).
pub fn verify_afriw(name: &str) -> Result<(u64, [u8; 32]), StreamErr> {
    let total = stream_size(name).ok_or_else(|| if is_damaged(name) { StreamErr::Damaged } else { StreamErr::NotFound })?;
    if total < AFRIW_HDR_LEN as u64 {
        return Err(StreamErr::Damaged);
    }
    let mut hdr = [0u8; AFRIW_HDR_LEN];
    let got_hdr = stream_read_at(name, 0, &mut hdr)?;
    if got_hdr != AFRIW_HDR_LEN || &hdr[0..8] != AFRIW_MAGIC {
        return Err(StreamErr::Damaged);
    }
    let version = u32::from_le_bytes([hdr[8], hdr[9], hdr[10], hdr[11]]);
    let flags = u32::from_le_bytes([hdr[12], hdr[13], hdr[14], hdr[15]]);
    if version != 1 || flags != 0 {
        return Err(StreamErr::Damaged);
    }
    let payload_len = u64::from_le_bytes([hdr[16], hdr[17], hdr[18], hdr[19], hdr[20], hdr[21], hdr[22], hdr[23]]);
    if (AFRIW_HDR_LEN as u64).checked_add(payload_len) != Some(total) {
        return Err(StreamErr::Damaged);
    }
    let mut want = [0u8; 32];
    want.copy_from_slice(&hdr[24..56]);
    let (hashed, got) = stream_hash_range(name, AFRIW_HDR_LEN as u64, Some(payload_len))?;
    if hashed != payload_len {
        return Err(StreamErr::Damaged);
    }
    if got != want {
        return Err(StreamErr::DigestMismatch);
    }
    Ok((total, got))
}

/// Shell diagnostics for B1 streamed weights (`weights sha256 <file> | verify <file> | cap`).
pub fn cmd_weights(rest: &str) {
    let mut it = rest.split_whitespace();
    let sub = it.next().unwrap_or("");
    let arg = it.next().unwrap_or("");
    match sub {
        "sha256" if !arg.is_empty() => match verify_file_sha256(arg, None) {
            Ok((sz, d)) => {
                let mut hex = [0u8; 64];
                crate::sha256::to_hex(&d, &mut hex);
                let s = core::str::from_utf8(&hex).unwrap_or("?");
                crate::kprintln!("weights sha256 {}: {} bytes sha256={}", arg, sz, s);
            }
            Err(e) => crate::kprintln!("weights sha256 {}: FAILED ({})", arg, e.as_str()),
        },
        "verify" if !arg.is_empty() => match verify_afriw(arg) {
            Ok((sz, d)) => {
                let mut hex = [0u8; 64];
                crate::sha256::to_hex(&d, &mut hex);
                let s = core::str::from_utf8(&hex).unwrap_or("?");
                crate::kprintln!("weights verify {}: ok ({} bytes, sha256={})", arg, sz, s);
            }
            Err(e) => crate::kprintln!("weights verify {}: FAILED ({})", arg, e.as_str()),
        },
        "cap" => {
            let cap = v1_dirty_cap().unwrap_or(0);
            let max = stream_max_bytes();
            crate::kprintln!("weights cap: dirty_cap={} max_bytes={} mounted={}", cap, max, v1_mounted());
        }
        _ => crate::kprintln!("usage: weights sha256 <file> | verify <file> | cap"),
    }
}

/// AfriHost SC-8a/SC-8b & L2c (AFR-0001 7.9): confined VFS scope roots on the PC kernel.
#[cfg(feature = "pc")]
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum ScopeKind {
    Www,
    AcmeChallenge,
    Zones,
    TlsKeys,
    Drive,
    AcmeWrite,
    Relay,
    Mail,
    MailKeys,
    ClusterKeys,
    ClusterKeysWrite,
    DriveSync,
    AiModels,
    AppWork { app: [u8; 32], app_len: u8 },
}

#[cfg(feature = "pc")]
pub fn valid_app_name(app: &[u8]) -> bool {
    !app.is_empty()
        && app.len() <= 32
        && app.iter().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || *b == b'_' || *b == b'-')
}

#[cfg(feature = "pc")]
impl ScopeKind {
    pub fn app_work(name: &[u8]) -> Option<Self> {
        if !valid_app_name(name) {
            return None;
        }
        let mut app = [0u8; 32];
        app[..name.len()].copy_from_slice(name);
        Some(Self::AppWork { app, app_len: name.len() as u8 })
    }
}

#[cfg(feature = "pc")]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ScopeErr {
    Inval,
    NoEnt,
    NotFile,
    NotEmpty,
    RoFs,
    NoSpc,
    Io,
}

#[cfg(feature = "pc")]
fn step_scope_dir(
    fs: &mut afrifs::Fs<KernelDisk>,
    dir: u64,
    part: &[u8],
    create_missing: bool,
) -> Result<u64, ScopeErr> {
    match fs.lookup(dir, part) {
        Ok(ino) => {
            let st = fs.stat(ino).map_err(|_| ScopeErr::NoEnt)?;
            if st.kind != afrifs::KIND_FOLDER {
                return Err(ScopeErr::NotFile);
            }
            Ok(ino)
        }
        Err(_) if create_missing => fs
            .create(dir, part, afrifs::KIND_FOLDER, false)
            .map_err(map_afrifs_scope_err),
        Err(_) => Err(ScopeErr::NoEnt),
    }
}

#[cfg(feature = "pc")]
fn resolve_scope_dir(
    fs: &mut afrifs::Fs<KernelDisk>,
    scope: ScopeKind,
    create_missing: bool,
) -> Result<u64, ScopeErr> {
    let mut dir = afrifs::ROOT_INO;
    match scope {
        ScopeKind::Www => {
            dir = step_scope_dir(fs, dir, b"srv", create_missing)?;
            step_scope_dir(fs, dir, b"www", create_missing)
        }
        ScopeKind::AcmeChallenge | ScopeKind::AcmeWrite => {
            dir = step_scope_dir(fs, dir, b"srv", create_missing)?;
            step_scope_dir(fs, dir, b"acme-challenge", create_missing)
        }
        ScopeKind::Zones => {
            dir = step_scope_dir(fs, dir, b"etc", create_missing)?;
            dir = step_scope_dir(fs, dir, b"afrihost", create_missing)?;
            step_scope_dir(fs, dir, b"zones", create_missing)
        }
        ScopeKind::TlsKeys => {
            dir = step_scope_dir(fs, dir, b"etc", create_missing)?;
            dir = step_scope_dir(fs, dir, b"afrihost", create_missing)?;
            step_scope_dir(fs, dir, b"tls", create_missing)
        }
        ScopeKind::Drive | ScopeKind::DriveSync => {
            dir = step_scope_dir(fs, dir, b"srv", create_missing)?;
            step_scope_dir(fs, dir, b"drive", create_missing)
        }
        ScopeKind::Relay => {
            dir = step_scope_dir(fs, dir, b"etc", create_missing)?;
            dir = step_scope_dir(fs, dir, b"afrihost", create_missing)?;
            step_scope_dir(fs, dir, b"relay", create_missing)
        }
        ScopeKind::Mail => {
            dir = step_scope_dir(fs, dir, b"srv", create_missing)?;
            step_scope_dir(fs, dir, b"mail", create_missing)
        }
        ScopeKind::MailKeys => {
            dir = step_scope_dir(fs, dir, b"etc", create_missing)?;
            dir = step_scope_dir(fs, dir, b"afrihost", create_missing)?;
            step_scope_dir(fs, dir, b"mail", create_missing)
        }
        ScopeKind::ClusterKeys | ScopeKind::ClusterKeysWrite => {
            dir = step_scope_dir(fs, dir, b"etc", create_missing)?;
            dir = step_scope_dir(fs, dir, b"afrihost", create_missing)?;
            step_scope_dir(fs, dir, b"cluster", create_missing)
        }
        ScopeKind::AiModels => {
            dir = step_scope_dir(fs, dir, b"srv", create_missing)?;
            dir = step_scope_dir(fs, dir, b"ai", create_missing)?;
            step_scope_dir(fs, dir, b"models", create_missing)
        }
        ScopeKind::AppWork { app, app_len } => {
            let name = &app[..(app_len as usize).min(32)];
            if !valid_app_name(name) {
                return Err(ScopeErr::Inval);
            }
            dir = step_scope_dir(fs, dir, b"srv", create_missing)?;
            dir = step_scope_dir(fs, dir, b"apps", create_missing)?;
            dir = step_scope_dir(fs, dir, name, create_missing)?;
            step_scope_dir(fs, dir, b"work", create_missing)
        }
    }
}

#[cfg(feature = "pc")]
fn valid_rel_subpath(rel: &str) -> bool {
    if rel.is_empty() || rel.len() > 128 {
        return false;
    }
    for b in rel.bytes() {
        if b == 0 || b == b'\\' || b < 0x20 || b == 0x7F {
            return false;
        }
    }
    for seg in rel.split('/') {
        if seg.is_empty() || seg == "." || seg == ".." || seg.len() > afrifs::MAX_NAME {
            return false;
        }
    }
    true
}

#[cfg(feature = "pc")]
#[derive(Clone, Copy, PartialEq, Eq)]
enum DriveRelOp {
    StatOrRead,
    WriteOrDelete,
    Mkdir,
    List,
}

#[cfg(feature = "pc")]
fn valid_sync_hex_id(seg: &str) -> bool {
    (16..=64).contains(&seg.len())
        && seg.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

#[cfg(feature = "pc")]
fn valid_drive_sync_rel(rel: &str, op: DriveRelOp) -> bool {
    if !valid_rel_subpath(rel) {
        return false;
    }
    let mut segs = [""; 6];
    let mut count = 0usize;
    for seg in rel.split('/') {
        if count >= 6 {
            return false;
        }
        segs[count] = seg;
        count += 1;
    }
    if count == 0 || !valid_app_name(segs[0].as_bytes()) {
        return false;
    }
    if count >= 2 && segs[1] == ".sync_tmp" {
        if count > 3 {
            return false;
        }
        if count == 2 {
            return matches!(op, DriveRelOp::Mkdir | DriveRelOp::List);
        }
        let leaf = segs[2];
        if leaf != "epochs.db" && !valid_sync_hex_id(leaf) {
            return false;
        }
        return matches!(op, DriveRelOp::StatOrRead | DriveRelOp::WriteOrDelete);
    }
    for &seg in &segs[1..count] {
        if seg.starts_with('.') || seg == ".sync_tmp" || seg == ".tokens.db" {
            return false;
        }
    }
    match op {
        DriveRelOp::StatOrRead | DriveRelOp::List => true,
        DriveRelOp::WriteOrDelete | DriveRelOp::Mkdir => count >= 2,
    }
}

#[cfg(feature = "pc")]
fn valid_read_subpath(scope: ScopeKind, rel: &str) -> bool {
    if !valid_rel_subpath(rel) {
        return false;
    }
    match scope {
        ScopeKind::Drive | ScopeKind::AiModels => !rel.split('/').any(|seg| seg.starts_with('.')),
        ScopeKind::DriveSync => valid_drive_sync_rel(rel, DriveRelOp::StatOrRead),
        _ => true,
    }
}

#[cfg(feature = "pc")]
fn valid_write_subpath(scope: ScopeKind, rel: &str) -> bool {
    if !valid_rel_subpath(rel) {
        return false;
    }
    if matches!(scope, ScopeKind::DriveSync) {
        return valid_drive_sync_rel(rel, DriveRelOp::WriteOrDelete);
    }
    let mut count = 0usize;
    for seg in rel.split('/') {
        if seg.starts_with('.') {
            return false;
        }
        count += 1;
        if count > 6 {
            return false;
        }
    }
    match scope {
        ScopeKind::Drive => count >= 2,
        ScopeKind::Mail => count >= 1,
        ScopeKind::AppWork { .. } => count >= 1,
        ScopeKind::AcmeWrite => {
            count == 1
                && (16..=128).contains(&rel.len())
                && rel.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
        }
        ScopeKind::Relay => count == 1 && rel == "epoch.dat",
        ScopeKind::ClusterKeysWrite => {
            count == 1 && matches!(rel, "peers.db" | "epoch.dat" | "cluster.conf" | "node.sk")
        }
        _ => false,
    }
}

#[cfg(feature = "pc")]
fn v1_resolve_scoped(
    fs: &mut afrifs::Fs<KernelDisk>,
    scope: ScopeKind,
    rel: &str,
) -> Result<(u64, afrifs::Stat), ScopeErr> {
    let dir = resolve_scope_dir(fs, scope, false)?;
    let mut cur = dir;
    let mut parts = rel.split('/');
    let Some(first) = parts.next() else { return Err(ScopeErr::Inval) };
    let mut seg = first;
    for next in parts {
        cur = fs.lookup(cur, seg.as_bytes()).map_err(|_| ScopeErr::NoEnt)?;
        let st = fs.stat(cur).map_err(|_| ScopeErr::NoEnt)?;
        if st.kind != afrifs::KIND_FOLDER {
            return Err(ScopeErr::NotFile);
        }
        seg = next;
    }
    let ino = fs.lookup(cur, seg.as_bytes()).map_err(|_| ScopeErr::NoEnt)?;
    let st = fs.stat(ino).map_err(|_| ScopeErr::NoEnt)?;
    if st.kind != afrifs::KIND_FILE {
        return Err(ScopeErr::NotFile);
    }
    Ok((ino, st))
}

#[cfg(feature = "pc")]
const FALLBACK_WWW_INDEX: &[u8] = b"<h1>AfriHost OK</h1>\n";
#[cfg(feature = "pc")]
const FALLBACK_ACME_TOK: &[u8] = b"valid-token_0123456789abcdef.afrihost-thumbprint\n";
#[cfg(feature = "pc")]
const FALLBACK_ZONE: &[u8] = b"ORIGIN afrisovera.local\nTTL 300\n@ 300 IN A 10.0.2.15\nwww 300 IN A 10.0.2.15\nwww 300 IN AAAA 2001:db8::1\n_acme-challenge 60 IN TXT valid-acme-token-0123\nalias 300 IN CNAME www.afrisovera.local\n";

#[cfg(feature = "pc")]
fn fallback_scope_bytes(scope: ScopeKind, rel: &str) -> Result<&'static [u8], ScopeErr> {
    match (scope, rel) {
        (ScopeKind::Www, "index.html") => Ok(FALLBACK_WWW_INDEX),
        (ScopeKind::Www, "subdir") => Err(ScopeErr::NotFile),
        (ScopeKind::AcmeChallenge, "valid-token_0123456789abcdef") => Ok(FALLBACK_ACME_TOK),
        (ScopeKind::Zones, "afrisovera.local") => Ok(FALLBACK_ZONE),
        _ => Err(ScopeErr::NoEnt),
    }
}

/// Stat a regular `KIND_FILE` inside `scope` (never escapes `scope_root_parts`).
#[cfg(feature = "pc")]
pub fn scope_stat(scope: ScopeKind, rel: &str) -> Result<u64, ScopeErr> {
    if !valid_read_subpath(scope, rel) {
        return Err(ScopeErr::Inval);
    }
    if let Some(fs) = v1() {
        let (_, st) = v1_resolve_scoped(fs, scope, rel)?;
        return Ok(st.size);
    }
    if !crate::qemu::fw_cfg_file(b"opt/afrisovera/test-grants") {
        return Err(ScopeErr::NoEnt);
    }
    Ok(fallback_scope_bytes(scope, rel)?.len() as u64)
}

/// Read up to `dst.len()` (`<= 4096`) bytes at `off` from a `KIND_FILE` inside `scope` via `read_at_uncached`.
#[cfg(feature = "pc")]
pub fn scope_read_at(scope: ScopeKind, rel: &str, off: u64, dst: &mut [u8]) -> Result<usize, ScopeErr> {
    if !valid_read_subpath(scope, rel) || dst.is_empty() || dst.len() > 4096 {
        return Err(ScopeErr::Inval);
    }
    if let Some(fs) = v1() {
        let (ino, _) = v1_resolve_scoped(fs, scope, rel)?;
        return fs.read_at_uncached(ino, off, dst).map_err(|_| ScopeErr::NoEnt);
    }
    if !crate::qemu::fw_cfg_file(b"opt/afrisovera/test-grants") {
        return Err(ScopeErr::NoEnt);
    }
    let data = fallback_scope_bytes(scope, rel)?;
    let off = usize::try_from(off).unwrap_or(usize::MAX);
    if off >= data.len() {
        return Ok(0);
    }
    let n = (data.len() - off).min(dst.len());
    dst[..n].copy_from_slice(&data[off..off + n]);
    Ok(n)
}

#[cfg(feature = "pc")]
fn map_afrifs_scope_err(e: afrifs::Error) -> ScopeErr {
    match e {
        afrifs::Error::ReadOnly => ScopeErr::RoFs,
        afrifs::Error::NoSpace | afrifs::Error::TooBig => ScopeErr::NoSpc,
        afrifs::Error::IsFolder | afrifs::Error::NotFolder => ScopeErr::NotFile,
        afrifs::Error::NotEmpty => ScopeErr::NotEmpty,
        afrifs::Error::NotFound => ScopeErr::NoEnt,
        afrifs::Error::Invalid => ScopeErr::Inval,
        _ => ScopeErr::Io,
    }
}

#[cfg(feature = "pc")]
fn ensure_scope_root(fs: &mut afrifs::Fs<KernelDisk>, scope: ScopeKind) -> Result<u64, ScopeErr> {
    resolve_scope_dir(fs, scope, true)
}

#[cfg(feature = "pc")]
fn scope_write_fs(need_bytes: usize) -> Result<&'static mut afrifs::Fs<KernelDisk>, ScopeErr> {
    if is_trial_ro() {
        return Err(ScopeErr::RoFs);
    }
    if !heap_ok(V1_HEAP_PEAK) {
        return Err(ScopeErr::NoSpc);
    }
    let Some(fs) = v1() else {
        return Err(ScopeErr::NoEnt);
    };
    if fs.is_read_only() {
        return Err(ScopeErr::RoFs);
    }
    let info = fs.fs_info();
    let need_blocks = (need_bytes as u64).div_ceil(afrifs::BLOCK as u64) + 16;
    if info.area_blocks == 0
        || info.free_blocks <= need_blocks
        || (info.free_blocks - need_blocks) * 4 <= info.area_blocks
    {
        return Err(ScopeErr::NoSpc);
    }
    fs.now_ns = now_ns();
    Ok(fs)
}

/// Write `data` (`<= 4096` B) at `off` into a regular file inside `ScopeKind::Drive`, `DriveSync`, `AcmeWrite`, `Relay`, `ClusterKeysWrite`, or `AppWork`.
/// Enforces trial-RO refusal, `heap_ok`, the mandatory 25% free-space floor, and `fs.sync()` CoW commit.
#[cfg(feature = "pc")]
pub fn scope_write_at(scope: ScopeKind, rel: &str, off: u64, data: &[u8]) -> Result<usize, ScopeErr> {
    if !valid_write_subpath(scope, rel)
        || data.len() > 4096
        || (data.is_empty() && off != 0)
        || off.checked_add(data.len() as u64).is_none_or(|end| end > 16 * 1024 * 1024)
    {
        return Err(ScopeErr::Inval);
    }
    let fs = scope_write_fs(data.len())?;
    if matches!(scope, ScopeKind::ClusterKeysWrite) && rel == "node.sk" {
        if let Ok(dir) = ensure_scope_root(fs, scope) {
            if fs.lookup(dir, b"node.sk").is_ok() {
                return Err(ScopeErr::RoFs);
            }
        }
        if off != 0 || (data.len() != 32 && data.len() != 64) {
            return Err(ScopeErr::Inval);
        }
    }
    let ino = if off > 0 {
        let (ino, st) = v1_resolve_scoped(fs, scope, rel)?;
        if off > st.size {
            return Err(ScopeErr::Inval);
        }
        ino
    } else {
        let mut dir = ensure_scope_root(fs, scope)?;
        let mut parts = rel.split('/');
        let Some(mut cur_seg) = parts.next() else {
            return Err(ScopeErr::Inval);
        };
        for next_seg in parts {
            dir = step_scope_dir(fs, dir, cur_seg.as_bytes(), true)?;
            cur_seg = next_seg;
        }
        let ino = fs
            .create(dir, cur_seg.as_bytes(), afrifs::KIND_FILE, false)
            .map_err(map_afrifs_scope_err)?;
        if data.is_empty() || !matches!(scope, ScopeKind::AppWork { .. }) {
            fs.set_size(ino, 0).map_err(map_afrifs_scope_err)?;
        }
        ino
    };
    let wrote = if data.is_empty() {
        0
    } else {
        fs.write_at(ino, off, data).map_err(map_afrifs_scope_err)?
    };
    fs.sync().map_err(map_afrifs_scope_err)?;
    Ok(wrote)
}

/// Resolve `(parent_dir_ino, leaf_segment)` strictly inside `scope` (requiring existing parent folders).
#[cfg(feature = "pc")]
fn resolve_scoped_parent<'a>(
    fs: &mut afrifs::Fs<KernelDisk>,
    mut dir: u64,
    rel: &'a str,
) -> Result<(u64, &'a str), ScopeErr> {
    let mut parts = rel.split('/');
    let Some(mut cur_seg) = parts.next() else {
        return Err(ScopeErr::Inval);
    };
    for next_seg in parts {
        dir = step_scope_dir(fs, dir, cur_seg.as_bytes(), false)?;
        cur_seg = next_seg;
    }
    Ok((dir, cur_seg))
}

/// Delete a regular file (or empty folder inside `ScopeKind::AppWork`) and commit via `fs.sync()`.
#[cfg(feature = "pc")]
pub fn scope_delete(scope: ScopeKind, rel: &str) -> Result<(), ScopeErr> {
    if !valid_write_subpath(scope, rel) {
        return Err(ScopeErr::Inval);
    }
    if is_trial_ro() {
        return Err(ScopeErr::RoFs);
    }
    let Some(fs) = v1() else {
        return Err(ScopeErr::NoEnt);
    };
    if fs.is_read_only() {
        return Err(ScopeErr::RoFs);
    }
    if matches!(scope, ScopeKind::ClusterKeysWrite) && rel == "node.sk" {
        return Err(ScopeErr::RoFs);
    }
    let root = resolve_scope_dir(fs, scope, false)?;
    let (dir, cur_seg) = resolve_scoped_parent(fs, root, rel)?;
    let ino = fs.lookup(dir, cur_seg.as_bytes()).map_err(|_| ScopeErr::NoEnt)?;
    let st = fs.stat(ino).map_err(|_| ScopeErr::NoEnt)?;
    let allow_folder = matches!(scope, ScopeKind::AppWork { .. });
    if st.kind != afrifs::KIND_FILE && !(allow_folder && st.kind == afrifs::KIND_FOLDER) {
        return Err(ScopeErr::NotFile);
    }
    fs.now_ns = now_ns();
    fs.remove(dir, cur_seg.as_bytes()).map_err(map_afrifs_scope_err)?;
    fs.sync().map_err(map_afrifs_scope_err)?;
    Ok(())
}

/// Create folder `rel` (and missing parents inside `scope`) and commit via `fs.sync()` (idempotent if already folder).
#[cfg(feature = "pc")]
pub fn scope_mkdir(scope: ScopeKind, rel: &str) -> Result<(), ScopeErr> {
    let ok = match scope {
        ScopeKind::DriveSync => valid_drive_sync_rel(rel, DriveRelOp::Mkdir),
        ScopeKind::Drive | ScopeKind::Mail | ScopeKind::AppWork { .. } => valid_write_subpath(scope, rel),
        _ => false,
    };
    if !ok {
        return Err(ScopeErr::Inval);
    }
    let fs = scope_write_fs(0)?;
    let mut dir = ensure_scope_root(fs, scope)?;
    for seg in rel.split('/') {
        dir = step_scope_dir(fs, dir, seg.as_bytes(), true)?;
    }
    fs.sync().map_err(map_afrifs_scope_err)?;
    Ok(())
}

/// Atomically rename `old_rel` to `new_rel` strictly inside `scope` and commit via `fs.sync()`.
#[cfg(feature = "pc")]
pub fn scope_rename(scope: ScopeKind, old_rel: &str, new_rel: &str) -> Result<(), ScopeErr> {
    if matches!(scope, ScopeKind::ClusterKeysWrite) && (old_rel == "node.sk" || new_rel == "node.sk") {
        return Err(ScopeErr::RoFs);
    }
    if !matches!(scope, ScopeKind::Drive | ScopeKind::DriveSync | ScopeKind::Mail | ScopeKind::AppWork { .. })
        || !valid_write_subpath(scope, old_rel)
        || !valid_write_subpath(scope, new_rel)
        || old_rel == new_rel
    {
        return Err(ScopeErr::Inval);
    }
    if matches!(scope, ScopeKind::DriveSync) {
        if old_rel.ends_with("/.sync_tmp/epochs.db") || new_rel.split('/').any(|s| s.starts_with('.')) {
            return Err(ScopeErr::Inval);
        }
    }
    let fs = scope_write_fs(0)?;
    let create_missing = !matches!(scope, ScopeKind::AppWork { .. });
    let root = resolve_scope_dir(fs, scope, create_missing)?;
    let (sdir, sname) = resolve_scoped_parent(fs, root, old_rel)?;
    if fs.lookup(sdir, sname.as_bytes()).is_err() {
        return Err(ScopeErr::NoEnt);
    }
    let mut ddir = root;
    let mut parts = new_rel.split('/');
    let Some(mut cur_seg) = parts.next() else {
        return Err(ScopeErr::Inval);
    };
    for next_seg in parts {
        ddir = step_scope_dir(fs, ddir, cur_seg.as_bytes(), create_missing)?;
        cur_seg = next_seg;
    }
    fs.rename(sdir, sname.as_bytes(), ddir, cur_seg.as_bytes())
        .map_err(map_afrifs_scope_err)?;
    fs.sync().map_err(map_afrifs_scope_err)?;
    Ok(())
}

/// List a folder inside `scope` (`rel == ""` lists scope root), writing `<D|F>\t<name>\t<size>\n` lines.
#[cfg(feature = "pc")]
pub fn scope_list(scope: ScopeKind, rel: &str, dst: &mut [u8]) -> Result<usize, ScopeErr> {
    if matches!(
        scope,
        ScopeKind::TlsKeys
            | ScopeKind::MailKeys
            | ScopeKind::Relay
            | ScopeKind::ClusterKeys
            | ScopeKind::ClusterKeysWrite
    ) || dst.is_empty()
        || dst.len() > 4096
    {
        return Err(ScopeErr::Inval);
    }
    if !rel.is_empty() {
        let ok = if matches!(scope, ScopeKind::DriveSync) {
            valid_drive_sync_rel(rel, DriveRelOp::List)
        } else {
            valid_rel_subpath(rel) && !rel.split('/').any(|s| s.starts_with('.'))
        };
        if !ok {
            return Err(ScopeErr::Inval);
        }
    }
    let Some(fs) = v1() else {
        return Err(ScopeErr::NoEnt);
    };
    let mut dir = match resolve_scope_dir(fs, scope, false) {
        Ok(d) => d,
        Err(ScopeErr::NoEnt) if rel.is_empty() => {
            if let ScopeKind::AppWork { app, app_len } = scope {
                let name = &app[..(app_len as usize).min(32)];
                if let Ok(srv) = fs.lookup(afrifs::ROOT_INO, b"srv") {
                    if let Ok(apps) = fs.lookup(srv, b"apps") {
                        if fs.lookup(apps, name).is_ok() {
                            return Ok(0);
                        }
                    }
                }
            }
            return Err(ScopeErr::NoEnt);
        }
        Err(e) => return Err(e),
    };
    if !rel.is_empty() {
        for seg in rel.split('/') {
            dir = step_scope_dir(fs, dir, seg.as_bytes(), false)?;
        }
    }
    let entries = fs.list(dir).map_err(map_afrifs_scope_err)?;
    let mut pos = 0usize;
    for e in entries {
        if e.name.is_empty() || e.name.starts_with(b".") {
            continue;
        }
        let is_dir = e.kind == afrifs::KIND_FOLDER;
        let size = if is_dir {
            0
        } else {
            fs.stat(e.ino).map(|s| s.size).unwrap_or(0)
        };
        let mut sz_buf = [0u8; 20];
        let mut sz_n = 0usize;
        let mut v = size;
        loop {
            sz_buf[19 - sz_n] = b'0' + (v % 10) as u8;
            sz_n += 1;
            v /= 10;
            if v == 0 {
                break;
            }
        }
        let line_len = 2 + e.name.len() + 1 + sz_n + 1;
        if pos + line_len > dst.len() {
            break;
        }
        dst[pos] = if is_dir { b'D' } else { b'F' };
        dst[pos + 1] = b'\t';
        dst[pos + 2..pos + 2 + e.name.len()].copy_from_slice(&e.name);
        dst[pos + 2 + e.name.len()] = b'\t';
        dst[pos + 3 + e.name.len()..pos + 3 + e.name.len() + sz_n]
            .copy_from_slice(&sz_buf[20 - sz_n..]);
        dst[pos + line_len - 1] = b'\n';
        pos += line_len;
    }
    Ok(pos)
}

/// Located cell artifact under `/srv/apps/<cell>/` for `SYS_AFRIGATE_CALL`.
#[cfg(feature = "pc")]
pub enum AppCellInfo {
    Bundle { ino: u64, size: usize },
    Nia(alloc::vec::Vec<u8>),
}

#[cfg(feature = "pc")]
fn read_v1_file_vec(fs: &mut afrifs::Fs<KernelDisk>, ino: u64, max_bytes: u64) -> Result<alloc::vec::Vec<u8>, ScopeErr> {
    let st = fs.stat(ino).map_err(map_afrifs_scope_err)?;
    if st.kind != afrifs::KIND_FILE {
        return Err(ScopeErr::NotFile);
    }
    if st.size == 0 || st.size > max_bytes {
        return Err(ScopeErr::Inval);
    }
    let total = st.size as usize;
    let mut out = alloc::vec![0u8; total];
    let mut off = 0usize;
    while off < total {
        let want = (total - off).min(4096);
        let got = fs
            .read_at_uncached(ino, off as u64, &mut out[off..off + want])
            .map_err(map_afrifs_scope_err)?;
        if got == 0 {
            crate::drbg::wipe(&mut out);
            return Err(ScopeErr::Io);
        }
        off += got;
    }
    Ok(out)
}

/// Locate `/srv/apps/<cell>/cell.nia` (`<= 256 KiB`) or `/srv/apps/<cell>/bundle.cpio` (`<= 16 MiB`)
/// without loading multi-megabyte bundles onto the kernel heap.
#[cfg(feature = "pc")]
pub fn app_cell_info(cell: &str) -> Result<AppCellInfo, ScopeErr> {
    if !valid_app_name(cell.as_bytes()) {
        return Err(ScopeErr::Inval);
    }
    let Some(fs) = v1() else {
        return Err(ScopeErr::NoEnt);
    };
    let srv = step_scope_dir(fs, afrifs::ROOT_INO, b"srv", false)?;
    let apps = step_scope_dir(fs, srv, b"apps", false)?;
    let cdir = step_scope_dir(fs, apps, cell.as_bytes(), false)?;
    if let Ok(ino) = fs.lookup(cdir, b"cell.nia") {
        return Ok(AppCellInfo::Nia(read_v1_file_vec(fs, ino, 256 * 1024)?));
    }
    if let Ok(ino) = fs.lookup(cdir, b"bundle.cpio") {
        let st = fs.stat(ino).map_err(map_afrifs_scope_err)?;
        if st.kind != afrifs::KIND_FILE {
            return Err(ScopeErr::NotFile);
        }
        if st.size == 0 || st.size > 16 * 1024 * 1024 {
            return Err(ScopeErr::Inval);
        }
        return Ok(AppCellInfo::Bundle { ino, size: st.size as usize });
    }
    Err(ScopeErr::NoEnt)
}

/// Stream up to `out.len()` bytes at `offset` from an `afrifs` V3 regular file inode via `read_at_uncached`.
#[cfg(feature = "pc")]
pub fn read_v1_ino_at(ino: u64, offset: u64, out: &mut [u8]) -> Result<usize, ScopeErr> {
    if out.is_empty() {
        return Ok(0);
    }
    let Some(fs) = v1() else {
        return Err(ScopeErr::NoEnt);
    };
    fs.read_at_uncached(ino, offset, out).map_err(map_afrifs_scope_err)
}

/// Read `/system/daraja-linux.bin` from `v1()` if present (used by `SYS_AFRIGATE_CALL` when `compat0` is off).
#[cfg(feature = "pc")]
pub fn read_system_bridge_bin() -> Option<alloc::vec::Vec<u8>> {
    let fs = v1()?;
    let sys = fs.lookup(afrifs::ROOT_INO, b"system").ok()?;
    let ino = fs.lookup(sys, b"daraja-linux.bin").ok()?;
    read_v1_file_vec(fs, ino, 128 * 1024).ok()
}

/// Test-rig helper (`opt/afrisovera/test-grants` only): seed `L2c` cells (`hello`, `loop`, `escape`, `niacell`)
/// under `/srv/apps/<cell>/` on mounted `afrifs` V3 from `fw_cfg opt/afrisovera/test-l2c-*`.
#[cfg(feature = "pc")]
pub fn afrihost_seed_l2c_v1() -> bool {
    if !crate::qemu::fw_cfg_file(b"opt/afrisovera/test-grants") {
        return false;
    }
    if is_trial_ro() {
        return false;
    }
    let Some(fs) = v1() else {
        return false;
    };
    if fs.is_read_only() {
        return false;
    }
    fs.now_ns = now_ns();
    let Ok(srv) = step_scope_dir(fs, afrifs::ROOT_INO, b"srv", true) else { return false };
    let Ok(apps) = step_scope_dir(fs, srv, b"apps", true) else { return false };
    let mut seeded_any = false;
    let specs: [(&[u8], &[u8], &[u8]); 4] = [
        (b"opt/afrisovera/test-l2c-hello", b"hello", b"bundle.cpio"),
        (b"opt/afrisovera/test-l2c-loop", b"loop", b"bundle.cpio"),
        (b"opt/afrisovera/test-l2c-escape", b"escape", b"bundle.cpio"),
        (b"opt/afrisovera/test-l2c-nia", b"niacell", b"cell.nia"),
    ];
    if let Some(ino) = fs
        .lookup(afrifs::ROOT_INO, b"system")
        .ok()
        .or_else(|| step_scope_dir(fs, afrifs::ROOT_INO, b"system", true).ok())
        .and_then(|sys| fs.create(sys, b"daraja-linux.bin", afrifs::KIND_FILE, false).ok())
    {
        if fs.set_size(ino, 0).is_ok() {
            if let Some(ok) = crate::qemu::fw_cfg_stream_chunks(b"opt/afrisovera/test-l2c-bridge", 128 * 1024, |off, chunk| {
                fs.write_at(ino, off, chunk).is_ok()
            }) {
                if !ok || fs.sync().is_err() {
                    return false;
                }
                seeded_any = true;
            }
        }
    }
    for (fw_name, app_name, fname) in specs {
        if !crate::qemu::fw_cfg_file(fw_name) {
            continue;
        }
        let Ok(cdir) = step_scope_dir(fs, apps, app_name, true) else { return false };
        let _ = step_scope_dir(fs, cdir, b"work", true);
        let Ok(ino) = fs.create(cdir, fname, afrifs::KIND_FILE, false) else { return false };
        if fs.set_size(ino, 0).is_err() {
            return false;
        }
        let Some(ok) = crate::qemu::fw_cfg_stream_chunks(fw_name, 8 * 1024 * 1024, |off, chunk| {
            fs.write_at(ino, off, chunk).is_ok()
        }) else {
            return false;
        };
        if !ok || fs.sync().is_err() {
            return false;
        }
        seeded_any = true;
    }
    seeded_any
}

/// Test-rig helper (`fw_cfg opt/afrisovera/test-grants` only): populate `/srv/www`, `/srv/acme-challenge`,
/// and `/etc/afrihost/zones` on the mounted `afrifs` volume for `pc-afrihost-test.sh`.
#[cfg(feature = "pc")]
pub fn afrihost_seed_test_v1() -> bool {
    if !crate::qemu::fw_cfg_file(b"opt/afrisovera/test-grants") {
        return false;
    }
    let Some(fs) = v1() else {
        return false;
    };
    fs.now_ns = now_ns();
    let ensure_dir = |fs: &mut afrifs::Fs<KernelDisk>, parent: u64, name: &[u8]| -> Option<u64> {
        if let Ok(ino) = fs.lookup(parent, name) {
            return Some(ino);
        }
        fs.create(parent, name, afrifs::KIND_FOLDER, false).ok()
    };
    let write_file = |fs: &mut afrifs::Fs<KernelDisk>, dir: u64, name: &[u8], data: &[u8]| -> bool {
        let Ok(ino) = fs.create(dir, name, afrifs::KIND_FILE, false) else { return false };
        fs.write_all(ino, data).is_ok()
    };
    let Some(srv) = ensure_dir(fs, afrifs::ROOT_INO, b"srv") else { return false };
    let Some(www) = ensure_dir(fs, srv, b"www") else { return false };
    let Some(acme) = ensure_dir(fs, srv, b"acme-challenge") else { return false };
    let Some(etc) = ensure_dir(fs, afrifs::ROOT_INO, b"etc") else { return false };
    let Some(afrihost) = ensure_dir(fs, etc, b"afrihost") else { return false };
    let Some(zones) = ensure_dir(fs, afrihost, b"zones") else { return false };

    let mut ok = true;
    ok &= write_file(fs, www, b"index.html", FALLBACK_WWW_INDEX);
    ok &= write_file(fs, www, b".env", b"SECRET_KEY=must_never_leak\n");
    ok &= ensure_dir(fs, www, b"subdir").is_some();

    // 12,288-byte file (3 x 4 KiB chunks) to verify multi-chunk read_at_uncached streaming.
    let mut big = [0u8; 12288];
    let mut i = 0usize;
    while i < big.len() {
        big[i] = b'A' + ((i / 256) % 26) as u8;
        i += 1;
    }
    ok &= write_file(fs, www, b"chunked.bin", &big);
    ok &= write_file(fs, acme, b"valid-token_0123456789abcdef", FALLBACK_ACME_TOK);
    ok &= write_file(fs, zones, b"afrisovera.local", FALLBACK_ZONE);
    let _ = fs.sync();
    ok
}

/// Test-rig helper (`fw_cfg opt/afrisovera/test-grants` only): seed SC-8b TLS cert/key, drive HMAC key,
/// `/srv/drive/docs`, and an `AcmeWrite`-provisioned challenge token from test-rig `fw_cfg` files.
#[cfg(feature = "pc")]
pub fn afrihost_seed_sc8b_v1() -> bool {
    if !crate::qemu::fw_cfg_file(b"opt/afrisovera/test-grants") {
        return false;
    }
    if !afrihost_seed_test_v1() {
        return false;
    }
    let Some(fs) = v1() else {
        return false;
    };
    fs.now_ns = now_ns();
    let Ok(tls_dir) = ensure_scope_root(fs, ScopeKind::TlsKeys) else { return false };
    let Ok(drv_dir) = ensure_scope_root(fs, ScopeKind::Drive) else { return false };
    if fs.lookup(drv_dir, b"docs").is_err() && fs.create(drv_dir, b"docs", afrifs::KIND_FOLDER, false).is_err() {
        return false;
    }

    let mut cert_buf = [0u8; 2048];
    let mut key_buf = [0u8; 256];
    let mut dk_buf = [0u8; 32];
    let Some(cn) = crate::qemu::fw_cfg_read_file(b"opt/afrisovera/test-sc8b-cert", &mut cert_buf) else {
        return false;
    };
    let Some(kn) = crate::qemu::fw_cfg_read_file(b"opt/afrisovera/test-sc8b-key", &mut key_buf) else {
        crate::drbg::wipe(&mut key_buf);
        return false;
    };
    let Some(dn) = crate::qemu::fw_cfg_read_file(b"opt/afrisovera/test-sc8b-drivekey", &mut dk_buf) else {
        crate::drbg::wipe(&mut key_buf);
        crate::drbg::wipe(&mut dk_buf);
        return false;
    };
    if cn == 0 || kn == 0 || dn != 32 {
        crate::drbg::wipe(&mut key_buf);
        crate::drbg::wipe(&mut dk_buf);
        return false;
    }
    let mut ok = true;
    for (name, bytes) in [
        (b"cert.der".as_slice(), &cert_buf[..cn]),
        (b"key.der".as_slice(), &key_buf[..kn]),
        (b"drive.key".as_slice(), &dk_buf[..dn]),
    ] {
        if let Ok(ino) = fs.create(tls_dir, name, afrifs::KIND_FILE, false) {
            ok &= fs.write_all(ino, bytes).is_ok();
        } else {
            ok = false;
        }
    }
    crate::drbg::wipe(&mut key_buf);
    crate::drbg::wipe(&mut dk_buf);
    if fs.sync().is_err() {
        ok = false;
    }
    if scope_write_at(
        ScopeKind::AcmeWrite,
        "sc8b-acme-token-0123456789abcd",
        0,
        b"sc8b-acme-token-0123456789abcd.thumbprint-sc8b\n",
    )
    .is_err()
    {
        ok = false;
    }
    ok
}

/// Test-rig helper (`fw_cfg opt/afrisovera/test-grants` only): fill `/srv/drive/docs/fill.bin` down to
/// ~26% free space so the next multi-chunk PUT triggers the 25% `afrifs` V3 free-space floor (`E_NOSPC` -> `507`).
#[cfg(feature = "pc")]
pub fn afrihost_seed_fill75_v1() -> bool {
    if !crate::qemu::fw_cfg_file(b"opt/afrisovera/test-grants") {
        return false;
    }
    let Some(fs) = v1() else {
        return false;
    };
    fs.now_ns = now_ns();
    let Ok(drv_dir) = ensure_scope_root(fs, ScopeKind::Drive) else { return false };
    let docs_dir = match fs.lookup(drv_dir, b"docs") {
        Ok(ino) => ino,
        Err(_) => match fs.create(drv_dir, b"docs", afrifs::KIND_FOLDER, false) {
            Ok(ino) => ino,
            Err(_) => return false,
        },
    };
    let Ok(ino) = fs.create(docs_dir, b"fill.bin", afrifs::KIND_FILE, false) else { return false };
    if fs.set_size(ino, 0).is_err() {
        return false;
    }
    let info0 = fs.fs_info();
    let target_free = info0.area_blocks / 4 + 2;
    let chunk = [0x5Au8; 4096];
    let mut off = 0u64;
    let mut step = 0u32;
    while fs.fs_info().free_blocks > target_free + 8 && off < 16 * 1024 * 1024 {
        if fs.write_at(ino, off, &chunk).is_err() {
            break;
        }
        off += chunk.len() as u64;
        step += 1;
        if step % 64 == 0 && fs.sync().is_err() {
            return false;
        }
    }
    fs.sync().is_ok()
}

/// Exact `(free_blocks, top_inode_leaf)` of the mounted `afrifs` V3 volume (PC `zerolagtest` audit).
#[cfg(feature = "pc")]
pub fn v1_free_blocks() -> Option<(u64, u64)> {
    v1().map(|fs| {
        let info = fs.fs_info();
        let highest_ino = afrifs::MAX_INODE.saturating_sub(info.inode_numbers_left).saturating_sub(1);
        (info.free_blocks, highest_ino / 16)
    })
}

/// Read `free_blocks`, `total_blocks`, and `block_bytes` from mounted `afrifs` V3 (`v1()`).
#[cfg(feature = "pc")]
pub fn afriadmin_fs_stats() -> (u64, u64, u32) {
    let Some(fs) = v1() else {
        return (0, 0, afrifs::BLOCK as u32);
    };
    let info = fs.fs_info();
    (info.free_blocks, info.area_blocks, afrifs::BLOCK as u32)
}

#[cfg(feature = "pc")]
fn afriadmin_remove_tree(fs: &mut afrifs::Fs<KernelDisk>, parent: u64, name: &[u8], depth: u8) -> Result<(), ScopeErr> {
    if depth > 6 {
        return Err(ScopeErr::Io);
    }
    let Ok(ino) = fs.lookup(parent, name) else {
        return Ok(());
    };
    let st = fs.stat(ino).map_err(map_afrifs_scope_err)?;
    if st.kind == afrifs::KIND_FOLDER {
        let entries = fs.list(ino).map_err(map_afrifs_scope_err)?;
        for e in entries {
            if e.name.is_empty() {
                continue;
            }
            afriadmin_remove_tree(fs, ino, &e.name, depth + 1)?;
        }
    }
    fs.remove(parent, name).map_err(map_afrifs_scope_err)
}

#[cfg(feature = "pc")]
fn afriadmin_copy_dir_inner(
    fs: &mut afrifs::Fs<KernelDisk>,
    src_dir: u64,
    dst_dir: u64,
    depth: u8,
    buf: &mut [u8],
) -> Result<(), ScopeErr> {
    if depth > 4 {
        return Err(ScopeErr::Io);
    }
    let entries = fs.list(src_dir).map_err(map_afrifs_scope_err)?;
    for e in entries {
        if e.name.is_empty() {
            continue;
        }
        if e.kind == afrifs::KIND_FOLDER {
            let child = fs.create(dst_dir, &e.name, afrifs::KIND_FOLDER, false).map_err(map_afrifs_scope_err)?;
            afriadmin_copy_dir_inner(fs, e.ino, child, depth + 1, buf)?;
        } else if e.kind == afrifs::KIND_FILE {
            let st = fs.stat(e.ino).map_err(map_afrifs_scope_err)?;
            if st.size > 64 * 1024 {
                continue;
            }
            let new_ino = fs.create(dst_dir, &e.name, afrifs::KIND_FILE, false).map_err(map_afrifs_scope_err)?;
            let mut off = 0u64;
            while off < st.size {
                let n = fs.read_at(e.ino, off, buf).map_err(map_afrifs_scope_err)?;
                if n == 0 {
                    break;
                }
                fs.write_at(new_ino, off, &buf[..n]).map_err(map_afrifs_scope_err)?;
                off += n as u64;
            }
        }
    }
    Ok(())
}

#[cfg(feature = "pc")]
fn afriadmin_copy_dir(fs: &mut afrifs::Fs<KernelDisk>, src_dir: u64, dst_dir: u64, depth: u8) -> Result<(), ScopeErr> {
    let mut buf = alloc::vec![0u8; 4096];
    let res = afriadmin_copy_dir_inner(fs, src_dir, dst_dir, depth, &mut buf);
    crate::drbg::wipe(&mut buf);
    res
}

/// SC-9 Condition 4.5: stage new `/etc/afrihost.next/`, atomically swap `/etc/afrihost` -> `/etc/afrihost.prev/`
/// and `/etc/afrihost.next/` -> `/etc/afrihost/` in one `fs.sync()` commit. Never touches `/home` or `/srv/drive`.
#[cfg(feature = "pc")]
pub fn afriadmin_apply_manifest(site_conf: &[u8], zone_name: &[u8], zone_bytes: &[u8]) -> Result<(), ScopeErr> {
    if crate::trial::on_trial() || is_trial_ro() {
        return Err(ScopeErr::RoFs);
    }
    if !heap_ok(V1_HEAP_PEAK) {
        return Err(ScopeErr::NoSpc);
    }
    let Some(fs) = v1() else {
        return Err(ScopeErr::NoEnt);
    };
    if fs.is_read_only() {
        return Err(ScopeErr::RoFs);
    }
    let info = fs.fs_info();
    let need_blocks = ((site_conf.len() + zone_bytes.len()) as u64).div_ceil(afrifs::BLOCK as u64) + 32;
    if info.area_blocks == 0 || info.free_blocks <= need_blocks || (info.free_blocks - need_blocks) * 4 <= info.area_blocks {
        return Err(ScopeErr::NoSpc);
    }
    fs.now_ns = now_ns();
    let etc = match fs.lookup(afrifs::ROOT_INO, b"etc") {
        Ok(i) => i,
        Err(_) => fs.create(afrifs::ROOT_INO, b"etc", afrifs::KIND_FOLDER, false).map_err(map_afrifs_scope_err)?,
    };
    afriadmin_remove_tree(fs, etc, b"afrihost.next", 0)?;
    let next_dir = fs.create(etc, b"afrihost.next", afrifs::KIND_FOLDER, false).map_err(map_afrifs_scope_err)?;

    // Preserve tls/, relay/, mail/, and cluster/ subdirectories if `/etc/afrihost` already exists.
    if let Ok(cur_dir) = fs.lookup(etc, b"afrihost") {
        for sub in [b"tls".as_slice(), b"relay".as_slice(), b"mail".as_slice(), b"cluster".as_slice()] {
            if let Ok(sub_ino) = fs.lookup(cur_dir, sub) {
                let dst_sub = fs.create(next_dir, sub, afrifs::KIND_FOLDER, false).map_err(map_afrifs_scope_err)?;
                afriadmin_copy_dir(fs, sub_ino, dst_sub, 0)?;
            }
        }
    }

    let zones_dir = fs.create(next_dir, b"zones", afrifs::KIND_FOLDER, false).map_err(map_afrifs_scope_err)?;
    let z_ino = fs.create(zones_dir, zone_name, afrifs::KIND_FILE, false).map_err(map_afrifs_scope_err)?;
    fs.write_all(z_ino, zone_bytes).map_err(map_afrifs_scope_err)?;
    let s_ino = fs.create(next_dir, b"site.conf", afrifs::KIND_FILE, false).map_err(map_afrifs_scope_err)?;
    fs.write_all(s_ino, site_conf).map_err(map_afrifs_scope_err)?;

    afriadmin_remove_tree(fs, etc, b"afrihost.prev", 0)?;
    if fs.lookup(etc, b"afrihost").is_ok() {
        fs.rename(etc, b"afrihost", etc, b"afrihost.prev").map_err(map_afrifs_scope_err)?;
    }
    fs.rename(etc, b"afrihost.next", etc, b"afrihost").map_err(map_afrifs_scope_err)?;
    fs.sync().map_err(map_afrifs_scope_err)?;
    Ok(())
}

/// SC-9 Condition 4.5: atomically swap `/etc/afrihost.prev/` back into `/etc/afrihost/` in one `fs.sync()`.
#[cfg(feature = "pc")]
pub fn afriadmin_rollback() -> Result<(), ScopeErr> {
    if crate::trial::on_trial() || is_trial_ro() {
        return Err(ScopeErr::RoFs);
    }
    if !heap_ok(V1_HEAP_PEAK) {
        return Err(ScopeErr::NoSpc);
    }
    let Some(fs) = v1() else {
        return Err(ScopeErr::NoEnt);
    };
    if fs.is_read_only() {
        return Err(ScopeErr::RoFs);
    }
    fs.now_ns = now_ns();
    let etc = fs.lookup(afrifs::ROOT_INO, b"etc").map_err(|_| ScopeErr::NoEnt)?;
    if fs.lookup(etc, b"afrihost.prev").is_err() {
        return Err(ScopeErr::NoEnt);
    }
    afriadmin_remove_tree(fs, etc, b"afrihost.tmp", 0)?;
    if fs.lookup(etc, b"afrihost").is_ok() {
        fs.rename(etc, b"afrihost", etc, b"afrihost.tmp").map_err(map_afrifs_scope_err)?;
    }
    fs.rename(etc, b"afrihost.prev", etc, b"afrihost").map_err(map_afrifs_scope_err)?;
    afriadmin_remove_tree(fs, etc, b"afrihost.tmp", 0)?;
    fs.sync().map_err(map_afrifs_scope_err)?;
    Ok(())
}

/// Seed initial `/etc/afrihost/site.conf` for `pc-afriadmin` (test-grants only).
#[cfg(feature = "pc")]
pub fn afriadmin_seed_baseline(site_conf: &[u8]) -> Result<(), ScopeErr> {
    if !crate::qemu::fw_cfg_file(b"opt/afrisovera/test-grants") {
        return Err(ScopeErr::RoFs);
    }
    if crate::trial::on_trial() || is_trial_ro() {
        return Err(ScopeErr::RoFs);
    }
    let Some(fs) = v1() else {
        return Err(ScopeErr::NoEnt);
    };
    fs.now_ns = now_ns();
    let etc = match fs.lookup(afrifs::ROOT_INO, b"etc") {
        Ok(i) => i,
        Err(_) => fs.create(afrifs::ROOT_INO, b"etc", afrifs::KIND_FOLDER, false).map_err(map_afrifs_scope_err)?,
    };
    let dir = match fs.lookup(etc, b"afrihost") {
        Ok(i) => i,
        Err(_) => fs.create(etc, b"afrihost", afrifs::KIND_FOLDER, false).map_err(map_afrifs_scope_err)?,
    };
    let s_ino = match fs.lookup(dir, b"site.conf") {
        Ok(i) => i,
        Err(_) => fs.create(dir, b"site.conf", afrifs::KIND_FILE, false).map_err(map_afrifs_scope_err)?,
    };
    fs.set_size(s_ino, 0).map_err(map_afrifs_scope_err)?;
    fs.write_all(s_ino, site_conf).map_err(map_afrifs_scope_err)?;
    afriadmin_remove_tree(fs, etc, b"afrihost.prev", 0)?;
    fs.sync().map_err(map_afrifs_scope_err)?;
    Ok(())
}

/// Read `/etc/afrihost/site.conf` bytes and return `Ok(len)`.
#[cfg(feature = "pc")]
pub fn afriadmin_read_site_conf(out: &mut [u8]) -> Result<usize, ScopeErr> {
    let Some(fs) = v1() else {
        return Err(ScopeErr::NoEnt);
    };
    let etc = fs.lookup(afrifs::ROOT_INO, b"etc").map_err(|_| ScopeErr::NoEnt)?;
    let dir = fs.lookup(etc, b"afrihost").map_err(|_| ScopeErr::NoEnt)?;
    let ino = fs.lookup(dir, b"site.conf").map_err(|_| ScopeErr::NoEnt)?;
    let st = fs.stat(ino).map_err(map_afrifs_scope_err)?;
    let want = (st.size as usize).min(out.len());
    fs.read_at(ino, 0, &mut out[..want]).map_err(map_afrifs_scope_err)
}

/// True if `/etc/afrihost.prev` exists on `v1()`.
#[cfg(feature = "pc")]
pub fn afriadmin_has_prev() -> bool {
    let Some(fs) = v1() else {
        return false;
    };
    let Ok(etc) = fs.lookup(afrifs::ROOT_INO, b"etc") else {
        return false;
    };
    fs.lookup(etc, b"afrihost.prev").is_ok()
}

/// Check that preserved TLS leaf cert and `/srv/drive/docs` remain intact on `v1()`.
#[cfg(feature = "pc")]
pub fn afriadmin_preserved_ok() -> (bool, bool) {
    let tls_ok = scope_stat(ScopeKind::TlsKeys, "cert.der").is_ok();
    let Some(fs) = v1() else {
        return (tls_ok, false);
    };
    let drive_ok = fs
        .lookup(afrifs::ROOT_INO, b"srv")
        .and_then(|s| fs.lookup(s, b"drive"))
        .and_then(|d| fs.lookup(d, b"docs"))
        .is_ok();
    (tls_ok, drive_ok)
}

/// Test-rig helper (`opt/afrisovera/test-grants` only): seed `/etc/afrihost/relay/` from fw_cfg files.
#[cfg(feature = "pc")]
pub fn afrirelay_seed_v1() -> bool {
    if !crate::qemu::fw_cfg_file(b"opt/afrisovera/test-grants") {
        return false;
    }
    let Some(fs) = v1() else {
        return false;
    };
    fs.now_ns = now_ns();
    let Ok(rdir) = ensure_scope_root(fs, ScopeKind::Relay) else {
        return false;
    };
    let mut buf = [0u8; 1024];
    let items: [(&[u8], &[u8]); 6] = [
        (b"opt/afrisovera/test-relay-conf", b"relay.conf"),
        (b"opt/afrisovera/test-relay-sk", b"node.sk"),
        (b"opt/afrisovera/test-relay-pk", b"peer.pk"),
        (b"opt/afrisovera/test-relay-acl", b"acl.txt"),
        (b"opt/afrisovera/test-relay-domains", b"domains.txt"),
        (b"opt/afrisovera/test-relay-epoch", b"epoch.dat"),
    ];
    let mut wrote_any = false;
    for (fw_name, fname) in items {
        if let Some(n) = crate::qemu::fw_cfg_read_file(fw_name, &mut buf) {
            let ino = match fs.lookup(rdir, fname) {
                Ok(i) => Ok(i),
                Err(_) => fs.create(rdir, fname, afrifs::KIND_FILE, false),
            };
            if let Ok(ino) = ino {
                let _ = fs.set_size(ino, 0);
                if fs.write_all(ino, &buf[..n]).is_ok() {
                    wrote_any = true;
                }
            }
        }
    }
    crate::drbg::wipe(&mut buf);
    if !wrote_any {
        return false;
    }
    fs.sync().is_ok()
}

/// Test-rig helper (`opt/afrisovera/test-grants` only): seed `/etc/afrihost/mail/` and `/srv/mail/`.
#[cfg(feature = "pc")]
pub fn afrimail_seed_v1() -> bool {
    if !crate::qemu::fw_cfg_file(b"opt/afrisovera/test-grants") {
        return false;
    }
    let Some(fs) = v1() else {
        return false;
    };
    fs.now_ns = now_ns();
    let Ok(mdir) = ensure_scope_root(fs, ScopeKind::MailKeys) else {
        return false;
    };
    if ensure_scope_root(fs, ScopeKind::Mail).is_err() {
        return false;
    }
    let mut buf = [0u8; 2048];
    let items: [(&[u8], &[u8]); 5] = [
        (b"opt/afrisovera/test-mail-cert", b"cert.der"),
        (b"opt/afrisovera/test-mail-key", b"key.der"),
        (b"opt/afrisovera/test-mail-dkim", b"dkim.ed25519"),
        (b"opt/afrisovera/test-mail-domains", b"domains.conf"),
        (b"opt/afrisovera/test-mail-users", b"users.auth"),
    ];
    let mut wrote_any = false;
    let mut mail_pin: Option<[u8; 32]> = None;
    for (fw_name, fname) in items {
        if let Some(n) = crate::qemu::fw_cfg_read_file(fw_name, &mut buf) {
            if fname == b"cert.der" && n > 0 {
                mail_pin = Some(crate::sha256::digest(&buf[..n]));
            }
            let ino = match fs.lookup(mdir, fname) {
                Ok(i) => Ok(i),
                Err(_) => fs.create(mdir, fname, afrifs::KIND_FILE, false),
            };
            if let Ok(ino) = ino {
                let _ = fs.set_size(ino, 0);
                if fs.write_all(ino, &buf[..n]).is_ok() {
                    wrote_any = true;
                }
            }
        }
    }
    let mut pin_override = [0u8; 32];
    if crate::qemu::fw_cfg_read_file(b"opt/afrisovera/test-mail-cert-sha256", &mut pin_override) == Some(32) {
        mail_pin = Some(pin_override);
    }
    if let Some(pin) = mail_pin {
        if let Ok(tdir) = ensure_scope_root(fs, ScopeKind::TlsKeys) {
            let ino = match fs.lookup(tdir, b"mail_cert.sha256") {
                Ok(i) => Ok(i),
                Err(_) => fs.create(tdir, b"mail_cert.sha256", afrifs::KIND_FILE, false),
            };
            if let Ok(ino) = ino {
                let _ = fs.set_size(ino, 0);
                let _ = fs.write_all(ino, &pin);
            }
        }
    }
    crate::drbg::wipe(&mut pin_override);
    crate::drbg::wipe(&mut buf);
    if !wrote_any {
        return false;
    }
    fs.sync().is_ok()
}

/// Test-rig helper (`opt/afrisovera/test-grants` only): fill `/srv/mail/local.test/fill/cur/fill.bin`
/// down to ~26% free space so a 256 KiB mail delivery hits the 25% `afrifs` V3 free-space floor (`E_NOSPC`).
#[cfg(feature = "pc")]
pub fn afrimail_seed_fill75_v1() -> bool {
    if !crate::qemu::fw_cfg_file(b"opt/afrisovera/test-grants") {
        return false;
    }
    let Some(fs) = v1() else {
        return false;
    };
    fs.now_ns = now_ns();
    let Ok(mut dir) = ensure_scope_root(fs, ScopeKind::Mail) else { return false };
    for seg in [b"local.test".as_slice(), b"fill", b"cur"] {
        dir = match fs.lookup(dir, seg) {
            Ok(i) => i,
            Err(_) => match fs.create(dir, seg, afrifs::KIND_FOLDER, false) {
                Ok(i) => i,
                Err(_) => return false,
            },
        };
    }
    let Ok(ino) = fs.create(dir, b"fill.bin", afrifs::KIND_FILE, false) else { return false };
    if fs.set_size(ino, 0).is_err() {
        return false;
    }
    let info0 = fs.fs_info();
    let target_free = info0.area_blocks / 4 + 2;
    let chunk = [0x5Au8; 4096];
    let mut off = 0u64;
    let mut step = 0u32;
    while fs.fs_info().free_blocks > target_free + 8 && off < 16 * 1024 * 1024 {
        if fs.write_at(ino, off, &chunk).is_err() {
            break;
        }
        off += chunk.len() as u64;
        step += 1;
        if step % 64 == 0 && fs.sync().is_err() {
            return false;
        }
    }
    fs.sync().is_ok()
}

/// Query mounted `afrifs` V3 volume `(area_blocks, free_blocks)` for `SYS_VFS_STATFS` (`97`).
#[cfg(feature = "pc")]
pub fn scope_statfs(_scope: ScopeKind) -> Result<(u64, u64), ScopeErr> {
    let Some(fs) = v1() else {
        return Err(ScopeErr::NoEnt);
    };
    let info = fs.fs_info();
    Ok((info.area_blocks, info.free_blocks))
}

/// Test-rig helper (`opt/afrisovera/test-grants` only): seed `/etc/afrihost/cluster/`,
/// `/srv/drive/backup/` test data, `.tokens.db` sentinel, deterministic 1-chunk mutation, or 75% disk fill.
#[cfg(feature = "pc")]
pub fn afrisync_seed_v1(arg: &str) -> bool {
    if !crate::qemu::fw_cfg_file(b"opt/afrisovera/test-grants") {
        return false;
    }
    let Some(fs) = v1() else {
        return false;
    };
    fs.now_ns = now_ns();
    if arg == "fill75" {
        return afrihost_seed_fill75_v1();
    }
    let Ok(drv_dir) = ensure_scope_root(fs, ScopeKind::DriveSync) else {
        return false;
    };
    let Ok(bdir) = step_scope_dir(fs, drv_dir, b"backup", true) else {
        return false;
    };
    if arg == "data" || arg == "mutate1" || arg == "mutate2" {
        if arg == "data" {
            let Ok(tok_ino) = fs.create(bdir, b".tokens.db", afrifs::KIND_FILE, false) else {
                return false;
            };
            let _ = fs.set_size(tok_ino, 0);
            if fs.write_all(tok_ino, b"secret-share-token\n").is_err() {
                return false;
            }
            let Ok(n_ino) = fs.create(bdir, b"notes.txt", afrifs::KIND_FILE, false) else {
                return false;
            };
            let _ = fs.set_size(n_ino, 0);
            let mut notes = [b'N'; 4096];
            notes[..24].copy_from_slice(b"AfriSync notes.txt v1!\n\n");
            if fs.write_all(n_ino, &notes).is_err() {
                return false;
            }
            let Ok(p_ino) = fs.create(bdir, b"photo.bin", afrifs::KIND_FILE, false) else {
                return false;
            };
            let _ = fs.set_size(p_ino, 0);
            let mut blk = [0u8; 4096];
            for ch in 0..8usize {
                for s in 0..16usize {
                    let val = ((ch * 17 + s * 3 + 0x21) & 0xFF) as u8;
                    blk.fill(val);
                    blk[0] = b'C';
                    blk[1] = b'0' + ch as u8;
                    let off = ((ch * 65536) + (s * 4096)) as u64;
                    if fs.write_at(p_ino, off, &blk).is_err() {
                        return false;
                    }
                }
            }
        } else {
            let Ok(p_ino) = fs.lookup(bdir, b"photo.bin") else {
                return false;
            };
            let mut blk = [0u8; 4096];
            if arg == "mutate1" {
                if fs.read_at(p_ino, 3 * 65536, &mut blk).is_err() {
                    return false;
                }
                blk[0] = b'M';
                blk[42] ^= 0x5A;
                if fs.write_at(p_ino, 3 * 65536, &blk).is_err() {
                    return false;
                }
            } else {
                // Mutate all 8 chunks so a mid-transfer drop at 205 KiB catches chunk ~3/8.
                for ch in 0..8u64 {
                    if fs.read_at(p_ino, ch * 65536, &mut blk).is_err() {
                        return false;
                    }
                    blk[0] = b'K';
                    blk[42] ^= (0x33u8).wrapping_add(ch as u8);
                    if fs.write_at(p_ino, ch * 65536, &blk).is_err() {
                        return false;
                    }
                }
            }
        }
        return fs.sync().is_ok();
    }

    let Ok(cdir) = ensure_scope_root(fs, ScopeKind::ClusterKeys) else {
        return false;
    };
    let mut buf = [0u8; 2048];
    let items: [(&[u8], &[u8]); 4] = [
        (b"opt/afrisovera/test-sync-sk", b"node.sk"),
        (b"opt/afrisovera/test-sync-peers", b"peers.db"),
        (b"opt/afrisovera/test-sync-sealkey", b"seal.key"),
        (b"opt/afrisovera/test-sync-conf", b"sync.conf"),
    ];
    let mut wrote_any = false;
    for (fw_name, fname) in items {
        if let Some(n) = crate::qemu::fw_cfg_read_file(fw_name, &mut buf) {
            let ino = match fs.lookup(cdir, fname) {
                Ok(i) => Ok(i),
                Err(_) => fs.create(cdir, fname, afrifs::KIND_FILE, false),
            };
            if let Ok(ino) = ino {
                let _ = fs.set_size(ino, 0);
                if fs.write_all(ino, &buf[..n]).is_ok() {
                    wrote_any = true;
                }
            }
        }
    }
    crate::drbg::wipe(&mut buf);
    if !wrote_any {
        return false;
    }
    fs.sync().is_ok()
}

/// Append or update a salted verifier line in `/etc/afrihost/mail/users.auth` on `v1()`.
/// Enforces trial-RO refusal, `heap_ok`, the mandatory 25% free-space floor, and a 4,096 B cap.
#[cfg(feature = "pc")]
pub fn afrimail_add_user_entry(line: &str) -> Result<(), ScopeErr> {
    let new_bytes = line.as_bytes();
    if new_bytes.is_empty() || new_bytes.len() > 4096 {
        return Err(ScopeErr::NoSpc);
    }
    if is_trial_ro() {
        return Err(ScopeErr::RoFs);
    }
    if !heap_ok(V1_HEAP_PEAK) {
        return Err(ScopeErr::NoSpc);
    }
    let Some(fs) = v1() else {
        return Err(ScopeErr::NoEnt);
    };
    if fs.is_read_only() {
        return Err(ScopeErr::RoFs);
    }
    let info = fs.fs_info();
    let need_blocks = (new_bytes.len() as u64).div_ceil(afrifs::BLOCK as u64) + 16;
    if info.area_blocks == 0
        || info.free_blocks <= need_blocks
        || (info.free_blocks - need_blocks) * 4 <= info.area_blocks
    {
        return Err(ScopeErr::NoSpc);
    }
    fs.now_ns = now_ns();
    let mdir = ensure_scope_root(fs, ScopeKind::MailKeys)?;
    let ino = match fs.lookup(mdir, b"users.auth") {
        Ok(i) => i,
        Err(_) => fs
            .create(mdir, b"users.auth", afrifs::KIND_FILE, false)
            .map_err(map_afrifs_scope_err)?,
    };
    let st = fs.stat(ino).map_err(map_afrifs_scope_err)?;
    if st.size > 4096 {
        return Err(ScopeErr::NoSpc);
    }
    let cur_len = st.size as usize;
    let new_user = new_bytes.split(|&b| b == b':').next().unwrap_or(b"");
    let mut cur = [0u8; 4096];
    if cur_len > 0 {
        let n = fs.read_at(ino, 0, &mut cur[..cur_len]).map_err(map_afrifs_scope_err)?;
        if n != cur_len {
            crate::drbg::wipe(&mut cur);
            return Err(ScopeErr::Io);
        }
    }
    let mut next = [0u8; 4096];
    let mut next_len = 0usize;
    let mut replaced = false;
    for raw_line in cur[..cur_len].split(|&b| b == b'\n') {
        if raw_line.is_empty() {
            continue;
        }
        let existing_user = raw_line.split(|&b| b == b':').next().unwrap_or(b"");
        if !new_user.is_empty() && existing_user.eq_ignore_ascii_case(new_user) {
            replaced = true;
            continue;
        }
        let need = raw_line.len() + 1;
        if next_len + need > 4096 {
            crate::drbg::wipe(&mut cur);
            crate::drbg::wipe(&mut next);
            return Err(ScopeErr::NoSpc);
        }
        next[next_len..next_len + raw_line.len()].copy_from_slice(raw_line);
        next_len += raw_line.len();
        next[next_len] = b'\n';
        next_len += 1;
    }
    if next_len + new_bytes.len() > 4096 {
        crate::drbg::wipe(&mut cur);
        crate::drbg::wipe(&mut next);
        return Err(ScopeErr::NoSpc);
    }
    next[next_len..next_len + new_bytes.len()].copy_from_slice(new_bytes);
    next_len += new_bytes.len();
    let wr = if replaced {
        fs.write_all(ino, &next[..next_len])
    } else {
        if st.size.checked_add(new_bytes.len() as u64).is_none_or(|end| end > 4096) {
            crate::drbg::wipe(&mut cur);
            crate::drbg::wipe(&mut next);
            return Err(ScopeErr::NoSpc);
        }
        fs.write_at(ino, st.size, new_bytes).map(|_| ())
    };
    crate::drbg::wipe(&mut cur);
    crate::drbg::wipe(&mut next);
    wr.map_err(map_afrifs_scope_err)?;
    fs.sync().map_err(map_afrifs_scope_err)?;
    Ok(())
}

#[cfg(feature = "pc")]
fn africloud_trim_ws(mut s: &[u8]) -> &[u8] {
    while let Some(&b) = s.first() {
        if matches!(b, b' ' | b'\t' | b'\r') {
            s = &s[1..];
        } else {
            break;
        }
    }
    while let Some(&b) = s.last() {
        if matches!(b, b' ' | b'\t' | b'\r') {
            s = &s[..s.len() - 1];
        } else {
            break;
        }
    }
    s
}

#[cfg(feature = "pc")]
fn africloud_is_hex64(s: &[u8]) -> bool {
    s.len() == 64 && s.iter().all(|b| b.is_ascii_hexdigit())
}

/// Count valid paired `v1 ` or legacy `<64_hex_pk> <ipv4>[:<port>]` entries in `/etc/afrihost/cluster/peers.db` on `v1()`.
#[cfg(feature = "pc")]
pub fn africloud_peer_count() -> u32 {
    let Some(fs) = v1() else {
        return 0;
    };
    let Ok((ino, st)) = v1_resolve_scoped(fs, ScopeKind::ClusterKeys, "peers.db") else {
        return 0;
    };
    let want = (st.size as usize).min(4096);
    if want == 0 {
        return 0;
    }
    let mut buf = [0u8; 4096];
    let Ok(n) = fs.read_at_uncached(ino, 0, &mut buf[..want]) else {
        return 0;
    };
    let mut count = 0u32;
    for raw_line in buf[..n].split(|&b| b == b'\n') {
        let line = africloud_trim_ws(raw_line);
        if line.is_empty() || line[0] == b'#' {
            continue;
        }
        if (line.starts_with(b"v1 ") || line.starts_with(b"v1\t")) && line.len() > 70 {
            let rest = africloud_trim_ws(&line[2..]);
            if let Some(sp) = rest.iter().position(|&b| b == b' ' || b == b'\t') {
                let tail = africloud_trim_ws(&rest[sp + 1..]);
                if africloud_is_hex64(&rest[..sp]) && tail.len() >= 7 && tail.contains(&b'.') {
                    count = count.saturating_add(1);
                }
            }
        } else if let Some(sp) = line.iter().position(|&b| b == b' ' || b == b'\t') {
            let tail = africloud_trim_ws(&line[sp + 1..]);
            if africloud_is_hex64(&line[..sp]) && tail.len() >= 7 && tail.contains(&b'.') {
                count = count.saturating_add(1);
            }
        }
    }
    count
}

/// Test-rig helper (`opt/afrisovera/test-grants` only): seed `/etc/afrihost/cluster/` from fw_cfg files if present.
#[cfg(feature = "pc")]
pub fn africloud_seed_v1() -> bool {
    if !crate::qemu::fw_cfg_file(b"opt/afrisovera/test-grants") {
        return false;
    }
    let Some(fs) = v1() else {
        return false;
    };
    fs.now_ns = now_ns();
    let Ok(cdir) = ensure_scope_root(fs, ScopeKind::ClusterKeysWrite) else {
        return false;
    };
    let mut buf = [0u8; 2048];
    let items: [(&[u8], &[u8]); 4] = [
        (b"opt/afrisovera/test-cluster-sk", b"node.sk"),
        (b"opt/afrisovera/test-cluster-conf", b"cluster.conf"),
        (b"opt/afrisovera/test-cluster-peers", b"peers.db"),
        (b"opt/afrisovera/test-cluster-epoch", b"epoch.dat"),
    ];
    let mut wrote_any = false;
    for (fw_name, fname) in items {
        if let Some(n) = crate::qemu::fw_cfg_read_file(fw_name, &mut buf) {
            let ino = match fs.lookup(cdir, fname) {
                Ok(i) => Ok(i),
                Err(_) => fs.create(cdir, fname, afrifs::KIND_FILE, false),
            };
            if let Ok(ino) = ino {
                let _ = fs.set_size(ino, 0);
                if fs.write_all(ino, &buf[..n]).is_ok() {
                    wrote_any = true;
                }
            }
        }
    }
    crate::drbg::wipe(&mut buf);
    if !wrote_any {
        return false;
    }
    fs.sync().is_ok()
}

/// Test-rig helper (`opt/afrisovera/test-grants` only): seed `/etc/afrihost/cluster/{node.sk,peers.db}`
/// and `/srv/ai/models/asili-tiny.afriw` (`AFRIW001`), or corrupt its payload (`arg == "corrupt"`).
#[cfg(feature = "pc")]
pub fn afriai_seed_v1(arg: &str) -> bool {
    if !crate::qemu::fw_cfg_file(b"opt/afrisovera/test-grants") {
        return false;
    }
    let Some(fs) = v1() else {
        return false;
    };
    fs.now_ns = now_ns();
    let Ok(mdir) = ensure_scope_root(fs, ScopeKind::AiModels) else {
        return false;
    };
    if arg == "corrupt" {
        let Ok(ino) = fs.lookup(mdir, b"asili-tiny.afriw") else {
            return false;
        };
        let mut blk = [0u8; 128];
        if fs.read_at(ino, 0, &mut blk).is_err() {
            return false;
        }
        blk[64 + 10] ^= 0x55;
        if fs.write_at(ino, 0, &blk).is_err() {
            return false;
        }
        return fs.sync().is_ok();
    }

    let mut wrote_any = false;
    let Ok(cdir) = ensure_scope_root(fs, ScopeKind::ClusterKeys) else {
        return false;
    };
    let mut kbuf = [0u8; 2048];
    for (fw_name, fname) in [
        (b"opt/afrisovera/test-ai-sk".as_slice(), b"node.sk".as_slice()),
        (b"opt/afrisovera/test-ai-peers".as_slice(), b"peers.db".as_slice()),
    ] {
        if let Some(n) = crate::qemu::fw_cfg_read_file(fw_name, &mut kbuf) {
            let ino = match fs.lookup(cdir, fname) {
                Ok(i) => Ok(i),
                Err(_) => fs.create(cdir, fname, afrifs::KIND_FILE, false),
            };
            if let Ok(ino) = ino {
                let _ = fs.set_size(ino, 0);
                if fs.write_all(ino, &kbuf[..n]).is_ok() {
                    wrote_any = true;
                }
            }
        }
    }
    crate::drbg::wipe(&mut kbuf);

    let mut mbuf = [0u8; 4160];
    let model_len = if let Some(n) = crate::qemu::fw_cfg_read_file(b"opt/afrisovera/test-ai-model", &mut mbuf) {
        n
    } else {
        // Synthesize deterministic 4 KiB quantized int8 AFRIW001 model when fw_cfg blob is omitted.
        mbuf[0..8].copy_from_slice(b"AFRIW001");
        mbuf[8..12].copy_from_slice(&1u32.to_le_bytes());
        mbuf[12..16].copy_from_slice(&0u32.to_le_bytes());
        mbuf[16..24].copy_from_slice(&4096u64.to_le_bytes());
        for i in 0..4096usize {
            mbuf[64 + i] = ((i.wrapping_mul(37).wrapping_add(11)) & 0x7F) as u8;
        }
        let d = crate::sha256::digest(&mbuf[64..4160]);
        mbuf[24..56].copy_from_slice(&d);
        4160
    };
    if model_len >= 64 {
        let ino = match fs.lookup(mdir, b"asili-tiny.afriw") {
            Ok(i) => Ok(i),
            Err(_) => fs.create(mdir, b"asili-tiny.afriw", afrifs::KIND_FILE, false),
        };
        if let Ok(ino) = ino {
            let _ = fs.set_size(ino, 0);
            if fs.write_all(ino, &mbuf[..model_len]).is_ok() {
                wrote_any = true;
            }
        }
    }
    crate::drbg::wipe(&mut mbuf);
    if !wrote_any {
        return false;
    }
    fs.sync().is_ok()
}
