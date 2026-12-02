//! Pure `#![no_std]`, `#![forbid(unsafe_code)]` AFR-0014 AfriSync protocol codec,
//! path confinement validator, 64 KiB chunk manifest & delta diff helper,
//! `AFRI_SYNC_CHUNK_V1` framing, and `peers.db` / `epochs.db` parsers (`0` external crates).

#![no_std]
#![forbid(unsafe_code)]

pub const PROTO_VER: u8 = 1;
pub const FLAG_SEAL_AT_REST: u8 = 1 << 0;

pub const CHUNK_SIZE: usize = 65_536;
pub const MAX_FILES_PER_BATCH: usize = 256;
pub const MAX_CHUNKS_PER_FILE: usize = 256;
pub const MAX_FILE_BYTES: u64 = 16 * 1024 * 1024;
pub const MAX_BUCKET_LEN: usize = 32;
pub const MAX_REL_PATH_LEN: usize = 128;
pub const MAX_NOISE_PT: usize = 16_384;
pub const MAX_CHUNK_SLICE: usize = 16_000;
pub const MAX_PEERS: usize = 16;

pub const CTX_SYNC_LINK: &[u8; 24] = b"AFRISOVERA-SYNC-LINK-V1\0";
pub const CTX_SYNC_CHUNK: &[u8; 25] = b"AFRISOVERA-SYNC-CHUNK-V1\0";
pub const ROLE_SYNC_LINK: u8 = 0x01;
pub const SYNC_PROLOGUE_LEN: usize = 33;

pub const AFSC_MAGIC: &[u8; 4] = b"AFSC";
pub const AFSC_VERSION: u8 = 1;
pub const AFSC_HEADER_LEN: usize = 21;
pub const AFSC_TAG_LEN: usize = 16;
pub const AFSC_OVERHEAD: usize = AFSC_HEADER_LEN + AFSC_TAG_LEN;
pub const AFSC_MAX_RECORD: usize = AFSC_OVERHEAD + CHUNK_SIZE;

pub const REC_SYNC_CLOSE: u8 = 0x06;
pub const REC_SYNC_HELLO: u8 = 0x20;
pub const REC_MANIFEST_ENTRY: u8 = 0x21;
pub const REC_CHUNK_WANT: u8 = 0x22;
pub const REC_CHUNK_DATA: u8 = 0x23;
pub const REC_COMMIT_ACK: u8 = 0x24;
pub const REC_SYNC_DONE: u8 = 0x25;

pub const CLOSE_NORMAL: u8 = 0x00;
pub const CLOSE_NOISE_FAILURE: u8 = 0x01;
pub const CLOSE_MALFORMED: u8 = 0x02;
pub const CLOSE_UNAUTHORIZED: u8 = 0x07;
pub const CLOSE_STALE_EPOCH: u8 = 0x08;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum CommitStatus {
    Ok = 0,
    NoSpace25Pct = 1,
    ReadOnly = 2,
    HashMismatch = 3,
    Inval = 4,
    StaleEpoch = 5,
}

impl CommitStatus {
    pub fn from_u8(v: u8) -> Option<Self> {
        match v {
            0 => Some(Self::Ok),
            1 => Some(Self::NoSpace25Pct),
            2 => Some(Self::ReadOnly),
            3 => Some(Self::HashMismatch),
            4 => Some(Self::Inval),
            5 => Some(Self::StaleEpoch),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SyncProtoErr {
    Invalid,
    Truncated,
    Overflow,
    BadPath,
    BadBucket,
    StaleEpoch,
}

pub fn validate_bucket_name(bucket: &[u8]) -> bool {
    !bucket.is_empty()
        && bucket.len() <= MAX_BUCKET_LEN
        && bucket
            .iter()
            .all(|&b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_' || b == b'-')
}

pub fn validate_manifest_rel_path(rel_path: &[u8]) -> bool {
    if rel_path.is_empty() || rel_path.len() > MAX_REL_PATH_LEN {
        return false;
    }
    if core::str::from_utf8(rel_path).is_err() {
        return false;
    }
    for &b in rel_path {
        if b <= 0x1F || b == 0x7F || b == b'\\' {
            return false;
        }
    }
    let mut seg_count = 0usize;
    for seg in rel_path.split(|&b| b == b'/') {
        if seg.is_empty()
            || seg == b"."
            || seg == b".."
            || seg == b".sync_tmp"
            || seg == b".tokens.db"
            || seg.starts_with(b".")
        {
            return false;
        }
        seg_count += 1;
        if seg_count > 5 {
            return false;
        }
    }
    seg_count >= 1
}

pub fn validate_scope_rel_pair(bucket: &[u8], rel_path: &[u8]) -> bool {
    if !validate_bucket_name(bucket) || !validate_manifest_rel_path(rel_path) {
        return false;
    }
    bucket.len() + 1 + rel_path.len() <= MAX_REL_PATH_LEN
}

pub fn validate_temp_hex_id(id: &[u8]) -> bool {
    (16..=64).contains(&id.len())
        && id.iter().all(|&b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

pub fn build_sync_prologue(sync_epoch: u64, out: &mut [u8; SYNC_PROLOGUE_LEN]) {
    out[..24].copy_from_slice(CTX_SYNC_LINK);
    out[24] = ROLE_SYNC_LINK;
    out[25..33].copy_from_slice(&sync_epoch.to_le_bytes());
}

pub fn expected_chunk_count(total_size: u64) -> Option<u16> {
    if total_size > MAX_FILE_BYTES {
        return None;
    }
    if total_size == 0 {
        return Some(0);
    }
    Some(((total_size - 1) / (CHUNK_SIZE as u64) + 1) as u16)
}

pub fn has_25pct_headroom(area_blocks: u64, free_blocks: u64, need_bytes: u64) -> bool {
    let need_blocks = need_bytes.div_ceil(4096).saturating_add(16);
    area_blocks > 0
        && free_blocks > need_blocks
        && (free_blocks - need_blocks).saturating_mul(4) > area_blocks
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SyncHello<'a> {
    pub proto_ver: u8,
    pub flags: u8,
    pub sync_epoch: u64,
    pub free_blocks: u64,
    pub area_blocks: u64,
    pub bucket: &'a [u8],
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ManifestEntry<'a> {
    pub file_idx: u16,
    pub rel_path: &'a [u8],
    pub total_size: u64,
    pub file_sha256: [u8; 32],
    pub n_chunks: u16,
    pub chunk_hashes_raw: &'a [u8],
}

impl<'a> ManifestEntry<'a> {
    pub fn chunk_hash(&self, idx: u16) -> Option<[u8; 32]> {
        if idx >= self.n_chunks {
            return None;
        }
        let off = (idx as usize) * 32;
        let end = off + 32;
        if end > self.chunk_hashes_raw.len() {
            return None;
        }
        let mut h = [0u8; 32];
        h.copy_from_slice(&self.chunk_hashes_raw[off..end]);
        Some(h)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ChunkWant {
    pub file_idx: u16,
    pub chunk_idx: u16,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ChunkData<'a> {
    pub file_idx: u16,
    pub chunk_idx: u16,
    pub slice_off: u16,
    pub slice_len: u16,
    pub total_chunk_len: u32,
    pub bytes: &'a [u8],
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CommitAck {
    pub file_idx: u16,
    pub status: CommitStatus,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SyncClose {
    pub reason: u8,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SyncFrame<'a> {
    Hello(SyncHello<'a>),
    Manifest(ManifestEntry<'a>),
    ChunkWant(ChunkWant),
    ChunkData(ChunkData<'a>),
    CommitAck(CommitAck),
    SyncDone,
    Close(SyncClose),
}

pub fn encode_sync_hello(
    flags: u8,
    sync_epoch: u64,
    free_blocks: u64,
    area_blocks: u64,
    bucket: &[u8],
    out: &mut [u8],
) -> Result<usize, SyncProtoErr> {
    if sync_epoch == 0 {
        return Err(SyncProtoErr::StaleEpoch);
    }
    if !validate_bucket_name(bucket) {
        return Err(SyncProtoErr::BadBucket);
    }
    let need = 28 + bucket.len();
    if need > MAX_NOISE_PT || need > out.len() {
        return Err(SyncProtoErr::Overflow);
    }
    out[0] = REC_SYNC_HELLO;
    out[1] = PROTO_VER;
    out[2] = flags;
    out[3..11].copy_from_slice(&sync_epoch.to_le_bytes());
    out[11..19].copy_from_slice(&free_blocks.to_le_bytes());
    out[19..27].copy_from_slice(&area_blocks.to_le_bytes());
    out[27] = bucket.len() as u8;
    out[28..need].copy_from_slice(bucket);
    Ok(need)
}

pub fn encode_manifest_entry(
    file_idx: u16,
    rel_path: &[u8],
    total_size: u64,
    file_sha256: &[u8; 32],
    chunk_hashes: &[[u8; 32]],
    out: &mut [u8],
) -> Result<usize, SyncProtoErr> {
    if (file_idx as usize) >= MAX_FILES_PER_BATCH {
        return Err(SyncProtoErr::Invalid);
    }
    if !validate_manifest_rel_path(rel_path) {
        return Err(SyncProtoErr::BadPath);
    }
    let Some(exp_chunks) = expected_chunk_count(total_size) else {
        return Err(SyncProtoErr::Invalid);
    };
    if chunk_hashes.len() != exp_chunks as usize || chunk_hashes.len() > MAX_CHUNKS_PER_FILE {
        return Err(SyncProtoErr::Invalid);
    }
    let hdr_len = 4 + rel_path.len() + 8 + 32 + 2;
    let need = hdr_len + chunk_hashes.len() * 32;
    if need > MAX_NOISE_PT || need > out.len() {
        return Err(SyncProtoErr::Overflow);
    }
    let mut pos = 0usize;
    out[pos] = REC_MANIFEST_ENTRY;
    pos += 1;
    out[pos..pos + 2].copy_from_slice(&file_idx.to_le_bytes());
    pos += 2;
    out[pos] = rel_path.len() as u8;
    pos += 1;
    out[pos..pos + rel_path.len()].copy_from_slice(rel_path);
    pos += rel_path.len();
    out[pos..pos + 8].copy_from_slice(&total_size.to_le_bytes());
    pos += 8;
    out[pos..pos + 32].copy_from_slice(file_sha256);
    pos += 32;
    out[pos..pos + 2].copy_from_slice(&(chunk_hashes.len() as u16).to_le_bytes());
    pos += 2;
    for ch in chunk_hashes {
        out[pos..pos + 32].copy_from_slice(ch);
        pos += 32;
    }
    Ok(pos)
}

pub fn encode_chunk_want(file_idx: u16, chunk_idx: u16, out: &mut [u8]) -> Result<usize, SyncProtoErr> {
    if (file_idx as usize) >= MAX_FILES_PER_BATCH || (chunk_idx as usize) >= MAX_CHUNKS_PER_FILE {
        return Err(SyncProtoErr::Invalid);
    }
    if out.len() < 5 {
        return Err(SyncProtoErr::Overflow);
    }
    out[0] = REC_CHUNK_WANT;
    out[1..3].copy_from_slice(&file_idx.to_le_bytes());
    out[3..5].copy_from_slice(&chunk_idx.to_le_bytes());
    Ok(5)
}

pub fn encode_chunk_data(
    file_idx: u16,
    chunk_idx: u16,
    slice_off: u16,
    total_chunk_len: u32,
    bytes: &[u8],
    out: &mut [u8],
) -> Result<usize, SyncProtoErr> {
    if (file_idx as usize) >= MAX_FILES_PER_BATCH
        || (chunk_idx as usize) >= MAX_CHUNKS_PER_FILE
        || total_chunk_len == 0
        || total_chunk_len > CHUNK_SIZE as u32
        || bytes.is_empty()
        || bytes.len() > MAX_CHUNK_SLICE
        || (slice_off as u32).checked_add(bytes.len() as u32).is_none_or(|e| e > total_chunk_len)
    {
        return Err(SyncProtoErr::Invalid);
    }
    let need = 13 + bytes.len();
    if need > MAX_NOISE_PT || need > out.len() {
        return Err(SyncProtoErr::Overflow);
    }
    out[0] = REC_CHUNK_DATA;
    out[1..3].copy_from_slice(&file_idx.to_le_bytes());
    out[3..5].copy_from_slice(&chunk_idx.to_le_bytes());
    out[5..7].copy_from_slice(&slice_off.to_le_bytes());
    out[7..9].copy_from_slice(&(bytes.len() as u16).to_le_bytes());
    out[9..13].copy_from_slice(&total_chunk_len.to_le_bytes());
    out[13..need].copy_from_slice(bytes);
    Ok(need)
}

pub fn encode_commit_ack(file_idx: u16, status: CommitStatus, out: &mut [u8]) -> Result<usize, SyncProtoErr> {
    if (file_idx as usize) >= MAX_FILES_PER_BATCH {
        return Err(SyncProtoErr::Invalid);
    }
    if out.len() < 4 {
        return Err(SyncProtoErr::Overflow);
    }
    out[0] = REC_COMMIT_ACK;
    out[1..3].copy_from_slice(&file_idx.to_le_bytes());
    out[3] = status as u8;
    Ok(4)
}

pub fn encode_sync_done(out: &mut [u8]) -> Result<usize, SyncProtoErr> {
    if out.is_empty() {
        return Err(SyncProtoErr::Overflow);
    }
    out[0] = REC_SYNC_DONE;
    Ok(1)
}

pub fn encode_sync_close(reason: u8, out: &mut [u8]) -> Result<usize, SyncProtoErr> {
    if out.len() < 2 {
        return Err(SyncProtoErr::Overflow);
    }
    out[0] = REC_SYNC_CLOSE;
    out[1] = reason;
    Ok(2)
}

pub fn decode_sync_frame(frame: &[u8]) -> Result<SyncFrame<'_>, SyncProtoErr> {
    if frame.is_empty() || frame.len() > MAX_NOISE_PT {
        return Err(SyncProtoErr::Invalid);
    }
    match frame[0] {
        REC_SYNC_HELLO => {
            if frame.len() < 28 {
                return Err(SyncProtoErr::Truncated);
            }
            let proto_ver = frame[1];
            if proto_ver != PROTO_VER {
                return Err(SyncProtoErr::Invalid);
            }
            let flags = frame[2];
            if (flags & !FLAG_SEAL_AT_REST) != 0 {
                return Err(SyncProtoErr::Invalid);
            }
            let sync_epoch = u64::from_le_bytes([
                frame[3], frame[4], frame[5], frame[6], frame[7], frame[8], frame[9], frame[10],
            ]);
            if sync_epoch == 0 {
                return Err(SyncProtoErr::StaleEpoch);
            }
            let free_blocks = u64::from_le_bytes([
                frame[11], frame[12], frame[13], frame[14], frame[15], frame[16], frame[17], frame[18],
            ]);
            let area_blocks = u64::from_le_bytes([
                frame[19], frame[20], frame[21], frame[22], frame[23], frame[24], frame[25], frame[26],
            ]);
            let blen = frame[27] as usize;
            if blen == 0 || blen > MAX_BUCKET_LEN || frame.len() != 28 + blen {
                return Err(SyncProtoErr::BadBucket);
            }
            let bucket = &frame[28..28 + blen];
            if !validate_bucket_name(bucket) {
                return Err(SyncProtoErr::BadBucket);
            }
            Ok(SyncFrame::Hello(SyncHello {
                proto_ver,
                flags,
                sync_epoch,
                free_blocks,
                area_blocks,
                bucket,
            }))
        }
        REC_MANIFEST_ENTRY => {
            if frame.len() < 4 {
                return Err(SyncProtoErr::Truncated);
            }
            let file_idx = u16::from_le_bytes([frame[1], frame[2]]);
            if (file_idx as usize) >= MAX_FILES_PER_BATCH {
                return Err(SyncProtoErr::Invalid);
            }
            let rlen = frame[3] as usize;
            if rlen == 0 || rlen > MAX_REL_PATH_LEN {
                return Err(SyncProtoErr::BadPath);
            }
            let meta_end = 4 + rlen + 8 + 32 + 2;
            if frame.len() < meta_end {
                return Err(SyncProtoErr::Truncated);
            }
            let rel_path = &frame[4..4 + rlen];
            if !validate_manifest_rel_path(rel_path) {
                return Err(SyncProtoErr::BadPath);
            }
            let mut p = 4 + rlen;
            let total_size = u64::from_le_bytes([
                frame[p], frame[p + 1], frame[p + 2], frame[p + 3],
                frame[p + 4], frame[p + 5], frame[p + 6], frame[p + 7],
            ]);
            p += 8;
            let mut file_sha256 = [0u8; 32];
            file_sha256.copy_from_slice(&frame[p..p + 32]);
            p += 32;
            let n_chunks = u16::from_le_bytes([frame[p], frame[p + 1]]);
            p += 2;
            let Some(exp_chunks) = expected_chunk_count(total_size) else {
                return Err(SyncProtoErr::Invalid);
            };
            if n_chunks != exp_chunks || (n_chunks as usize) > MAX_CHUNKS_PER_FILE {
                return Err(SyncProtoErr::Invalid);
            }
            let hash_bytes = (n_chunks as usize) * 32;
            if frame.len() != p + hash_bytes {
                return Err(SyncProtoErr::Invalid);
            }
            Ok(SyncFrame::Manifest(ManifestEntry {
                file_idx,
                rel_path,
                total_size,
                file_sha256,
                n_chunks,
                chunk_hashes_raw: &frame[p..],
            }))
        }
        REC_CHUNK_WANT => {
            if frame.len() != 5 {
                return Err(SyncProtoErr::Invalid);
            }
            let file_idx = u16::from_le_bytes([frame[1], frame[2]]);
            let chunk_idx = u16::from_le_bytes([frame[3], frame[4]]);
            if (file_idx as usize) >= MAX_FILES_PER_BATCH || (chunk_idx as usize) >= MAX_CHUNKS_PER_FILE {
                return Err(SyncProtoErr::Invalid);
            }
            Ok(SyncFrame::ChunkWant(ChunkWant { file_idx, chunk_idx }))
        }
        REC_CHUNK_DATA => {
            if frame.len() < 13 {
                return Err(SyncProtoErr::Truncated);
            }
            let file_idx = u16::from_le_bytes([frame[1], frame[2]]);
            let chunk_idx = u16::from_le_bytes([frame[3], frame[4]]);
            let slice_off = u16::from_le_bytes([frame[5], frame[6]]);
            let slice_len = u16::from_le_bytes([frame[7], frame[8]]);
            let total_chunk_len = u32::from_le_bytes([frame[9], frame[10], frame[11], frame[12]]);
            if (file_idx as usize) >= MAX_FILES_PER_BATCH
                || (chunk_idx as usize) >= MAX_CHUNKS_PER_FILE
                || total_chunk_len == 0
                || total_chunk_len > CHUNK_SIZE as u32
                || slice_len == 0
                || (slice_len as usize) > MAX_CHUNK_SLICE
                || (slice_off as u32)
                    .checked_add(slice_len as u32)
                    .is_none_or(|e| e > total_chunk_len)
                || frame.len() != 13 + (slice_len as usize)
            {
                return Err(SyncProtoErr::Invalid);
            }
            Ok(SyncFrame::ChunkData(ChunkData {
                file_idx,
                chunk_idx,
                slice_off,
                slice_len,
                total_chunk_len,
                bytes: &frame[13..],
            }))
        }
        REC_COMMIT_ACK => {
            if frame.len() != 4 {
                return Err(SyncProtoErr::Invalid);
            }
            let file_idx = u16::from_le_bytes([frame[1], frame[2]]);
            if (file_idx as usize) >= MAX_FILES_PER_BATCH {
                return Err(SyncProtoErr::Invalid);
            }
            let Some(status) = CommitStatus::from_u8(frame[3]) else {
                return Err(SyncProtoErr::Invalid);
            };
            Ok(SyncFrame::CommitAck(CommitAck { file_idx, status }))
        }
        REC_SYNC_DONE => {
            if frame.len() != 1 {
                return Err(SyncProtoErr::Invalid);
            }
            Ok(SyncFrame::SyncDone)
        }
        REC_SYNC_CLOSE => {
            if frame.len() != 2 {
                return Err(SyncProtoErr::Invalid);
            }
            Ok(SyncFrame::Close(SyncClose { reason: frame[1] }))
        }
        _ => Err(SyncProtoErr::Invalid),
    }
}

// ---------------------------------------------------------------------------
// AFRI_SYNC_CHUNK_V1 (at-rest chunk sealing header & AAD)
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AfscRecord<'a> {
    pub chunk_idx: u32,
    pub nonce12: [u8; 12],
    pub ct_and_tag: &'a [u8],
}

pub fn encode_afsc_header(chunk_idx: u32, nonce12: &[u8; 12], out: &mut [u8; AFSC_HEADER_LEN]) {
    out[0..4].copy_from_slice(AFSC_MAGIC);
    out[4] = AFSC_VERSION;
    out[5..9].copy_from_slice(&chunk_idx.to_le_bytes());
    out[9..21].copy_from_slice(nonce12);
}

pub fn parse_afsc_record(buf: &[u8]) -> Result<AfscRecord<'_>, SyncProtoErr> {
    if buf.len() < AFSC_OVERHEAD || buf.len() > AFSC_MAX_RECORD {
        return Err(SyncProtoErr::Invalid);
    }
    if &buf[0..4] != AFSC_MAGIC || buf[4] != AFSC_VERSION {
        return Err(SyncProtoErr::Invalid);
    }
    let chunk_idx = u32::from_le_bytes([buf[5], buf[6], buf[7], buf[8]]);
    if chunk_idx as usize >= MAX_CHUNKS_PER_FILE {
        return Err(SyncProtoErr::Invalid);
    }
    let mut nonce12 = [0u8; 12];
    nonce12.copy_from_slice(&buf[9..21]);
    Ok(AfscRecord {
        chunk_idx,
        nonce12,
        ct_and_tag: &buf[21..],
    })
}

pub fn build_afsc_aad(
    bucket: &[u8],
    rel_path: &[u8],
    chunk_idx: u32,
    plain_sha256: &[u8; 32],
    out: &mut [u8],
) -> Result<usize, SyncProtoErr> {
    if !validate_bucket_name(bucket) || !validate_manifest_rel_path(rel_path) {
        return Err(SyncProtoErr::BadPath);
    }
    let need = CTX_SYNC_CHUNK.len() + bucket.len() + 1 + rel_path.len() + 4 + 32;
    if out.len() < need {
        return Err(SyncProtoErr::Overflow);
    }
    let mut p = 0usize;
    out[p..p + CTX_SYNC_CHUNK.len()].copy_from_slice(CTX_SYNC_CHUNK);
    p += CTX_SYNC_CHUNK.len();
    out[p..p + bucket.len()].copy_from_slice(bucket);
    p += bucket.len();
    out[p] = 0;
    p += 1;
    out[p..p + rel_path.len()].copy_from_slice(rel_path);
    p += rel_path.len();
    out[p..p + 4].copy_from_slice(&chunk_idx.to_le_bytes());
    p += 4;
    out[p..p + 32].copy_from_slice(plain_sha256);
    p += 32;
    Ok(p)
}

// ---------------------------------------------------------------------------
// peers.db & epochs.db parsers / formatters
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PeerEntry {
    pub pk: [u8; 32],
    pub ip: [u8; 4],
    pub port: u16,
}

impl PeerEntry {
    pub const fn empty() -> Self {
        Self { pk: [0u8; 32], ip: [0u8; 4], port: 51822 }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct EpochEntry {
    pub pk: [u8; 32],
    pub last_epoch: u64,
}

impl EpochEntry {
    pub const fn empty() -> Self {
        Self { pk: [0u8; 32], last_epoch: 0 }
    }
}

fn trim_ascii(mut s: &[u8]) -> &[u8] {
    while let Some(&b) = s.first() {
        if b == b' ' || b == b'\t' || b == b'\r' {
            s = &s[1..];
        } else {
            break;
        }
    }
    while let Some(&b) = s.last() {
        if b == b' ' || b == b'\t' || b == b'\r' {
            s = &s[..s.len() - 1];
        } else {
            break;
        }
    }
    s
}

fn hex_nibble(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

pub fn parse_hex32(s: &[u8], out: &mut [u8; 32]) -> bool {
    let t = trim_ascii(s);
    if t.len() != 64 {
        return false;
    }
    for i in 0..32 {
        let Some(hi) = hex_nibble(t[i * 2]) else { return false };
        let Some(lo) = hex_nibble(t[i * 2 + 1]) else { return false };
        out[i] = (hi << 4) | lo;
    }
    true
}

pub fn parse_ipv4(s: &[u8]) -> Option<[u8; 4]> {
    let t = trim_ascii(s);
    let mut octs = [0u8; 4];
    let mut idx = 0usize;
    for part in t.split(|&b| b == b'.') {
        if idx >= 4 || part.is_empty() || part.len() > 3 {
            return None;
        }
        let mut v = 0u16;
        for &b in part {
            if !b.is_ascii_digit() {
                return None;
            }
            v = v * 10 + (b - b'0') as u16;
            if v > 255 {
                return None;
            }
        }
        octs[idx] = v as u8;
        idx += 1;
    }
    if idx == 4 { Some(octs) } else { None }
}

pub fn parse_u64_decimal(s: &[u8]) -> Option<u64> {
    let t = trim_ascii(s);
    if t.is_empty() || t.len() > 20 {
        return None;
    }
    let mut v = 0u64;
    for &b in t {
        if !b.is_ascii_digit() {
            return None;
        }
        v = v.checked_mul(10)?.checked_add((b - b'0') as u64)?;
    }
    Some(v)
}

pub fn parse_u16_decimal(s: &[u8]) -> Option<u16> {
    let v = parse_u64_decimal(s)?;
    u16::try_from(v).ok()
}

/// Parse `peers.db` lines: `<64_hex_x25519_pk> <ipv4>[:<port>]` (default port 51822).
pub fn parse_peers_db(data: &[u8], out: &mut [PeerEntry; MAX_PEERS]) -> usize {
    let mut count = 0usize;
    for raw_line in data.split(|&b| b == b'\n') {
        let line = trim_ascii(raw_line);
        if line.is_empty() || line.starts_with(b"#") {
            continue;
        }
        let Some(sp) = line.iter().position(|&b| b == b' ' || b == b'\t') else {
            continue;
        };
        let mut pk = [0u8; 32];
        if !parse_hex32(&line[..sp], &mut pk) {
            continue;
        }
        let rest = trim_ascii(&line[sp + 1..]);
        let (ip_s, port) = if let Some(col) = rest.iter().position(|&b| b == b':') {
            let Some(p) = parse_u16_decimal(&rest[col + 1..]).filter(|&p| p != 0) else {
                continue;
            };
            (&rest[..col], p)
        } else {
            (rest, 51822)
        };
        let Some(ip) = parse_ipv4(ip_s) else {
            continue;
        };
        if let Some(existing) = out[..count].iter_mut().find(|e| e.pk == pk) {
            existing.ip = ip;
            existing.port = port;
        } else if count < MAX_PEERS {
            out[count] = PeerEntry { pk, ip, port };
            count += 1;
        }
    }
    count
}

/// Parse `epochs.db` lines: `<64_hex_x25519_pk> <decimal_epoch>`.
pub fn parse_epochs_db(data: &[u8], out: &mut [EpochEntry; MAX_PEERS]) -> usize {
    let mut count = 0usize;
    for raw_line in data.split(|&b| b == b'\n') {
        let line = trim_ascii(raw_line);
        if line.is_empty() || line.starts_with(b"#") {
            continue;
        }
        let Some(sp) = line.iter().position(|&b| b == b' ' || b == b'\t') else {
            continue;
        };
        let mut pk = [0u8; 32];
        if !parse_hex32(&line[..sp], &mut pk) {
            continue;
        }
        let Some(ep) = parse_u64_decimal(&line[sp + 1..]) else {
            continue;
        };
        if let Some(existing) = out[..count].iter_mut().find(|e| e.pk == pk) {
            if ep > existing.last_epoch {
                existing.last_epoch = ep;
            }
        } else if count < MAX_PEERS {
            out[count] = EpochEntry { pk, last_epoch: ep };
            count += 1;
        }
    }
    count
}

pub fn format_epochs_db(entries: &[EpochEntry], out: &mut [u8]) -> Option<usize> {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut pos = 0usize;
    for e in entries {
        if pos + 66 > out.len() {
            return None;
        }
        for &b in &e.pk {
            out[pos] = HEX[(b >> 4) as usize];
            out[pos + 1] = HEX[(b & 0x0f) as usize];
            pos += 2;
        }
        out[pos] = b' ';
        pos += 1;
        let mut tmp = [0u8; 20];
        let mut k = 0usize;
        let mut v = e.last_epoch;
        if v == 0 {
            tmp[0] = b'0';
            k = 1;
        } else {
            while v > 0 {
                tmp[k] = b'0' + (v % 10) as u8;
                v /= 10;
                k += 1;
            }
        }
        if pos + k + 1 > out.len() {
            return None;
        }
        while k > 0 {
            k -= 1;
            out[pos] = tmp[k];
            pos += 1;
        }
        out[pos] = b'\n';
        pos += 1;
    }
    Some(pos)
}

pub fn check_and_advance_epoch(
    entries: &mut [EpochEntry; MAX_PEERS],
    count: &mut usize,
    pk: &[u8; 32],
    sync_epoch: u64,
) -> bool {
    if sync_epoch == 0 {
        return false;
    }
    for e in &mut entries[..(*count).min(MAX_PEERS)] {
        if &e.pk == pk {
            if sync_epoch <= e.last_epoch {
                return false;
            }
            e.last_epoch = sync_epoch;
            return true;
        }
    }
    if *count >= MAX_PEERS {
        return false;
    }
    entries[*count] = EpochEntry { pk: *pk, last_epoch: sync_epoch };
    *count += 1;
    true
}

// ---------------------------------------------------------------------------
// Pure safe SHA-256 & 64 KiB delta diff helper
// ---------------------------------------------------------------------------

const H0: [u32; 8] = [
    0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab, 0x5be0cd19,
];

#[rustfmt::skip]
const K: [u32; 64] = [
    0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4, 0xab1c5ed5,
    0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe, 0x9bdc06a7, 0xc19bf174,
    0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f, 0x4a7484aa, 0x5cb0a9dc, 0x76f988da,
    0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7, 0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967,
    0x27b70a85, 0x2e1b2138, 0x4d2c6dfc, 0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85,
    0xa2bfe8a1, 0xa81a664b, 0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070,
    0x19a4c116, 0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
    0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7, 0xc67178f2,
];

fn sha256_compress(h: &mut [u32; 8], block: &[u8; 64]) {
    let mut w = [0u32; 64];
    for t in 0..16 {
        w[t] = u32::from_be_bytes([block[t * 4], block[t * 4 + 1], block[t * 4 + 2], block[t * 4 + 3]]);
    }
    for t in 16..64 {
        let s0 = w[t - 15].rotate_right(7) ^ w[t - 15].rotate_right(18) ^ (w[t - 15] >> 3);
        let s1 = w[t - 2].rotate_right(17) ^ w[t - 2].rotate_right(19) ^ (w[t - 2] >> 10);
        w[t] = w[t - 16].wrapping_add(s0).wrapping_add(w[t - 7]).wrapping_add(s1);
    }
    let (mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut hh) =
        (h[0], h[1], h[2], h[3], h[4], h[5], h[6], h[7]);
    for t in 0..64 {
        let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
        let ch = (e & f) ^ ((!e) & g);
        let t1 = hh.wrapping_add(s1).wrapping_add(ch).wrapping_add(K[t]).wrapping_add(w[t]);
        let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
        let maj = (a & b) ^ (a & c) ^ (b & c);
        let t2 = s0.wrapping_add(maj);
        hh = g;
        g = f;
        f = e;
        e = d.wrapping_add(t1);
        d = c;
        c = b;
        b = a;
        a = t1.wrapping_add(t2);
    }
    h[0] = h[0].wrapping_add(a);
    h[1] = h[1].wrapping_add(b);
    h[2] = h[2].wrapping_add(c);
    h[3] = h[3].wrapping_add(d);
    h[4] = h[4].wrapping_add(e);
    h[5] = h[5].wrapping_add(f);
    h[6] = h[6].wrapping_add(g);
    h[7] = h[7].wrapping_add(hh);
}

pub struct Sha256State {
    h: [u32; 8],
    buf: [u8; 64],
    fill: usize,
    total: u64,
}

impl Sha256State {
    pub const fn new() -> Self {
        Self { h: H0, buf: [0u8; 64], fill: 0, total: 0 }
    }

    pub fn update(&mut self, mut data: &[u8]) {
        self.total = self.total.wrapping_add(data.len() as u64);
        if self.fill > 0 {
            let take = (64 - self.fill).min(data.len());
            self.buf[self.fill..self.fill + take].copy_from_slice(&data[..take]);
            self.fill += take;
            data = &data[take..];
            if self.fill < 64 {
                return;
            }
            let blk = self.buf;
            sha256_compress(&mut self.h, &blk);
            self.fill = 0;
        }
        while data.len() >= 64 {
            let mut blk = [0u8; 64];
            blk.copy_from_slice(&data[..64]);
            sha256_compress(&mut self.h, &blk);
            data = &data[64..];
        }
        self.buf[..data.len()].copy_from_slice(data);
        self.fill = data.len();
    }

    pub fn finish(mut self) -> [u8; 32] {
        let bitlen = self.total.wrapping_mul(8);
        let rem = self.fill;
        let mut block = [0u8; 64];
        block[..rem].copy_from_slice(&self.buf[..rem]);
        block[rem] = 0x80;
        if rem >= 56 {
            sha256_compress(&mut self.h, &block);
            block = [0u8; 64];
        }
        block[56..64].copy_from_slice(&bitlen.to_be_bytes());
        sha256_compress(&mut self.h, &block);
        let mut out = [0u8; 32];
        for (i, &w) in self.h.iter().enumerate() {
            out[i * 4..i * 4 + 4].copy_from_slice(&w.to_be_bytes());
        }
        self.h.fill(0);
        self.buf.fill(0);
        out
    }
}

pub fn sha256_digest(data: &[u8]) -> [u8; 32] {
    let mut s = Sha256State::new();
    s.update(data);
    s.finish()
}

/// Compute which chunk indices (`0..manifest.n_chunks`) differ from `local_hashes`.
pub fn delta_diff(manifest: &ManifestEntry<'_>, local_hashes: &[[u8; 32]], out_want: &mut [u16]) -> usize {
    let mut n = 0usize;
    let total = (manifest.n_chunks as usize).min(MAX_CHUNKS_PER_FILE);
    for idx in 0..total {
        let Some(src_h) = manifest.chunk_hash(idx as u16) else {
            break;
        };
        if idx >= local_hashes.len() || local_hashes[idx] != src_h {
            if n < out_want.len() {
                out_want[n] = idx as u16;
                n += 1;
            }
        }
    }
    n
}
