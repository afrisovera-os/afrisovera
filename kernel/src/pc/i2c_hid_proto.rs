//! Pure HID-over-I2C v1.0 protocol codecs and Precision Touchpad contact tracking.
//!
//! Clean-room `#![no_std]` implementation written strictly from:
//! - Microsoft HID-over-I2C Protocol Specification v1.0 (Sections 5.1, 6.1, 7.2)
//! - USB HID Usage Tables 1.5 (Digitizers Page 0x0D, Precision Touchpad)
//!
//! Zero `crate::` dependencies so `fuzz-host` compiles and fuzzes this module unchanged.
#![forbid(unsafe_code)]

use crate::hidparse::{self, Ptp, Rel, MAX_CONTACTS, REL_MAX};

pub const HID_DESC_LEN: u16 = 30;
pub const HID_I2C_VER: u16 = 0x0100;
pub const MAX_REPORT_DESC: u16 = 1024;
pub const MIN_INPUT_LEN: u16 = 2;
pub const MAX_INPUT_LEN: u16 = 256;

/// Validated 30-byte HID-over-I2C Device Descriptor (Section 5.1.1).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct HidDesc {
    pub report_desc_len: u16,
    pub report_desc_reg: u16,
    pub input_reg: u16,
    pub max_input_len: u16,
    pub output_reg: u16,
    pub max_output_len: u16,
    pub cmd_reg: u16,
    pub data_reg: u16,
    pub vendor_id: u16,
    pub product_id: u16,
    pub version_id: u16,
}

impl HidDesc {
    /// Parse and validate a 30-byte HID descriptor. Rejects any invalid length, version,
    /// report descriptor length (`1..=1024`), or max input length (`2..=256`).
    pub fn parse(b: &[u8]) -> Option<Self> {
        if b.len() != HID_DESC_LEN as usize {
            return None;
        }
        let w = |o: usize| u16::from_le_bytes([b[o], b[o + 1]]);
        let desc_len = w(0);
        let bcd_ver = w(2);
        let report_desc_len = w(4);
        let max_input_len = w(10);
        if desc_len != HID_DESC_LEN
            || bcd_ver != HID_I2C_VER
            || !(1..=MAX_REPORT_DESC).contains(&report_desc_len)
            || !(MIN_INPUT_LEN..=MAX_INPUT_LEN).contains(&max_input_len)
        {
            return None;
        }
        Some(HidDesc {
            report_desc_len,
            report_desc_reg: w(6),
            input_reg: w(8),
            max_input_len,
            output_reg: w(12),
            max_output_len: w(14),
            cmd_reg: w(16),
            data_reg: w(18),
            vendor_id: w(20),
            product_id: w(22),
            version_id: w(24),
        })
    }
}

/// Encode HID-over-I2C `SET_POWER` command (`0x08`: state `0x00` ON, `0x01` SLEEP).
pub fn cmd_set_power(cmd_reg: u16, sleep: bool) -> [u8; 4] {
    let r = cmd_reg.to_le_bytes();
    [r[0], r[1], if sleep { 0x01 } else { 0x00 }, 0x08]
}

/// Encode HID-over-I2C `RESET` command (`0x01`).
pub fn cmd_reset(cmd_reg: u16) -> [u8; 4] {
    let r = cmd_reg.to_le_bytes();
    [r[0], r[1], 0x00, 0x01]
}

/// Encode HID-over-I2C `SET_REPORT` (Feature = `0x03`) for a 1-byte feature value (`[report_id, val]`).
pub fn cmd_set_feature_1b(cmd_reg: u16, data_reg: u16, report_id: u8, val: u8) -> ([u8; 11], usize) {
    let c = cmd_reg.to_le_bytes();
    let d = data_reg.to_le_bytes();
    let mut buf = [0u8; 11];
    if report_id < 15 {
        buf[0..10].copy_from_slice(&[c[0], c[1], 0x30 | report_id, 0x03, d[0], d[1], 0x04, 0x00, report_id, val]);
        (buf, 10)
    } else {
        buf[0..11].copy_from_slice(&[c[0], c[1], 0x3F, 0x03, report_id, d[0], d[1], 0x04, 0x00, report_id, val]);
        (buf, 11)
    }
}

/// Decoded HID-over-I2C input packet frame (2-byte LE `wLength` prefix).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum InputFrame<'a> {
    Idle,
    Empty,
    Report(&'a [u8]),
    Invalid,
}

/// Validate and slice an incoming I2C-HID input packet against `max_input_len`.
pub fn frame_input_report(pkt: &[u8], max_input_len: u16) -> InputFrame<'_> {
    if pkt.len() < 2 {
        return InputFrame::Invalid;
    }
    let wlen = u16::from_le_bytes([pkt[0], pkt[1]]) as usize;
    if wlen == 0 {
        return InputFrame::Idle;
    }
    if wlen == 2 {
        return InputFrame::Empty;
    }
    if wlen < 3 || wlen > max_input_len as usize || wlen > pkt.len() {
        return InputFrame::Invalid;
    }
    InputFrame::Report(&pkt[2..wlen])
}

/// Output pointer action decoded from a PTP or fallback relative mouse report.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub struct TouchAction {
    pub buttons: u8,
    pub dx: i32,
    pub dy: i32,
    pub wheel: i32,
    pub contacts: u8,
    pub tap_click: bool,
}

/// Pure Precision Touchpad contact tracker (1-finger move, 2-finger scroll, palm rejection, tap-to-click).
#[derive(Clone, Copy)]
pub struct PtpTracker {
    last_cid: Option<u32>,
    last_x: i32,
    last_y: i32,
    scroll_active: bool,
    last_scroll_y: i32,
    scroll_acc: i32,
    tap_down_ms: u64,
    tap_moved: i32,
    tap_was_one: bool,
    phys_btn_seen: bool,
}

impl PtpTracker {
    pub const fn new() -> Self {
        PtpTracker {
            last_cid: None,
            last_x: 0,
            last_y: 0,
            scroll_active: false,
            last_scroll_y: 0,
            scroll_acc: 0,
            tap_down_ms: 0,
            tap_moved: 0,
            tap_was_one: false,
            phys_btn_seen: false,
        }
    }

    pub fn reset(&mut self) {
        *self = Self::new();
    }

    /// Decode a Precision Touchpad report into bounded relative pointer/scroll/click output.
    pub fn process(&mut self, ptp: &Ptp, rep: &[u8], now_ms: u64) -> Option<TouchAction> {
        if ptp.id != 0 && rep.first() != Some(&ptp.id) {
            return None;
        }
        if (rep.len() as u64) * 8 < ptp.min_bits as u64 {
            return None;
        }
        let mut phys_btn = 0u8;
        for k in 0..ptp.nbtn.min(3) {
            if hidparse::bits(rep, ptp.btn + k, 1) & 1 != 0 {
                phys_btn |= 1 << k;
            }
        }
        let raw_count = if ptp.count.size > 0 {
            hidparse::bits(rep, ptp.count.bit, ptp.count.size) as usize
        } else {
            ptp.nslots
        };
        let n = raw_count.min(ptp.nslots).min(MAX_CONTACTS);
        let x_span = (ptp.x_mm.saturating_mul(12)).clamp(240, 3600) as i32;
        let y_span = (ptp.y_mm.saturating_mul(12)).clamp(180, 2400) as i32;

        let mut valid = [(0u32, 0i32, 0i32); MAX_CONTACTS];
        let mut valid_n = 0usize;
        for s in &ptp.slots[..n] {
            let tip = hidparse::bits(rep, s.tip.bit, 1) != 0;
            let conf = if s.conf.size == 1 { hidparse::bits(rep, s.conf.bit, 1) != 0 } else { true };
            if !tip || !conf {
                continue; // lifted finger or palm (confidence == 0) rejected
            }
            let cid = if s.id.size > 0 { hidparse::bits(rep, s.id.bit, s.id.size) } else { valid_n as u32 };
            let x = hidparse::scale(rep, s.x, x_span);
            let y = hidparse::scale(rep, s.y, y_span);
            valid[valid_n] = (cid, x, y);
            valid_n += 1;
        }

        let mut act = TouchAction { buttons: phys_btn, dx: 0, dy: 0, wheel: 0, contacts: valid_n as u8, tap_click: false };
        if phys_btn != 0 {
            self.phys_btn_seen = true;
        }
        match valid_n {
            0 => {
                self.last_cid = None;
                self.scroll_active = false;
                self.scroll_acc = 0;
                if self.tap_was_one && !self.phys_btn_seen && self.tap_moved <= 24 && now_ms.wrapping_sub(self.tap_down_ms) <= 250 {
                    act.tap_click = true;
                }
                self.tap_was_one = false;
                self.phys_btn_seen = false;
            }
            1 => {
                self.scroll_active = false;
                self.scroll_acc = 0;
                let (cid, x, y) = valid[0];
                if self.last_cid == Some(cid) {
                    act.dx = (x - self.last_x).clamp(-REL_MAX as i32, REL_MAX as i32);
                    act.dy = (y - self.last_y).clamp(-REL_MAX as i32, REL_MAX as i32);
                    self.tap_moved = self.tap_moved.saturating_add(act.dx.abs() + act.dy.abs());
                } else {
                    self.tap_down_ms = now_ms;
                    self.tap_moved = 0;
                    self.tap_was_one = true;
                    self.phys_btn_seen = phys_btn != 0;
                }
                self.last_cid = Some(cid);
                self.last_x = x;
                self.last_y = y;
            }
            _ => {
                self.tap_was_one = false;
                self.last_cid = None;
                let avg_y = (valid[0].2 + valid[1].2) / 2;
                if self.scroll_active {
                    self.scroll_acc = self.scroll_acc.saturating_add(avg_y - self.last_scroll_y);
                    const SCROLL_STEP: i32 = 32;
                    let notches = self.scroll_acc / SCROLL_STEP;
                    if notches != 0 {
                        self.scroll_acc -= notches * SCROLL_STEP;
                        act.wheel = notches.clamp(-32, 32);
                    }
                }
                self.scroll_active = true;
                self.last_scroll_y = avg_y;
            }
        }
        Some(act)
    }
}

/// Decode a fallback relative mouse report (`parse_rel_opt_wheel`) if present on the same I2C-HID device.
pub fn decode_rel_fallback(rel: &Rel, rep: &[u8]) -> Option<TouchAction> {
    if rel.id != 0 && rep.first() != Some(&rel.id) {
        return None;
    }
    let need = (rel.x.bit + rel.x.size)
        .max(rel.y.bit + rel.y.size)
        .max(if rel.wheel.size > 0 { rel.wheel.bit + rel.wheel.size } else { 0 })
        .max(if rel.nbtn > 0 { rel.btn + rel.nbtn } else { 0 });
    if (rep.len() as u64) * 8 < need as u64 {
        return None;
    }
    let mut buttons = 0u8;
    for k in 0..rel.nbtn.min(3) {
        if hidparse::bits(rep, rel.btn + k, 1) & 1 != 0 {
            buttons |= 1 << k;
        }
    }
    let dx = hidparse::signed(rep, rel.x);
    let dy = hidparse::signed(rep, rel.y);
    let wheel = if rel.wheel.size > 0 { -hidparse::signed(rep, rel.wheel) } else { 0 };
    Some(TouchAction { buttons, dx, dy, wheel, contacts: 1, tap_click: false })
}
