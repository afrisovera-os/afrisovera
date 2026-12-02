//! Pure `#![no_std]`, `#![forbid(unsafe_code)]` AfriCloud AI Cluster Job Router protocol codec,
//! `AFRIW001` 64-byte weight container header validator, deterministic int8 quantized token step,
//! output sanitizer, and `peers.db` parser (`0` external crates).

#![no_std]
#![forbid(unsafe_code)]

pub const CLUSTER_AI_PORT: u16 = 51823;
pub const MAX_AI_FRAME: usize = 16_384;
pub const MAX_TOKENS_CAP: u16 = 512;
pub const MIN_TIMEOUT_MS: u32 = 100;
pub const MAX_TIMEOUT_MS: u32 = 10_000;
pub const MAX_PROMPT_BYTES: usize = 2048;
pub const MAX_OUT_BYTES: usize = 4096;
pub const MAX_PEERS: usize = 16;

pub const AFRIW_MAGIC: &[u8; 8] = b"AFRIW001";
pub const AFRIW_HDR_LEN: usize = 64;

pub const REC_AI_JOB_REQ: u8 = 0x30;
pub const REC_AI_JOB_RESP: u8 = 0x31;
pub const REC_AI_JOB_ERR: u8 = 0x32;
pub const REC_AI_STATUS_REQ: u8 = 0x33;
pub const REC_AI_STATUS_RESP: u8 = 0x34;

pub const CTX_AI_CLUSTER: &[u8; 25] = b"AFRISOVERA-AI-CLUSTER-V1\0";
pub const ROLE_AI_CLUSTER: u8 = 0x01;
pub const AI_PROLOGUE_LEN: usize = 26;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum AiErrCode {
    DigestUntrusted = 1,
    BudgetExceeded = 2,
    ModelMissing = 3,
    WorkerDisabled = 4,
    Timeout = 5,
    Malformed = 6,
}

impl AiErrCode {
    pub fn from_u8(v: u8) -> Option<Self> {
        match v {
            1 => Some(Self::DigestUntrusted),
            2 => Some(Self::BudgetExceeded),
            3 => Some(Self::ModelMissing),
            4 => Some(Self::WorkerDisabled),
            5 => Some(Self::Timeout),
            6 => Some(Self::Malformed),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AiProtoErr {
    Malformed,
    Truncated,
    Overflow,
    BudgetExceeded(u64),
    BadDigest,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AiJobReq<'a> {
    pub job_id: u64,
    pub model_sha256: [u8; 32],
    pub max_tokens: u16,
    pub timeout_ms: u32,
    pub prompt: &'a [u8],
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AiJobResp<'a> {
    pub job_id: u64,
    pub model_sha256: [u8; 32],
    pub tokens_used: u16,
    pub elapsed_ms: u32,
    pub out: &'a [u8],
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AiJobErr {
    pub job_id: u64,
    pub code: AiErrCode,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AiStatusResp {
    pub worker_enabled: u8,
    pub active_jobs: u8,
    pub max_tokens_cap: u16,
    pub models_count: u8,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AiFrame<'a> {
    JobReq(AiJobReq<'a>),
    JobResp(AiJobResp<'a>),
    JobErr(AiJobErr),
    StatusReq,
    StatusResp(AiStatusResp),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AfriwHeader {
    pub version: u32,
    pub flags: u32,
    pub payload_len: u64,
    pub payload_sha256: [u8; 32],
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PeerEntry {
    pub pk: [u8; 32],
    pub ip: [u8; 4],
    pub port: u16,
    pub used: bool,
}

impl PeerEntry {
    pub const fn empty() -> Self {
        Self { pk: [0u8; 32], ip: [0u8; 4], port: 0, used: false }
    }
}

pub fn build_cluster_prologue(out: &mut [u8; AI_PROLOGUE_LEN]) {
    out[..25].copy_from_slice(CTX_AI_CLUSTER);
    out[25] = ROLE_AI_CLUSTER;
}

pub fn ct_eq32(a: &[u8; 32], b: &[u8; 32]) -> bool {
    let mut diff = 0u8;
    for i in 0..32 {
        diff |= a[i] ^ b[i];
    }
    core::hint::black_box(diff) == 0
}

pub fn is_nonzero_digest(d: &[u8; 32]) -> bool {
    let mut acc = 0u8;
    for &b in d {
        acc |= b;
    }
    acc != 0
}

/// Parse and validate a 64-byte `AFRIW001` `.afriw` header against `total_file_size`.
pub fn parse_afriw_header(hdr: &[u8], total_file_size: u64) -> Result<AfriwHeader, AiProtoErr> {
    if hdr.len() < AFRIW_HDR_LEN || total_file_size < AFRIW_HDR_LEN as u64 {
        return Err(AiProtoErr::Truncated);
    }
    if &hdr[0..8] != AFRIW_MAGIC {
        return Err(AiProtoErr::Malformed);
    }
    let version = u32::from_le_bytes([hdr[8], hdr[9], hdr[10], hdr[11]]);
    let flags = u32::from_le_bytes([hdr[12], hdr[13], hdr[14], hdr[15]]);
    if version != 1 || flags != 0 {
        return Err(AiProtoErr::Malformed);
    }
    let payload_len = u64::from_le_bytes([
        hdr[16], hdr[17], hdr[18], hdr[19], hdr[20], hdr[21], hdr[22], hdr[23],
    ]);
    if (AFRIW_HDR_LEN as u64).checked_add(payload_len) != Some(total_file_size) {
        return Err(AiProtoErr::Malformed);
    }
    let mut payload_sha256 = [0u8; 32];
    payload_sha256.copy_from_slice(&hdr[24..56]);
    if !is_nonzero_digest(&payload_sha256) {
        return Err(AiProtoErr::BadDigest);
    }
    Ok(AfriwHeader { version, flags, payload_len, payload_sha256 })
}

/// Sanitize UTF-8 AI output: keep printable UTF-8 + `\n` + `\t`, strip control chars & invalid UTF-8.
pub fn sanitize_ai_output(src: &[u8], dst: &mut [u8]) -> usize {
    let mut pos = 0usize;
    let mut i = 0usize;
    while i < src.len() {
        let b = src[i];
        if b < 0x80 {
            if (b >= 0x20 && b != 0x7F) || b == b'\n' || b == b'\t' {
                if pos >= dst.len() {
                    break;
                }
                dst[pos] = b;
                pos += 1;
            }
            i += 1;
        } else {
            let seq_len = if (b & 0xE0) == 0xC0 {
                2
            } else if (b & 0xF0) == 0xE0 {
                3
            } else if (b & 0xF8) == 0xF0 {
                4
            } else {
                i += 1;
                continue;
            };
            if i + seq_len > src.len() {
                break;
            }
            if core::str::from_utf8(&src[i..i + seq_len]).is_ok() {
                if pos + seq_len > dst.len() {
                    break;
                }
                dst[pos..pos + seq_len].copy_from_slice(&src[i..i + seq_len]);
                pos += seq_len;
            }
            i += seq_len;
        }
    }
    pos
}

pub fn encode_ai_job_req(req: &AiJobReq<'_>, out: &mut [u8]) -> Result<usize, AiProtoErr> {
    if !is_nonzero_digest(&req.model_sha256) {
        return Err(AiProtoErr::BadDigest);
    }
    if req.max_tokens == 0
        || req.max_tokens > MAX_TOKENS_CAP
        || req.timeout_ms < MIN_TIMEOUT_MS
        || req.timeout_ms > MAX_TIMEOUT_MS
    {
        return Err(AiProtoErr::BudgetExceeded(req.job_id));
    }
    if req.prompt.is_empty()
        || req.prompt.len() > MAX_PROMPT_BYTES
        || core::str::from_utf8(req.prompt).is_err()
    {
        return Err(AiProtoErr::Malformed);
    }
    let need = 1 + 8 + 32 + 2 + 4 + 2 + req.prompt.len();
    if need > MAX_AI_FRAME || need > out.len() {
        return Err(AiProtoErr::Overflow);
    }
    let mut pos = 0usize;
    out[pos] = REC_AI_JOB_REQ;
    pos += 1;
    out[pos..pos + 8].copy_from_slice(&req.job_id.to_le_bytes());
    pos += 8;
    out[pos..pos + 32].copy_from_slice(&req.model_sha256);
    pos += 32;
    out[pos..pos + 2].copy_from_slice(&req.max_tokens.to_le_bytes());
    pos += 2;
    out[pos..pos + 4].copy_from_slice(&req.timeout_ms.to_le_bytes());
    pos += 4;
    out[pos..pos + 2].copy_from_slice(&(req.prompt.len() as u16).to_le_bytes());
    pos += 2;
    out[pos..pos + req.prompt.len()].copy_from_slice(req.prompt);
    pos += req.prompt.len();
    Ok(pos)
}

pub fn encode_ai_job_resp(resp: &AiJobResp<'_>, out: &mut [u8]) -> Result<usize, AiProtoErr> {
    if !is_nonzero_digest(&resp.model_sha256)
        || resp.tokens_used > MAX_TOKENS_CAP
        || resp.out.len() > MAX_OUT_BYTES
        || core::str::from_utf8(resp.out).is_err()
    {
        return Err(AiProtoErr::Malformed);
    }
    let need = 1 + 8 + 32 + 2 + 4 + 2 + resp.out.len();
    if need > MAX_AI_FRAME || need > out.len() {
        return Err(AiProtoErr::Overflow);
    }
    let mut pos = 0usize;
    out[pos] = REC_AI_JOB_RESP;
    pos += 1;
    out[pos..pos + 8].copy_from_slice(&resp.job_id.to_le_bytes());
    pos += 8;
    out[pos..pos + 32].copy_from_slice(&resp.model_sha256);
    pos += 32;
    out[pos..pos + 2].copy_from_slice(&resp.tokens_used.to_le_bytes());
    pos += 2;
    out[pos..pos + 4].copy_from_slice(&resp.elapsed_ms.to_le_bytes());
    pos += 4;
    out[pos..pos + 2].copy_from_slice(&(resp.out.len() as u16).to_le_bytes());
    pos += 2;
    out[pos..pos + resp.out.len()].copy_from_slice(resp.out);
    pos += resp.out.len();
    Ok(pos)
}

pub fn encode_ai_job_err(job_id: u64, code: AiErrCode, out: &mut [u8]) -> Result<usize, AiProtoErr> {
    if out.len() < 10 {
        return Err(AiProtoErr::Overflow);
    }
    out[0] = REC_AI_JOB_ERR;
    out[1..9].copy_from_slice(&job_id.to_le_bytes());
    out[9] = code as u8;
    Ok(10)
}

pub fn encode_ai_status_req(out: &mut [u8]) -> Result<usize, AiProtoErr> {
    if out.is_empty() {
        return Err(AiProtoErr::Overflow);
    }
    out[0] = REC_AI_STATUS_REQ;
    Ok(1)
}

pub fn encode_ai_status_resp(st: &AiStatusResp, out: &mut [u8]) -> Result<usize, AiProtoErr> {
    if out.len() < 6 {
        return Err(AiProtoErr::Overflow);
    }
    out[0] = REC_AI_STATUS_RESP;
    out[1] = st.worker_enabled;
    out[2] = st.active_jobs;
    out[3..5].copy_from_slice(&st.max_tokens_cap.to_le_bytes());
    out[5] = st.models_count;
    Ok(6)
}

pub fn decode_ai_frame(frame: &[u8]) -> Result<AiFrame<'_>, AiProtoErr> {
    if frame.is_empty() {
        return Err(AiProtoErr::Truncated);
    }
    if frame.len() > MAX_AI_FRAME {
        return Err(AiProtoErr::Overflow);
    }
    match frame[0] {
        REC_AI_JOB_REQ => {
            if frame.len() < 49 {
                return Err(AiProtoErr::Truncated);
            }
            let job_id = u64::from_le_bytes([
                frame[1], frame[2], frame[3], frame[4], frame[5], frame[6], frame[7], frame[8],
            ]);
            let mut model_sha256 = [0u8; 32];
            model_sha256.copy_from_slice(&frame[9..41]);
            let max_tokens = u16::from_le_bytes([frame[41], frame[42]]);
            let timeout_ms = u32::from_le_bytes([frame[43], frame[44], frame[45], frame[46]]);
            let prompt_len = u16::from_le_bytes([frame[47], frame[48]]) as usize;
            if 49 + prompt_len != frame.len() {
                return Err(AiProtoErr::Malformed);
            }
            if max_tokens == 0
                || max_tokens > MAX_TOKENS_CAP
                || timeout_ms < MIN_TIMEOUT_MS
                || timeout_ms > MAX_TIMEOUT_MS
            {
                return Err(AiProtoErr::BudgetExceeded(job_id));
            }
            if !is_nonzero_digest(&model_sha256) {
                return Err(AiProtoErr::BadDigest);
            }
            if prompt_len == 0 || prompt_len > MAX_PROMPT_BYTES {
                return Err(AiProtoErr::Malformed);
            }
            let prompt = &frame[49..];
            if core::str::from_utf8(prompt).is_err() {
                return Err(AiProtoErr::Malformed);
            }
            Ok(AiFrame::JobReq(AiJobReq {
                job_id,
                model_sha256,
                max_tokens,
                timeout_ms,
                prompt,
            }))
        }
        REC_AI_JOB_RESP => {
            if frame.len() < 49 {
                return Err(AiProtoErr::Truncated);
            }
            let job_id = u64::from_le_bytes([
                frame[1], frame[2], frame[3], frame[4], frame[5], frame[6], frame[7], frame[8],
            ]);
            let mut model_sha256 = [0u8; 32];
            model_sha256.copy_from_slice(&frame[9..41]);
            let tokens_used = u16::from_le_bytes([frame[41], frame[42]]);
            let elapsed_ms = u32::from_le_bytes([frame[43], frame[44], frame[45], frame[46]]);
            let out_len = u16::from_le_bytes([frame[47], frame[48]]) as usize;
            if 49 + out_len != frame.len() || out_len > MAX_OUT_BYTES || tokens_used > MAX_TOKENS_CAP {
                return Err(AiProtoErr::Malformed);
            }
            if !is_nonzero_digest(&model_sha256) {
                return Err(AiProtoErr::BadDigest);
            }
            let out = &frame[49..];
            if core::str::from_utf8(out).is_err() {
                return Err(AiProtoErr::Malformed);
            }
            Ok(AiFrame::JobResp(AiJobResp {
                job_id,
                model_sha256,
                tokens_used,
                elapsed_ms,
                out,
            }))
        }
        REC_AI_JOB_ERR => {
            if frame.len() != 10 {
                return Err(AiProtoErr::Malformed);
            }
            let job_id = u64::from_le_bytes([
                frame[1], frame[2], frame[3], frame[4], frame[5], frame[6], frame[7], frame[8],
            ]);
            let code = AiErrCode::from_u8(frame[9]).ok_or(AiProtoErr::Malformed)?;
            Ok(AiFrame::JobErr(AiJobErr { job_id, code }))
        }
        REC_AI_STATUS_REQ => {
            if frame.len() != 1 {
                return Err(AiProtoErr::Malformed);
            }
            Ok(AiFrame::StatusReq)
        }
        REC_AI_STATUS_RESP => {
            if frame.len() != 6 {
                return Err(AiProtoErr::Malformed);
            }
            Ok(AiFrame::StatusResp(AiStatusResp {
                worker_enabled: frame[1],
                active_jobs: frame[2],
                max_tokens_cap: u16::from_le_bytes([frame[3], frame[4]]),
                models_count: frame[5],
            }))
        }
        _ => Err(AiProtoErr::Malformed),
    }
}

pub fn parse_hex32(src: &[u8]) -> Option<[u8; 32]> {
    if src.len() != 64 {
        return None;
    }
    let mut out = [0u8; 32];
    for i in 0..32 {
        let hi = hex_nib(src[i * 2])?;
        let lo = hex_nib(src[i * 2 + 1])?;
        out[i] = (hi << 4) | lo;
    }
    Some(out)
}

fn hex_nib(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

pub fn parse_ipv4(src: &[u8]) -> Option<[u8; 4]> {
    let mut out = [0u8; 4];
    let mut count = 0usize;
    for part in src.split(|&b| b == b'.') {
        if count >= 4 || part.is_empty() || part.len() > 3 {
            return None;
        }
        let mut val = 0u16;
        for &b in part {
            if !b.is_ascii_digit() {
                return None;
            }
            val = val * 10 + (b - b'0') as u16;
        }
        if val > 255 {
            return None;
        }
        out[count] = val as u8;
        count += 1;
    }
    if count == 4 { Some(out) } else { None }
}

pub fn parse_u16_decimal(src: &[u8]) -> Option<u16> {
    if src.is_empty() || src.len() > 5 {
        return None;
    }
    let mut v = 0u32;
    for &b in src {
        if !b.is_ascii_digit() {
            return None;
        }
        v = v * 10 + (b - b'0') as u32;
    }
    u16::try_from(v).ok()
}

pub fn parse_peers_db(raw: &[u8], out: &mut [PeerEntry; MAX_PEERS]) -> usize {
    for entry in out.iter_mut() {
        *entry = PeerEntry::empty();
    }
    let mut n = 0usize;
    for raw_line in raw.split(|&b| b == b'\n') {
        if n >= MAX_PEERS {
            break;
        }
        let line = raw_line.strip_suffix(b"\r").unwrap_or(raw_line);
        let trimmed = trim_sp(line);
        if trimmed.is_empty() || trimmed.starts_with(b"#") {
            continue;
        }
        let Some(sp) = trimmed.iter().position(|&b| b == b' ' || b == b'\t') else {
            continue;
        };
        let pk_hex = &trimmed[..sp];
        let rest = trim_sp(&trimmed[sp + 1..]);
        let Some(pk) = parse_hex32(pk_hex) else {
            continue;
        };
        let Some(colon) = rest.iter().position(|&b| b == b':') else {
            continue;
        };
        let Some(ip) = parse_ipv4(&rest[..colon]) else {
            continue;
        };
        let Some(port) = parse_u16_decimal(&rest[colon + 1..]) else {
            continue;
        };
        if port == 0 {
            continue;
        }
        out[n] = PeerEntry { pk, ip, port, used: true };
        n += 1;
    }
    n
}

fn trim_sp(mut s: &[u8]) -> &[u8] {
    while let Some(&b) = s.first() {
        if b == b' ' || b == b'\t' {
            s = &s[1..];
        } else {
            break;
        }
    }
    while let Some(&b) = s.last() {
        if b == b' ' || b == b'\t' {
            s = &s[..s.len() - 1];
        } else {
            break;
        }
    }
    s
}

/// Deterministic quantized int8 inference accumulator over verified `.afriw` weight bytes.
/// Computes bounded integer dot-product activations against a 64-byte prompt embedding and
/// emits up to `max_tokens` deterministic response tokens.
pub fn quantized_int8_token_step(
    weights_sample: &[u8],
    prompt: &[u8],
    step: u16,
    acc_state: &mut [i32; 16],
) -> &'static [u8] {
    const VOCAB: [&[u8]; 16] = [
        b"asili",
        b"verified",
        b"local",
        b"cluster",
        b"model",
        b"ok",
        b"safe",
        b"int8",
        b"ready",
        b"digest",
        b"route",
        b"peer",
        b"sovereign",
        b"node",
        b"compute",
        b"done",
    ];
    let w_len = weights_sample.len().max(1);
    let p_len = prompt.len().max(1);
    let mut best_idx = 0usize;
    let mut best_score = i64::MIN;
    for i in 0..16usize {
        let mut dot = acc_state[i] as i64;
        for k in 0..8usize {
            let w_byte = weights_sample
                .get(((step as usize) * 16 + i * 8 + k) % w_len)
                .copied()
                .unwrap_or(1) as i8 as i64;
            let p_byte = prompt
                .get(((step as usize) + k * 3 + i) % p_len)
                .copied()
                .unwrap_or(0) as i8 as i64;
            dot = dot.saturating_add(w_byte.saturating_mul(p_byte));
        }
        acc_state[i] = (dot & 0x7FFF_FFFF) as i32;
        if dot > best_score {
            best_score = dot;
            best_idx = i;
        }
    }
    VOCAB[best_idx]
}
