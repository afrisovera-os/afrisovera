//! The panel's EDID, and the desk's scale chosen from it (docs/design/afriui.md section 29, slice 2, with the
//! architect's conditions of 15 Nov 2026).
//!
//! EDID is untrusted input from the panel, through the firmware. Only the 128-byte base block is ever looked at, and
//! only its size fields: it counts when its 8-byte header is right and its 128 bytes sum to 0 (mod 256); the
//! physical size comes from the first detailed timing descriptor (millimetres), else from bytes 21 and 22
//! (centimetres); a size giving under 60 or over 400 pixels an inch is unknown. Pure functions, no unsafe, no state:
//! compiled unchanged into fuzz-host (the `edid` target and its table).

/// The base block: nothing past it is read.
pub const BLOCK: usize = 128;
const HEADER: [u8; 8] = [0x00, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0x00];
/// Pixels an inch that count; outside them the size is not believed.
pub const PPI_MIN: u32 = 60;
pub const PPI_MAX: u32 = 400;

/// What a block says.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Edid {
    /// No block, or under 128 bytes.
    None,
    BadHeader,
    BadSum,
    /// A good block with no physical size (0 in both places).
    NoSize,
    /// The image's width and height in millimetres.
    Size(u32, u32),
}

/// Read a base block. Only `b[..BLOCK]` is touched; a shorter slice is `None`.
pub fn parse(b: &[u8]) -> Edid {
    if b.len() < BLOCK {
        return Edid::None;
    }
    let b = &b[..BLOCK];
    if b[..8] != HEADER {
        return Edid::BadHeader;
    }
    if b.iter().fold(0u8, |a, &x| a.wrapping_add(x)) != 0 {
        return Edid::BadSum;
    }
    // the first detailed timing descriptor (bytes 54 to 71) is a timing when its pixel clock is not 0
    let (mut w, mut h) = (0u32, 0u32);
    if b[54] != 0 || b[55] != 0 {
        w = b[66] as u32 | ((b[68] as u32 >> 4) << 8);
        h = b[67] as u32 | ((b[68] as u32 & 0x0F) << 8);
    }
    if w == 0 || h == 0 {
        w = b[21] as u32 * 10;
        h = b[22] as u32 * 10;
    }
    if w == 0 || h == 0 {
        Edid::NoSize
    } else {
        Edid::Size(w, h)
    }
}

/// Pixels an inch across a panel `px` pixels and `mm` millimetres wide (0 when the width is 0).
pub fn ppi(px: u32, mm: u32) -> u32 {
    if mm == 0 {
        return 0;
    }
    (px as u64 * 254 / (mm as u64 * 10)) as u32
}

/// Why a scale was chosen.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Why {
    /// From the panel's size: this many pixels an inch.
    Ppi(u32),
    /// The panel's size was unknown (no block, a bad one, no size) or out of range (this many pixels an inch, 0 when
    /// there was none): the pixel rule.
    Rule(u32),
}

/// The desk's scale in quarters (4 = 1x to 8 = 2x) for a screen of sw x sh pixels and what its EDID says:
/// - with a believable size, pixels an inch over 96, to the nearest quarter (a 15.6 inch 1920x1080 panel, 141 ppi,
///   is 1.5);
/// - otherwise the pixel rule, min(sw / 1280, sh / 720) rounded down to a quarter, at least 1 (the architect: no size
///   usually means a desktop monitor, a KVM or a VM, so 1920x1080 is 1.5 and 1366x768 is 1).
/// Clamped to 1 to 2. (`canvas::set_native` lowers it further to keep 640x480 logical pixels.)
pub fn choose(sw: u32, sh: u32, e: Edid) -> (u32, Why) {
    let mut seen = 0;
    if let Edid::Size(w, _) = e {
        let p = ppi(sw, w);
        if (PPI_MIN..=PPI_MAX).contains(&p) {
            return (((p + 12) / 24).clamp(4, 8), Why::Ppi(p));
        }
        seen = p;
    }
    let q = (sw as u64 * 4 / 1280).min(sh as u64 * 4 / 720).clamp(4, 8) as u32;
    (q, Why::Rule(seen))
}
