//! Pure Bluetooth LE HCI ACL and L2CAP framing (BT Slice 1a, UNIVERSAL_CLASS_DRIVERS_PLAN.md).
//!
//! Written clean-room from Bluetooth Core Specification Vol 4 Part E (HCI ACL Data Packets) and
//! Vol 3 Part A (L2CAP Basic Mode, fixed CIDs 0x0004 ATT, 0x0005 LE Signaling, 0x0006 SMP).
//! Zero `crate::` hardware dependencies and `#![forbid(unsafe_code)]`, so `fuzz-host` compiles
//! this file unchanged.
#![forbid(unsafe_code)]

/// Fixed L2CAP channel ID for Attribute Protocol (ATT).
pub const CID_ATT: u16 = 0x0004;
/// Fixed L2CAP channel ID for LE Signaling.
pub const CID_LE_SIG: u16 = 0x0005;
/// Fixed L2CAP channel ID for Security Manager Protocol (SMP).
pub const CID_SMP: u16 = 0x0006;

/// Maximum L2CAP SDU payload accepted or emitted (Core Spec LE basic mode, plan cap 512 B).
pub const MAX_SDU: usize = 512;

/// LE Signaling command codes (Core Spec Vol 3 Part A 4).
pub const LE_SIG_CMD_REJECT: u8 = 0x01;
pub const LE_SIG_CONN_PARAM_REQ: u8 = 0x12;
pub const LE_SIG_CONN_PARAM_RSP: u8 = 0x13;

/// SMP Pairing Failed code and "Pairing Not Supported" reason (Slice 1a).
pub const SMP_PAIRING_FAILED: u8 = 0x05;
pub const SMP_REASON_NOT_SUPPORTED: u8 = 0x05;

/// Reassembles HCI ACL fragments for one active connection handle into complete L2CAP SDUs.
pub struct Reasm {
    handle: u16,
    buf: [u8; MAX_SDU],
    got: usize,
    want: usize,
    cid: u16,
    active: bool,
    pub sdus: u64,
    pub dropped: u64,
}

impl Reasm {
    pub const fn new() -> Self {
        Self {
            handle: 0xFFFF,
            buf: [0; MAX_SDU],
            got: 0,
            want: 0,
            cid: 0,
            active: false,
            sdus: 0,
            dropped: 0,
        }
    }

    pub fn set_handle(&mut self, handle: u16) {
        self.handle = handle & 0x0FFF;
        self.active = false;
        self.got = 0;
        self.want = 0;
        self.cid = 0;
    }

    pub fn reset(&mut self) {
        self.handle = 0xFFFF;
        self.active = false;
        self.got = 0;
        self.want = 0;
        self.cid = 0;
    }

    /// Feed one HCI ACL Data Packet (`[handle_flags(2), data_len(2), payload..]`) from USB Bulk IN.
    /// Complete, bounds-checked L2CAP SDUs are passed to `on_sdu(cid, sdu)`.
    pub fn feed(&mut self, acl_pkt: &[u8], on_sdu: &mut dyn FnMut(u16, &[u8])) {
        if acl_pkt.len() < 4 {
            self.active = false;
            self.dropped += 1;
            return;
        }
        let hf = u16::from_le_bytes([acl_pkt[0], acl_pkt[1]]);
        let handle = hf & 0x0FFF;
        let pb = (hf >> 12) & 0x03;
        let bc = (hf >> 14) & 0x03;
        let dlen = u16::from_le_bytes([acl_pkt[2], acl_pkt[3]]) as usize;
        if bc != 0 || 4 + dlen != acl_pkt.len() || handle != self.handle {
            self.active = false;
            self.dropped += 1;
            return;
        }
        let payload = &acl_pkt[4..];
        match pb {
            0b00 | 0b10 => {
                if self.active {
                    self.active = false;
                    self.dropped += 1;
                }
                if payload.len() < 4 {
                    self.dropped += 1;
                    return;
                }
                let pdu_len = u16::from_le_bytes([payload[0], payload[1]]) as usize;
                let cid = u16::from_le_bytes([payload[2], payload[3]]);
                let body = &payload[4..];
                if pdu_len > MAX_SDU || body.len() > pdu_len {
                    self.dropped += 1;
                    return;
                }
                self.buf[..body.len()].copy_from_slice(body);
                self.got = body.len();
                self.want = pdu_len;
                self.cid = cid;
                if self.got == self.want {
                    self.sdus += 1;
                    on_sdu(cid, &self.buf[..self.want]);
                } else {
                    self.active = true;
                }
            }
            0b01 => {
                if !self.active || payload.is_empty() || self.got + payload.len() > self.want {
                    self.active = false;
                    self.dropped += 1;
                    return;
                }
                self.buf[self.got..self.got + payload.len()].copy_from_slice(payload);
                self.got += payload.len();
                if self.got == self.want {
                    self.active = false;
                    self.sdus += 1;
                    on_sdu(self.cid, &self.buf[..self.want]);
                }
            }
            _ => {
                self.active = false;
                self.dropped += 1;
            }
        }
    }
}

/// Encode a single L2CAP PDU (`pdu.len() <= MAX_SDU`) into one HCI ACL packet.
/// Returns total HCI ACL packet byte length, or None if out of bounds.
pub fn encode_acl(handle: u16, cid: u16, pdu: &[u8], out: &mut [u8]) -> Option<usize> {
    if pdu.len() > MAX_SDU || out.len() < 8 + pdu.len() {
        return None;
    }
    let hf = (handle & 0x0FFF) | (0b00 << 12);
    let acl_len = (4 + pdu.len()) as u16;
    let pdu_len = pdu.len() as u16;
    out[0..2].copy_from_slice(&hf.to_le_bytes());
    out[2..4].copy_from_slice(&acl_len.to_le_bytes());
    out[4..6].copy_from_slice(&pdu_len.to_le_bytes());
    out[6..8].copy_from_slice(&cid.to_le_bytes());
    out[8..8 + pdu.len()].copy_from_slice(pdu);
    Some(8 + pdu.len())
}

/// Fragment an L2CAP PDU into one or more HCI ACL packets respecting controller `acl_mtu` (>= 27).
pub fn fragment_acl(handle: u16, cid: u16, pdu: &[u8], acl_mtu: usize, mut emit: impl FnMut(&[u8]) -> bool) -> bool {
    if pdu.len() > MAX_SDU || acl_mtu < 8 {
        return false;
    }
    let mut pkt = [0u8; 4 + 4 + MAX_SDU];
    if 4 + pdu.len() <= acl_mtu {
        let Some(n) = encode_acl(handle, cid, pdu, &mut pkt) else { return false };
        return emit(&pkt[..n]);
    }
    let first_body = (acl_mtu - 4).min(pdu.len());
    let hf0 = handle & 0x0FFF;
    let acl_len0 = (4 + first_body) as u16;
    pkt[0..2].copy_from_slice(&hf0.to_le_bytes());
    pkt[2..4].copy_from_slice(&acl_len0.to_le_bytes());
    pkt[4..6].copy_from_slice(&(pdu.len() as u16).to_le_bytes());
    pkt[6..8].copy_from_slice(&cid.to_le_bytes());
    pkt[8..8 + first_body].copy_from_slice(&pdu[..first_body]);
    if !emit(&pkt[..8 + first_body]) {
        return false;
    }
    let mut off = first_body;
    while off < pdu.len() {
        let chunk = (pdu.len() - off).min(acl_mtu);
        let hf = (handle & 0x0FFF) | (0b01 << 12);
        pkt[0..2].copy_from_slice(&hf.to_le_bytes());
        pkt[2..4].copy_from_slice(&(chunk as u16).to_le_bytes());
        pkt[4..4 + chunk].copy_from_slice(&pdu[off..off + chunk]);
        if !emit(&pkt[..4 + chunk]) {
            return false;
        }
        off += chunk;
    }
    true
}

/// Handle an incoming L2CAP LE Signaling (`CID_LE_SIG`) SDU.
/// Returns Some(len) in `out` when a response SDU must be sent back on `CID_LE_SIG`.
pub fn handle_le_sig(sdu: &[u8], out: &mut [u8; 16]) -> Option<usize> {
    if sdu.len() < 4 {
        return None;
    }
    let code = sdu[0];
    let ident = sdu[1];
    let len = u16::from_le_bytes([sdu[2], sdu[3]]) as usize;
    if ident == 0 || 4 + len != sdu.len() {
        return None;
    }
    let data = &sdu[4..];
    match code {
        LE_SIG_CMD_REJECT => None,
        LE_SIG_CONN_PARAM_REQ if len == 8 => {
            let imin = u16::from_le_bytes([data[0], data[1]]);
            let imax = u16::from_le_bytes([data[2], data[3]]);
            let lat = u16::from_le_bytes([data[4], data[5]]);
            let tout = u16::from_le_bytes([data[6], data[7]]);
            let valid = (0x0006..=0x0C80).contains(&imin)
                && imax >= imin
                && imax <= 0x0C80
                && lat <= 0x01F3
                && (0x000A..=0x0C80).contains(&tout);
            let res: u16 = if valid { 0x0000 } else { 0x0001 };
            out[0] = LE_SIG_CONN_PARAM_RSP;
            out[1] = ident;
            out[2..4].copy_from_slice(&2u16.to_le_bytes());
            out[4..6].copy_from_slice(&res.to_le_bytes());
            Some(6)
        }
        _ => {
            out[0] = LE_SIG_CMD_REJECT;
            out[1] = ident;
            out[2..4].copy_from_slice(&2u16.to_le_bytes());
            out[4..6].copy_from_slice(&0u16.to_le_bytes()); // 0x0000 = Command not understood
            Some(6)
        }
    }
}

/// Handle an incoming SMP (`CID_SMP`) SDU in Slice 1a (no crypto/pairing yet).
/// Returns Some([0x05, 0x05]) Pairing Failed (Pairing Not Supported) unless already a Failure PDU.
pub fn handle_smp_slice1a(sdu: &[u8]) -> Option<[u8; 2]> {
    let &code = sdu.first()?;
    if code == SMP_PAIRING_FAILED {
        None
    } else {
        Some([SMP_PAIRING_FAILED, SMP_REASON_NOT_SUPPORTED])
    }
}
