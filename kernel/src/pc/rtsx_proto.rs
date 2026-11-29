//! Pure `#![forbid(unsafe_code)]` Realtek RTS522A (`10ec:522a`) and SD card protocol codecs.
//!
//! Clean-room `#![no_std]` module written strictly from:
//! - SD Physical Layer Simplified Specification v3.01+ (SD commands, R1/R2/R3/R6/R7 responses,
//!   OCR, CID, CSD v1.0/v2.0/v3.0 capacity calculation, SCR, and write-protect rules)
//! - OpenBSD `sys/dev/pci/rtsx_pci.c`, `sys/dev/ic/rtsx.c`, and `sys/dev/ic/rtsxreg.h` (`ISC`
//!   license) for Realtek RTS522A BAR0 MMIO (`HCBAR`, `HCBCTLR`, `HDBAR`, `HDBCTLR`, `HAIMR`,
//!   `BIPR`, `BIER`) and indirect card/PHY register offsets and sequencing facts
//!
//! Zero Linux GPL `rtsx_pcr.c` code. Zero `crate::` hardware dependencies; compiled unchanged
//! into `fuzz-host` for libFuzzer coverage and host unit tests.

#![forbid(unsafe_code)]

/// Maximum number of 32-bit entries in one host command ring (`1024` bytes).
pub const CMD_RING_MAX: usize = 256;
/// Maximum bounce DMA payload size in bytes (`16` sectors of `512` bytes).
pub const DMA_BUF_MAX: usize = 8192;
/// Bounded spin iterations when TSC frequency is not yet calibrated.
pub const SPIN_CAP: u32 = 250_000;

/// PCI BAR0 MMIO register offsets (OpenBSD `rtsxreg.h`).
pub const HCBAR: u64 = 0x00;
pub const HCBCTLR: u64 = 0x04;
pub const HDBAR: u64 = 0x08;
pub const HDBCTLR: u64 = 0x0C;
pub const HAIMR: u64 = 0x10;
pub const BIPR: u64 = 0x14;
pub const BIER: u64 = 0x18;

/// `HCBCTLR` flags.
pub const HCBCTLR_START_CMD: u32 = 1 << 31;
pub const HCBCTLR_STOP_CMD: u32 = 1 << 28;

/// `HDBCTLR` flags.
pub const HDBCTLR_TRIG_DMA: u32 = 1 << 31;
pub const HDBCTLR_ADMA_MODE: u32 = 1 << 30;
pub const HDBCTLR_DMA_READ: u32 = 1 << 29;
pub const HDBCTLR_STOP_DMA: u32 = 1 << 28;

/// `HAIMR` flags.
pub const HAIMR_START: u32 = 1 << 31;
pub const HAIMR_WRITE: u32 = 1 << 30;

/// `BIPR` / `BIER` interrupt and slot status bits.
pub const BIPR_CMD_DONE: u32 = 1 << 31;
pub const BIPR_DATA_DONE: u32 = 1 << 30;
pub const BIPR_TRANS_OK: u32 = 1 << 29;
pub const BIPR_TRANS_FAIL: u32 = 1 << 28;
pub const BIPR_SD_INT: u32 = 1 << 25;
pub const BIPR_SD_WRITE_PROTECT: u32 = 1 << 19;
pub const BIPR_SD_EXIST: u32 = 1 << 16;

/// Indirect controller registers accessed via `HAIMR` or the command ring (`rtsxreg.h`).
pub const REG_PPBUF_BASE2: u16 = 0xFA00;
pub const REG_FPDCTL: u16 = 0xFC00;
pub const REG_CLK_DIV: u16 = 0xFC02;
pub const REG_CLK_SEL: u16 = 0xFC03;
pub const REG_SSC_CTL1: u16 = 0xFC11;
pub const REG_SSC_CTL2: u16 = 0xFC12;
pub const REG_CARD_PWR_CTL: u16 = 0xFD50;
pub const REG_CARD_SHARE_MODE: u16 = 0xFD52;
pub const REG_CARD_DRIVE_SEL: u16 = 0xFD53;
pub const REG_CARD_STOP: u16 = 0xFD54;
pub const REG_CARD_CLK_EN: u16 = 0xFD69;
pub const REG_CARD_OE: u16 = 0xFD6C;
pub const REG_OCPCTL: u16 = 0xFD80;
pub const REG_SD_CFG1: u16 = 0xFDA0;
pub const REG_SD_CFG2: u16 = 0xFDA1;
pub const REG_SD_CFG3: u16 = 0xFDA2;
pub const REG_SD_STAT1: u16 = 0xFDA3;
pub const REG_SD_STAT2: u16 = 0xFDA4;
pub const REG_SD_BUS_STAT: u16 = 0xFDA5;
pub const REG_SD_SAMPLE_POINT_CTL: u16 = 0xFDA7;
pub const REG_SD_PUSH_POINT_CTL: u16 = 0xFDA8;
pub const REG_SD_CMD0: u16 = 0xFDA9;
pub const REG_SD_CMD1: u16 = 0xFDAA;
pub const REG_SD_CMD2: u16 = 0xFDAB;
pub const REG_SD_CMD3: u16 = 0xFDAC;
pub const REG_SD_CMD4: u16 = 0xFDAD;
pub const REG_SD_CMD5: u16 = 0xFDAE;
pub const REG_SD_BYTE_CNT_L: u16 = 0xFDAF;
pub const REG_SD_BYTE_CNT_H: u16 = 0xFDB0;
pub const REG_SD_BLOCK_CNT_L: u16 = 0xFDB1;
pub const REG_SD_BLOCK_CNT_H: u16 = 0xFDB2;
pub const REG_SD_TRANSFER: u16 = 0xFDB3;
pub const REG_SD_CMD_STATE: u16 = 0xFDB5;
pub const REG_SD_DATA_STATE: u16 = 0xFDB6;
pub const REG_DMA_CTL: u16 = 0xFE58;
pub const REG_DMA_RST_CTL: u16 = 0xFE59;
pub const REG_DMA_DATA_CTL: u16 = 0xFE5A;
pub const REG_PWR_GATE_CTRL: u16 = 0xFE75;
pub const REG_LDO_PWR_SEL: u16 = 0xFE78;

/// SD transfer mode values (`REG_SD_TRANSFER`).
pub const SD_TRANSFER_START: u8 = 0x80;
pub const SD_TRANSFER_END: u8 = 0x40;
pub const SD_TRANSFER_ERR: u8 = 0x20;
pub const SD_TM_NORMAL_WRITE: u8 = 0x00;
pub const SD_TM_AUTO_WRITE3: u8 = 0x01;
pub const SD_TM_AUTO_READ2: u8 = 0x05;
pub const SD_TM_AUTO_READ3: u8 = 0x06;
pub const SD_TM_CMD_RSP: u8 = 0x08;
pub const SD_TM_NORMAL_READ: u8 = 0x02;

/// `REG_SD_CFG2` response flags.
pub const SD_CFG2_CALC_CRC7: u8 = 0x80;
pub const SD_CFG2_CHECK_CRC7: u8 = 0x40;
pub const SD_CFG2_NO_CHECK_CRC16: u8 = 0x20;
pub const SD_CFG2_NO_WAIT_CRC_END: u8 = 0x10;
pub const SD_CFG2_RSP_NONE: u8 = 0x00;
pub const SD_CFG2_RSP_LEN_6: u8 = 0x01;
pub const SD_CFG2_RSP_LEN_17: u8 = 0x02;

/// SG scatter-gather descriptor flags (`rtsxreg.h`).
pub const SG_VALID: u32 = 0x01;
pub const SG_END: u32 = 0x02;
pub const SG_INT: u32 = 0x04;
pub const SG_LINK: u32 = 0x10;
pub const SG_TRANS_DATA: u32 = 0x20;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ProtoErr {
    InvalidReg,
    InvalidOp,
    RingFull,
    RingEmpty,
    BadDmaAddr,
    BadLength,
    BadSgList,
    Timeout,
    TransferFailed,
    BadResponse,
    CardError,
    UnsupportedCsd,
    Overflow,
}

/// Returns true if `reg` is a valid RTSX internal register address (`0x0000..=0x3FFF` or `0xF000..=0xFFFF`).
pub fn valid_internal_reg(reg: u16) -> bool {
    reg <= 0x3FFF || reg >= 0xF000
}

/// Encodes an indirect `HAIMR` read word (`HAIMR_START | ((reg & 0x3FFF) << 16)`).
pub fn encode_haimr_read(reg: u16) -> Option<u32> {
    if !valid_internal_reg(reg) {
        return None;
    }
    Some(HAIMR_START | (((reg & 0x3FFF) as u32) << 16))
}

/// Encodes an indirect `HAIMR` write word (`HAIMR_START | HAIMR_WRITE | ((reg & 0x3FFF) << 16) | 0xFF00 | val`).
pub fn encode_haimr_write(reg: u16, val: u8) -> Option<u32> {
    if !valid_internal_reg(reg) {
        return None;
    }
    Some(HAIMR_START | HAIMR_WRITE | (((reg & 0x3FFF) as u32) << 16) | 0xFF00 | (val as u32))
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct HaimrCmd {
    pub busy: bool,
    pub write: bool,
    pub reg14: u16,
    pub mask: u8,
    pub val: u8,
}

/// Decodes a 32-bit `HAIMR` register word.
pub fn decode_haimr(word: u32) -> HaimrCmd {
    HaimrCmd {
        busy: (word & HAIMR_START) != 0,
        write: (word & HAIMR_WRITE) != 0,
        reg14: ((word >> 16) & 0x3FFF) as u16,
        mask: ((word >> 8) & 0xFF) as u8,
        val: (word & 0xFF) as u8,
    }
}

/// Host command ring operation code (bits `[31:30]`).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[repr(u8)]
pub enum CmdOp {
    ReadReg = 0,
    WriteReg = 1,
    CheckReg = 2,
}

/// Encodes one 32-bit host command ring descriptor word.
pub fn encode_host_cmd(op: CmdOp, reg: u16, mask: u8, val: u8) -> Option<u32> {
    if !valid_internal_reg(reg) {
        return None;
    }
    let op_bits = (op as u32) << 30;
    let reg_bits = ((reg & 0x3FFF) as u32) << 16;
    let mask_bits = (mask as u32) << 8;
    Some(op_bits | reg_bits | mask_bits | (val as u32))
}

/// Decodes one 32-bit host command ring word, rejecting reserved opcode `3`.
pub fn decode_host_cmd(word: u32) -> Option<(CmdOp, u16, u8, u8)> {
    let op = match (word >> 30) & 0x3 {
        0 => CmdOp::ReadReg,
        1 => CmdOp::WriteReg,
        2 => CmdOp::CheckReg,
        _ => return None,
    };
    let reg14 = ((word >> 16) & 0x3FFF) as u16;
    let mask = ((word >> 8) & 0xFF) as u8;
    let val = (word & 0xFF) as u8;
    Some((op, reg14, mask, val))
}

/// Fixed-capacity `256 x u32` host command ring builder.
pub struct CmdRing {
    pub words: [u32; CMD_RING_MAX],
    pub len: usize,
}

impl CmdRing {
    pub const fn new() -> Self {
        Self { words: [0; CMD_RING_MAX], len: 0 }
    }

    pub fn clear(&mut self) {
        self.len = 0;
    }

    pub fn push(&mut self, op: CmdOp, reg: u16, mask: u8, val: u8) -> Result<(), ProtoErr> {
        if self.len >= CMD_RING_MAX {
            return Err(ProtoErr::RingFull);
        }
        let w = encode_host_cmd(op, reg, mask, val).ok_or(ProtoErr::InvalidReg)?;
        self.words[self.len] = w;
        self.len += 1;
        Ok(())
    }

    pub fn push_write(&mut self, reg: u16, mask: u8, val: u8) -> Result<(), ProtoErr> {
        self.push(CmdOp::WriteReg, reg, mask, val)
    }

    pub fn push_read(&mut self, reg: u16) -> Result<(), ProtoErr> {
        self.push(CmdOp::ReadReg, reg, 0, 0)
    }

    pub fn push_check(&mut self, reg: u16, mask: u8, val: u8) -> Result<(), ProtoErr> {
        self.push(CmdOp::CheckReg, reg, mask, val)
    }

    pub fn as_slice(&self) -> &[u32] {
        &self.words[..self.len]
    }

    pub fn hcbctlr(&self) -> Option<u32> {
        if self.len == 0 || self.len > CMD_RING_MAX {
            return None;
        }
        Some(HCBCTLR_START_CMD | (self.len as u32 & 0x00FF_FFFF))
    }
}

/// Validates a host command ring slice (`1..=256` words, all valid opcodes).
pub fn validate_cmd_ring(words: &[u32]) -> Result<(), ProtoErr> {
    if words.is_empty() || words.len() > CMD_RING_MAX {
        return Err(if words.is_empty() { ProtoErr::RingEmpty } else { ProtoErr::RingFull });
    }
    for &w in words {
        if decode_host_cmd(w).is_none() {
            return Err(ProtoErr::InvalidOp);
        }
    }
    Ok(())
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct SgDesc {
    pub addr: u32,
    pub len: usize,
    pub flags: u32,
    pub end: bool,
    pub intr: bool,
}

/// Encodes one 64-bit (`[u32; 2]`) ADMA scatter-gather descriptor, enforcing `< 4 GiB` DMA bounds.
pub fn encode_sg_desc(dma_addr: u64, len: usize, end: bool, intr: bool) -> Option<[u32; 2]> {
    if len == 0 || len > DMA_BUF_MAX || len % 4 != 0 {
        return None;
    }
    let end_addr = dma_addr.checked_add(len as u64)?;
    if end_addr > (1u64 << 32) {
        return None;
    }
    let mut flags = SG_VALID | SG_TRANS_DATA;
    if end {
        flags |= SG_END;
    }
    if intr {
        flags |= SG_INT;
    }
    let dw0 = ((len as u32) << 16) | flags;
    Some([dw0, dma_addr as u32])
}

/// Decodes and validates a single `[u32; 2]` SG descriptor.
pub fn decode_sg_desc(words: [u32; 2]) -> Option<SgDesc> {
    let dw0 = words[0];
    let addr = words[1];
    let flags = dw0 & 0xFF;
    let len = (dw0 >> 16) as usize;
    if (flags & SG_VALID) == 0 || (flags & SG_LINK) != 0 || (flags & SG_TRANS_DATA) == 0 {
        return None;
    }
    if len == 0 || len > DMA_BUF_MAX || len % 4 != 0 {
        return None;
    }
    let end_addr = (addr as u64).checked_add(len as u64)?;
    if end_addr > (1u64 << 32) {
        return None;
    }
    Some(SgDesc {
        addr,
        len,
        flags,
        end: (flags & SG_END) != 0,
        intr: (flags & SG_INT) != 0,
    })
}

/// Validates a scatter-gather descriptor list and returns total transfer bytes.
pub fn validate_sg_list(descs: &[[u32; 2]], max_bytes: usize) -> Result<usize, ProtoErr> {
    if descs.is_empty() || descs.len() > 64 {
        return Err(ProtoErr::BadSgList);
    }
    let mut total = 0usize;
    let mut saw_end = false;
    for (idx, &w) in descs.iter().enumerate() {
        if saw_end {
            return Err(ProtoErr::BadSgList);
        }
        let d = decode_sg_desc(w).ok_or(ProtoErr::BadSgList)?;
        total = total.checked_add(d.len).ok_or(ProtoErr::Overflow)?;
        if total > max_bytes {
            return Err(ProtoErr::BadLength);
        }
        if d.end {
            saw_end = true;
            if idx + 1 != descs.len() {
                return Err(ProtoErr::BadSgList);
            }
        }
    }
    if !saw_end {
        return Err(ProtoErr::BadSgList);
    }
    Ok(total)
}

/// SD R1 32-bit card status (SD Physical Layer Spec Section 4.10.1).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct R1Status {
    pub raw: u32,
    pub card_locked: bool,
    pub app_cmd: bool,
    pub ready_for_data: bool,
    pub current_state: u8,
    pub error_bits: u32,
}

/// Card status error bits (`R1` bits 31:19, 16, 15, 13, 3; excluding `READY_FOR_DATA` 8, `APP_CMD` 5, state `[12:9]`).
const R1_ERR_MASK: u32 = 0xFDF9_E008;

impl R1Status {
    pub fn has_error(&self) -> bool {
        self.error_bits != 0
    }
}

pub fn decode_r1_u32(raw: u32) -> R1Status {
    R1Status {
        raw,
        card_locked: (raw & (1 << 25)) != 0,
        app_cmd: (raw & (1 << 5)) != 0,
        ready_for_data: (raw & (1 << 8)) != 0,
        current_state: ((raw >> 9) & 0xF) as u8,
        error_bits: raw & R1_ERR_MASK,
    }
}

pub fn decode_r1_be(raw4: &[u8]) -> Option<R1Status> {
    if raw4.len() < 4 {
        return None;
    }
    let raw = u32::from_be_bytes([raw4[0], raw4[1], raw4[2], raw4[3]]);
    Some(decode_r1_u32(raw))
}

/// Decodes SD R6 (`CMD3` SEND_RELATIVE_ADDR) 4-byte big-endian response into 16-bit RCA.
pub fn decode_r6_rca(raw4: &[u8]) -> Result<u16, ProtoErr> {
    if raw4.len() < 4 {
        return Err(ProtoErr::BadResponse);
    }
    let word = u32::from_be_bytes([raw4[0], raw4[1], raw4[2], raw4[3]]);
    let rca = (word >> 16) as u16;
    let status = word & 0xFFFF;
    // R6 status bits 15 (COM_CRC_ERROR), 14 (ILLEGAL_COMMAND), 13 (ERROR).
    if (status & 0xE000) != 0 || rca == 0 {
        return Err(ProtoErr::CardError);
    }
    Ok(rca)
}

/// Verifies SD R7 (`CMD8` SEND_IF_COND) 4-byte big-endian response against expected VHS and check pattern.
pub fn decode_r7_echo(raw4: &[u8], want_vhs: u8, want_pat: u8) -> bool {
    if raw4.len() < 4 {
        return false;
    }
    let word = u32::from_be_bytes([raw4[0], raw4[1], raw4[2], raw4[3]]);
    ((word >> 8) & 0xF) as u8 == (want_vhs & 0xF) && (word & 0xFF) as u8 == want_pat
}

/// SD OCR (`ACMD41` R3) decoded fields.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct OcrInfo {
    pub raw: u32,
    pub ready: bool,
    pub ccs: bool,
    pub s18a: bool,
    pub vdd_32_34: bool,
}

pub fn decode_ocr(raw4: &[u8]) -> Option<OcrInfo> {
    if raw4.len() < 4 {
        return None;
    }
    let raw = u32::from_be_bytes([raw4[0], raw4[1], raw4[2], raw4[3]]);
    Some(OcrInfo {
        raw,
        ready: (raw & (1 << 31)) != 0,
        ccs: (raw & (1 << 30)) != 0,
        s18a: (raw & (1 << 24)) != 0,
        vdd_32_34: (raw & (3 << 20)) != 0,
    })
}

/// SD CID (`CMD2` R2) fields.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct SdCid {
    pub mid: u8,
    pub oid: [u8; 2],
    pub pnm: [u8; 5],
    pub prv: u8,
    pub psn: u32,
    pub mdt: u16,
}

/// Normalizes a 15-byte `[127:8]` or 16-byte `[127:0]` R2 response slice into `[127:8]` (15 bytes MSB-first).
fn r2_15(raw: &[u8]) -> Option<[u8; 15]> {
    if raw.len() == 15 {
        let mut b = [0u8; 15];
        b.copy_from_slice(raw);
        Some(b)
    } else if raw.len() >= 16 {
        // Accept both: standard SD R2 17-byte frame payload [1..16] (start+cmd skipped) or 16-byte [0..15]
        let mut b = [0u8; 15];
        b.copy_from_slice(&raw[..15]);
        Some(b)
    } else {
        None
    }
}

/// Decodes SD CID (`CMD2` R2 response, 15 or 16 bytes big-endian from bit 127 down).
pub fn decode_cid(raw: &[u8]) -> Option<SdCid> {
    let b = r2_15(raw)?;
    let mut pnm = [b' '; 5];
    for (i, dst) in pnm.iter_mut().enumerate() {
        let ch = b[3 + i];
        *dst = if ch.is_ascii_graphic() || ch == b' ' { ch } else { b'?' };
    }
    Some(SdCid {
        mid: b[0],
        oid: [b[1], b[2]],
        pnm,
        prv: b[8],
        psn: u32::from_be_bytes([b[9], b[10], b[11], b[12]]),
        mdt: u16::from_be_bytes([b[13] & 0x0F, b[14]]),
    })
}

/// SD CSD (`CMD9` R2) decoded geometry.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct SdCsd {
    pub version: u8,
    pub sectors: u64,
    pub read_bl_len: u8,
    pub high_capacity: bool,
}

/// Extracts bit field `[hi..=lo]` (`127 >= hi >= lo >= 8`) from a 15-byte R2 `[127:8]` buffer.
fn r2_bits(b: &[u8; 15], hi: u32, lo: u32) -> u64 {
    let mut val = 0u64;
    let mut bit = hi;
    loop {
        let idx = ((127 - bit) / 8) as usize;
        let shift = (bit % 8) as u8;
        val = (val << 1) | (((b[idx] >> shift) & 1) as u64);
        if bit == lo {
            break;
        }
        bit -= 1;
    }
    val
}

/// Decodes SD CSD (`CMD9` R2 response, 15 or 16 bytes big-endian) with overflow-safe capacity math.
pub fn decode_csd(raw: &[u8]) -> Result<SdCsd, ProtoErr> {
    let b = r2_15(raw).ok_or(ProtoErr::BadResponse)?;
    let structure = r2_bits(&b, 127, 126) as u8;
    let read_bl_len = r2_bits(&b, 83, 80) as u8;
    match structure {
        0 => {
            // CSD v1.0 (SDSC): READ_BL_LEN must be 9..=11 (512..=2048 B).
            if !(9..=11).contains(&read_bl_len) {
                return Err(ProtoErr::UnsupportedCsd);
            }
            let c_size = r2_bits(&b, 73, 62);
            let c_size_mult = r2_bits(&b, 49, 47) as u32;
            let mult_shift = c_size_mult + 2;
            let bl_shift = read_bl_len as u32;
            let bytes = c_size
                .checked_add(1)
                .and_then(|v| v.checked_shl(mult_shift))
                .and_then(|v| v.checked_shl(bl_shift))
                .ok_or(ProtoErr::Overflow)?;
            let sectors = bytes / 512;
            if sectors == 0 {
                return Err(ProtoErr::UnsupportedCsd);
            }
            Ok(SdCsd { version: 1, sectors, read_bl_len, high_capacity: false })
        }
        1 => {
            // CSD v2.0 (SDHC/SDXC): capacity = (C_SIZE + 1) * 512 KiB = (C_SIZE + 1) * 1024 sectors.
            let c_size = r2_bits(&b, 69, 48);
            let sectors = c_size
                .checked_add(1)
                .and_then(|v| v.checked_mul(1024))
                .ok_or(ProtoErr::Overflow)?;
            if sectors == 0 {
                return Err(ProtoErr::UnsupportedCsd);
            }
            Ok(SdCsd { version: 2, sectors, read_bl_len, high_capacity: true })
        }
        2 => {
            // CSD v3.0 (SDUC): 28-bit C_SIZE, capacity = (C_SIZE + 1) * 1024 sectors.
            let c_size = r2_bits(&b, 75, 48);
            let sectors = c_size
                .checked_add(1)
                .and_then(|v| v.checked_mul(1024))
                .ok_or(ProtoErr::Overflow)?;
            if sectors == 0 {
                return Err(ProtoErr::UnsupportedCsd);
            }
            Ok(SdCsd { version: 3, sectors, read_bl_len, high_capacity: true })
        }
        _ => Err(ProtoErr::UnsupportedCsd),
    }
}

/// SD SCR (`ACMD51`, 8 bytes) decoded fields.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct SdScr {
    pub scr_structure: u8,
    pub sd_spec: u8,
    pub bus_4bit: bool,
    pub sd_spec3: bool,
}

pub fn decode_scr(raw8: &[u8]) -> Result<SdScr, ProtoErr> {
    if raw8.len() < 8 {
        return Err(ProtoErr::BadResponse);
    }
    let scr_structure = (raw8[0] >> 4) & 0x0F;
    if scr_structure != 0 {
        return Err(ProtoErr::BadResponse);
    }
    let sd_spec = raw8[0] & 0x0F;
    let bus_widths = raw8[1] & 0x0F;
    let sd_spec3 = (raw8[2] & 0x80) != 0;
    Ok(SdScr {
        scr_structure,
        sd_spec,
        bus_4bit: (bus_widths & 0x04) != 0,
        sd_spec3,
    })
}

/// Builds the 6-byte SD wire command packet written into `REG_SD_CMD0..=REG_SD_CMD5`.
pub fn sd_cmd_bytes(cmd_idx: u8, arg: u32) -> [u8; 6] {
    let a = arg.to_be_bytes();
    [0x40 | (cmd_idx & 0x3F), a[0], a[1], a[2], a[3], 0]
}

/// Classification of sector 0 on an SD card.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum MediaKind {
    EmptySlot,
    OursAfrivfs,
    Blank,
    ForeignData,
}

pub fn classify_sector0(s0: &[u8; 512], is_ours: bool) -> MediaKind {
    if is_ours {
        MediaKind::OursAfrivfs
    } else if s0.iter().all(|&b| b == 0) {
        MediaKind::Blank
    } else {
        MediaKind::ForeignData
    }
}

/// Mandatory `A0-2` + `SD_WP` + U4 `trial` write-protection decision.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum WriteGuardReason {
    Ok,
    NoCard,
    TrialReadOnly,
    HardwareWriteProtect,
    ForeignFilesystem,
    UnclaimedMedia,
}

pub fn check_write_allowed(kind: MediaKind, claimed: bool, wp_off: bool, trial_ro: bool) -> WriteGuardReason {
    if matches!(kind, MediaKind::EmptySlot) {
        return WriteGuardReason::NoCard;
    }
    if trial_ro {
        return WriteGuardReason::TrialReadOnly;
    }
    if !wp_off {
        return WriteGuardReason::HardwareWriteProtect;
    }
    match kind {
        MediaKind::ForeignData => WriteGuardReason::ForeignFilesystem,
        MediaKind::Blank if !claimed => WriteGuardReason::UnclaimedMedia,
        MediaKind::OursAfrivfs if !claimed => WriteGuardReason::UnclaimedMedia,
        MediaKind::Blank | MediaKind::OursAfrivfs => WriteGuardReason::Ok,
        MediaKind::EmptySlot => WriteGuardReason::NoCard,
    }
}

pub fn check_claim_allowed(kind: MediaKind, claimed: bool, wp_off: bool, trial_ro: bool) -> WriteGuardReason {
    if matches!(kind, MediaKind::EmptySlot) {
        return WriteGuardReason::NoCard;
    }
    if trial_ro {
        return WriteGuardReason::TrialReadOnly;
    }
    if !wp_off {
        return WriteGuardReason::HardwareWriteProtect;
    }
    match kind {
        MediaKind::Blank if !claimed => WriteGuardReason::Ok,
        MediaKind::Blank => WriteGuardReason::UnclaimedMedia,
        MediaKind::OursAfrivfs => WriteGuardReason::Ok,
        MediaKind::ForeignData => WriteGuardReason::ForeignFilesystem,
        MediaKind::EmptySlot => WriteGuardReason::NoCard,
    }
}

/// Abstract RTSX MMIO + DMA bounce interface for deterministic host/kernel testing and live MMIO.
pub trait RtsxIo {
    fn rd32(&mut self, off: u64) -> u32;
    fn wr32(&mut self, off: u64, val: u32);
    fn past_deadline(&self) -> bool;
    /// Executes a pre-built host command ring (`HCBAR` / `HCBCTLR`) and returns completion.
    fn run_cmd_ring(&mut self, ring: &CmdRing) -> Result<(), ProtoErr>;
    /// Executes a DMA transfer (`HDBAR` / `HDBCTLR`) using the bounce buffer.
    fn run_dma(&mut self, read: bool, len: usize) -> Result<(), ProtoErr>;
    /// Reads `len` bytes from the bounce buffer after a DMA read.
    fn copy_from_dma(&self, dst: &mut [u8]);
    /// Writes `src` bytes into the bounce buffer before a DMA write.
    fn copy_to_dma(&mut self, src: &[u8]);
}

/// Reads one internal register via `HAIMR` (`0x10`) with bounded deadline/spin cap.
pub fn haimr_read(io: &mut dyn RtsxIo, reg: u16) -> Result<u8, ProtoErr> {
    let cmd = encode_haimr_read(reg).ok_or(ProtoErr::InvalidReg)?;
    io.wr32(HAIMR, cmd);
    for _ in 0..SPIN_CAP {
        let v = io.rd32(HAIMR);
        if (v & HAIMR_START) == 0 {
            return Ok((v & 0xFF) as u8);
        }
        if io.past_deadline() {
            return Err(ProtoErr::Timeout);
        }
    }
    Err(ProtoErr::Timeout)
}

/// Writes one internal register via `HAIMR` (`0x10`) with bounded deadline/spin cap.
pub fn haimr_write(io: &mut dyn RtsxIo, reg: u16, val: u8) -> Result<(), ProtoErr> {
    let cmd = encode_haimr_write(reg, val).ok_or(ProtoErr::InvalidReg)?;
    io.wr32(HAIMR, cmd);
    for _ in 0..SPIN_CAP {
        let v = io.rd32(HAIMR);
        if (v & HAIMR_START) == 0 {
            return Ok(());
        }
        if io.past_deadline() {
            return Err(ProtoErr::Timeout);
        }
    }
    Err(ProtoErr::Timeout)
}

/// Reads `out.len()` bytes (`<= 16`) from `REG_SD_CMD0..` / `REG_PPBUF_BASE2` via `HAIMR`.
pub fn read_cmd_rsp_bytes(io: &mut dyn RtsxIo, base_reg: u16, out: &mut [u8]) -> Result<(), ProtoErr> {
    for (i, slot) in out.iter_mut().enumerate() {
        *slot = haimr_read(io, base_reg.wrapping_add(i as u16))?;
    }
    Ok(())
}

/// Executes an SD command without data transfer through the host command ring.
pub fn send_sd_cmd(io: &mut dyn RtsxIo, cmd_idx: u8, arg: u32, cfg2: u8) -> Result<(), ProtoErr> {
    let pkt = sd_cmd_bytes(cmd_idx, arg);
    let mut ring = CmdRing::new();
    for (i, &b) in pkt.iter().enumerate() {
        ring.push_write(REG_SD_CMD0 + i as u16, 0xFF, b)?;
    }
    ring.push_write(REG_SD_CFG2, 0xFF, cfg2)?;
    ring.push_write(REG_SD_TRANSFER, 0xFF, SD_TRANSFER_START | SD_TM_CMD_RSP)?;
    ring.push_check(REG_SD_TRANSFER, SD_TRANSFER_END | SD_TRANSFER_ERR, SD_TRANSFER_END)?;
    io.run_cmd_ring(&ring)
}

/// Reads one 512-byte block via `CMD17` into the controller's `PPBUF_BASE2` (`0xFA00`) register FIFO (no DMA).
pub fn read_sd_single_fifo(
    io: &mut dyn RtsxIo,
    lba: u64,
    high_cap: bool,
    dst: &mut [u8; 512],
) -> Result<(), ProtoErr> {
    let addr_arg = if high_cap {
        u32::try_from(lba).map_err(|_| ProtoErr::Overflow)?
    } else {
        u32::try_from(lba.checked_mul(512).ok_or(ProtoErr::Overflow)?).map_err(|_| ProtoErr::Overflow)?
    };
    let pkt = sd_cmd_bytes(17, addr_arg);
    let mut ring = CmdRing::new();
    for (i, &b) in pkt.iter().enumerate() {
        ring.push_write(REG_SD_CMD0 + i as u16, 0xFF, b)?;
    }
    ring.push_write(REG_SD_BYTE_CNT_L, 0xFF, 0x00)?;
    ring.push_write(REG_SD_BYTE_CNT_H, 0xFF, 0x02)?;
    ring.push_write(REG_SD_BLOCK_CNT_L, 0xFF, 0x01)?;
    ring.push_write(REG_SD_BLOCK_CNT_H, 0xFF, 0x00)?;
    ring.push_write(REG_SD_CFG2, 0xFF, SD_CFG2_CALC_CRC7 | SD_CFG2_CHECK_CRC7 | SD_CFG2_RSP_LEN_6)?;
    ring.push_write(REG_DMA_CTL, 0x03, 0x00)?;
    ring.push_write(REG_SD_TRANSFER, 0xFF, SD_TRANSFER_START | SD_TM_NORMAL_READ)?;
    ring.push_check(REG_SD_TRANSFER, SD_TRANSFER_END | SD_TRANSFER_ERR, SD_TRANSFER_END)?;
    io.run_cmd_ring(&ring)?;
    for (i, slot) in dst.iter_mut().enumerate() {
        *slot = haimr_read(io, REG_PPBUF_BASE2 + i as u16)?;
    }
    Ok(())
}

/// Writes one 512-byte block via `CMD24` from the controller's `PPBUF_BASE2` (`0xFA00`) register FIFO (no DMA).
pub fn write_sd_single_fifo(
    io: &mut dyn RtsxIo,
    lba: u64,
    high_cap: bool,
    src: &[u8; 512],
) -> Result<(), ProtoErr> {
    let addr_arg = if high_cap {
        u32::try_from(lba).map_err(|_| ProtoErr::Overflow)?
    } else {
        u32::try_from(lba.checked_mul(512).ok_or(ProtoErr::Overflow)?).map_err(|_| ProtoErr::Overflow)?
    };
    for (i, &b) in src.iter().enumerate() {
        haimr_write(io, REG_PPBUF_BASE2 + i as u16, b)?;
    }
    let pkt = sd_cmd_bytes(24, addr_arg);
    let mut ring = CmdRing::new();
    for (i, &b) in pkt.iter().enumerate() {
        ring.push_write(REG_SD_CMD0 + i as u16, 0xFF, b)?;
    }
    ring.push_write(REG_SD_BYTE_CNT_L, 0xFF, 0x00)?;
    ring.push_write(REG_SD_BYTE_CNT_H, 0xFF, 0x02)?;
    ring.push_write(REG_SD_BLOCK_CNT_L, 0xFF, 0x01)?;
    ring.push_write(REG_SD_BLOCK_CNT_H, 0xFF, 0x00)?;
    ring.push_write(REG_SD_CFG2, 0xFF, SD_CFG2_CALC_CRC7 | SD_CFG2_CHECK_CRC7 | SD_CFG2_RSP_LEN_6)?;
    ring.push_write(REG_DMA_CTL, 0x03, 0x00)?;
    ring.push_write(REG_SD_TRANSFER, 0xFF, SD_TRANSFER_START | SD_TM_NORMAL_WRITE)?;
    ring.push_check(REG_SD_TRANSFER, SD_TRANSFER_END | SD_TRANSFER_ERR, SD_TRANSFER_END)?;
    io.run_cmd_ring(&ring)
}

/// Reads `count` (`1..=16`) 512-byte blocks via `CMD17` (when `count == 1`) or `CMD18` (when `count > 1`) + `HDBAR` DMA.
pub fn read_sd_blocks(
    io: &mut dyn RtsxIo,
    lba: u64,
    high_cap: bool,
    count: usize,
    dst: &mut [u8],
) -> Result<(), ProtoErr> {
    if count == 0 || count > 16 || dst.len() != count * 512 {
        return Err(ProtoErr::BadLength);
    }
    let addr_arg = if high_cap {
        u32::try_from(lba).map_err(|_| ProtoErr::Overflow)?
    } else {
        u32::try_from(lba.checked_mul(512).ok_or(ProtoErr::Overflow)?).map_err(|_| ProtoErr::Overflow)?
    };
    let cmd_idx = if count == 1 { 17u8 } else { 18u8 };
    let pkt = sd_cmd_bytes(cmd_idx, addr_arg);
    let mut ring = CmdRing::new();
    for (i, &b) in pkt.iter().enumerate() {
        ring.push_write(REG_SD_CMD0 + i as u16, 0xFF, b)?;
    }
    ring.push_write(REG_SD_BYTE_CNT_L, 0xFF, 0x00)?;
    ring.push_write(REG_SD_BYTE_CNT_H, 0xFF, 0x02)?;
    ring.push_write(REG_SD_BLOCK_CNT_L, 0xFF, (count & 0xFF) as u8)?;
    ring.push_write(REG_SD_BLOCK_CNT_H, 0xFF, ((count >> 8) & 0xFF) as u8)?;
    ring.push_write(REG_SD_CFG2, 0xFF, SD_CFG2_CALC_CRC7 | SD_CFG2_CHECK_CRC7 | SD_CFG2_RSP_LEN_6)?;
    ring.push_write(REG_DMA_CTL, 0x03, 0x01)?;
    let tm = if count == 1 { SD_TM_NORMAL_READ } else { SD_TM_AUTO_READ2 };
    ring.push_write(REG_SD_TRANSFER, 0xFF, SD_TRANSFER_START | tm)?;
    ring.push_check(REG_SD_TRANSFER, SD_TRANSFER_END | SD_TRANSFER_ERR, SD_TRANSFER_END)?;
    io.run_cmd_ring(&ring)?;
    io.run_dma(true, count * 512)?;
    io.copy_from_dma(dst);
    Ok(())
}

/// Writes `count` (`1..=16`) 512-byte blocks via `CMD24` (when `count == 1`) or `CMD25` (when `count > 1`) + DMA.
pub fn write_sd_blocks(
    io: &mut dyn RtsxIo,
    lba: u64,
    high_cap: bool,
    count: usize,
    src: &[u8],
) -> Result<(), ProtoErr> {
    if count == 0 || count > 16 || src.len() != count * 512 {
        return Err(ProtoErr::BadLength);
    }
    let addr_arg = if high_cap {
        u32::try_from(lba).map_err(|_| ProtoErr::Overflow)?
    } else {
        u32::try_from(lba.checked_mul(512).ok_or(ProtoErr::Overflow)?).map_err(|_| ProtoErr::Overflow)?
    };
    io.copy_to_dma(src);
    let cmd_idx = if count == 1 { 24u8 } else { 25u8 };
    let pkt = sd_cmd_bytes(cmd_idx, addr_arg);
    let mut ring = CmdRing::new();
    for (i, &b) in pkt.iter().enumerate() {
        ring.push_write(REG_SD_CMD0 + i as u16, 0xFF, b)?;
    }
    ring.push_write(REG_SD_BYTE_CNT_L, 0xFF, 0x00)?;
    ring.push_write(REG_SD_BYTE_CNT_H, 0xFF, 0x02)?;
    ring.push_write(REG_SD_BLOCK_CNT_L, 0xFF, (count & 0xFF) as u8)?;
    ring.push_write(REG_SD_BLOCK_CNT_H, 0xFF, ((count >> 8) & 0xFF) as u8)?;
    ring.push_write(REG_SD_CFG2, 0xFF, SD_CFG2_CALC_CRC7 | SD_CFG2_CHECK_CRC7 | SD_CFG2_RSP_LEN_6)?;
    ring.push_write(REG_DMA_CTL, 0x03, 0x01)?;
    let tm = if count == 1 { SD_TM_NORMAL_WRITE } else { SD_TM_AUTO_WRITE3 };
    ring.push_write(REG_SD_TRANSFER, 0xFF, SD_TRANSFER_START | tm)?;
    ring.push_check(REG_SD_TRANSFER, SD_TRANSFER_END | SD_TRANSFER_ERR, SD_TRANSFER_END)?;
    io.run_cmd_ring(&ring)?;
    io.run_dma(false, count * 512)?;
    Ok(())
}

/// Card identity + geometry produced by the SD bring-up sequence.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct CardInfo {
    pub sectors: u64,
    pub high_capacity: bool,
    pub rca: u16,
    pub wp_off: bool,
    pub name: [u8; 5],
}

/// Runs the SD Physical Layer start-up sequence (`CMD0`, `CMD8`, `ACMD41`, `CMD2`, `CMD3`, `CMD9`, `CMD7`, `CMD16`)
/// over any `RtsxIo` implementation.
pub fn sd_card_startup(io: &mut dyn RtsxIo, wp_off: bool) -> Result<CardInfo, ProtoErr> {
    // Power up SD card rail and enable 400 kHz 1-bit clock through controller indirect registers.
    haimr_write(io, REG_CARD_SHARE_MODE, 0x04)?;
    haimr_write(io, REG_CARD_PWR_CTL, 0x03)?;
    haimr_write(io, REG_CARD_CLK_EN, 0x04)?;
    haimr_write(io, REG_CARD_OE, 0x04)?;
    haimr_write(io, REG_SD_CFG1, 0x80)?;

    // CMD0: GO_IDLE_STATE
    send_sd_cmd(io, 0, 0, SD_CFG2_RSP_NONE)?;

    // CMD8: SEND_IF_COND (2.7-3.6 V, check pattern 0xAA). v1.x cards stay silent.
    let v2 = if send_sd_cmd(io, 8, 0x01AA, SD_CFG2_CALC_CRC7 | SD_CFG2_CHECK_CRC7 | SD_CFG2_RSP_LEN_6).is_ok() {
        let mut r7 = [0u8; 4];
        read_cmd_rsp_bytes(io, REG_SD_CMD1, &mut r7)?;
        decode_r7_echo(&r7, 0x01, 0xAA)
    } else {
        false
    };

    // ACMD41: SD_SEND_OP_COND until busy bit 31 is set.
    let want_ocr = 0x00FF_8000 | if v2 { 1 << 30 } else { 0 };
    let mut ocr_info: Option<OcrInfo> = None;
    for _ in 0..100 {
        send_sd_cmd(io, 55, 0, SD_CFG2_CALC_CRC7 | SD_CFG2_CHECK_CRC7 | SD_CFG2_RSP_LEN_6)?;
        send_sd_cmd(io, 41, want_ocr, SD_CFG2_CALC_CRC7 | SD_CFG2_NO_CHECK_CRC16 | SD_CFG2_RSP_LEN_6)?;
        let mut r3 = [0u8; 4];
        read_cmd_rsp_bytes(io, REG_SD_CMD1, &mut r3)?;
        if let Some(info) = decode_ocr(&r3) {
            if info.ready {
                ocr_info = Some(info);
                break;
            }
        }
        if io.past_deadline() {
            return Err(ProtoErr::Timeout);
        }
    }
    let ocr = ocr_info.ok_or(ProtoErr::Timeout)?;

    // CMD2: ALL_SEND_CID (17-byte R2 response placed in PPBUF_BASE2).
    send_sd_cmd(io, 2, 0, SD_CFG2_CALC_CRC7 | SD_CFG2_CHECK_CRC7 | SD_CFG2_RSP_LEN_17)?;
    let mut cid_raw = [0u8; 16];
    read_cmd_rsp_bytes(io, REG_PPBUF_BASE2, &mut cid_raw)?;
    let cid = decode_cid(&cid_raw).ok_or(ProtoErr::BadResponse)?;

    // CMD3: SEND_RELATIVE_ADDR (R6).
    send_sd_cmd(io, 3, 0, SD_CFG2_CALC_CRC7 | SD_CFG2_CHECK_CRC7 | SD_CFG2_RSP_LEN_6)?;
    let mut r6 = [0u8; 4];
    read_cmd_rsp_bytes(io, REG_SD_CMD1, &mut r6)?;
    let rca = decode_r6_rca(&r6)?;

    // CMD9: SEND_CSD (17-byte R2 response in PPBUF_BASE2).
    send_sd_cmd(io, 9, (rca as u32) << 16, SD_CFG2_CALC_CRC7 | SD_CFG2_CHECK_CRC7 | SD_CFG2_RSP_LEN_17)?;
    let mut csd_raw = [0u8; 16];
    read_cmd_rsp_bytes(io, REG_PPBUF_BASE2, &mut csd_raw)?;
    let csd = decode_csd(&csd_raw)?;

    // CMD7: SELECT_CARD.
    send_sd_cmd(io, 7, (rca as u32) << 16, SD_CFG2_CALC_CRC7 | SD_CFG2_CHECK_CRC7 | SD_CFG2_RSP_LEN_6)?;

    // CMD16: SET_BLOCKLEN = 512 for SDSC cards.
    if !ocr.ccs {
        send_sd_cmd(io, 16, 512, SD_CFG2_CALC_CRC7 | SD_CFG2_CHECK_CRC7 | SD_CFG2_RSP_LEN_6)?;
    }

    Ok(CardInfo {
        sectors: csd.sectors,
        high_capacity: ocr.ccs,
        rca,
        wp_off,
        name: cid.pnm,
    })
}

/// `A0-3` first-8-blocks single-block (`CMD17` / register FIFO) vs multi-block ring/DMA (`CMD18` / `HDBAR`)
/// cross-check. Returns `Ok(true)` when multi-block DMA matched single-block reads byte-for-byte,
/// or `Ok(false)` when multi-block DMA differed or failed (safe fallback to single-block reads).
pub fn verify_multi_vs_single(
    io: &mut dyn RtsxIo,
    sectors: u64,
    high_cap: bool,
) -> Result<bool, ProtoErr> {
    let k = 8usize.min(sectors as usize);
    if k <= 1 {
        return Ok(false);
    }
    let mut multi_buf = [0u8; 8 * 512];
    if read_sd_blocks(io, 0, high_cap, k, &mut multi_buf[..k * 512]).is_err() {
        return Ok(false);
    }
    let mut one = [0u8; 512];
    for b in 0..k {
        read_sd_single_fifo(io, b as u64, high_cap, &mut one)?;
        if multi_buf[b * 512..(b + 1) * 512] != one {
            return Ok(false);
        }
    }
    Ok(true)
}
