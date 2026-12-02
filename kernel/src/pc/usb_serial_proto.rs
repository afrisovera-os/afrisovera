//! Pure `#![no_std]` `#![forbid(unsafe_code)]` Universal USB Serial protocol codecs (`W17-C`).
//!
//! Clean-room implementation written from:
//! - USB 2.0 / 3.2 Configuration, Interface, and Endpoint Descriptor binary layout;
//! - USB-IF CDC PSTN Subclass v1.2 (`SET_LINE_CODING 0x20`, `SET_CONTROL_LINE_STATE 0x22`);
//! - OpenBSD/FreeBSD ISC/BSD-licensed `uchcom(4)` (CH340/CH341), `uslcom(4)` (CP210x),
//!   and `uplcom(4)` (PL2303) register/control facts, plus FTDI AN232B-04/05 2-byte status prefix.
//!
//! Safety invariants enforced for `fuzz-host` (`usb_serial_proto`):
//! - Descriptor walk strictly rejects `bLength < 2` and enforces `MAX_DESCS = 64` (zero infinite loops).
//! - CDC-ACM serial matches only AT/standard PSTN protocols (`0x00`, `0x01..=0x06`), never `0xFF`,
//!   so RNDIS (`usb_class(2, 2, 0xFF)`) in `NET_BINDS` is never misbound as a serial port.

#![forbid(unsafe_code)]
#![allow(dead_code)]

/// Maximum descriptors inspected inside a single USB configuration tree.
pub const MAX_DESCS: usize = 64;

const USB_DESC_CONFIG: u8 = 2;
const USB_DESC_INTERFACE: u8 = 4;
const USB_DESC_ENDPOINT: u8 = 5;

/// Recognized USB-to-serial chip family.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum SerialKind {
    Ftdi,
    CdcAcm,
    Cp210x,
    Ch340,
    Pl2303,
}

impl SerialKind {
    pub const fn driver_label(self) -> &'static str {
        match self {
            SerialKind::Ftdi => "FTDI",
            SerialKind::CdcAcm => "CDC-ACM",
            SerialKind::Cp210x => "CP210x",
            SerialKind::Ch340 => "CH340",
            SerialKind::Pl2303 => "PL2303",
        }
    }
}

/// Matched serial chip metadata.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct ChipMatch {
    pub kind: SerialKind,
    pub name: &'static str,
    pub multiport: bool,
}

/// Extracted Bulk IN/OUT endpoint and interface numbers for configuring xHCI.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct SerialEndpoints {
    pub config_val: u8,
    pub comm_if: u8,
    pub data_if: u8,
    pub alt_setting: u8,
    pub ep_in: u8,
    pub mps_in: u16,
    pub ep_out: u8,
    pub mps_out: u16,
    pub is_cdc_split: bool,
}

/// Single USB EP0 SETUP packet plus optional short OUT payload (`<= 8` bytes).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct CtrlReq {
    pub bm_request_type: u8,
    pub b_request: u8,
    pub w_value: u16,
    pub w_index: u16,
    pub data: [u8; 8],
    pub data_len: u8,
}

impl CtrlReq {
    pub const fn empty() -> Self {
        Self { bm_request_type: 0, b_request: 0, w_value: 0, w_index: 0, data: [0; 8], data_len: 0 }
    }

    pub const fn no_data(bm_request_type: u8, b_request: u8, w_value: u16, w_index: u16) -> Self {
        Self { bm_request_type, b_request, w_value, w_index, data: [0; 8], data_len: 0 }
    }
}

/// Match curated USB-serial vendor/product IDs.
pub const fn classify_vid_pid(vid: u16, pid: u16) -> Option<ChipMatch> {
    match (vid, pid) {
        (0x0403, 0x6001) => Some(ChipMatch { kind: SerialKind::Ftdi, name: "FT232R/FT232BM", multiport: false }),
        (0x0403, 0x6010) => Some(ChipMatch { kind: SerialKind::Ftdi, name: "FT2232", multiport: true }),
        (0x0403, 0x6011) => Some(ChipMatch { kind: SerialKind::Ftdi, name: "FT4232", multiport: true }),
        (0x0403, 0x6014) => Some(ChipMatch { kind: SerialKind::Ftdi, name: "FT232H", multiport: false }),
        (0x0403, 0x6015) => Some(ChipMatch { kind: SerialKind::Ftdi, name: "FT-X", multiport: false }),
        (0x10C4, 0xEA60) => Some(ChipMatch { kind: SerialKind::Cp210x, name: "CP2102/CP210x", multiport: false }),
        (0x10C4, 0xEA70) => Some(ChipMatch { kind: SerialKind::Cp210x, name: "CP2105 Dual", multiport: true }),
        (0x10C4, 0xEA71) => Some(ChipMatch { kind: SerialKind::Cp210x, name: "CP2108 Quad", multiport: true }),
        (0x1A86, 0x7523) => Some(ChipMatch { kind: SerialKind::Ch340, name: "CH340", multiport: false }),
        (0x1A86, 0x5523) => Some(ChipMatch { kind: SerialKind::Ch340, name: "CH341", multiport: false }),
        (0x067B, 0x2303) => Some(ChipMatch { kind: SerialKind::Pl2303, name: "PL2303", multiport: false }),
        (0x067B, 0x23A3) => Some(ChipMatch { kind: SerialKind::Pl2303, name: "PL2303GC", multiport: false }),
        _ => None,
    }
}

/// Match either a curated VID:PID or a non-vendor CDC-ACM serial interface `(class, sub, proto)`.
/// Explicitly excludes `proto == 0xFF` (RNDIS) so `NET_BINDS` retains priority without overlap.
pub const fn classify_usb(class: u8, sub: u8, proto: u8, vid: u16, pid: u16) -> Option<ChipMatch> {
    if let Some(m) = classify_vid_pid(vid, pid) {
        return Some(m);
    }
    if class == 0x02 && sub == 0x02 && proto <= 0x06 {
        return Some(ChipMatch { kind: SerialKind::CdcAcm, name: "CDC-ACM Serial", multiport: false });
    }
    None
}

/// Parse a USB Configuration Descriptor tree for Bulk IN/OUT endpoints matching `kind`.
pub fn parse_config_desc(desc: &[u8], kind: SerialKind) -> Option<SerialEndpoints> {
    if desc.len() < 9 || desc[1] != USB_DESC_CONFIG {
        return None;
    }
    let total = (u16::from_le_bytes([desc[2], desc[3]]) as usize).min(desc.len());
    let config_val = desc[5];
    if config_val == 0 {
        return None;
    }

    let mut i = 0usize;
    let mut descs = 0usize;

    let mut have_comm = false;
    let mut comm_if = 0u8;
    let mut active_if = false;
    let mut cur_if = 0u8;
    let mut cur_alt = 0u8;
    let mut ein: Option<(u8, u16)> = None;
    let mut eout: Option<(u8, u16)> = None;
    let mut seen_vendor_if = false;

    while i + 2 <= total && descs < MAX_DESCS {
        descs += 1;
        let len = desc[i] as usize;
        if len < 2 || i + len > total {
            break;
        }
        match desc[i + 1] {
            USB_DESC_INTERFACE if len >= 9 => {
                // If we already collected both endpoints for a valid interface, return them.
                if let (Some((epi, mpsi)), Some((epo, mpso))) = (ein, eout) {
                    return Some(SerialEndpoints {
                        config_val,
                        comm_if: if have_comm { comm_if } else { cur_if },
                        data_if: cur_if,
                        alt_setting: cur_alt,
                        ep_in: epi,
                        mps_in: mpsi,
                        ep_out: epo,
                        mps_out: mpso,
                        is_cdc_split: kind == SerialKind::CdcAcm && have_comm && cur_if != comm_if,
                    });
                }
                let if_num = desc[i + 2];
                let alt = desc[i + 3];
                let cls = desc[i + 5];
                let sub = desc[i + 6];
                let proto = desc[i + 7];

                match kind {
                    SerialKind::CdcAcm => {
                        if cls == 0x02 && sub == 0x02 && proto <= 0x06 {
                            have_comm = true;
                            comm_if = if_num;
                            cur_if = if_num;
                            cur_alt = alt;
                            active_if = true;
                            ein = None;
                            eout = None;
                        } else if cls == 0x0A {
                            cur_if = if_num;
                            cur_alt = alt;
                            active_if = true;
                            ein = None;
                            eout = None;
                        } else {
                            active_if = false;
                        }
                    }
                    _ => {
                        if !seen_vendor_if {
                            seen_vendor_if = true;
                            cur_if = if_num;
                            cur_alt = alt;
                            active_if = true;
                            ein = None;
                            eout = None;
                        } else {
                            active_if = false;
                        }
                    }
                }
            }
            USB_DESC_ENDPOINT if active_if && len >= 7 => {
                let addr = desc[i + 2];
                let attrs = desc[i + 3];
                let raw_mps = u16::from_le_bytes([desc[i + 4], desc[i + 5]]) & 0x07FF;
                let ep_num = addr & 0x0F;
                if (attrs & 0x03) == 0x02 && ep_num != 0 {
                    let mps = raw_mps.clamp(8, 512);
                    if (addr & 0x80) != 0 {
                        if ein.is_none() {
                            ein = Some((ep_num, mps));
                        }
                    } else if eout.is_none() {
                        eout = Some((ep_num, mps));
                    }
                }
            }
            _ => {}
        }
        i += len;
    }

    if let (Some((epi, mpsi)), Some((epo, mpso))) = (ein, eout) {
        return Some(SerialEndpoints {
            config_val,
            comm_if: if have_comm { comm_if } else { cur_if },
            data_if: cur_if,
            alt_setting: cur_alt,
            ep_in: epi,
            mps_in: mpsi,
            ep_out: epo,
            mps_out: mpso,
            is_cdc_split: kind == SerialKind::CdcAcm && have_comm && cur_if != comm_if,
        });
    }
    None
}

/// Build the EP0 line-coding / handshake control requests (115200 baud, 8N1, DTR+RTS).
/// Returns the number of populated requests written into `out`.
pub fn line_setup_reqs(
    kind: SerialKind,
    eps: &SerialEndpoints,
    multiport: bool,
    out: &mut [CtrlReq; 8],
) -> usize {
    let baud_le = 115_200u32.to_le_bytes();
    match kind {
        SerialKind::Ftdi => {
            let idx = if multiport { (eps.comm_if as u16).saturating_add(1) } else { 0 };
            out[0] = CtrlReq::no_data(0x40, 0x00, 0x0000, idx); // SIO_RESET
            out[1] = CtrlReq::no_data(0x40, 0x01, 0x0303, idx); // SIO_SET_MODEM_CTRL (DTR+RTS)
            out[2] = CtrlReq::no_data(0x40, 0x02, 0x0000, idx); // SIO_SET_FLOW_CTRL (none)
            out[3] = CtrlReq::no_data(0x40, 0x03, 26, idx); // SIO_SET_BAUD_RATE (3MHz/26 = 115200)
            out[4] = CtrlReq::no_data(0x40, 0x04, 0x0008, idx); // SIO_SET_DATA (8N1)
            5
        }
        SerialKind::CdcAcm => {
            let mut n = 0;
            if eps.alt_setting != 0 {
                out[n] = CtrlReq::no_data(0x01, 0x0B, eps.alt_setting as u16, eps.data_if as u16); // SET_INTERFACE
                n += 1;
            }
            let mut lc = CtrlReq {
                bm_request_type: 0x21,
                b_request: 0x20, // SET_LINE_CODING
                w_value: 0,
                w_index: eps.comm_if as u16,
                data: [0; 8],
                data_len: 7,
            };
            lc.data[..4].copy_from_slice(&baud_le);
            lc.data[4] = 0; // 1 stop bit
            lc.data[5] = 0; // no parity
            lc.data[6] = 8; // 8 data bits
            out[n] = lc;
            out[n + 1] = CtrlReq::no_data(0x21, 0x22, 0x0003, eps.comm_if as u16); // SET_CONTROL_LINE_STATE DTR|RTS
            n + 2
        }
        SerialKind::Cp210x => {
            let idx = eps.comm_if as u16;
            out[0] = CtrlReq::no_data(0x41, 0x00, 0x0001, idx); // IFC_ENABLE = 1
            let mut br = CtrlReq {
                bm_request_type: 0x41,
                b_request: 0x1E, // SET_BAUDRATE
                w_value: 0,
                w_index: idx,
                data: [0; 8],
                data_len: 4,
            };
            br.data[..4].copy_from_slice(&baud_le);
            out[1] = br;
            out[2] = CtrlReq::no_data(0x41, 0x03, 0x0800, idx); // SET_LINE_CTL: 8N1
            out[3] = CtrlReq::no_data(0x41, 0x07, 0x0303, idx); // SET_MHS: DTR+RTS
            4
        }
        SerialKind::Ch340 => {
            // CH340/CH341 vendor initialization and 115200 8N1 setup (uchcom facts).
            out[0] = CtrlReq::no_data(0x40, 0xA1, 0x0000, 0x0000);
            out[1] = CtrlReq::no_data(0x40, 0x9A, 0x2518, 0x00C3); // LCR: 8N1 enable RX/TX
            out[2] = CtrlReq::no_data(0x40, 0x9A, 0x1312, 0xCC03); // Prescaler + divisor for 115200
            out[3] = CtrlReq::no_data(0x40, 0xA4, 0x009F, 0x0000); // Active-low DTR+RTS
            4
        }
        SerialKind::Pl2303 => {
            // PL2303: CDC PSTN line coding + modem control DTR|RTS (uplcom facts).
            let mut lc = CtrlReq {
                bm_request_type: 0x21,
                b_request: 0x20,
                w_value: 0,
                w_index: 0,
                data: [0; 8],
                data_len: 7,
            };
            lc.data[..4].copy_from_slice(&baud_le);
            lc.data[6] = 8;
            out[0] = lc;
            out[1] = CtrlReq::no_data(0x21, 0x22, 0x0003, 0);
            out[2] = CtrlReq::no_data(0x40, 0x01, 0x0000, 0);
            3
        }
    }
}

/// Extract clean serial payload bytes from a raw Bulk IN packet.
/// FTDI chips prepend 2 modem/line status bytes on every IN packet; other classes send raw bytes.
pub fn unframe_rx(kind: SerialKind, pkt: &[u8]) -> &[u8] {
    match kind {
        SerialKind::Ftdi => {
            if pkt.len() > 2 {
                &pkt[2..]
            } else {
                &[]
            }
        }
        SerialKind::CdcAcm | SerialKind::Cp210x | SerialKind::Ch340 | SerialKind::Pl2303 => pkt,
    }
}
