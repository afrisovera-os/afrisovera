//! USB HID report descriptors (HID 1.11 section 6.2.2) and the fields read from reports, for
//! the absolute pointer (a touchscreen, tablet or a remote console's mouse) and the wheel mouse.
//! Moved out of xhci.rs on 14 Nov 2026 so the fuzz-host crate compiles it unchanged (target
//! `hid_report`). Pure: no `crate::` paths, no hardware, no unsafe. A descriptor and every
//! report come from the plugged device, so nothing here trusts a size, count or offset it gives.
#![forbid(unsafe_code)]

/// One field of a report: where it starts (bits from the report's first byte, the report ID
/// byte included), how wide, and its logical range.
#[derive(Clone, Copy)]
pub struct Field {
    pub bit: u32,
    pub size: u32,
    pub min: i32,
    pub max: i32,
}
pub const NOF: Field = Field { bit: 0, size: 0, min: 0, max: 0 };
/// The absolute pointer's report: its report ID (0 = none), absolute X and Y, and the
/// buttons (`nbtn` one-bit fields from `btn`; a touchscreen's tip switch counts as the left).
#[derive(Clone, Copy)]
pub struct Abs {
    pub id: u8,
    pub x: Field,
    pub y: Field,
    pub btn: u32,
    pub nbtn: u32,
    pub tip: bool,
}

/// Every variable Input field of a HID report descriptor, in order: `on(report id, usage
/// (page << 16 | id), the field, the Input item's flags, its index in the item, the item's
/// count)`. A field's bit counts from the report's first byte, the report ID byte included.
/// None when the descriptor uses more report IDs than are followed, or when an Input item would
/// end past bit 2^32 - 1 (a device's Report Size and Report Count are its own to choose, and the
/// kernel's debug image stops on an overflow). Push/pop and long items are skipped.
pub fn hid_inputs(r: &[u8], mut on: impl FnMut(u8, u32, Field, u32, u32, u32)) -> Option<()> {
    let (mut page, mut lmin, mut lmax, mut lmax_u, mut rsize, mut rcount, mut rid) = (0u32, 0i32, 0i32, 0i32, 0u32, 0u32, 0u8);
    let (mut usages, mut nu, mut umin, mut umax, mut range) = ([0u32; 16], 0usize, 0u32, 0u32, false);
    let (mut offs, mut noffs) = ([(0u8, 0u32); 8], 0usize); // (report id, its next input bit)
    let mut i = 0;
    while i < r.len() {
        let b = r[i];
        if b == 0xFE {
            // a long item: 0xFE, its data size, its tag, the data
            i += 3 + *r.get(i + 1)? as usize;
            continue;
        }
        let n = [0usize, 1, 2, 4][(b & 3) as usize];
        if i + 1 + n > r.len() {
            break;
        }
        let mut u = 0u32;
        for k in 0..n {
            u |= (r[i + 1 + k] as u32) << (8 * k);
        }
        let s = match n {
            1 => u as u8 as i8 as i32,
            2 => u as u16 as i16 as i32,
            4 => u as i32,
            _ => 0,
        };
        let full = |v: u32| if n == 4 { v } else { page << 16 | v };
        match ((b >> 2) & 3, b >> 4) {
            (1, 0) => page = u,
            (1, 1) => lmin = s,
            (1, 2) => (lmax, lmax_u) = (s, u as i32),
            (1, 7) => rsize = u,
            (1, 8) => rid = u as u8,
            (1, 9) => rcount = u,
            (2, 0) => {
                if nu < usages.len() {
                    usages[nu] = full(u);
                    nu += 1;
                }
            }
            (2, 1) => (umin, range) = (full(u), true),
            (2, 2) => (umax, range) = (full(u), true),
            (0, 8) => {
                // an Input item: its fields follow the previous ones of the same report
                let o = match offs[..noffs].iter().position(|e| e.0 == rid) {
                    Some(o) => o,
                    None if noffs < offs.len() => {
                        offs[noffs] = (rid, if rid != 0 { 8 } else { 0 });
                        noffs += 1;
                        noffs - 1
                    }
                    None => return None,
                };
                let base = offs[o].1;
                let next = rsize.checked_mul(rcount).and_then(|n| base.checked_add(n))?;
                let max = if lmax < lmin { lmax_u } else { lmax };
                if u & 1 == 0 && u & 2 != 0 {
                    for k in 0..rcount.min(64) {
                        let usage = if nu > 0 {
                            usages[(k as usize).min(nu - 1)]
                        } else if range {
                            umin.saturating_add(k).min(umax)
                        } else {
                            0
                        };
                        on(rid, usage, Field { bit: base + k * rsize, size: rsize, min: lmin, max }, u, k, rcount);
                    }
                }
                offs[o].1 = next;
                (nu, range) = (0, false);
            }
            (0, _) => (nu, range) = (0, false), // output, feature, collection, end: locals end
            _ => {}
        }
        i += 1 + n;
    }
    Some(())
}

/// A HID report descriptor -> the first absolute X/Y pair (Generic Desktop X 0x30, Y 0x31,
/// input, variable, not relative) and, in the same report, the buttons (Button page 1..3) or
/// else a digitizer's tip switch (0x0D:0x42). None for a relative mouse, a keyboard, or
/// anything without absolute X and Y.
pub fn parse_abs(r: &[u8]) -> Option<Abs> {
    let mut x: Option<(u8, Field)> = None;
    let mut y: Option<Field> = None;
    let (mut btns, mut nb) = ([(0u8, 0u32, 0u32); 4], 0usize); // first buttons per report id
    let (mut tips, mut nt) = ([(0u8, 0u32); 4], 0usize); // first tip switch per report id
    hid_inputs(r, |rid, usage, f, flags, k, rcount| {
        let absolute = flags & 4 == 0 && f.size > 0 && f.size <= 32 && f.max > f.min;
        match usage {
            0x0001_0030 if absolute && x.is_none() => x = Some((rid, f)),
            0x0001_0031 if absolute && y.is_none() && x.map(|x| x.0) == Some(rid) => y = Some(f),
            0x0009_0001 if f.size == 1 && nb < btns.len() && !btns[..nb].iter().any(|e| e.0 == rid) => {
                btns[nb] = (rid, f.bit, (rcount - k).min(3));
                nb += 1;
            }
            0x000D_0042 if f.size == 1 && nt < tips.len() && !tips[..nt].iter().any(|e| e.0 == rid) => {
                tips[nt] = (rid, f.bit);
                nt += 1;
            }
            _ => {}
        }
    })?;
    let (id, x) = x?;
    let y = y?;
    let mut a = Abs { id, x, y, btn: 0, nbtn: 0, tip: false };
    if let Some(&(_, bit, n)) = btns[..nb].iter().find(|e| e.0 == id) {
        (a.btn, a.nbtn) = (bit, n);
    } else if let Some(&(_, bit)) = tips[..nt].iter().find(|e| e.0 == id) {
        (a.btn, a.nbtn, a.tip) = (bit, 1, true);
    }
    Some(a)
}

/// A relative mouse's report: its report ID (0 = none), relative X, Y and wheel (Generic
/// Desktop 0x38), and the buttons (`nbtn` one-bit fields from `btn`).
#[derive(Clone, Copy)]
pub struct Rel {
    pub id: u8,
    pub x: Field,
    pub y: Field,
    pub wheel: Field,
    pub btn: u32,
    pub nbtn: u32,
}

/// A HID report descriptor -> the first relative X/Y pair with a wheel in the same report,
/// and that report's buttons. None for a mouse without a wheel (it stays a boot mouse).
pub fn parse_rel(r: &[u8]) -> Option<Rel> {
    parse_rel_inner(r, true)
}

/// A HID report descriptor -> the first relative X/Y pair (with or without a wheel) in the
/// same report, and that report's buttons. When the descriptor omits a wheel, `wheel` is `NOF`
/// (`wheel.size == 0`). Used by BLE HOGP mice (Slice 1a) that omit a scroll wheel.
pub fn parse_rel_opt_wheel(r: &[u8]) -> Option<Rel> {
    parse_rel_inner(r, false)
}

fn parse_rel_inner(r: &[u8], require_wheel: bool) -> Option<Rel> {
    let mut x: Option<(u8, Field)> = None;
    let (mut y, mut w): (Option<Field>, Option<Field>) = (None, None);
    let (mut btns, mut nb) = ([(0u8, 0u32, 0u32); 8], 0usize); // first buttons per report id
    hid_inputs(r, |rid, usage, f, flags, k, rcount| {
        let rel = flags & 4 != 0 && f.size >= 2 && f.size <= 32 && f.min < 0;
        let same = x.map(|x| x.0) == Some(rid);
        match usage {
            0x0001_0030 if rel && x.is_none() => x = Some((rid, f)),
            0x0001_0031 if rel && y.is_none() && same => y = Some(f),
            0x0001_0038 if rel && w.is_none() && same => w = Some(f),
            0x0009_0001 if f.size == 1 && nb < btns.len() && !btns[..nb].iter().any(|e| e.0 == rid) => {
                btns[nb] = (rid, f.bit, (rcount - k).min(3));
                nb += 1;
            }
            _ => {}
        }
    })?;
    let (id, x) = x?;
    let wheel = if require_wheel { w? } else { w.unwrap_or(NOF) };
    let mut m = Rel { id, x, y: y?, wheel, btn: 0, nbtn: 0 };
    if let Some(&(_, bit, n)) = btns[..nb].iter().find(|e| e.0 == id) {
        (m.btn, m.nbtn) = (bit, n);
    }
    Some(m)
}

/// `size` bits of report `r` from bit `bit` (little-endian, as HID packs them).
pub fn bits(r: &[u8], bit: u32, size: u32) -> u32 {
    let mut v = 0u32;
    for k in 0..size.min(32) {
        let Some(b) = bit.checked_add(k) else { break };
        if r.get((b / 8) as usize).is_some_and(|&x| x >> (b % 8) & 1 != 0) {
            v |= 1 << k;
        }
    }
    v
}

/// A field's value, sign-extended when its logical minimum is negative, and held to plus or
/// minus 32767: a 16-bit mouse fits whole, and a device that claims more in one report cannot
/// push the acceleration curve (ps2::accelerate) or the pointer sum past an i32.
pub fn signed(r: &[u8], f: Field) -> i32 {
    let v = bits(r, f.bit, f.size) as i64;
    let v = if f.min < 0 && f.size > 0 && f.size <= 32 && v >> (f.size - 1) & 1 != 0 { v - (1 << f.size) } else { v };
    v.clamp(-REL_MAX, REL_MAX) as i32
}

/// The largest move `signed` gives, either way.
pub const REL_MAX: i64 = 32767;

/// A field's value scaled onto 0..=`span`-1 pixels (guarded against invalid bounds or span <= 1).
pub fn scale(r: &[u8], f: Field, span: i32) -> i32 {
    let mut v = bits(r, f.bit, f.size) as i64;
    if f.min < 0 && f.size > 0 && f.size <= 32 && v >> (f.size - 1) & 1 != 0 {
        v -= 1 << f.size; // a signed field
    }
    let (lo, hi) = (f.min as i64, f.max as i64);
    if hi <= lo || span <= 1 {
        return 0;
    }
    ((v.clamp(lo, hi) - lo) * (span as i64 - 1) / (hi - lo)) as i32
}

/// Maximum number of concurrent Precision Touchpad finger slots parsed from one report.
pub const MAX_CONTACTS: usize = 5;

/// One Precision Touchpad finger slot (`0x0D:0x22` Finger collection).
#[derive(Clone, Copy)]
pub struct PtpContactField {
    pub tip: Field,
    pub conf: Field,
    pub id: Field,
    pub x: Field,
    pub y: Field,
}

pub const NO_CONTACT_FIELD: PtpContactField = PtpContactField {
    tip: NOF,
    conf: NOF,
    id: NOF,
    x: NOF,
    y: NOF,
};

/// Parsed Precision Touchpad (`0x0D:0x05` / `0x0D:0x04` with `0x0D:0x22` Finger slots) report layout.
#[derive(Clone, Copy)]
pub struct Ptp {
    pub id: u8,
    pub nslots: usize,
    pub slots: [PtpContactField; MAX_CONTACTS],
    pub count: Field,
    pub btn: u32,
    pub nbtn: u32,
    pub x_mm: u32,
    pub y_mm: u32,
    pub min_bits: u32,
}

#[derive(Clone, Copy, Default)]
struct GlobalState {
    page: u32,
    lmin: i32,
    lmax: i32,
    lmax_u: i32,
    pmin: i32,
    pmax: i32,
    unit: u32,
    uexp: i32,
    rsize: u32,
    rid: u8,
    rcount: u32,
}

fn phys_mm(pmin: i32, pmax: i32, unit: u32, uexp: i32) -> u32 {
    if pmax <= pmin {
        return 0;
    }
    let span = (pmax as i64 - pmin as i64) as u64;
    let exp = if (8..=15).contains(&uexp) { uexp - 16 } else { uexp };
    if !(-4..=2).contains(&exp) {
        return 0;
    }
    let mm10 = match unit & 0xF {
        1 => span.saturating_mul(100), // cm -> 0.1 mm
        3 => span.saturating_mul(254), // inch -> 0.1 mm
        _ => return 0,
    };
    let val = if exp >= 0 {
        let mut p = 1u64;
        for _ in 0..exp {
            p = p.saturating_mul(10);
        }
        mm10.saturating_mul(p) / 10
    } else {
        let mut p = 10u64;
        for _ in 0..(-exp) {
            p = p.saturating_mul(10);
        }
        mm10 / p
    };
    if (20..=300).contains(&val) { val as u32 } else { 0 }
}

fn end_bit(f: Field) -> Option<u32> {
    if f.size == 0 { Some(0) } else { f.bit.checked_add(f.size) }
}

/// Parse a HID report descriptor for a Precision Touchpad (`0x0D:0x05` / `0x0D:0x04` containing
/// `0x0D:0x22` Finger collections). Validates `Logical Max > Logical Min`, `Physical Max > Physical Min`
/// (when physical bounds are used), `Report Size in 1..=32`, and `nslots <= MAX_CONTACTS`.
pub fn parse_ptp(r: &[u8]) -> Option<Ptp> {
    let mut g = GlobalState::default();
    let mut gstack = [GlobalState::default(); 8];
    let mut gsp = 0usize;
    let (mut usages, mut nu, mut umin, mut umax, mut range) = ([0u32; 16], 0usize, 0u32, 0u32, false);
    let (mut offs, mut noffs) = ([(0u8, 0u32); 8], 0usize);

    // Collection nesting stack: (usage, is_ptp_app, is_finger)
    let mut cstack = [(0u32, false, false); 8];
    let mut csp = 0usize;
    let mut in_ptp = false;
    let mut in_finger = false;

    let mut cur = NO_CONTACT_FIELD;
    let mut cur_rid: Option<u8> = None;
    let mut slots = [NO_CONTACT_FIELD; MAX_CONTACTS];
    let mut nslots = 0usize;
    let mut ptp_id: Option<u8> = None;
    let mut count_field: Option<(u8, Field)> = None;
    let (mut btns, mut nb) = ([(0u8, 0u32, 0u32); 4], 0usize);
    let (mut x_mm, mut y_mm) = (0u32, 0u32);

    let mut i = 0usize;
    while i < r.len() {
        let b = r[i];
        if b == 0xFE {
            i = i.checked_add(3)?.checked_add(*r.get(i + 1)? as usize)?;
            continue;
        }
        let n = [0usize, 1, 2, 4][(b & 3) as usize];
        if i + 1 + n > r.len() {
            break;
        }
        let mut u = 0u32;
        for k in 0..n {
            u |= (r[i + 1 + k] as u32) << (8 * k);
        }
        let s = match n {
            1 => u as u8 as i8 as i32,
            2 => u as u16 as i16 as i32,
            4 => u as i32,
            _ => 0,
        };
        let full = |v: u32, page: u32| if n == 4 { v } else { page << 16 | v };
        match ((b >> 2) & 3, b >> 4) {
            (1, 0) => g.page = u,
            (1, 1) => g.lmin = s,
            (1, 2) => (g.lmax, g.lmax_u) = (s, u as i32),
            (1, 3) => g.pmin = s,
            (1, 4) => g.pmax = s,
            (1, 5) => g.uexp = s,
            (1, 6) => g.unit = u,
            (1, 7) => g.rsize = u,
            (1, 8) => g.rid = u as u8,
            (1, 9) => g.rcount = u,
            (1, 10) => {
                if gsp < gstack.len() {
                    gstack[gsp] = g;
                    gsp += 1;
                }
            }
            (1, 11) => {
                if gsp > 0 {
                    gsp -= 1;
                    g = gstack[gsp];
                }
            }
            (2, 0) => {
                if nu < usages.len() {
                    usages[nu] = full(u, g.page);
                    nu += 1;
                }
            }
            (2, 1) => (umin, range) = (full(u, g.page), true),
            (2, 2) => (umax, range) = (full(u, g.page), true),
            (0, 10) => {
                // Collection
                let cu = if nu > 0 { usages[0] } else if range { umin } else { 0 };
                let is_app = u == 1 && (cu == 0x000D_0005 || cu == 0x000D_0004);
                let is_f = in_ptp && cu == 0x000D_0022;
                if csp < cstack.len() {
                    cstack[csp] = (cu, is_app, is_f);
                    csp += 1;
                }
                if is_app {
                    in_ptp = true;
                }
                if is_f && !in_finger {
                    in_finger = true;
                    cur = NO_CONTACT_FIELD;
                    cur_rid = None;
                }
                (nu, range) = (0, false);
            }
            (0, 12) => {
                // End Collection
                if csp > 0 {
                    csp -= 1;
                    let (_, was_app, was_f) = cstack[csp];
                    if was_f {
                        in_finger = false;
                        if let Some(rid) = cur_rid {
                            let valid_slot = cur.tip.size == 1
                                && (1..=32).contains(&cur.x.size)
                                && (1..=32).contains(&cur.y.size)
                                && cur.x.max > cur.x.min
                                && cur.y.max > cur.y.min
                                && (cur.id.size == 0 || (1..=32).contains(&cur.id.size))
                                && nslots < MAX_CONTACTS
                                && ptp_id.map_or(true, |id| id == rid);
                            if valid_slot {
                                ptp_id = Some(rid);
                                slots[nslots] = cur;
                                nslots += 1;
                            }
                        }
                    }
                    if was_app {
                        in_ptp = cstack[..csp].iter().any(|e| e.1);
                    }
                }
                (nu, range) = (0, false);
            }
            (0, 8) => {
                let o = match offs[..noffs].iter().position(|e| e.0 == g.rid) {
                    Some(o) => o,
                    None if noffs < offs.len() => {
                        offs[noffs] = (g.rid, if g.rid != 0 { 8 } else { 0 });
                        noffs += 1;
                        noffs - 1
                    }
                    None => return None,
                };
                let base = offs[o].1;
                let next = g.rsize.checked_mul(g.rcount).and_then(|bits| base.checked_add(bits))?;
                let max = if g.lmax < g.lmin { g.lmax_u } else { g.lmax };
                if u & 1 == 0 && u & 2 != 0 && in_ptp {
                    for k in 0..g.rcount.min(64) {
                        let usage = if nu > 0 {
                            usages[(k as usize).min(nu - 1)]
                        } else if range {
                            umin.saturating_add(k).min(umax)
                        } else {
                            0
                        };
                        let f = Field { bit: base + k * g.rsize, size: g.rsize, min: g.lmin, max };
                        let abs_axis = u & 4 == 0 && (1..=32).contains(&f.size) && f.max > f.min;
                        if in_finger {
                            if cur_rid.map_or(true, |id| id == g.rid) {
                                cur_rid = Some(g.rid);
                                match usage {
                                    0x000D_0042 if f.size == 1 && cur.tip.size == 0 => cur.tip = f,
                                    0x000D_0047 if f.size == 1 && cur.conf.size == 0 => cur.conf = f,
                                    0x000D_0051 if (1..=32).contains(&f.size) && cur.id.size == 0 => cur.id = f,
                                    0x0001_0030 if abs_axis && cur.x.size == 0 => {
                                        cur.x = f;
                                        if x_mm == 0 {
                                            x_mm = phys_mm(g.pmin, g.pmax, g.unit, g.uexp);
                                        }
                                    }
                                    0x0001_0031 if abs_axis && cur.y.size == 0 => {
                                        cur.y = f;
                                        if y_mm == 0 {
                                            y_mm = phys_mm(g.pmin, g.pmax, g.unit, g.uexp);
                                        }
                                    }
                                    _ => {}
                                }
                            }
                        } else {
                            match usage {
                                0x000D_0054 if (1..=32).contains(&f.size) && count_field.is_none() => {
                                    count_field = Some((g.rid, f));
                                }
                                0x0009_0001 if f.size == 1 && nb < btns.len() && !btns[..nb].iter().any(|e| e.0 == g.rid) => {
                                    btns[nb] = (g.rid, f.bit, (g.rcount - k).min(3));
                                    nb += 1;
                                }
                                _ => {}
                            }
                        }
                    }
                }
                offs[o].1 = next;
                (nu, range) = (0, false);
            }
            (0, _) => (nu, range) = (0, false),
            _ => {}
        }
        i += 1 + n;
    }

    let id = ptp_id?;
    if nslots == 0 {
        return None;
    }
    let count = match count_field {
        Some((cid, f)) if cid == id => f,
        _ => NOF,
    };
    let (btn, nbtn) = btns[..nb].iter().find(|e| e.0 == id).map_or((0, 0), |&(_, b, n)| (b, n));
    let mut min_bits = end_bit(count)?;
    if nbtn > 0 {
        min_bits = min_bits.max(btn.checked_add(nbtn)?);
    }
    for s in &slots[..nslots] {
        min_bits = min_bits
            .max(end_bit(s.tip)?)
            .max(end_bit(s.conf)?)
            .max(end_bit(s.id)?)
            .max(end_bit(s.x)?)
            .max(end_bit(s.y)?);
    }
    Some(Ptp {
        id,
        nslots,
        slots,
        count,
        btn,
        nbtn,
        x_mm: if x_mm > 0 { x_mm } else { 100 },
        y_mm: if y_mm > 0 { y_mm } else { 60 },
        min_bits,
    })
}

/// Find the Feature Report ID (`0x0D:0x52` Input Mode inside `0x0D:0x0E` Configuration collection)
/// so Precision Touchpads that default to mouse emulation can be switched to PTP mode (`0x03`).
pub fn parse_ptp_input_mode_id(r: &[u8]) -> Option<u8> {
    let (mut page, mut rid) = (0u32, 0u8);
    let (mut usages, mut nu) = ([0u32; 8], 0usize);
    let mut cstack = [0u32; 8];
    let mut csp = 0usize;
    let mut in_cfg = false;
    let mut i = 0usize;
    while i < r.len() {
        let b = r[i];
        if b == 0xFE {
            i = i.checked_add(3)?.checked_add(*r.get(i + 1)? as usize)?;
            continue;
        }
        let n = [0usize, 1, 2, 4][(b & 3) as usize];
        if i + 1 + n > r.len() {
            break;
        }
        let mut u = 0u32;
        for k in 0..n {
            u |= (r[i + 1 + k] as u32) << (8 * k);
        }
        let full = if n == 4 { u } else { page << 16 | u };
        match ((b >> 2) & 3, b >> 4) {
            (1, 0) => page = u,
            (1, 8) => rid = u as u8,
            (2, 0) => {
                if nu < usages.len() {
                    usages[nu] = full;
                    nu += 1;
                }
            }
            (0, 10) => {
                let cu = if nu > 0 { usages[0] } else { 0 };
                if csp < cstack.len() {
                    cstack[csp] = cu;
                    csp += 1;
                }
                if cu == 0x000D_000E {
                    in_cfg = true;
                }
                nu = 0;
            }
            (0, 12) => {
                if csp > 0 {
                    csp -= 1;
                    if cstack[csp] == 0x000D_000E {
                        in_cfg = cstack[..csp].contains(&0x000D_000E);
                    }
                }
                nu = 0;
            }
            (0, 11) => {
                if in_cfg && usages[..nu].contains(&0x000D_0052) && rid != 0 {
                    return Some(rid);
                }
                nu = 0;
            }
            (0, _) => nu = 0,
            _ => {}
        }
        i += 1 + n;
    }
    None
}
