//! The update file's READ-ONLY half (safe updates, AFR-0010), moved out of pc/update.rs unchanged so it can be
//! fuzzed (security model rule 12; the reliability engineer's map, 22 Nov 2026): the FAT32 stick reader, the
//! update file header with its signature check, the PE32+ test, and the whole check without printing
//! (`check_core`). Its only kernel calls are the USB stick's read-only reads (`xhci::msc_read_only*`,
//! `msc_block_size`), plus `ed25519` and `sha256`, which are pure. fuzz-host compiles this file unchanged by #[path]
//! (target `update_stick`). The key table, the release version and every printed line stay in pc/update.rs.

use crate::sha256::{self, Sha256};

/// The machine an update must be made for.
pub const TARGET: &[u8] = b"pc-x86_64";

pub const MAGIC: &[u8; 8] = b"AFRIUPD1";
pub const HDR: usize = 128;
pub const SIG: usize = 64;
pub const BODY: u64 = (HDR + SIG) as u64;
pub const FORMAT: u32 = 1;
pub const BOOT_MAX: u64 = 64 << 20;
pub const CONTEXT: &[u8] = b"AfriSovera update v1\0";
pub const NAME: &[u8; 11] = b"UPDATE  AFU";

#[derive(Clone, Copy, PartialEq)]
pub enum Purpose {
    Update,
}

pub struct Key {
    pub public: [u8; 32],
    pub purpose: Purpose,
    /// a key whose secret is in the repo (scripts/make-update.py): test builds only
    pub demo: bool,
}


/// The trusted key for `purpose` whose id (first 8 bytes of its SHA-256) is `id`, in `keys` (the kernel's table,
/// pc/update.rs `KEYS`; a test's own table in fuzz-host).
pub fn key_for<'a>(keys: &'a [Key], id: &[u8], purpose: Purpose) -> Option<&'a Key> {
    keys.iter().find(|k| k.purpose == purpose && sha256::digest(&k.public)[..8] == *id)
}

pub fn u16le(b: &[u8], o: usize) -> u16 {
    u16::from_le_bytes([b[o], b[o + 1]])
}
pub fn u32le(b: &[u8], o: usize) -> u32 {
    u32::from_le_bytes([b[o], b[o + 1], b[o + 2], b[o + 3]])
}
pub fn u64le(b: &[u8], o: usize) -> u64 {
    u32le(b, o) as u64 | (u32le(b, o + 4) as u64) << 32
}

/// One sector of the stick. A read that fails is tried again, up to three times in all: a stick the driver had to
/// reset answers the next read (seen on QEMU under load: "the data stage got no answer", 14 Nov 2026), and the
/// driver names every failure in its own line. Nothing read here is trusted anyway: the header is signed and the
/// boot file's SHA-256 checked, and staging compares the ESP's copy with it again.
pub fn rd(n: u64, b: &mut [u8; 512]) -> bool {
    (0..3).any(|_| crate::xhci::msc_read_only(n, b))
}

// --- a READ-ONLY FAT32 reader for the stick (512-byte sector numbers throughout) ---

pub struct Vol {
    pub spc: u64,      // 512-byte sectors per cluster
    pub fat0: u64,     // the first FAT's first sector
    pub data0: u64,    // cluster 2's first sector
    pub clusters: u64, // data clusters, numbered 2 ..= clusters + 1
    pub root: u32,
}

pub fn fat32_at(start: u64, cap: u64) -> Result<Vol, &'static str> {
    let mut s = [0u8; 512];
    if !rd(start, &mut s) {
        return Err("its first sector could not be read");
    }
    if s[510] != 0x55 || s[511] != 0xAA {
        return Err("no file system");
    }
    let bps = u16le(&s, 11) as u64;
    let spc = s[13] as u64;
    let rsvd = u16le(&s, 14) as u64;
    let nfats = s[16] as u64;
    let tot = if u16le(&s, 19) != 0 { u16le(&s, 19) as u64 } else { u32le(&s, 32) as u64 };
    let fatsz = u32le(&s, 36) as u64;
    if !matches!(bps, 512 | 1024 | 2048 | 4096) || spc == 0 || !spc.is_power_of_two() || spc > 128 || rsvd == 0 || !(1..=2).contains(&nfats) {
        return Err("not a FAT file system");
    }
    if u16le(&s, 17) != 0 || u16le(&s, 22) != 0 || fatsz == 0 {
        return Err("FAT12 or FAT16, not FAT32");
    }
    let per = bps / 512;
    let meta = rsvd + nfats * fatsz;
    if meta >= tot || start + tot * per > cap {
        return Err("a damaged FAT32 boot sector");
    }
    let clusters = (tot - meta) / spc;
    if clusters < 65525 || (clusters + 2) * 4 > fatsz * bps {
        return Err("a damaged FAT32 boot sector");
    }
    let root = u32le(&s, 44);
    if root < 2 || root as u64 >= clusters + 2 {
        return Err("a damaged FAT32 boot sector");
    }
    Ok(Vol { spc: spc * per, fat0: start + rsvd * per, data0: start + meta * per, clusters, root })
}

/// The stick's FAT32: the whole stick (no table), the first FAT partition of an MBR, or GPT entry 1.
pub fn volume() -> Result<Vol, &'static str> {
    let cap = crate::xhci::msc_read_only_capacity();
    let mut s = [0u8; 512];
    if !rd(0, &mut s) {
        return Err("its first sector could not be read");
    }
    if &s[82..90] == b"FAT32   " {
        return fat32_at(0, cap);
    }
    if s[510] != 0x55 || s[511] != 0xAA {
        return Err("no partition table");
    }
    // Partition starts and the GPT's own place are counted in the stick's blocks. Until a stick with blocks
    // other than 512 bytes is read in its own units, it is refused here rather than read in the wrong place.
    if crate::xhci::msc_block_size() != 512 {
        return Err("a partition table on a stick whose blocks are not 512 bytes, not read yet");
    }
    if s[450] == 0xEE {
        let mut h = [0u8; 512];
        if !rd(1, &mut h) || &h[..8] != b"EFI PART" {
            return Err("a damaged GPT");
        }
        let ents = u64le(&h, 72);
        let mut e = [0u8; 512];
        if ents >= cap || !rd(ents, &mut e) {
            return Err("a damaged GPT");
        }
        return fat32_at(u64le(&e, 32), cap);
    }
    for i in 0..4 {
        let o = 446 + 16 * i;
        if matches!(s[o + 4], 0x0B | 0x0C | 0xEF) {
            return fat32_at(u32le(&s, o + 8) as u64, cap);
        }
    }
    Err("no FAT32 partition")
}

/// One FAT sector kept in memory during a chain walk (`at` is u64::MAX when it holds nothing).
pub struct Fat {
    pub at: u64,
    pub s: [u8; 512],
}

impl Vol {
    /// The FAT entry for cluster `c`: the next cluster, or None at the chain's end or on a bad entry. The last
    /// FAT sector read stays in `f`, so a walk along a chain reads each FAT sector once, not once per cluster.
    pub fn next_in(&self, c: u32, f: &mut Fat) -> Option<u32> {
        let at = c as u64 * 4;
        let sec = self.fat0 + at / 512;
        if f.at != sec {
            f.at = u64::MAX;
            if !rd(sec, &mut f.s) {
                return None;
            }
            f.at = sec;
        }
        let n = u32le(&f.s, (at % 512) as usize) & 0x0FFF_FFFF;
        if n >= 2 && (n as u64) < self.clusters + 2 { Some(n) } else { None }
    }
    pub fn sector(&self, c: u32) -> u64 {
        self.data0 + (c as u64 - 2) * self.spc
    }
    /// `update.afu` in the root folder: (first cluster, size). FAT32 allows at most 65,536 entries (2 MiB) in a
    /// folder, so the walk stops there: a looping root chain on a big stick is a refusal, not a hang.
    pub fn find(&self) -> Result<Option<(u32, u32)>, &'static str> {
        const MAX_SECTORS: u64 = 65_536 * 32 / 512;
        let mut c = self.root;
        let mut read = 0u64;
        let mut fat = Fat { at: u64::MAX, s: [0; 512] };
        loop {
            for k in 0..self.spc {
                if read == MAX_SECTORS {
                    return Err("the root folder's cluster chain is damaged");
                }
                read += 1;
                let mut s = [0u8; 512];
                if !rd(self.sector(c) + k, &mut s) {
                    return Err("the root folder could not be read");
                }
                for e in s.chunks(32) {
                    if e[0] == 0 {
                        return Ok(None);
                    }
                    if e[0] == 0xE5 || e[11] == 0x0F || e[11] & 0x18 != 0 {
                        continue;
                    }
                    if &e[..11] == NAME {
                        let clus = (u16le(e, 20) as u32) << 16 | u16le(e, 26) as u32;
                        return Ok(Some((clus, u32le(e, 28))));
                    }
                }
            }
            match self.next_in(c, &mut fat) {
                Some(n) => c = n,
                None => return Ok(None),
            }
        }
    }
    /// Every 512-byte sector of the file starting at cluster `c`, `size` bytes long, in order, to `each`
    /// (sector index, bytes); false if `each` says stop. Err if the chain is shorter than the size.
    pub fn stream(&self, mut c: u32, size: u64, mut each: impl FnMut(u64, &[u8; 512]) -> bool) -> Result<(), &'static str> {
        let secs = size.div_ceil(512);
        let mut i = 0u64;
        let mut fat = Fat { at: u64::MAX, s: [0; 512] };
        if c < 2 || c as u64 >= self.clusters + 2 {
            return Err("the file's cluster chain on the stick is damaged");
        }
        loop {
            for k in 0..self.spc {
                if i == secs {
                    return Ok(());
                }
                let mut s = [0u8; 512];
                if !rd(self.sector(c) + k, &mut s) {
                    return Err("the stick could not be read");
                }
                if !each(i, &s) {
                    return Ok(());
                }
                i += 1;
            }
            if i == secs {
                return Ok(());
            }
            match self.next_in(c, &mut fat) {
                Some(n) => c = n,
                None => return Err("the file's cluster chain on the stick is damaged"),
            }
        }
    }
}

/// A checked update: what `updatecheck` reports and later steps act on.
pub struct Checked {
    pub version: u32,
    pub boot_size: u64,
    pub boot_sha: [u8; 32],
    pub demo: bool,
}

/// The header's checks, signature included: Ok(the checked fields, minus the boot file's hash check).
pub fn header(h: &[u8; 512], file_len: u64, keys: &[Key]) -> Result<Checked, &'static str> {
    if file_len < BODY {
        return Err("it is shorter than an update file's header");
    }
    if &h[..8] != MAGIC {
        return Err("it is not an AfriSovera update file (wrong magic)");
    }
    if u32le(h, 8) as usize != HDR {
        return Err("its header length is not 128 bytes");
    }
    if u32le(h, 12) != FORMAT {
        return Err("its format is not one this system reads");
    }
    if u32le(h, 36) != 0 || h[88..HDR].iter().any(|&b| b != 0) {
        return Err("its reserved bytes are not zero");
    }
    let Some(key) = key_for(keys, &h[40..48], Purpose::Update) else {
        return Err("it is signed by a key this system does not trust for updates");
    };
    let mut msg = [0u8; CONTEXT.len() + HDR];
    msg[..CONTEXT.len()].copy_from_slice(CONTEXT);
    msg[CONTEXT.len()..].copy_from_slice(&h[..HDR]);
    let mut sig = [0u8; SIG];
    sig.copy_from_slice(&h[HDR..HDR + SIG]);
    if !crate::ed25519::verify(&key.public, &msg, &sig) {
        return Err("its signature does not match its header");
    }
    // signed from here on
    let t = &h[16..32];
    let tn = t.iter().position(|&b| b == 0).unwrap_or(16);
    if &t[..tn] != TARGET || t[tn..].iter().any(|&b| b != 0) {
        return Err("it is made for another kind of machine, not pc-x86_64");
    }
    let boot_size = u64le(h, 48);
    if boot_size == 0 || boot_size > BOOT_MAX {
        return Err("its boot file size is out of bounds (1 byte to 64 MiB)");
    }
    if file_len != BODY + boot_size {
        return Err("its length does not match its header (cut short or extra bytes)");
    }
    let mut boot_sha = [0u8; 32];
    boot_sha.copy_from_slice(&h[56..88]);
    Ok(Checked { version: u32le(h, 32), boot_size, boot_sha, demo: key.demo })
}

/// The first bytes of the boot file: an x86-64 UEFI program (PE32+, machine 0x8664)?
pub fn is_pe64(b: &[u8; 512]) -> bool {
    if &b[..2] != b"MZ" {
        return false;
    }
    let p = u32le(b, 0x3c) as usize;
    p + 26 <= b.len() && &b[p..p + 4] == b"PE\0\0" && u16le(b, p + 4) == 0x8664 && u16le(b, p + 24) == 0x20b
}

/// What the whole check found. update.rs's `check` turns it into its own words, byte for byte as before.
pub enum Verdict {
    /// no stick plugged in
    NoStick,
    /// the stick has no FAT32 file system this reader takes (why)
    NoFs(&'static str),
    /// no update.afu in the top folder
    NoFile,
    /// the file is refused (why)
    Refused(&'static str),
    /// a good file, but not newer than `release` (its version)
    NotNewer(u32),
    /// accepted: the checked fields, the volume, the file's first cluster
    Accepted(Checked, Vol, u32),
}

/// The whole check, with no printing: the stick's file system, update.afu, the signed header (against `keys`), the
/// version (above `release`), a second read of the header, the boot file's SHA-256 and its PE32+ machine.
pub fn check_core(release: u32, keys: &[Key]) -> Verdict {
    if crate::xhci::msc_read_only_capacity() == 0 {
        return Verdict::NoStick;
    }
    let v = match volume() {
        Ok(v) => v,
        Err(why) => return Verdict::NoFs(why),
    };
    let (clus, size) = match v.find() {
        Ok(Some(f)) => f,
        Ok(None) => return Verdict::NoFile,
        Err(why) => return Verdict::Refused(why),
    };
    let size = size as u64;
    let mut first = [0u8; 512];
    if size > 0 {
        if let Err(why) = v.stream(clus, size.min(512), |_, s| {
            first = *s;
            false
        }) {
            return Verdict::Refused(why);
        }
    }
    let c = match header(&first, size, keys) {
        Ok(c) => c,
        Err(why) => return Verdict::Refused(why),
    };
    if c.version <= release {
        return Verdict::NotNewer(c.version);
    }
    // the second read: the signed header again, the boot file through SHA-256, its first 512 bytes kept
    let mut sha = Sha256::new();
    let mut head = [0u8; 512];
    let mut kept = 0usize;
    let mut same = true;
    let total = BODY + c.boot_size;
    let r = v.stream(clus, total, |i, s| {
        let at = i * 512;
        let lo = if at < BODY { (BODY - at) as usize } else { 0 };
        if i == 0 && s[..BODY as usize] != first[..BODY as usize] {
            same = false;
            return false;
        }
        let hi = ((total - at).min(512)) as usize;
        if lo < hi {
            let part = &s[lo..hi];
            sha.update(part);
            let take = (head.len() - kept).min(part.len());
            head[kept..kept + take].copy_from_slice(&part[..take]);
            kept += take;
        }
        true
    });
    if let Err(why) = r {
        return Verdict::Refused(why);
    }
    if !same {
        return Verdict::Refused("the USB stick gave different bytes on a second read");
    }
    if sha.finish() != c.boot_sha {
        return Verdict::Refused("its boot file does not match the SHA-256 in its header");
    }
    if !is_pe64(&head) {
        return Verdict::Refused("its boot file is not an x86-64 UEFI program");
    }
    Verdict::Accepted(c, v, clus)
}
