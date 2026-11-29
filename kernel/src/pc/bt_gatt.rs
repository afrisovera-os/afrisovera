//! Pure Bluetooth ATT/GATT Client and HOGP Mouse Parser (BT Slice 1a, UNIVERSAL_CLASS_DRIVERS_PLAN.md).
//!
//! Written clean-room from Bluetooth Core Specification Vol 3 Part F (ATT), Vol 3 Part G (GATT),
//! and Bluetooth SIG HID over GATT Profile (HOGP) v1.0. Zero `crate::` hardware dependencies and
//! `#![forbid(unsafe_code)]`, so `fuzz-host` compiles this file unchanged.
#![forbid(unsafe_code)]

use crate::hidparse::{self, Rel, NOF};

pub const ATT_ERROR_RSP: u8 = 0x01;
pub const ATT_EXCHANGE_MTU_REQ: u8 = 0x02;
pub const ATT_EXCHANGE_MTU_RSP: u8 = 0x03;
pub const ATT_FIND_INFO_REQ: u8 = 0x04;
pub const ATT_FIND_INFO_RSP: u8 = 0x05;
pub const ATT_FIND_BY_TYPE_VALUE_REQ: u8 = 0x06;
pub const ATT_FIND_BY_TYPE_VALUE_RSP: u8 = 0x07;
pub const ATT_READ_BY_TYPE_REQ: u8 = 0x08;
pub const ATT_READ_BY_TYPE_RSP: u8 = 0x09;
pub const ATT_READ_REQ: u8 = 0x0A;
pub const ATT_READ_RSP: u8 = 0x0B;
pub const ATT_READ_BLOB_REQ: u8 = 0x0C;
pub const ATT_READ_BLOB_RSP: u8 = 0x0D;
pub const ATT_READ_MULTIPLE_REQ: u8 = 0x0E;
pub const ATT_READ_MULTIPLE_RSP: u8 = 0x0F;
pub const ATT_READ_BY_GROUP_TYPE_REQ: u8 = 0x10;
pub const ATT_READ_BY_GROUP_TYPE_RSP: u8 = 0x11;
pub const ATT_WRITE_REQ: u8 = 0x12;
pub const ATT_WRITE_RSP: u8 = 0x13;
pub const ATT_PREPARE_WRITE_REQ: u8 = 0x16;
pub const ATT_PREPARE_WRITE_RSP: u8 = 0x17;
pub const ATT_EXECUTE_WRITE_REQ: u8 = 0x18;
pub const ATT_EXECUTE_WRITE_RSP: u8 = 0x19;
pub const ATT_HANDLE_VALUE_NTF: u8 = 0x1B;
pub const ATT_HANDLE_VALUE_IND: u8 = 0x1D;
pub const ATT_HANDLE_VALUE_CFM: u8 = 0x1E;
pub const ATT_READ_MULTI_VAR_REQ: u8 = 0x20;
pub const ATT_READ_MULTI_VAR_RSP: u8 = 0x21;
pub const ATT_WRITE_CMD: u8 = 0x52;

pub const ATT_ERR_INVALID_PDU: u8 = 0x04;
pub const ATT_ERR_INSUFF_AUTH: u8 = 0x05;
pub const ATT_ERR_REQ_NOT_SUPPORTED: u8 = 0x06;
pub const ATT_ERR_ATTR_NOT_FOUND: u8 = 0x0A;
pub const ATT_ERR_INSUFF_ENC_KEY_SIZE: u8 = 0x0C;
pub const ATT_ERR_INSUFF_ENC: u8 = 0x0F;

pub const UUID_PRIMARY_SERVICE: u16 = 0x2800;
pub const UUID_CHARACTERISTIC: u16 = 0x2803;
pub const UUID_CCCD: u16 = 0x2902;
pub const UUID_REPORT_REF: u16 = 0x2908;
pub const UUID_HID_SERVICE: u16 = 0x1812;
pub const UUID_REPORT_MAP: u16 = 0x2A4B;
pub const UUID_REPORT: u16 = 0x2A4D;
pub const UUID_PROTOCOL_MODE: u16 = 0x2A4E;

pub const ATT_MIN_MTU: u16 = 23;
pub const ATT_MAX_MTU: u16 = 247;
pub const MAX_REPORT_MAP: usize = 1024;
pub const MAX_REPORTS: usize = 8;
pub const MAX_GATT_STEPS: u16 = 64;

/// A decoded ATT PDU with every length checked against the slice.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum AttPdu<'a> {
    ErrorRsp { req_op: u8, handle: u16, code: u8 },
    ExchangeMtuRsp { server_mtu: u16 },
    FindInfoRsp { format: u8, body: &'a [u8] },
    ReadByTypeRsp { item_len: u8, body: &'a [u8] },
    ReadRsp { value: &'a [u8] },
    ReadBlobRsp { part: &'a [u8] },
    ReadByGroupTypeRsp { item_len: u8, body: &'a [u8] },
    WriteRsp,
    Notification { handle: u16, value: &'a [u8] },
    Other(u8),
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum AttBad {
    Empty,
    Short,
    BadFormat,
}

/// True only for ATT response opcodes (never peer requests, notifications, or indications).
pub const fn is_att_response(op: u8) -> bool {
    matches!(
        op,
        ATT_ERROR_RSP
            | ATT_EXCHANGE_MTU_RSP
            | ATT_FIND_INFO_RSP
            | ATT_FIND_BY_TYPE_VALUE_RSP
            | ATT_READ_BY_TYPE_RSP
            | ATT_READ_RSP
            | ATT_READ_BLOB_RSP
            | ATT_READ_MULTIPLE_RSP
            | ATT_READ_BY_GROUP_TYPE_RSP
            | ATT_WRITE_RSP
            | ATT_PREPARE_WRITE_RSP
            | ATT_EXECUTE_WRITE_RSP
            | ATT_READ_MULTI_VAR_RSP
    )
}

/// Build a non-blocking ATT server/confirmation reply for peer-initiated ATT PDUs:
/// `0x1D` Indication -> `0x1E` Confirmation; `0x02` Exchange MTU Req -> `0x03` Exchange MTU Rsp;
/// other peer ATT client requests -> `0x01` Error Response (`0x06` Request Not Supported).
pub fn peer_att_reply(pdu: &[u8], out: &mut [u8; 8]) -> Option<usize> {
    let &op = pdu.first()?;
    match op {
        ATT_HANDLE_VALUE_IND => {
            if pdu.len() < 3 {
                return None;
            }
            out[0] = ATT_HANDLE_VALUE_CFM;
            Some(1)
        }
        ATT_EXCHANGE_MTU_REQ => {
            if pdu.len() == 3 {
                out[0] = ATT_EXCHANGE_MTU_RSP;
                out[1..3].copy_from_slice(&ATT_MAX_MTU.to_le_bytes());
                Some(3)
            } else {
                out[0] = ATT_ERROR_RSP;
                out[1] = op;
                out[2] = 0;
                out[3] = 0;
                out[4] = ATT_ERR_INVALID_PDU;
                Some(5)
            }
        }
        ATT_FIND_INFO_REQ
        | ATT_FIND_BY_TYPE_VALUE_REQ
        | ATT_READ_BY_TYPE_REQ
        | ATT_READ_REQ
        | ATT_READ_BLOB_REQ
        | ATT_READ_MULTIPLE_REQ
        | ATT_READ_BY_GROUP_TYPE_REQ
        | ATT_WRITE_REQ
        | ATT_PREPARE_WRITE_REQ
        | ATT_EXECUTE_WRITE_REQ
        | ATT_READ_MULTI_VAR_REQ => {
            out[0] = ATT_ERROR_RSP;
            out[1] = op;
            out[2] = 0;
            out[3] = 0;
            out[4] = ATT_ERR_REQ_NOT_SUPPORTED;
            Some(5)
        }
        _ => None,
    }
}

/// Parse one ATT PDU from an L2CAP `CID_ATT` SDU.
pub fn parse_att(pdu: &[u8]) -> Result<AttPdu<'_>, AttBad> {
    let &op = pdu.first().ok_or(AttBad::Empty)?;
    Ok(match op {
        ATT_ERROR_RSP => {
            if pdu.len() != 5 {
                return Err(AttBad::Short);
            }
            AttPdu::ErrorRsp {
                req_op: pdu[1],
                handle: u16::from_le_bytes([pdu[2], pdu[3]]),
                code: pdu[4],
            }
        }
        ATT_EXCHANGE_MTU_RSP => {
            if pdu.len() != 3 {
                return Err(AttBad::Short);
            }
            AttPdu::ExchangeMtuRsp { server_mtu: u16::from_le_bytes([pdu[1], pdu[2]]) }
        }
        ATT_FIND_INFO_RSP => {
            if pdu.len() < 2 {
                return Err(AttBad::Short);
            }
            let fmt = pdu[1];
            let stride = match fmt {
                1 => 4usize,
                2 => 18usize,
                _ => return Err(AttBad::BadFormat),
            };
            let body = &pdu[2..];
            if body.is_empty() || body.len() % stride != 0 {
                return Err(AttBad::BadFormat);
            }
            AttPdu::FindInfoRsp { format: fmt, body }
        }
        ATT_READ_BY_TYPE_RSP => {
            if pdu.len() < 2 {
                return Err(AttBad::Short);
            }
            let ilen = pdu[1] as usize;
            let body = &pdu[2..];
            if ilen < 3 || body.is_empty() || body.len() % ilen != 0 {
                return Err(AttBad::BadFormat);
            }
            AttPdu::ReadByTypeRsp { item_len: pdu[1], body }
        }
        ATT_READ_RSP => AttPdu::ReadRsp { value: &pdu[1..] },
        ATT_READ_BLOB_RSP => AttPdu::ReadBlobRsp { part: &pdu[1..] },
        ATT_READ_BY_GROUP_TYPE_RSP => {
            if pdu.len() < 2 {
                return Err(AttBad::Short);
            }
            let ilen = pdu[1] as usize;
            let body = &pdu[2..];
            if ilen < 6 || body.is_empty() || body.len() % ilen != 0 {
                return Err(AttBad::BadFormat);
            }
            AttPdu::ReadByGroupTypeRsp { item_len: pdu[1], body }
        }
        ATT_WRITE_RSP => {
            if pdu.len() != 1 {
                return Err(AttBad::BadFormat);
            }
            AttPdu::WriteRsp
        }
        ATT_HANDLE_VALUE_NTF => {
            if pdu.len() < 3 {
                return Err(AttBad::Short);
            }
            AttPdu::Notification {
                handle: u16::from_le_bytes([pdu[1], pdu[2]]),
                value: &pdu[3..],
            }
        }
        _ => AttPdu::Other(op),
    })
}

#[derive(Clone, Copy)]
pub struct ReportSlot {
    pub decl_handle: u16,
    pub val_handle: u16,
    pub end_handle: u16,
    pub props: u8,
    pub cccd_handle: u16,
    pub ref_handle: u16,
    pub report_id: u8,
    pub report_type: u8,
}

const EMPTY_REPORT: ReportSlot = ReportSlot {
    decl_handle: 0,
    val_handle: 0,
    end_handle: 0,
    props: 0,
    cccd_handle: 0,
    ref_handle: 0,
    report_id: 0,
    report_type: 0,
};

/// Immutable snapshot shared safely with the timer IRQ once HOGP descriptors are ready.
#[derive(Clone, Copy)]
pub struct HogpMap {
    pub rel: Rel,
    pub handles: [(u16, u8); MAX_REPORTS], // (val_handle, report_id) for Input reports
    pub count: usize,
}

impl HogpMap {
    pub const EMPTY: Self = Self {
        rel: Rel { id: 0, x: NOF, y: NOF, wheel: NOF, btn: 0, nbtn: 0 },
        handles: [(0, 0); MAX_REPORTS],
        count: 0,
    };
}

/// Decoded relative mouse event from one `ATT_HANDLE_VALUE_NTF`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct MouseDelta {
    pub buttons: u8,
    pub dx: i32,
    pub dy: i32,
    pub wheel: i32,
}

/// Decode an incoming `ATT_HANDLE_VALUE_NTF` (`handle`, `value`) using a verified `HogpMap`.
pub fn decode_notification(map: &HogpMap, handle: u16, value: &[u8]) -> Option<MouseDelta> {
    let (_, report_id) = map.handles[..map.count.min(MAX_REPORTS)].iter().copied().find(|&(h, _)| h == handle)?;
    let rel = map.rel;
    if rel.x.size == 0 || rel.y.size == 0 {
        return None;
    }
    let mut buf = [0u8; 65];
    let n = value.len().min(64);
    let len = if report_id != 0 {
        buf[0] = report_id;
        buf[1..1 + n].copy_from_slice(&value[..n]);
        1 + n
    } else {
        buf[..n].copy_from_slice(&value[..n]);
        n
    };
    let r = &buf[..len];
    if rel.id != 0 && r.first() != Some(&rel.id) {
        return None;
    }
    let need_bits = (rel.x.bit + rel.x.size)
        .max(rel.y.bit + rel.y.size)
        .max(rel.wheel.bit + rel.wheel.size)
        .max(if rel.nbtn > 0 { rel.btn + rel.nbtn } else { 0 });
    if (r.len() as u32) * 8 < need_bits {
        return None;
    }
    let mut buttons = 0u8;
    for k in 0..rel.nbtn.min(3) {
        buttons |= (hidparse::bits(r, rel.btn + k, 1) as u8) << k;
    }
    let dx = hidparse::signed(r, rel.x);
    let dy = hidparse::signed(r, rel.y);
    let wheel = if rel.wheel.size != 0 {
        hidparse::signed(r, rel.wheel).clamp(-127, 127)
    } else {
        0
    };
    Some(MouseDelta { buttons, dx, dy, wheel })
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Phase {
    Idle,
    Mtu,
    DiscoverSvc(u16),
    DiscoverChars(u16),
    ReadReportMap,
    ReadReportMapBlob,
    FindDescs(usize, u16),
    ReadReportRef(usize),
    SetProtoMode,
    EnableCccd(usize),
    Ready,
    Failed,
}

/// Output action requested by `HogpClient`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Action {
    /// Send `len` bytes from `tx_out[..len]` and wait for an ATT response.
    SendReq(usize),
    /// Send `len` bytes from `tx_out[..len]` (`Write Command`, no response expected), then advance immediately.
    SendCmd(usize),
    /// Discovery finished cleanly; HOGP map is ready.
    Ready,
    /// Discovery failed with a plain-words reason.
    Failed(&'static str),
}

/// Deterministic, zero-heap GATT HID-over-GATT (HOGP) mouse client state machine.
pub struct HogpClient {
    phase: Phase,
    steps: u16,
    pub mtu: u16,
    svc_start: u16,
    svc_end: u16,
    proto_mode: Option<(u16, u8)>,
    report_map_handle: u16,
    report_map: [u8; MAX_REPORT_MAP],
    report_map_len: usize,
    reports: [ReportSlot; MAX_REPORTS],
    n_reports: usize,
    prev_char_end_idx: Option<usize>,
    rel: Option<Rel>,
}

impl HogpClient {
    pub const fn new() -> Self {
        Self {
            phase: Phase::Idle,
            steps: 0,
            mtu: ATT_MIN_MTU,
            svc_start: 0,
            svc_end: 0,
            proto_mode: None,
            report_map_handle: 0,
            report_map: [0; MAX_REPORT_MAP],
            report_map_len: 0,
            reports: [EMPTY_REPORT; MAX_REPORTS],
            n_reports: 0,
            prev_char_end_idx: None,
            rel: None,
        }
    }

    pub fn is_ready(&self) -> bool {
        self.phase == Phase::Ready
    }

    pub fn rel(&self) -> Option<Rel> {
        self.rel
    }

    /// Build the immutable `HogpMap` snapshot for IRQ notification dispatch once descriptors are read.
    pub fn hogp_map(&self) -> Option<HogpMap> {
        let rel = self.rel?;
        let mut map = HogpMap::EMPTY;
        map.rel = rel;
        for r in &self.reports[..self.n_reports] {
            if r.report_type == 1 && r.report_id == rel.id && r.val_handle != 0 && map.count < MAX_REPORTS {
                map.handles[map.count] = (r.val_handle, r.report_id);
                map.count += 1;
            }
        }
        if map.count == 0 {
            None
        } else {
            Some(map)
        }
    }

    /// True once Report Map, Report Reference descriptors, and Protocol Mode are ready and we are entering CCCD enable.
    pub fn ready_for_notifications(&self) -> bool {
        matches!(self.phase, Phase::EnableCccd(_) | Phase::Ready) && self.rel.is_some()
    }

    /// Start GATT HOGP discovery by emitting `ATT_EXCHANGE_MTU_REQ`.
    pub fn start(&mut self, out: &mut [u8; 32]) -> Action {
        self.phase = Phase::Mtu;
        self.steps = 1;
        out[0] = ATT_EXCHANGE_MTU_REQ;
        out[1..3].copy_from_slice(&ATT_MAX_MTU.to_le_bytes());
        Action::SendReq(3)
    }

    fn fail(&mut self, msg: &'static str) -> Action {
        self.phase = Phase::Failed;
        Action::Failed(msg)
    }

    fn emit_read_by_group(start: u16, end: u16, uuid16: u16, out: &mut [u8; 32]) -> Action {
        out[0] = ATT_READ_BY_GROUP_TYPE_REQ;
        out[1..3].copy_from_slice(&start.to_le_bytes());
        out[3..5].copy_from_slice(&end.to_le_bytes());
        out[5..7].copy_from_slice(&uuid16.to_le_bytes());
        Action::SendReq(7)
    }

    fn emit_read_by_type(start: u16, end: u16, uuid16: u16, out: &mut [u8; 32]) -> Action {
        out[0] = ATT_READ_BY_TYPE_REQ;
        out[1..3].copy_from_slice(&start.to_le_bytes());
        out[3..5].copy_from_slice(&end.to_le_bytes());
        out[5..7].copy_from_slice(&uuid16.to_le_bytes());
        Action::SendReq(7)
    }

    fn emit_find_info(start: u16, end: u16, out: &mut [u8; 32]) -> Action {
        out[0] = ATT_FIND_INFO_REQ;
        out[1..3].copy_from_slice(&start.to_le_bytes());
        out[3..5].copy_from_slice(&end.to_le_bytes());
        Action::SendReq(5)
    }

    fn emit_read(handle: u16, out: &mut [u8; 32]) -> Action {
        out[0] = ATT_READ_REQ;
        out[1..3].copy_from_slice(&handle.to_le_bytes());
        Action::SendReq(3)
    }

    fn emit_read_blob(handle: u16, off: u16, out: &mut [u8; 32]) -> Action {
        out[0] = ATT_READ_BLOB_REQ;
        out[1..3].copy_from_slice(&handle.to_le_bytes());
        out[3..5].copy_from_slice(&off.to_le_bytes());
        Action::SendReq(5)
    }

    fn emit_write_req(handle: u16, val: &[u8], out: &mut [u8; 32]) -> Action {
        let n = val.len().min(29);
        out[0] = ATT_WRITE_REQ;
        out[1..3].copy_from_slice(&handle.to_le_bytes());
        out[3..3 + n].copy_from_slice(&val[..n]);
        Action::SendReq(3 + n)
    }

    fn begin_chars(&mut self, out: &mut [u8; 32]) -> Action {
        self.phase = Phase::DiscoverChars(self.svc_start);
        Self::emit_read_by_type(self.svc_start, self.svc_end, UUID_CHARACTERISTIC, out)
    }

    fn begin_report_map(&mut self, out: &mut [u8; 32]) -> Action {
        if self.report_map_handle == 0 || self.n_reports == 0 {
            return self.fail("HID service is missing Report Map or Report characteristic");
        }
        self.phase = Phase::ReadReportMap;
        Self::emit_read(self.report_map_handle, out)
    }

    fn finish_report_map(&mut self, out: &mut [u8; 32]) -> Action {
        let Some(rel) = hidparse::parse_rel_opt_wheel(&self.report_map[..self.report_map_len]) else {
            return self.fail("HID report map has no relative X/Y mouse");
        };
        self.rel = Some(rel);
        self.advance_find_descs(0, out)
    }

    fn advance_find_descs(&mut self, mut idx: usize, out: &mut [u8; 32]) -> Action {
        while idx < self.n_reports {
            let r = self.reports[idx];
            if r.val_handle < r.end_handle {
                let start = r.val_handle + 1;
                self.phase = Phase::FindDescs(idx, start);
                return Self::emit_find_info(start, r.end_handle, out);
            }
            idx += 1;
        }
        self.advance_read_ref(0, out)
    }

    fn advance_read_ref(&mut self, mut idx: usize, out: &mut [u8; 32]) -> Action {
        while idx < self.n_reports {
            if self.reports[idx].ref_handle != 0 {
                self.phase = Phase::ReadReportRef(idx);
                return Self::emit_read(self.reports[idx].ref_handle, out);
            } else if self.rel.map_or(false, |rel| rel.id == 0) && (self.reports[idx].props & 0x10 != 0) {
                self.reports[idx].report_type = 1;
            }
            idx += 1;
        }
        self.begin_proto_mode(out)
    }

    fn begin_proto_mode(&mut self, out: &mut [u8; 32]) -> Action {
        if let Some((h, props)) = self.proto_mode {
            if props & 0x08 != 0 {
                self.phase = Phase::SetProtoMode;
                return Self::emit_write_req(h, &[0x01], out);
            } else if props & 0x04 != 0 {
                self.phase = Phase::EnableCccd(0);
                out[0] = ATT_WRITE_CMD;
                out[1..3].copy_from_slice(&h.to_le_bytes());
                out[3] = 0x01;
                return Action::SendCmd(4);
            }
        }
        self.advance_enable_cccd(0, out)
    }

    /// Continue after sending an `Action::SendCmd` (Write Command without response).
    pub fn advance(&mut self, out: &mut [u8; 32]) -> Action {
        match self.phase {
            Phase::EnableCccd(idx) => self.advance_enable_cccd(idx, out),
            _ => self.fail("unexpected GATT advance state"),
        }
    }

    fn advance_enable_cccd(&mut self, mut idx: usize, out: &mut [u8; 32]) -> Action {
        let Some(rel) = self.rel else {
            return self.fail("no HOGP input report handle found");
        };
        while idx < self.n_reports {
            let r = self.reports[idx];
            if r.report_type == 1 && r.report_id == rel.id && r.cccd_handle != 0 {
                self.phase = Phase::EnableCccd(idx);
                return Self::emit_write_req(r.cccd_handle, &[0x01, 0x00], out);
            }
            idx += 1;
        }
        if self.hogp_map().is_none() {
            return self.fail("no HOGP input report handle found");
        }
        self.phase = Phase::Ready;
        Action::Ready
    }

    /// Process one incoming ATT response SDU (`CID_ATT`) and produce the next request or terminal verdict.
    pub fn on_att(&mut self, pdu: &[u8], out: &mut [u8; 32]) -> Action {
        if self.steps >= MAX_GATT_STEPS {
            return self.fail("GATT discovery exceeded step limit");
        }
        self.steps += 1;
        let Ok(msg) = parse_att(pdu) else {
            return self.fail("malformed ATT response");
        };
        if let AttPdu::ErrorRsp { code, .. } = msg {
            if matches!(code, ATT_ERR_INSUFF_AUTH | ATT_ERR_INSUFF_ENC_KEY_SIZE | ATT_ERR_INSUFF_ENC) {
                return self.fail("this BLE mouse requires encrypted pairing, awaiting BT Slice 1b");
            }
        }
        match (self.phase, msg) {
            (Phase::Mtu, AttPdu::ExchangeMtuRsp { server_mtu }) => {
                self.mtu = server_mtu.clamp(ATT_MIN_MTU, ATT_MAX_MTU);
                self.phase = Phase::DiscoverSvc(0x0001);
                Self::emit_read_by_group(0x0001, 0xFFFF, UUID_PRIMARY_SERVICE, out)
            }
            (Phase::Mtu, AttPdu::ErrorRsp { .. }) => {
                self.mtu = ATT_MIN_MTU;
                self.phase = Phase::DiscoverSvc(0x0001);
                Self::emit_read_by_group(0x0001, 0xFFFF, UUID_PRIMARY_SERVICE, out)
            }
            (Phase::DiscoverSvc(cursor), AttPdu::ReadByGroupTypeRsp { item_len, body }) => {
                let ilen = item_len as usize;
                let mut last_end = 0u16;
                for item in body.chunks_exact(ilen) {
                    let start = u16::from_le_bytes([item[0], item[1]]);
                    let end = u16::from_le_bytes([item[2], item[3]]);
                    if start == 0 || end < start || start < cursor {
                        return self.fail("invalid GATT service handle range");
                    }
                    last_end = end;
                    if ilen == 6 && u16::from_le_bytes([item[4], item[5]]) == UUID_HID_SERVICE {
                        self.svc_start = start;
                        self.svc_end = end;
                        return self.begin_chars(out);
                    }
                }
                if last_end == 0xFFFF || last_end < cursor {
                    return self.fail("no HID service (0x1812) found");
                }
                let next = last_end + 1;
                self.phase = Phase::DiscoverSvc(next);
                Self::emit_read_by_group(next, 0xFFFF, UUID_PRIMARY_SERVICE, out)
            }
            (Phase::DiscoverSvc(_), AttPdu::ErrorRsp { code: ATT_ERR_ATTR_NOT_FOUND, .. }) => {
                self.fail("no HID service (0x1812) found")
            }
            (Phase::DiscoverChars(cursor), AttPdu::ReadByTypeRsp { item_len, body }) => {
                let ilen = item_len as usize;
                if ilen < 7 {
                    return self.fail("invalid characteristic declaration length");
                }
                let mut last_decl = 0u16;
                for item in body.chunks_exact(ilen) {
                    let decl = u16::from_le_bytes([item[0], item[1]]);
                    let props = item[2];
                    let val = u16::from_le_bytes([item[3], item[4]]);
                    if decl < cursor || decl > self.svc_end || val <= decl || val > self.svc_end {
                        return self.fail("invalid GATT characteristic handle");
                    }
                    if let Some(prev) = self.prev_char_end_idx.take() {
                        self.reports[prev].end_handle = (decl - 1).min(self.svc_end);
                    }
                    last_decl = decl;
                    if ilen == 7 {
                        let uuid = u16::from_le_bytes([item[5], item[6]]);
                        match uuid {
                            UUID_PROTOCOL_MODE if self.proto_mode.is_none() => {
                                self.proto_mode = Some((val, props));
                            }
                            UUID_REPORT_MAP if self.report_map_handle == 0 => {
                                self.report_map_handle = val;
                            }
                            UUID_REPORT if self.n_reports < MAX_REPORTS => {
                                let idx = self.n_reports;
                                self.reports[idx] = ReportSlot {
                                    decl_handle: decl,
                                    val_handle: val,
                                    end_handle: self.svc_end,
                                    props,
                                    ..EMPTY_REPORT
                                };
                                self.prev_char_end_idx = Some(idx);
                                self.n_reports += 1;
                            }
                            _ => {}
                        }
                    }
                }
                if last_decl >= self.svc_end || last_decl < cursor {
                    return self.begin_report_map(out);
                }
                let next = last_decl + 1;
                self.phase = Phase::DiscoverChars(next);
                Self::emit_read_by_type(next, self.svc_end, UUID_CHARACTERISTIC, out)
            }
            (Phase::DiscoverChars(_), AttPdu::ErrorRsp { code: ATT_ERR_ATTR_NOT_FOUND, .. }) => {
                self.begin_report_map(out)
            }
            (Phase::ReadReportMap, AttPdu::ReadRsp { value }) => {
                let take = value.len().min(MAX_REPORT_MAP - self.report_map_len);
                self.report_map[self.report_map_len..self.report_map_len + take].copy_from_slice(&value[..take]);
                self.report_map_len += take;
                if value.len() >= (self.mtu as usize).saturating_sub(1) && self.report_map_len < MAX_REPORT_MAP {
                    self.phase = Phase::ReadReportMapBlob;
                    Self::emit_read_blob(self.report_map_handle, self.report_map_len as u16, out)
                } else {
                    self.finish_report_map(out)
                }
            }
            (Phase::ReadReportMapBlob, AttPdu::ReadBlobRsp { part }) => {
                if part.is_empty() {
                    return self.finish_report_map(out);
                }
                let take = part.len().min(MAX_REPORT_MAP - self.report_map_len);
                self.report_map[self.report_map_len..self.report_map_len + take].copy_from_slice(&part[..take]);
                self.report_map_len += take;
                if part.len() < (self.mtu as usize).saturating_sub(1) || self.report_map_len >= MAX_REPORT_MAP {
                    self.finish_report_map(out)
                } else {
                    Self::emit_read_blob(self.report_map_handle, self.report_map_len as u16, out)
                }
            }
            (Phase::ReadReportMapBlob, AttPdu::ErrorRsp { code: 0x07 | 0x0B, .. }) if self.report_map_len > 0 => {
                self.finish_report_map(out)
            }
            (Phase::FindDescs(idx, cursor), AttPdu::FindInfoRsp { format, body }) => {
                let stride = if format == 1 { 4 } else { 18 };
                let end_h = self.reports[idx].end_handle;
                let mut last_h = 0u16;
                for item in body.chunks_exact(stride) {
                    let h = u16::from_le_bytes([item[0], item[1]]);
                    if h < cursor || h > end_h {
                        return self.fail("invalid GATT descriptor handle");
                    }
                    last_h = h;
                    if format == 1 {
                        let uuid = u16::from_le_bytes([item[2], item[3]]);
                        if uuid == UUID_CCCD && self.reports[idx].cccd_handle == 0 {
                            self.reports[idx].cccd_handle = h;
                        } else if uuid == UUID_REPORT_REF && self.reports[idx].ref_handle == 0 {
                            self.reports[idx].ref_handle = h;
                        }
                    }
                }
                if last_h >= end_h || last_h < cursor {
                    self.advance_find_descs(idx + 1, out)
                } else {
                    let next = last_h + 1;
                    self.phase = Phase::FindDescs(idx, next);
                    Self::emit_find_info(next, end_h, out)
                }
            }
            (Phase::FindDescs(idx, _), AttPdu::ErrorRsp { code: ATT_ERR_ATTR_NOT_FOUND, .. }) => {
                self.advance_find_descs(idx + 1, out)
            }
            (Phase::ReadReportRef(idx), AttPdu::ReadRsp { value }) => {
                if value.len() >= 2 {
                    self.reports[idx].report_id = value[0];
                    self.reports[idx].report_type = value[1];
                }
                self.advance_read_ref(idx + 1, out)
            }
            (Phase::ReadReportRef(idx), AttPdu::ErrorRsp { .. }) => {
                self.advance_read_ref(idx + 1, out)
            }
            (Phase::SetProtoMode, AttPdu::WriteRsp) | (Phase::SetProtoMode, AttPdu::ErrorRsp { .. }) => {
                self.advance_enable_cccd(0, out)
            }
            (Phase::EnableCccd(idx), AttPdu::WriteRsp) => {
                self.advance_enable_cccd(idx + 1, out)
            }
            (_, AttPdu::ErrorRsp { .. }) => self.fail("peer rejected GATT request"),
            _ => self.fail("unexpected ATT response for current GATT phase"),
        }
    }
}
