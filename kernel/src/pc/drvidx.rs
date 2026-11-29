//! DRV-AI-2 signed hardware catalog (`MANIFEST.idx`, `AFRIDRV1`) and anonymous `missing-drivers.req` formatter.
//!
//! Pure `#![no_std]`, `#![forbid(unsafe_code)]` module with zero `crate::` hardware dependencies so `fuzz-host`
//! compiles and fuzzes the exact kernel parser unchanged via `#[path]`.
//!
//! Wire format (`AFRIDRV1`, little-endian, max 4 MiB):
//! - 64-byte header (`magic`, `format_version=1`, `flags=0`, `catalog_seq>=1`, `created_unix`, `entry_count`,
//!   `strtab_size`, `key_id`, 24-byte zero `reserved`);
//! - `entry_count` sorted 64-byte entries in strict ascending `(bus_kind, id_a, id_b, id_mask, min_rev_or_mask)` order;
//! - `strtab_size` string table (plain `[A-Za-z0-9._-]` names, 1..=64 bytes, never starting with `.`);
//! - 96-byte EOF trailer: `signer_pubkey[32] || signature[64]`, where `signature` is
//!   `Ed25519(sk, "AFRISOVERA-DRV-CATALOG-V1\0" || SHA-256(file[0..trailer_offset]))`.
//!
//! Slice 3 execution firewall: `pkg_kind = 1` (`AsiliDriverV1`) and `2` (`FirmwareBlob`) are read-only metadata
//! only and are strictly refused for execution or loading.
#![forbid(unsafe_code)]
#![allow(dead_code)]

use core::sync::atomic::{AtomicU32, Ordering};

pub const MAGIC: &[u8; 8] = b"AFRIDRV1";
pub const DOMAIN_SEP: &[u8; 26] = b"AFRISOVERA-DRV-CATALOG-V1\0";
pub const FORMAT_VERSION: u16 = 1;
pub const HDR_LEN: usize = 64;
pub const ENTRY_LEN: usize = 64;
pub const TRAILER_LEN: usize = 96;
pub const MAX_CATALOG_BYTES: usize = 4 * 1024 * 1024;
pub const MAX_ENTRIES: usize = 65_536;
pub const MAX_STRTAB: usize = 2_097_152;
pub const MAX_PKG_NAME: usize = 64;
pub const MAX_PKG_SIZE: u64 = 16 * 1024 * 1024;
pub const CATALOG_MIN_SEQ: u32 = 1;

pub const FLAG_REDIST_FW: u8 = 1 << 0;
pub const FLAG_IOMMU_G12: u8 = 1 << 1;
pub const FLAG_PRIVACY_GATED: u8 = 1 << 2;

/// A trusted driver catalog public key (strictly separate from update.rs UPDATE keys and integrity.rs APP keys).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct CatalogKey {
    pub public: [u8; 32],
    /// Key whose secret seed is in the repo (tools/drv/mk_manifest_idx.py): test builds only.
    pub demo: bool,
}

/// Demo driver catalog public key: Ed25519 seed 41 42 .. 60 (`tools/drv/mk_manifest_idx.py`), NOT a secret.
#[rustfmt::skip]
pub const DEMO_CATALOG_KEY: [u8; 32] = [
    0xad, 0xc1, 0x40, 0x11, 0xf8, 0x2d, 0x1c, 0x56, 0xd9, 0x56, 0xaa, 0x4f, 0x9d, 0x73, 0xd8, 0x85,
    0x83, 0x61, 0xa6, 0x06, 0x04, 0x85, 0x25, 0xe0, 0xd0, 0x8c, 0x63, 0x8d, 0xc7, 0x5d, 0xd8, 0xc7,
];

/// Compile-time table checked by `pc/update.rs` under `#[cfg(feature = "release")]`.
pub const DRIVER_CATALOG_KEY_TABLE: [CatalogKey; 1] = [CatalogKey { public: DEMO_CATALOG_KEY, demo: true }];

/// Dedicated driver catalog trust table (never shared with update or app signing).
pub static DRIVER_CATALOG_KEYS: [CatalogKey; 1] = DRIVER_CATALOG_KEY_TABLE;

/// Monotonic in-RAM anti-rollback tracker for `catalog_seq`.
///
/// Reload vs rollback semantics:
/// - `catalog_seq == 0` is always refused (`ZeroSeq`).
/// - Before any catalog is trusted in this boot (`last == 0`), the effective floor is `CATALOG_MIN_SEQ` (`1`).
/// - Once a catalog with sequence `N >= 1` is accepted, any catalog with `seq < N` is strictly refused (`Rollback`).
/// - Re-reading the same sequence `seq == N` is allowed idempotently when `require_newer == false`, and refused
///   with `NotNewer` when `require_newer == true`.
pub struct SeqFloor {
    last: AtomicU32,
}

impl SeqFloor {
    pub const fn new() -> Self {
        Self { last: AtomicU32::new(0) }
    }

    pub fn floor(&self) -> u32 {
        self.last.load(Ordering::Acquire).max(CATALOG_MIN_SEQ)
    }

    pub fn last_trusted(&self) -> u32 {
        self.last.load(Ordering::Acquire)
    }

    pub fn check_seq(&self, seq: u32, require_newer: bool) -> Result<(), VerifyError> {
        if seq < CATALOG_MIN_SEQ {
            return Err(VerifyError::ZeroSeq);
        }
        let cur = self.last.load(Ordering::Acquire);
        if cur > 0 {
            if seq < cur {
                return Err(VerifyError::Rollback);
            }
            if require_newer && seq == cur {
                return Err(VerifyError::NotNewer);
            }
        }
        Ok(())
    }

    pub fn advance_seq(&self, seq: u32, require_newer: bool) -> Result<u32, VerifyError> {
        if seq < CATALOG_MIN_SEQ {
            return Err(VerifyError::ZeroSeq);
        }
        loop {
            let cur = self.last.load(Ordering::Acquire);
            if cur > 0 {
                if seq < cur {
                    return Err(VerifyError::Rollback);
                }
                if require_newer && seq == cur {
                    return Err(VerifyError::NotNewer);
                }
                if seq == cur {
                    return Ok(cur);
                }
            }
            if self
                .last
                .compare_exchange(cur, seq, Ordering::AcqRel, Ordering::Acquire)
                .is_ok()
            {
                return Ok(seq);
            }
        }
    }
}

/// Global in-RAM monotonic floor for the running kernel.
pub static LAST_TRUSTED_SEQ: SeqFloor = SeqFloor::new();

#[repr(u8)]
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
pub enum BusKind {
    PciId = 1,
    PciClass = 2,
    UsbId = 3,
    UsbClass = 4,
    AcpiHid = 5,
}

impl BusKind {
    fn from_u8(v: u8) -> Option<Self> {
        match v {
            1 => Some(Self::PciId),
            2 => Some(Self::PciClass),
            3 => Some(Self::UsbId),
            4 => Some(Self::UsbClass),
            5 => Some(Self::AcpiHid),
            _ => None,
        }
    }
}

#[repr(u8)]
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum PkgKind {
    AsiliDriverV1 = 1,
    FirmwareBlob = 2,
    BuiltinStatusHint = 3,
}

impl PkgKind {
    fn from_u8(v: u8) -> Option<Self> {
        match v {
            1 => Some(Self::AsiliDriverV1),
            2 => Some(Self::FirmwareBlob),
            3 => Some(Self::BuiltinStatusHint),
            _ => None,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::AsiliDriverV1 => "asili-v1",
            Self::FirmwareBlob => "firmware",
            Self::BuiltinStatusHint => "builtin-hint",
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum VerifyError {
    TooShort,
    TooLarge,
    BadMagic,
    BadVersion,
    NonZeroFlags,
    NonZeroReserved,
    BadCounts,
    BadLength,
    ZeroSeq,
    Rollback,
    NotNewer,
    BadKeyId,
    UntrustedKey,
    BadSignature,
    BadEntry,
    UnsortedOrDuplicate,
    BadName,
    ExecutionDisabled,
}

impl VerifyError {
    pub fn reason(self) -> &'static str {
        match self {
            Self::TooShort => "file is shorter than AFRIDRV1 header and trailer",
            Self::TooLarge => "file exceeds 4 MiB catalog limit",
            Self::BadMagic => "wrong magic (expected AFRIDRV1)",
            Self::BadVersion => "unsupported catalog format version",
            Self::NonZeroFlags => "header flags must be zero",
            Self::NonZeroReserved => "header reserved bytes must be zero",
            Self::BadCounts => "entry count or string table size exceeds limits",
            Self::BadLength => "file length does not match header counts",
            Self::ZeroSeq => "catalog sequence 0 is forbidden",
            Self::Rollback => "catalog sequence is older than trusted floor (rollback rejected)",
            Self::NotNewer => "catalog sequence is not newer than trusted floor",
            Self::BadKeyId => "key_id does not match trailer public key",
            Self::UntrustedKey => "signer key is not in DRIVER_CATALOG_KEYS",
            Self::BadSignature => "Ed25519 signature check failed",
            Self::BadEntry => "malformed catalog entry",
            Self::UnsortedOrDuplicate => "catalog entries are unsorted or duplicate",
            Self::BadName => "invalid package name in string table",
            Self::ExecutionDisabled => "Slice 3 execution firewall refuses loading .asili or firmware blobs",
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Entry {
    pub bus_kind: BusKind,
    pub pkg_kind: PkgKind,
    pub min_rev_or_mask: u8,
    pub flags: u8,
    pub id_a: u32,
    pub id_b: u32,
    pub id_mask: u16,
    pub abi_major: u8,
    pub abi_minor: u8,
    pub pkg_name_off: u32,
    pub pkg_name_len: u16,
    pub pkg_size: u64,
    pub pkg_sha256: [u8; 32],
}

impl Entry {
    fn sort_key(&self) -> (u8, u32, u32, u16, u8) {
        (
            self.bus_kind as u8,
            self.id_a,
            self.id_b,
            self.id_mask,
            self.min_rev_or_mask,
        )
    }
}

pub struct CatalogView<'a> {
    bytes: &'a [u8],
    pub catalog_seq: u32,
    pub created_unix: u64,
    pub entry_count: usize,
    strtab_off: usize,
    strtab_len: usize,
    pub demo_key: bool,
    pub key_id: [u8; 8],
}

fn u16le(b: &[u8], o: usize) -> u16 {
    u16::from_le_bytes([b[o], b[o + 1]])
}

fn u32le(b: &[u8], o: usize) -> u32 {
    u32::from_le_bytes([b[o], b[o + 1], b[o + 2], b[o + 3]])
}

fn u64le(b: &[u8], o: usize) -> u64 {
    u64::from_le_bytes([
        b[o],
        b[o + 1],
        b[o + 2],
        b[o + 3],
        b[o + 4],
        b[o + 5],
        b[o + 6],
        b[o + 7],
    ])
}

/// Pure ASCII filename check matching `fwdb::plain`: `[A-Za-z0-9._-]`, 1..=64 bytes, never starting with `.`.
pub fn valid_pkg_name(name: &[u8]) -> bool {
    if name.is_empty() || name.len() > MAX_PKG_NAME || name[0] == b'.' {
        return false;
    }
    name.iter()
        .all(|&b| matches!(b, b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'.' | b'_' | b'-'))
}

/// Encode a 4..=8 byte ACPI `_HID` into `(id_a, id_b)` big-endian chunks so numeric sorting matches ASCII order.
pub fn encode_acpi_hid(hid: &[u8]) -> Option<(u32, u32)> {
    if hid.is_empty() || hid.len() > 8 {
        return None;
    }
    if !hid
        .iter()
        .all(|&c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == b'_')
    {
        return None;
    }
    let mut buf = [0u8; 8];
    buf[..hid.len()].copy_from_slice(hid);
    Some((
        u32::from_be_bytes([buf[0], buf[1], buf[2], buf[3]]),
        u32::from_be_bytes([buf[4], buf[5], buf[6], buf[7]]),
    ))
}

fn parse_entry(b: &[u8], strtab: &[u8]) -> Result<Entry, VerifyError> {
    if b.len() != ENTRY_LEN {
        return Err(VerifyError::BadEntry);
    }
    let bus_kind = BusKind::from_u8(b[0]).ok_or(VerifyError::BadEntry)?;
    let pkg_kind = PkgKind::from_u8(b[1]).ok_or(VerifyError::BadEntry)?;
    let min_rev_or_mask = b[2];
    let flags = b[3];
    if flags & !0x07 != 0 {
        return Err(VerifyError::BadEntry);
    }
    let id_a = u32le(b, 4);
    let id_b = u32le(b, 8);
    let id_mask = u16le(b, 12);
    let abi_major = b[14];
    let abi_minor = b[15];
    let pkg_name_off = u32le(b, 16);
    let pkg_name_len = u16le(b, 20);
    let reserved = u16le(b, 22);
    let pkg_size = u64le(b, 24);
    if reserved != 0 {
        return Err(VerifyError::BadEntry);
    }
    if pkg_size == 0 || pkg_size > MAX_PKG_SIZE {
        return Err(VerifyError::BadEntry);
    }
    if pkg_kind != PkgKind::AsiliDriverV1 && (abi_major != 0 || abi_minor != 0) {
        return Err(VerifyError::BadEntry);
    }
    match bus_kind {
        BusKind::PciId => {
            if id_a > 0xFFFF || id_b > 0xFFFF {
                return Err(VerifyError::BadEntry);
            }
        }
        BusKind::PciClass => {
            if min_rev_or_mask != 0 || id_mask != 0 || id_a > 0x00FF_FFFF || id_b > 0x00FF_FFFF {
                return Err(VerifyError::BadEntry);
            }
        }
        BusKind::UsbId => {
            if min_rev_or_mask != 0 || id_mask != 0 || id_a > 0xFFFF || id_b > 0xFFFF {
                return Err(VerifyError::BadEntry);
            }
        }
        BusKind::UsbClass => {
            if min_rev_or_mask > 7 || id_mask != 0 || id_a > 0xFF || id_b > 0xFFFF {
                return Err(VerifyError::BadEntry);
            }
        }
        BusKind::AcpiHid => {
            if min_rev_or_mask != 0 || id_mask != 0 {
                return Err(VerifyError::BadEntry);
            }
            let mut raw = [0u8; 8];
            raw[..4].copy_from_slice(&id_a.to_be_bytes());
            raw[4..8].copy_from_slice(&id_b.to_be_bytes());
            let end = raw.iter().position(|&c| c == 0).unwrap_or(8);
            if end < 4
                || raw[end..].iter().any(|&c| c != 0)
                || !raw[..end]
                    .iter()
                    .all(|&c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == b'_')
            {
                return Err(VerifyError::BadEntry);
            }
        }
    }
    if pkg_name_len == 0 || (pkg_name_len as usize) > MAX_PKG_NAME {
        return Err(VerifyError::BadName);
    }
    let off = pkg_name_off as usize;
    let end = off.checked_add(pkg_name_len as usize).ok_or(VerifyError::BadName)?;
    let name = strtab.get(off..end).ok_or(VerifyError::BadName)?;
    if !valid_pkg_name(name) {
        return Err(VerifyError::BadName);
    }
    let mut pkg_sha256 = [0u8; 32];
    pkg_sha256.copy_from_slice(&b[32..64]);
    Ok(Entry {
        bus_kind,
        pkg_kind,
        min_rev_or_mask,
        flags,
        id_a,
        id_b,
        id_mask,
        abi_major,
        abi_minor,
        pkg_name_off,
        pkg_name_len,
        pkg_size,
        pkg_sha256,
    })
}

/// Parse and strictly verify an `AFRIDRV1` catalog buffer with injected `sha256` and `ed_verify` primitives.
///
/// Checks magic, format version, zero flags/reserved, overflow-safe length, key_id + trust-table match,
/// Ed25519 signature over `"AFRISOVERA-DRV-CATALOG-V1\0" || SHA-256(payload)`, entry sort order (no duplicates),
/// string table bounds/characters, and monotonic `catalog_seq >= floor.max(CATALOG_MIN_SEQ)`.
pub fn verify_with<'a>(
    bytes: &'a [u8],
    keys: &[CatalogKey],
    seq_floor: u32,
    sha256: fn(&[u8]) -> [u8; 32],
    ed_verify: fn(&[u8; 32], &[u8], &[u8; 64]) -> bool,
) -> Result<CatalogView<'a>, VerifyError> {
    if bytes.len() < HDR_LEN + TRAILER_LEN {
        return Err(VerifyError::TooShort);
    }
    if bytes.len() > MAX_CATALOG_BYTES {
        return Err(VerifyError::TooLarge);
    }
    if &bytes[0..8] != MAGIC {
        return Err(VerifyError::BadMagic);
    }
    if u16le(bytes, 8) != FORMAT_VERSION {
        return Err(VerifyError::BadVersion);
    }
    if u16le(bytes, 10) != 0 {
        return Err(VerifyError::NonZeroFlags);
    }
    if bytes[40..64].iter().any(|&b| b != 0) {
        return Err(VerifyError::NonZeroReserved);
    }
    let catalog_seq = u32le(bytes, 12);
    let created_unix = u64le(bytes, 16);
    let entry_count_u32 = u32le(bytes, 24);
    let strtab_size_u32 = u32le(bytes, 28);
    if (entry_count_u32 as usize) > MAX_ENTRIES || (strtab_size_u32 as usize) > MAX_STRTAB {
        return Err(VerifyError::BadCounts);
    }
    let entry_count = entry_count_u32 as usize;
    let strtab_len = strtab_size_u32 as usize;
    let entries_bytes = entry_count.checked_mul(ENTRY_LEN).ok_or(VerifyError::BadLength)?;
    let strtab_off = HDR_LEN.checked_add(entries_bytes).ok_or(VerifyError::BadLength)?;
    let trailer_off = strtab_off.checked_add(strtab_len).ok_or(VerifyError::BadLength)?;
    let total_len = trailer_off.checked_add(TRAILER_LEN).ok_or(VerifyError::BadLength)?;
    if bytes.len() != total_len {
        return Err(VerifyError::BadLength);
    }

    let mut key_id = [0u8; 8];
    key_id.copy_from_slice(&bytes[32..40]);
    let trailer = &bytes[trailer_off..trailer_off + TRAILER_LEN];
    let mut pubkey = [0u8; 32];
    pubkey.copy_from_slice(&trailer[0..32]);
    let mut sig = [0u8; 64];
    sig.copy_from_slice(&trailer[32..96]);

    let pk_hash = sha256(&pubkey);
    if pk_hash[..8] != key_id {
        return Err(VerifyError::BadKeyId);
    }
    let trusted = keys
        .iter()
        .find(|k| k.public == pubkey)
        .ok_or(VerifyError::UntrustedKey)?;

    let payload_hash = sha256(&bytes[..trailer_off]);
    let mut msg = [0u8; DOMAIN_SEP.len() + 32];
    msg[..DOMAIN_SEP.len()].copy_from_slice(DOMAIN_SEP);
    msg[DOMAIN_SEP.len()..].copy_from_slice(&payload_hash);
    if !ed_verify(&pubkey, &msg, &sig) {
        return Err(VerifyError::BadSignature);
    }

    // Verified by trusted signature from here on.
    if catalog_seq < CATALOG_MIN_SEQ {
        return Err(VerifyError::ZeroSeq);
    }
    if catalog_seq < seq_floor.max(CATALOG_MIN_SEQ) {
        return Err(VerifyError::Rollback);
    }

    let strtab = &bytes[strtab_off..trailer_off];
    let mut prev_key: Option<(u8, u32, u32, u16, u8)> = None;
    for i in 0..entry_count {
        let off = HDR_LEN + i * ENTRY_LEN;
        let ent = parse_entry(&bytes[off..off + ENTRY_LEN], strtab)?;
        let key = ent.sort_key();
        if let Some(pk) = prev_key {
            if key <= pk {
                return Err(VerifyError::UnsortedOrDuplicate);
            }
        }
        prev_key = Some(key);
    }

    Ok(CatalogView {
        bytes,
        catalog_seq,
        created_unix,
        entry_count,
        strtab_off,
        strtab_len,
        demo_key: trusted.demo,
        key_id,
    })
}

/// Slice 3 execution firewall: driver/firmware packages listed in `MANIFEST.idx` may never be loaded or executed.
pub fn can_execute_or_load(_pkg_kind: PkgKind) -> bool {
    false
}

/// Refuses all execution/loading requests in Slice 3 (`AFR-0002` v1 / `fwdb` gated separately).
pub fn load_package(_entry: &Entry) -> Result<(), VerifyError> {
    Err(VerifyError::ExecutionDisabled)
}

impl<'a> CatalogView<'a> {
    pub fn entry(&self, idx: usize) -> Option<Entry> {
        if idx >= self.entry_count {
            return None;
        }
        let off = HDR_LEN + idx * ENTRY_LEN;
        let strtab = self.bytes.get(self.strtab_off..self.strtab_off + self.strtab_len)?;
        parse_entry(self.bytes.get(off..off + ENTRY_LEN)?, strtab).ok()
    }

    pub fn entry_name(&self, e: &Entry) -> Option<&'a str> {
        let off = self.strtab_off.checked_add(e.pkg_name_off as usize)?;
        let end = off.checked_add(e.pkg_name_len as usize)?;
        if end > self.strtab_off + self.strtab_len {
            return None;
        }
        core::str::from_utf8(self.bytes.get(off..end)?).ok()
    }

    /// Lower bound index for the first entry with `bus_kind >= target`.
    fn bus_start(&self, target: BusKind) -> usize {
        let t = target as u8;
        let (mut lo, mut hi) = (0usize, self.entry_count);
        while lo < hi {
            let mid = lo + (hi - lo) / 2;
            let k = self.bytes[HDR_LEN + mid * ENTRY_LEN];
            if k < t {
                lo = mid + 1;
            } else {
                hi = mid;
            }
        }
        lo
    }

    /// Match a PCI device against the catalog; returns `(entry, pkg_name, is_exact_id)`.
    /// Exact `PciId` match beats `PciClass` match (`AFR-0002` Section 5.1).
    pub fn match_pci(&self, vendor: u16, device: u16, class24: u32, rev: u8) -> Option<(Entry, &'a str, bool)> {
        let mut i = self.bus_start(BusKind::PciId);
        let mut best_id: Option<(Entry, &'a str)> = None;
        while i < self.entry_count {
            let Some(e) = self.entry(i) else { break };
            if e.bus_kind != BusKind::PciId {
                break;
            }
            if e.id_a == vendor as u32
                && (device & e.id_mask) == ((e.id_b as u16) & e.id_mask)
                && rev >= e.min_rev_or_mask
            {
                if let Some(nm) = self.entry_name(&e) {
                    if e.id_mask == 0xFFFF {
                        return Some((e, nm, true));
                    }
                    if best_id.is_none() {
                        best_id = Some((e, nm));
                    }
                }
            }
            i += 1;
        }
        if let Some((e, nm)) = best_id {
            return Some((e, nm, true));
        }

        let mut j = self.bus_start(BusKind::PciClass);
        while j < self.entry_count {
            let Some(e) = self.entry(j) else { break };
            if e.bus_kind != BusKind::PciClass {
                break;
            }
            if (class24 & e.id_b) == (e.id_a & e.id_b) {
                if let Some(nm) = self.entry_name(&e) {
                    return Some((e, nm, false));
                }
            }
            j += 1;
        }
        None
    }

    /// Match a USB device against the catalog; returns `(entry, pkg_name, is_exact_id)`.
    /// Exact `UsbId` match beats `UsbClass` match (`AFR-0002` Section 5.1).
    pub fn match_usb(&self, vendor: u16, product: u16, cls: u8, sub: u8, proto: u8) -> Option<(Entry, &'a str, bool)> {
        let mut i = self.bus_start(BusKind::UsbId);
        let mut wild_id: Option<(Entry, &'a str)> = None;
        while i < self.entry_count {
            let Some(e) = self.entry(i) else { break };
            if e.bus_kind != BusKind::UsbId {
                break;
            }
            if e.id_a == vendor as u32 {
                if e.id_b == product as u32 {
                    if let Some(nm) = self.entry_name(&e) {
                        return Some((e, nm, true));
                    }
                } else if e.id_b == 0xFFFF && wild_id.is_none() {
                    if let Some(nm) = self.entry_name(&e) {
                        wild_id = Some((e, nm));
                    }
                }
            }
            i += 1;
        }
        if let Some((e, nm)) = wild_id {
            return Some((e, nm, true));
        }

        let mut j = self.bus_start(BusKind::UsbClass);
        while j < self.entry_count {
            let Some(e) = self.entry(j) else { break };
            if e.bus_kind != BusKind::UsbClass {
                break;
            }
            let m = e.min_rev_or_mask;
            let esub = ((e.id_b >> 8) & 0xFF) as u8;
            let eproto = (e.id_b & 0xFF) as u8;
            if (m & 1 == 0 || cls == e.id_a as u8)
                && (m & 2 == 0 || sub == esub)
                && (m & 4 == 0 || proto == eproto)
            {
                if let Some(nm) = self.entry_name(&e) {
                    return Some((e, nm, false));
                }
            }
            j += 1;
        }
        None
    }

    /// Match an ACPI `_HID` against the catalog (`BusKind::AcpiHid`).
    pub fn match_acpi(&self, hid: &[u8]) -> Option<(Entry, &'a str, bool)> {
        let (want_a, want_b) = encode_acpi_hid(hid)?;
        let mut lo = self.bus_start(BusKind::AcpiHid);
        let mut hi = self.entry_count;
        while lo < hi {
            let mid = lo + (hi - lo) / 2;
            let e = self.entry(mid)?;
            if e.bus_kind != BusKind::AcpiHid {
                hi = mid;
                continue;
            }
            match (e.id_a, e.id_b).cmp(&(want_a, want_b)) {
                core::cmp::Ordering::Less => lo = mid + 1,
                core::cmp::Ordering::Greater => hi = mid,
                core::cmp::Ordering::Equal => {
                    let nm = self.entry_name(&e)?;
                    return Some((e, nm, true));
                }
            }
        }
        None
    }
}

// ------------------------------------------------------------------------------------------------
// Anonymous `missing-drivers.req` schema allowlist formatter and validator

pub const MISSING_REQ_HDR: &[u8] = b"AFRISOVERA MISSING DRIVERS REQUEST 1\n";

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct MissingPci {
    pub vendor: u16,
    pub device: u16,
    pub class24: u32,
    pub rev: u8,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct MissingUsb {
    pub vendor: u16,
    pub product: u16,
    pub class: u8,
    pub sub: u8,
    pub proto: u8,
    pub rev: u8,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct MissingAcpi {
    pub hid: [u8; 9],
    pub len: u8,
}

struct BufWriter<'a> {
    buf: &'a mut [u8],
    pos: usize,
}

impl<'a> BufWriter<'a> {
    fn new(buf: &'a mut [u8]) -> Self {
        Self { buf, pos: 0 }
    }

    fn push_bytes(&mut self, s: &[u8]) -> bool {
        let Some(end) = self.pos.checked_add(s.len()) else {
            return false;
        };
        if end > self.buf.len() {
            return false;
        }
        self.buf[self.pos..end].copy_from_slice(s);
        self.pos = end;
        true
    }

    fn push_hex_u8(&mut self, v: u8) -> bool {
        const HEX: &[u8; 16] = b"0123456789abcdef";
        self.push_bytes(&[HEX[(v >> 4) as usize], HEX[(v & 0xF) as usize]])
    }

    fn push_hex_u16(&mut self, v: u16) -> bool {
        self.push_hex_u8((v >> 8) as u8) && self.push_hex_u8(v as u8)
    }

    fn push_hex_u24(&mut self, v: u32) -> bool {
        self.push_hex_u8(((v >> 16) & 0xFF) as u8)
            && self.push_hex_u8(((v >> 8) & 0xFF) as u8)
            && self.push_hex_u8((v & 0xFF) as u8)
    }
}

/// Format an anonymous `missing-drivers.req` strictly using the `arch`, `pci_ids`, `usb_ids`, `acpi_ids` allowlist.
/// Returns the byte count written into `out`, or `None` if `out` is too small or an input fails allowlist validation.
pub fn format_missing_req(
    arch: &str,
    pcis: &[MissingPci],
    usbs: &[MissingUsb],
    acpis: &[MissingAcpi],
    out: &mut [u8],
) -> Option<usize> {
    if arch != "x86_64" && arch != "aarch64" {
        return None;
    }
    let mut w = BufWriter::new(out);
    if !w.push_bytes(MISSING_REQ_HDR)
        || !w.push_bytes(b"arch: ")
        || !w.push_bytes(arch.as_bytes())
        || !w.push_bytes(b"\npci_ids:\n")
    {
        return None;
    }
    for p in pcis {
        if !w.push_bytes(b"  pci ")
            || !w.push_hex_u16(p.vendor)
            || !w.push_bytes(b":")
            || !w.push_hex_u16(p.device)
            || !w.push_bytes(b" class=")
            || !w.push_hex_u24(p.class24 & 0x00FF_FFFF)
            || !w.push_bytes(b" rev=")
            || !w.push_hex_u8(p.rev)
            || !w.push_bytes(b"\n")
        {
            return None;
        }
    }
    if !w.push_bytes(b"usb_ids:\n") {
        return None;
    }
    for u in usbs {
        let cls24 = ((u.class as u32) << 16) | ((u.sub as u32) << 8) | (u.proto as u32);
        if !w.push_bytes(b"  usb ")
            || !w.push_hex_u16(u.vendor)
            || !w.push_bytes(b":")
            || !w.push_hex_u16(u.product)
            || !w.push_bytes(b" class=")
            || !w.push_hex_u24(cls24)
            || !w.push_bytes(b" rev=")
            || !w.push_hex_u8(u.rev)
            || !w.push_bytes(b"\n")
        {
            return None;
        }
    }
    if !w.push_bytes(b"acpi_ids:\n") {
        return None;
    }
    for a in acpis {
        let len = a.len as usize;
        if !(4..=9).contains(&len) {
            return None;
        }
        let hid = &a.hid[..len];
        if !hid
            .iter()
            .all(|&c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == b'_')
        {
            return None;
        }
        if !w.push_bytes(b"  acpi ") || !w.push_bytes(hid) || !w.push_bytes(b"\n") {
            return None;
        }
    }
    Some(w.pos)
}

fn is_lower_hex(b: &[u8]) -> bool {
    b.iter().all(|&c| matches!(c, b'0'..=b'9' | b'a'..=b'f'))
}

/// Strict parser/allowlist validator for `missing-drivers.req`: accepts ONLY `arch`, `pci_ids`, `usb_ids`, `acpi_ids`.
pub fn validate_missing_req(data: &[u8]) -> bool {
    if !data.ends_with(b"\n") {
        return false;
    }
    let mut lines = data.split(|&b| b == b'\n');
    if lines.next() != Some(b"AFRISOVERA MISSING DRIVERS REQUEST 1") {
        return false;
    }
    let Some(arch) = lines.next() else {
        return false;
    };
    if arch != b"arch: x86_64" && arch != b"arch: aarch64" {
        return false;
    }
    if lines.next() != Some(b"pci_ids:") {
        return false;
    }
    let mut stage = 0u8; // 0 = pci_ids, 1 = usb_ids, 2 = acpi_ids
    let mut saw_trailing_empty = false;
    for ln in lines {
        if saw_trailing_empty {
            return false;
        }
        if ln.is_empty() {
            saw_trailing_empty = true;
            continue;
        }
        match stage {
            0 => {
                if ln == b"usb_ids:" {
                    stage = 1;
                } else if !valid_bus_tuple_line_no_nl(ln, b"  pci ") {
                    return false;
                }
            }
            1 => {
                if ln == b"acpi_ids:" {
                    stage = 2;
                } else if !valid_bus_tuple_line_no_nl(ln, b"  usb ") {
                    return false;
                }
            }
            2 => {
                let Some(hid) = ln.strip_prefix(b"  acpi ") else {
                    return false;
                };
                if !(4..=9).contains(&hid.len())
                    || !hid
                        .iter()
                        .all(|&c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == b'_')
                {
                    return false;
                }
            }
            _ => return false,
        }
    }
    stage == 2 && saw_trailing_empty
}

fn valid_bus_tuple_line_no_nl(line: &[u8], prefix: &[u8]) -> bool {
    let Some(rest) = line.strip_prefix(prefix) else {
        return false;
    };
    rest.len() == 29
        && is_lower_hex(&rest[0..4])
        && rest[4] == b':'
        && is_lower_hex(&rest[5..9])
        && &rest[9..16] == b" class="
        && is_lower_hex(&rest[16..22])
        && &rest[22..27] == b" rev="
        && is_lower_hex(&rest[27..29])
}
