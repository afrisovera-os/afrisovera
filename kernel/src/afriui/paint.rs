//! The Sovereign UI's paint (docs/design/afriui.md section 14): the theme (palette,
//! cloths, cut-corner primitives, text, icons) and every drawing function of the PC desktop.
//! It reads the model in desk.rs (`use super::*`: the window state, geometry and app data) and
//! never changes it, except for its own frame count and timing; the model never draws. When the
//! phone moves over, it keeps the model and gets its paint here (afriui.md section 9).

use super::*;

#[path = "face.rs"]
mod face; // the Sovereign face (afriui.md section 16)

#[path = "look.rs"]
pub(super) mod look; // the premium look, step 2: corners, soft shadows, see-through panels (afriui.md section 30)

#[path = "flagship.rs"]
mod flagship; // Wave 16A flagship desktop visual polish (physical-pixel wallpaper, bevels, chrome)

#[path = "vector.rs"]
pub(super) mod vector; // smooth text that scales (afriui.md section 26)

#[path = "shape_data.rs"]
pub(super) mod shape_data; // the shaper's generated tables (SHAPING_PLAN.md C1)

#[path = "shape_data_deva.rs"]
pub(super) mod shape_data_deva; // face 2, Devanagari, and its tables (SHAPING_C3_PLAN.md)

#[path = "bidi.rs"]
pub(super) mod bidi; // right to left and mixed lines (UAX 9)

#[path = "gsub.rs"]
pub(super) mod gsub; // the font's substitution and mark lookups, compiled offline

#[path = "indic.rs"]
pub(super) mod indic; // Devanagari: syllables and reordering around the font's lookups

#[path = "shape.rs"]
pub(super) mod shape; // Arabic shaped by the font's lookups, laid out by bidi

#[path = "cluster_data.rs"]
pub(super) mod cluster_data; // the segmenter's generated tables (tools/face/cluster_src.py, UCD 16.0.0)

#[path = "cluster.rs"]
pub(super) mod cluster; // grapheme clusters (UAX #29), one per text cell (call 69 cell_put_text)

/// Which face the desk's proportional text uses: the outline font (true, the default) or the Sovereign bitmap face
/// (`desk font bitmap`, kept as the fallback until premium step 5). The Terminal and cell windows keep the bitmap
/// face either way until step 3.
pub(super) static VECTOR: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(true);

/// While set, the text being measured or drawn is prose (`shape::Text::Prose`: notices), so the explicit bidi
/// embeddings and overrides inside it work. Unset, every string is an identity string (titles, names), and those
/// controls are dropped (the architect's rule, SHAPING_C2_PLAN C2b). Mainline only; set only by `prose`.
static PROSE: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);

fn text_kind() -> shape::Text {
    if PROSE.load(core::sync::atomic::Ordering::Relaxed) {
        shape::Text::Prose
    } else {
        shape::Text::Identity
    }
}

/// Measure or draw prose inside `f` (notices).
pub(super) fn prose<R>(f: impl FnOnce() -> R) -> R {
    PROSE.store(true, core::sync::atomic::Ordering::Relaxed);
    let r = f();
    PROSE.store(false, core::sync::atomic::Ordering::Relaxed);
    r
}

fn vector_on() -> bool {
    VECTOR.load(core::sync::atomic::Ordering::Relaxed)
}

const NIGHT: u32 = 0x10_0C_0A; // the Spine: warm black, not grey

const WALL_TOP: u32 = 0x1B_15_12; // soil gradient

const WALL_BOT: u32 = 0x0A_08_07;

const MUD: u32 = 0x24_1C_17; // mud-cloth marks, one shade above the soil

const SURFACE: u32 = 0x1E_18_14;

const SURFACE2: u32 = 0x2A_21_1B; // selected rows, lit tiles

const TITLE_ON: u32 = 0x2A_21_1B; // the lintel (title bar) with focus

const TITLE_OFF: u32 = 0x1C_16_13;

const SURFACE_OFF: u32 = 0x16_12_10; // unfocused window bodies sink back (review D1)

const LINE: u32 = 0x4A_3B_2F; // lifted from 3A2E25 (review S1: window edges must separate)

const TEXT: u32 = 0xF2_EA_DC; // shea

const DIM: u32 = 0xB0_A3_91;

const GOLD: u32 = 0xF2_C1_4E;

const GOLD_DEEP: u32 = 0xC8_96_3A;

const GOLD_DARK: u32 = 0x5E_47_21;

const GOLD_PALE: u32 = 0xFF_EB_B8;

const RED: u32 = 0xC1_12_1F;

const GREEN: u32 = 0x2E_9E_6A; // malachite

const OCHRE: u32 = 0xD0_8A_2E;

const INDIGO: u32 = 0x34_50_8F; // adire

const CHARCOAL: u32 = 0x26_1F_1A;

const SHADOW: u32 = 0x05_04_03;

const TERM_BG: u32 = 0x0E_0B_09;

const TERM_TEXT: u32 = 0xD8_CE_BE;

/// The system cloth (the Spine's woven edge): the 8 Nov kente band, kept.
const KENTE: [u32; 6] = [GOLD_DEEP, NIGHT, GREEN, GOLD_DEEP, RED, NIGHT];

/// Each app's cloth (section 4): its focus mark, woven along the top of its lintel.
const CLOTH: [[u32; 3]; 5] = [[OCHRE, NIGHT, GOLD], [GREEN, NIGHT, GOLD], [INDIGO, TEXT, GOLD], [GOLD, RED, GREEN], [CHARCOAL, GOLD, CHARCOAL]];

/// While an app draws its body, everything it draws is clipped to its window, and the
/// window's bottom-right cut corner stays cut: (x, y, w, h, cut). Mainline only.
static mut CLIP: Option<(i32, i32, i32, i32, i32)> = None;

/// The damaged box being redrawn (afriui.md section 15): every fill is clipped to it.
/// The whole screen when a full frame is drawn. Mainline only.
static mut DCLIP: Rect = (0, 0, i32::MAX / 2, i32::MAX / 2);

// ---- The scale (afriui.md section 29 and its amendment). The desk lays out in logical pixels; these primitives are
// the only place a logical edge becomes a physical one, u(v) = ceil(v * Q / 4), Q = 4 * S. Every edge is the u() of
// one logical coordinate, so shapes that share an edge share it exactly, and the pointer's floor(P * 4 / Q) lands in
// x..x+w exactly when P lies in u(x)..u(x+w). At Q = 4 every function here is the identity, so S = 1 draws the same
// pixels with the same calls as before.

/// The desk's scale in quarters (4 = 1x, 8 = 2x).
fn q() -> i64 {
    crate::canvas::q() as i64
}
/// The scale is 1x: the primitives take the pre-slice path, with no conversion at all (the performance engineer's
/// bisect, 15 Nov: the conversions cost 12% of a 1x frame in a debug build).
#[inline(always)]
pub(super) fn one() -> bool {
    crate::canvas::q() == 4
}
/// A logical coordinate's physical pixel: ceil(v * Q / 4).
pub(super) fn u(v: i32) -> i32 {
    let q = q();
    if q == 4 {
        return v;
    }
    (v as i64 * q + 3).div_euclid(4).clamp(i32::MIN as i64, i32::MAX as i64) as i32
}
/// The logical row or column a physical pixel lies in: floor(p * 4 / Q).
fn lfloor(p: i32) -> i32 {
    let q = q();
    if q == 4 {
        return p;
    }
    (p as i64 * 4).div_euclid(q) as i32
}
/// The logical coordinate at or after a physical one: ceil(p * 4 / Q) (where text drawn at physical sizes ends).
fn lceil(p: i32) -> i32 {
    let q = q();
    if q == 4 {
        return p;
    }
    (p as i64 * 4 + q - 1).div_euclid(q) as i32
}
/// A size (a corner, a cap height) at the scale, rounded to the nearest pixel.
fn sz(k: i32) -> i32 {
    let q = q();
    if q == 4 {
        return k;
    }
    (k as i64 * q + 2).div_euclid(4) as i32
}
/// The canvas in physical pixels.
fn pw() -> i32 {
    crate::canvas::width() as i32
}
fn ph() -> i32 {
    crate::canvas::height() as i32
}
/// The box being redrawn, in physical pixels.
pub(super) fn dclip_p() -> Rect {
    // SAFETY: DCLIP is set and reset around a partial frame, in mainline only.
    let (dx, dy, dw, dh) = unsafe { DCLIP };
    if one() {
        return (dx, dy, dw, dh);
    }
    let (x0, y0) = (u(dx), u(dy));
    (x0, y0, u(dx.saturating_add(dw)) - x0, u(dy.saturating_add(dh)) - y0)
}
/// A logical box in physical pixels: (x, y, w, h) with each edge the u() of its logical edge.
fn pbox(x: i32, y: i32, w: i32, h: i32) -> Rect {
    let (x0, y0) = (u(x), u(y));
    (x0, y0, u(x + w) - x0, u(y + h) - y0)
}

/// A logical rectangle, clipped to the box being redrawn, the screen and an app's window with its cut corner.
fn rect(x: i32, y: i32, w: i32, h: i32, c: u32) {
    if one() {
        return rect1(x, y, w, h, c);
    }
    fill_p(u(x), u(y), u(x.saturating_add(w)), u(y.saturating_add(h)), c);
}
/// A physical rectangle (look.rs and text at physical sizes).
pub(super) fn prect(x: i32, y: i32, w: i32, h: i32, c: u32) {
    if one() {
        return rect1(x, y, w, h, c);
    }
    fill_p(x, y, x.saturating_add(w), y.saturating_add(h), c);
}
/// `rect` at 1x: exactly the drawing before the scale (logical and physical pixels are the same).
fn rect1(x: i32, y: i32, w: i32, h: i32, c: u32) {
    // SAFETY: DCLIP is set and reset around a partial frame, in mainline only.
    let (dx, dy, dw, dh) = unsafe { DCLIP };
    let (x0c, y0c) = (x.max(dx), y.max(dy));
    let (w, h) = (
        x.saturating_add(w).min(dx.saturating_add(dw)) - x0c,
        y.saturating_add(h).min(dy.saturating_add(dh)) - y0c,
    );
    if w <= 0 || h <= 0 {
        return;
    }
    let (x, y) = (x0c, y0c);
    let (mut x0, mut y0) = (x.max(0), y.max(0));
    let (mut x1, mut y1) = (x.saturating_add(w).min(pw()), y.saturating_add(h).min(ph()));
    // SAFETY: CLIP is set and cleared around an app's body drawing, in mainline only.
    if let Some((cx, cy, cw, ch, k)) = unsafe { CLIP } {
        x0 = x0.max(cx);
        y0 = y0.max(cy);
        x1 = x1.min(cx + cw);
        y1 = y1.min(cy + ch);
        let zone = cy + ch - k; // the rows the bottom-right cut runs through
        if k > 0 && y1 > zone && x1 > cx + cw - k && x1 > x0 {
            if y0 < zone {
                crate::canvas::fill_rect(x0 as usize, y0 as usize, (x1 - x0) as usize, (zone - y0) as usize, c);
            }
            for yy in y0.max(zone)..y1 {
                let r = (cx + cw - (yy - zone)).min(x1); // row j of the cut is inset by j + 1
                if r > x0 {
                    crate::canvas::fill_rect(x0 as usize, yy as usize, (r - x0) as usize, 1, c);
                }
            }
            return;
        }
    }
    if x1 > x0 && y1 > y0 {
        crate::canvas::fill_rect(x0 as usize, y0 as usize, (x1 - x0) as usize, (y1 - y0) as usize, c);
    }
}
/// The physical pixels [x0, x1) x [y0, y1), clipped as `rect` clips. An app window's bottom-right cut is worked out
/// per logical row (row j of the cut is inset by j + 1 logical pixels), so its steps scale with the window.
fn fill_p(x0: i32, y0: i32, x1: i32, y1: i32, c: u32) {
    let (dx, dy, dw, dh) = dclip_p();
    let (mut x0, mut y0) = (x0.max(dx).max(0), y0.max(dy).max(0));
    let (mut x1, mut y1) = (x1.min(dx + dw).min(pw()), y1.min(dy + dh).min(ph()));
    if x1 <= x0 || y1 <= y0 {
        return;
    }
    // SAFETY: CLIP is set and cleared around an app's body drawing, in mainline only.
    if let Some((cx, cy, cw, ch, k)) = unsafe { CLIP } {
        x0 = x0.max(u(cx));
        y0 = y0.max(u(cy));
        x1 = x1.min(u(cx + cw));
        y1 = y1.min(u(cy + ch));
        let lzone = cy + ch - k; // the logical rows the bottom-right cut runs through
        let zone = u(lzone);
        if k > 0 && y1 > zone && x1 > u(cx + cw - k) && x1 > x0 {
            if y0 < zone {
                crate::canvas::fill_rect(x0 as usize, y0 as usize, (x1 - x0) as usize, (zone - y0) as usize, c);
            }
            for yy in y0.max(zone)..y1 {
                let r = u(cx + cw - (lfloor(yy) - lzone)).min(x1); // row j of the cut is inset by j + 1
                if r > x0 {
                    crate::canvas::fill_rect(x0 as usize, yy as usize, (r - x0) as usize, 1, c);
                }
            }
            return;
        }
    }
    if x1 > x0 && y1 > y0 {
        crate::canvas::fill_rect(x0 as usize, y0 as usize, (x1 - x0) as usize, (y1 - y0) as usize, c);
    }
}

/// How far row j of a shape h rows high is inset on the left and on the right, for corners
/// cut at 45 degrees: tl, tr, br, bl pixels (afriui.md section 3).
fn cut_inset(j: i32, h: i32, tl: i32, tr: i32, br: i32, bl: i32) -> (i32, i32) {
    look::insets(j, h, tl, tr, br, bl)
}

/// A filled shape with its corners in the current style (afriui.md sections 3 and 27): cut at 45 degrees (hard, as
/// before, or smooth), or round.
fn cut(x: i32, y: i32, w: i32, h: i32, tl: i32, tr: i32, br: i32, bl: i32, c: u32) {
    let (x, y, w, h) = pbox(x, y, w, h);
    look::shape(x, y, w, h, sz(tl), sz(tr), sz(br), sz(bl), c, 255);
}

/// The same shape at alpha a over what is there (the see-through panels).
fn cut_a(x: i32, y: i32, w: i32, h: i32, tl: i32, tr: i32, br: i32, bl: i32, c: u32, a: u8) {
    let (x, y, w, h) = pbox(x, y, w, h);
    look::shape(x, y, w, h, sz(tl), sz(tr), sz(br), sz(bl), c, a);
}

/// Softly blurs the pixels behind a translucent panel strictly inside its shape boundaries.
fn blur_cut(x: i32, y: i32, w: i32, h: i32, tl: i32, tr: i32, br: i32, bl: i32) {
    let (x, y, w, h) = pbox(x, y, w, h);
    look::blur_panel(x, y, w, h, sz(tl), sz(tr), sz(br), sz(bl));
}

/// The one-pixel outline of a shape. The hard style is drawn exactly as before step 2.
fn cut_frame(x: i32, y: i32, w: i32, h: i32, tl: i32, tr: i32, br: i32, bl: i32, c: u32) {
    if look::corners() != look::Corners::Hard {
        // one physical pixel wide at every scale, as a hairline should be
        let (x, y, w, h) = pbox(x, y, w, h);
        look::frame(x, y, w, h, sz(tl), sz(tr), sz(br), sz(bl), c);
        return;
    }
    for j in 0..h {
        let (l, r) = cut_inset(j, h, tl, tr, br, bl);
        if j == 0 || j == h - 1 {
            rect(x + l, y + j, w - l - r, 1, c);
        } else {
            rect(x + l, y + j, 1, 1, c);
            rect(x + w - r - 1, y + j, 1, 1, c);
        }
    }
}

/// A shape's shadow: soft (step 2) or the hard relief copy 4 pixels down and right (before). None in touch mode.
fn shadow(x: i32, y: i32, w: i32, h: i32, tl: i32, tr: i32, br: i32, bl: i32, hard: i32, reach: i32) {
    if st().touch {
        return;
    }
    if look::soft() {
        // the shadow's profile stays in physical pixels (7 out, 4 down) for now: a finer shadow at 2x, never a
        // blockier one
        let (x, y, w, h) = pbox(x, y, w, h);
        look::shadow(x, y, w, h, sz(tl), sz(tr), sz(br), sz(bl), reach);
    } else {
        cut(x + hard, y + hard, w, h, tl, tr, br, bl, SHADOW);
    }
}

/// A tile, button or chip: all four corners cut, k pixels.
fn chip(x: i32, y: i32, w: i32, h: i32, k: i32, c: u32) {
    cut(x, y, w, h, k, k, k, k, c);
}

/// A woven band (kente rhythm): `rows` rows of 2 px, blocks of 8 px in the cloth's colours,
/// each row offset by half a block, as strips of cloth are. Row j of the band is kept inside
/// [x + inset(j).0, x + w - inset(j).1) so it follows a cut corner.
fn weave(x: i32, y: i32, w: i32, rows: i32, cloth: &[u32], inset: &dyn Fn(i32) -> (i32, i32)) {
    for row in 0..rows {
        for j in 0..2 {
            let yy = row * 2 + j;
            let (l, r) = inset(yy);
            let (lo, hi) = (x + l, x + w - r);
            let mut bx = x - (row % 2) * 4;
            let mut k = row as usize * 3;
            while bx < hi {
                let (a, b) = (bx.max(lo), (bx + 8).min(hi));
                if b > a {
                    rect(a, y + yy, b - a, 1, cloth[k % cloth.len()]);
                }
                bx += 8;
                k += 1;
            }
        }
    }
}

/// The same weave standing up (the Spine's edge): columns of 2 px, blocks 8 px tall.
fn weave_v(x: i32, y: i32, h: i32, cols: i32, cloth: &[u32]) {
    for col in 0..cols {
        let mut by = y - (col % 2) * 4;
        let mut k = col as usize * 3;
        while by < y + h {
            let (a, b) = (by.max(y), (by + 8).min(y + h));
            rect(x + col * 2, a, 2, b - a, cloth[k % cloth.len()]);
            by += 8;
            k += 1;
        }
    }
}

fn lerp(a: u32, b: u32, t: i32) -> u32 {
    let t = t.clamp(0, 100);
    let ch = |sh: u32| -> u32 {
        let av = ((a >> sh) & 0xff) as i32;
        let bv = ((b >> sh) & 0xff) as i32;
        (av + (bv - av) * t / 100) as u32
    };
    (ch(16) << 16) | (ch(8) << 8) | ch(0)
}

/// One glyph of the Sovereign face (face.rs) at (x, y), `scale` pixels a dot: each row's runs
/// of ink are one fill each (fewer calls than a fill per dot).
fn glyph_at(x: i32, y: i32, rows: &[u8; 12], w: i32, c: u32, scale: i32) {
    for (r, &bits) in rows.iter().enumerate() {
        if bits == 0 {
            continue;
        }
        let mut col = 0;
        while col < w {
            if (bits >> (7 - col)) & 1 == 1 {
                let start = col;
                while col < w && (bits >> (7 - col)) & 1 == 1 {
                    col += 1;
                }
                rect(x + start * scale, y + r as i32 * scale, (col - start) * scale, scale, c);
            } else {
                col += 1;
            }
        }
    }
}

/// Proportional text (afriui.md sections 16 and 26). (x0, y0) is the top of the capitals, which are face::CAP rows
/// at `scale` 1; descenders hang below the baseline (face::LINE_H rows in all; marks above capitals rise a little
/// above y0 in the outline face). Returns the end x. In the outline face `s` is UTF-8; in the bitmap face a byte
/// outside ASCII draws as the face's box.
fn text(x0: i32, y0: i32, s: &[u8], c: u32, scale: i32) -> i32 {
    // a line wholly above or below the box being redrawn: only its width is needed
    // SAFETY: mainline only.
    let (_, dy, _, dh) = unsafe { DCLIP };
    let rise = if vector_on() { 4 * scale } else { 0 };
    if !s.is_empty() && (y0 - rise >= dy + dh || y0 + face::LINE_H * scale + rise <= dy) {
        return x0 + text_w(s, scale) + if vector_on() { 0 } else { scale };
    }
    if vector_on() {
        return vtext(x0, y0, s, c, face::CAP * scale);
    }
    let mut x = x0;
    for &b in s {
        let (w, rows) = face::glyph(b);
        glyph_at(x, y0, rows, w, c, scale);
        x += (w + 1) * scale;
    }
    x
}

pub(super) fn text_w(s: &[u8], scale: i32) -> i32 {
    if vector_on() {
        return vtext_w(s, face::CAP * scale);
    }
    let w: i32 = s.iter().map(|&b| face::glyph(b).0 + 1).sum();
    ((w - 1) * scale).max(0)
}

/// The width of UTF-8 text in the outline face at a cap height, in whole logical pixels (rounded up). The text is
/// measured at its physical size, as it is drawn (section 29).
pub(super) fn vtext_w(s: &[u8], cap: i32) -> i32 {
    if q() == 4 {
        return vtext_w_p(s, cap);
    }
    lceil(vtext_w_p(s, sz(cap)))
}

/// `vtext_w` in physical pixels.
fn vtext_w_p(s: &[u8], cap: i32) -> i32 {
    if shape::needed(s) {
        // the same decision as vtext, so a measured width always matches the drawn one
        return (shape::layout_as(s, cap, None, text_kind(), &mut |_, _, _| {}) + 255) >> 8;
    }
    let mut pen = 0;
    let mut i = 0;
    while i < s.len() {
        let cp = vector::next_char(s, &mut i);
        pen += match vector::lookup_at(cp, cap) {
            Some(g) => vector::advance(g, cap),
            None => vector::box_size(cap).1 * 256,
        };
    }
    (pen + 255) >> 8
}

/// UTF-8 text in the outline face, (x0, y0) the top of the capitals, `cap` the cap height, all logical. Each glyph is
/// placed to a quarter of a physical pixel at the physical cap height, so text is sharp at every scale (section
/// 29); a character the font does not have draws as a box. Returns the end x, logical.
pub(super) fn vtext(x0: i32, y0: i32, s: &[u8], c: u32, cap: i32) -> i32 {
    if q() == 4 {
        return vtext_p(x0, y0, s, c, cap);
    }
    lceil(vtext_p(u(x0), u(y0), s, c, sz(cap)))
}

/// `vtext` in physical pixels.
fn vtext_p(x0: i32, y0: i32, s: &[u8], c: u32, cap: i32) -> i32 {
    let cap = vector::clamp_cap(cap);
    if shape::needed(s) {
        return vshaped(x0, y0, s, c, cap);
    }
    let base = y0 + cap;
    let gamma = vector::gamma_for(c);
    if let Some((l, t, w, h, off, adv)) = run(s, cap) {
        // SAFETY: mainline only; the run's bytes are not touched until the next `run`.
        let buf = unsafe { &(&*core::ptr::addr_of!(RUN_BUF))[off..off + w * h] };
        cover(x0 + l, base + t, w, h, buf, c, gamma);
        return x0 + ((adv + 255) >> 8);
    }
    let mut pen = x0 * 256;
    let mut i = 0;
    while i < s.len() {
        let cp = vector::next_char(s, &mut i);
        match vector::lookup_at(cp, cap) {
            Some(g) => {
                let px = pen >> 8;
                vector::glyph(g, cap, (pen >> 6) & 3, &mut |l, t, w, h, cov| cover(px + l, base + t, w, h, cov, c, gamma));
                pen += vector::advance(g, cap);
            }
            None => {
                let (bw, adv) = vector::box_size(cap);
                let bx = (pen >> 8) + (adv - bw) / 2;
                prect(bx, y0, bw, 1, c);
                prect(bx, base - 1, bw, 1, c);
                prect(bx, y0, 1, cap, c);
                prect(bx + bw - 1, y0, 1, cap, c);
                pen += adv * 256;
            }
        }
    }
    (pen + 255) >> 8
}

/// A line that needs shaping (right to left, Arabic): shaped and ordered by shape::layout as one isolated paragraph,
/// its direction from its own first strong character, so a call's text never reorders the text of another call (the
/// architect's rule for titles: the app's name and the desk's own marks are separate calls). Returns the end x.
fn vshaped(x0: i32, y0: i32, s: &[u8], c: u32, cap: i32) -> i32 {
    let base = y0 + cap;
    let gamma = vector::gamma_for(c);
    let start = x0 * 256;
    let w = shape::layout_as(s, cap, None, text_kind(), &mut |g, x, y| {
        let p = start + x;
        if g.boxed {
            let (bw, adv) = vector::box_size(cap);
            let bx = (p >> 8) + (adv - bw) / 2;
            prect(bx, y0, bw, 1, c);
            prect(bx, base - 1, bw, 1, c);
            prect(bx, y0, 1, cap, c);
            prect(bx + bw - 1, y0, 1, cap, c);
        } else {
            let px = p >> 8;
            vector::glyph_in(g.face, g.g, cap, (p >> 6) & 3, &mut |l, t, w, h, cov| cover(px + l, base + y + t, w, h, cov, c, gamma));
        }
    });
    (start + w + 255) >> 8
}

// ---- The text run cache (afriui.md section 30; the architect's follow-up 2 of step 1, and his conditions)

/// Runs longer than this are drawn glyph by glyph and never cached.
const RUN_MAX: usize = 120;
const RUN_SLOTS: usize = 128;
#[cfg(not(target_arch = "x86_64"))] const RUN_ARENA: usize = 64 * 1024; // the PC's size, and why: the end of this file
#[derive(Clone, Copy)]
struct Run {
    hash: u32,
    cap: i32,
    len: usize,
    bytes: [u8; RUN_MAX],
    off: u32,
    w: u16,
    h: u16,
    left: i16,
    top: i16,
    adv: i32,
    used: bool,
}
const NO_RUN: Run = Run { hash: 0, cap: 0, len: 0, bytes: [0; RUN_MAX], off: 0, w: 0, h: 0, left: 0, top: 0, adv: 0, used: false };
static mut RUNS: [Run; RUN_SLOTS] = [NO_RUN; RUN_SLOTS];
static mut RUN_BUF: [u8; RUN_ARENA] = [0; RUN_ARENA];
static mut RUN_USED: usize = 0;
static mut RUN_N: usize = 0;
/// (hits, runs made, times emptied), for the probe.
pub(super) static mut RUN_STATS: (u64, u64, u64) = (0, 0, 0);
/// The cache is on (`desk look runs on|off`), and a test switch that makes every key's hash collide (the
/// architect's condition: a hit compares the whole string, the cap height and the start, never the hash alone).
pub(super) static RUN_ON: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(true);
pub(super) static RUN_WEAK: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);

fn run_hash(s: &[u8], cap: i32) -> u32 {
    let h = s.iter().fold(0x811c_9dc5u32, |h, &b| (h ^ b as u32).wrapping_mul(0x0100_0193)) ^ (cap as u32).wrapping_mul(0x9e37_79b9);
    if RUN_WEAK.load(core::sync::atomic::Ordering::Relaxed) {
        h & 1
    } else {
        h
    }
}

/// Empty the run cache (before a new run when it is full, and from the probe). Nothing drawn from it is held.
pub(super) fn run_reset() {
    // SAFETY: mainline only.
    unsafe {
        for r in (&mut *core::ptr::addr_of_mut!(RUNS)).iter_mut() {
            r.used = false;
        }
        RUN_N = 0;
        RUN_USED = 0;
        RUN_STATS.2 += 1;
    }
}

/// The run for `s` at a cap height, from the cache or made now: (left, top, w, h, offset in RUN_BUF, advance in
/// 1/256 pixel), the box relative to the pen's start and the baseline. None: not cached (too long, a character the
/// font lacks, too big, or the cache is off); the caller draws glyph by glyph. The pen always starts on a whole pixel
/// (callers pass whole x), so the quarter pixel of the start is always 0 and is not part of the key.
fn run(s: &[u8], cap: i32) -> Option<(i32, i32, usize, usize, usize, i32)> {
    if !RUN_ON.load(core::sync::atomic::Ordering::Relaxed) || s.is_empty() || s.len() > RUN_MAX {
        return None;
    }
    let hash = run_hash(s, cap);
    let mut i = (hash.wrapping_mul(2654435761) >> 25) as usize % RUN_SLOTS;
    // SAFETY: mainline only; the slots and the arena are touched only here and in run_reset.
    let runs = unsafe { &mut *core::ptr::addr_of_mut!(RUNS) };
    for _ in 0..RUN_SLOTS {
        let r = &runs[i];
        if !r.used {
            break;
        }
        // a hit compares the whole key: the hash first, then the cap height, the length and every byte
        if r.hash == hash && r.cap == cap && r.len == s.len() && &r.bytes[..r.len] == s {
            // SAFETY: as above.
            unsafe { RUN_STATS.0 += 1 };
            return Some((r.left as i32, r.top as i32, r.w as usize, r.h as usize, r.off as usize, r.adv));
        }
        i = (i + 1) % RUN_SLOTS;
    }
    // a miss: first the run's box, then its coverage, glyph by glyph as `vtext` places them
    let (mut x0, mut y0, mut x1, mut y1, mut pen) = (i32::MAX, i32::MAX, i32::MIN, i32::MIN, 0i32);
    let mut k = 0;
    while k < s.len() {
        let g = vector::lookup_at(vector::next_char(s, &mut k), cap)?;
        let px = pen >> 8;
        vector::glyph(g, cap, (pen >> 6) & 3, &mut |l, t, w, h, _| {
            if w > 0 && h > 0 {
                x0 = x0.min(px + l);
                y0 = y0.min(t);
                x1 = x1.max(px + l + w as i32);
                y1 = y1.max(t + h as i32);
            }
        });
        pen += vector::advance(g, cap);
    }
    if x1 <= x0 || y1 <= y0 {
        return None; // spaces only: nothing to cache
    }
    let (w, h) = ((x1 - x0) as usize, (y1 - y0) as usize);
    if w * h > RUN_ARENA / 4 {
        return None;
    }
    // SAFETY: mainline only.
    unsafe {
        if RUN_USED + w * h > RUN_ARENA || RUN_N * 4 >= RUN_SLOTS * 3 {
            // empty it before any byte of the new run is written (as the glyph cache does)
            for r in runs.iter_mut() {
                r.used = false;
            }
            RUN_N = 0;
            RUN_USED = 0;
            RUN_STATS.2 += 1;
        }
        let off = RUN_USED;
        let buf = &mut (&mut *core::ptr::addr_of_mut!(RUN_BUF))[off..off + w * h];
        buf.fill(0);
        let (mut pen, mut k) = (0i32, 0);
        while k < s.len() {
            let g = vector::lookup_at(vector::next_char(s, &mut k), cap)?;
            let px = pen >> 8;
            vector::glyph(g, cap, (pen >> 6) & 3, &mut |l, t, gw, gh, cov| {
                for r in 0..gh {
                    let row = (t + r as i32 - y0) as usize * w + (px + l - x0) as usize;
                    for c in 0..gw {
                        let d = &mut buf[row + c];
                        *d = d.saturating_add(cov[r * gw + c]);
                    }
                }
            });
            pen += vector::advance(g, cap);
        }
        RUN_USED += w * h;
        RUN_N += 1;
        RUN_STATS.1 += 1;
        // a free slot: the table is at most three quarters full, so the probe ends
        let mut i = (hash.wrapping_mul(2654435761) >> 25) as usize % RUN_SLOTS;
        while runs[i].used {
            i = (i + 1) % RUN_SLOTS;
        }
        let mut bytes = [0u8; RUN_MAX];
        bytes[..s.len()].copy_from_slice(s);
        runs[i] = Run { hash, cap, len: s.len(), bytes, off: off as u32, w: w as u16, h: h as u16, left: x0 as i16, top: y0 as i16, adv: pen, used: true };
        Some((x0, y0, w, h, off, pen))
    }
}

/// Mix a glyph's coverage (w x h bytes) into the screen at (x, y), clipped as `rect` clips: to the box being
/// redrawn, to the screen, and to an app's window with its bottom-right corner cut.
fn cover(x: i32, y: i32, w: usize, h: usize, cov: &[u8], c: u32, gamma: &[u8; 256]) {
    cover_stride(x, y, w, h, cov, w, c, gamma);
}

/// One pixel of colour c at alpha a (1 to 254), clipped as `rect` clips (the box redrawn, the screen, an app's window
/// and its cut corner): the edge pixels of corners and outlines, without `cover`'s slices.
pub(super) fn mix1(x: i32, y: i32, a: u8, c: u32) {
    if one() {
        return mix_1x(x, y, a, c);
    }
    for yy in u(y)..u(y + 1) {
        for xx in u(x)..u(x + 1) {
            mix_p(xx, yy, a, c);
        }
    }
}

/// `mix1` for one physical pixel (look.rs's edge pixels), clipped as `fill_p` clips.
pub(super) fn mix_p(x: i32, y: i32, a: u8, c: u32) {
    if one() {
        return mix_1x(x, y, a, c);
    }
    let (dx, dy, dw, dh) = dclip_p();
    if x < dx.max(0) || y < dy.max(0) || x >= (dx + dw).min(pw()) || y >= (dy + dh).min(ph()) {
        return;
    }
    // SAFETY: mainline only.
    if let Some((cx, cy, cw, ch, k)) = unsafe { CLIP } {
        if x < u(cx) || y < u(cy) || x >= u(cx + cw) || y >= u(cy + ch) {
            return;
        }
        let zone = cy + ch - k;
        let ly = lfloor(y);
        if k > 0 && ly >= zone && x >= u(cx + cw - (ly - zone)) {
            return;
        }
    }
    crate::canvas::mix(x as usize, y as usize, c, a as u32);
}

/// One pixel at 1x: exactly the drawing before the scale.
fn mix_1x(x: i32, y: i32, a: u8, c: u32) {
    // SAFETY: mainline only.
    let (dx, dy, dw, dh) = unsafe { DCLIP };
    if x < dx.max(0) || y < dy.max(0) || x >= dx.saturating_add(dw).min(pw()) || y >= dy.saturating_add(dh).min(ph()) {
        return;
    }
    // SAFETY: mainline only.
    if let Some((cx, cy, cw, ch, k)) = unsafe { CLIP } {
        if x < cx || y < cy || x >= cx + cw || y >= cy + ch {
            return;
        }
        let zone = cy + ch - k;
        if k > 0 && y >= zone && x >= cx + cw - (y - zone) {
            return;
        }
    }
    crate::canvas::mix(x as usize, y as usize, c, a as u32);
}

/// `cover` with the coverage `stride` bytes a row; a stride of 0 reads the same row for every row (a flat alpha).
fn cover_stride(x: i32, y: i32, w: usize, h: usize, cov: &[u8], stride: usize, c: u32, gamma: &[u8; 256]) {
    // physical pixels: its callers are text at its physical size and look.rs (section 29)
    let (w, h, st) = (w as i32, h as i32, stride as i32);
    let (dx, dy, dw, dh) = dclip_p();
    let (mut x0, mut y0) = (x.max(dx).max(0), y.max(dy).max(0));
    let (mut x1, mut y1) = ((x + w).min(dx + dw).min(pw()), (y + h).min(dy + dh).min(ph()));
    let mut cutk = None;
    // SAFETY: mainline only.
    if let Some((cx, cy, cw, ch, k)) = unsafe { CLIP } {
        if one() {
            x0 = x0.max(cx);
            y0 = y0.max(cy);
            x1 = x1.min(cx + cw);
            y1 = y1.min(cy + ch);
            if k > 0 && y1 > cy + ch - k && x1 > cx + cw - k {
                cutk = Some((cx + cw, cy + ch - k));
            }
        } else {
            x0 = x0.max(u(cx));
            y0 = y0.max(u(cy));
            x1 = x1.min(u(cx + cw));
            y1 = y1.min(u(cy + ch));
            if k > 0 && y1 > u(cy + ch - k) && x1 > u(cx + cw - k) {
                cutk = Some((cx + cw, cy + ch - k));
            }
        }
    }
    if x1 <= x0 || y1 <= y0 {
        return;
    }
    let at = |xx: i32, yy: i32| ((yy - y) * st + (xx - x)) as usize;
    // black with no gamma (the soft shadows) takes the darkening path: the same pixels, half the work
    let dark = c == 0 && core::ptr::eq(gamma, &look::IDENT);
    let put = |x: usize, y: usize, w: usize, h: usize, a: &[u8]| {
        if dark {
            crate::canvas::shade(x, y, w, h, a, stride);
        } else {
            crate::canvas::blend(x, y, w, h, a, stride, c, gamma);
        }
    };
    match cutk {
        None => put(x0 as usize, y0 as usize, (x1 - x0) as usize, (y1 - y0) as usize, &cov[at(x0, y0)..]),
        Some((right, zone)) => {
            // row j of the cut is inset by j + 1 logical pixels, as in `fill_p`
            let one = one();
            for yy in y0..y1 {
                let ly = if one { yy } else { lfloor(yy) };
                let r = if ly < zone { x1 } else if one { x1.min(right - (ly - zone)) } else { x1.min(u(right - (ly - zone))) };
                if r > x0 {
                    put(x0 as usize, yy as usize, (r - x0) as usize, 1, &cov[at(x0, yy)..]);
                }
            }
        }
    }
}

/// The marks a person relies on are never see-through and never mixed (the architect, section 30): when a
/// see-through panel (the Spine, a toast, the notifications list, the Circle) lies over the cell window's title, its
/// file name, "unsigned" mark and Close anyway are drawn again over the panel, opaque, on the lintel's own ground.
/// Not where a window above the cell window hides them. Within the box being redrawn only.
fn marks_on_top() {
    if !look::glass() {
        return;
    }
    let s = st();
    let c = App::Cell as usize;
    if !s.wins[c].open || s.wins[c].min || cell_owner().is_none() {
        return;
    }
    let (x, y, _, _) = win_rect(c);
    let (_, _, ux, uw, ax, aw, _, _) = lintel_parts();
    let nx = x + 12 + 12 + 8;
    let right = (ux + uw).max(ax + aw);
    let th = title_h();
    let mb: Rect = (nx - 2, y + 6, right - nx + 4, th - 6);
    if mb.2 <= 0 {
        return;
    }
    let over = touches(dock_box(), mb)
        || toast_box().is_some_and(|b| touches(b, mb))
        || (s.notes_open && touches(panel_box(notes_box()), mb))
        || (s.launcher && touches(panel_box(launcher_box()), mb));
    if !over {
        return;
    }
    if let Some(p) = (0..s.nz).position(|k| s.z[k] == c) {
        if (p + 1..s.nz).any(|k| touches(win_rect(s.z[k]), mb)) {
            return;
        }
    }
    // SAFETY: mainline only; restored right after.
    let keep = unsafe { DCLIP };
    let (x0, y0) = (keep.0.max(mb.0), keep.1.max(mb.1));
    let (x1, y1) = ((keep.0 + keep.2).min(mb.0 + mb.2), (keep.1 + keep.3).min(mb.1 + mb.3));
    if x1 > x0 && y1 > y0 {
        // SAFETY: as above.
        unsafe { DCLIP = (x0, y0, x1 - x0, y1 - y0) };
        window_whole(c);
        // SAFETY: as above.
        unsafe { DCLIP = keep };
    }
}

/// Where the cell window's last drawn title put its parts: (window x, width, mark x, mark width, Close anyway x and
/// width, buttons x, name cut), for `desk cell titlecheck`. Mainline only.
static mut LINTEL: (i32, i32, i32, i32, i32, i32, i32, bool) = (0, 0, 0, 0, 0, 0, 0, false);

pub(super) fn lintel_parts() -> (i32, i32, i32, i32, i32, i32, i32, bool) {
    // SAFETY: mainline only.
    unsafe { LINTEL }
}

/// The narrowest lintel that holds an app's title whole: the icon, a name cut to "..", the unsigned mark, Close
/// anyway and the title buttons, with their gaps (afriui.md section 26, the architect's follow-up 1).
pub(super) fn lintel_min_w() -> i32 {
    lintel_min_w_in(lang::current())
}

/// The narrowest lintel in a given language: its words for the unsigned mark and Close anyway are measured, as the
/// title drawing draws them (the architect's condition 3, 13 Nov), so no language's mark is ever cut.
pub(super) fn lintel_min_w_in(l: lang::Lang) -> i32 {
    // the smallest the lintel ever draws: its text at 1x (a touch lintel too, when 2x would not fit: title_ts)
    lintel_need(l, 1, true, true)
}

/// The lintel's width with its text at scale `ts`: the icon, a name cut to "..", the unsigned mark when `unsigned`,
/// Close anyway when `offer`, and the title buttons, with their gaps.
pub(super) fn lintel_need(l: lang::Lang, ts: i32, unsigned: bool, offer: bool) -> i32 {
    let touch = st().touch;
    let isz = if touch { 16 } else { 12 };
    let bw = if touch { 44 } else { 22 };
    let uw = if unsigned { text_w(lang::text_in(l, lang::Msg::TitleUnsigned), ts) + 10 * ts + 6 * ts } else { 0 };
    let any = if offer { anyway_w(l, ts) + 8 * ts } else { 0 };
    let dots = text_w(b"..", ts) + ts;
    let buttons = if touch { 2 * bw + 8 } else { 3 * bw + 12 }; // minimise (both), maximise (pointer), close
    12 + isz + 8 + dots + 8 * ts + uw + any + buttons
}

/// The scale of a window's title text: 1x with the pointer; 2x with touch, except an app's cell window whose whole
/// title (its unsigned mark, and Close anyway, which can appear at any time) would not fit the window at 2x, as on a
/// phone 360 px wide: then 1x, so the mark is never cut (the narrow desk, 22 Nov). The buttons keep their 44 px.
pub(super) fn title_ts(a: usize) -> i32 {
    if !st().touch {
        return 1;
    }
    if APPS[a] != App::Cell {
        return 2;
    }
    let unsigned = cell_owner().is_some_and(|o| !o.1);
    let (_, _, w, _) = win_rect(a);
    if lintel_need(lang::current(), 2, unsigned, true) <= w {
        2
    } else {
        1
    }
}

/// The width of the red Close anyway button: its word with 2 px a side at scale `ts`, and never narrower than the
/// 84 px (x ts) it has always had, so the English title is the same as before.
pub(super) fn anyway_w(l: lang::Lang, ts: i32) -> i32 {
    (text_w(lang::text_in(l, lang::Msg::TitleAnyway), ts) + 4 * ts).max(84 * ts)
}

/// The longest start of `s` (whole characters) that fits in `room` pixels with ".." after it; (s, false) when all
/// of `s` fits, and an empty start when not even ".." would.
pub(super) fn fit(s: &[u8], room: i32, ts: i32) -> (&[u8], bool) {
    if text_w(s, ts) <= room {
        return (s, false);
    }
    let dots = text_w(b"..", ts) + ts;
    let (mut i, mut best) = (0, 0);
    while i < s.len() {
        let mut j = i;
        if vector_on() {
            vector::next_char(s, &mut j);
        } else {
            j += 1;
        }
        if text_w(&s[..j], ts) + dots > room {
            break;
        }
        best = j;
        i = j;
    }
    (&s[..best], true)
}

/// Horizontally resample one source coverage row of `src_w` pixels into `dst_w` pixels using
/// exact area-weighted box filtering so wide glyphs (`'m'`, `'w'`, `'M'`, `'W'`) fit the cell
/// at the exact same cap height and x-height as every other glyph.
fn resample_cov_row(src: &[u8], src_w: usize, dst: &mut [u8], dst_w: usize) {
    for dx in 0..dst_w {
        let s0 = dx * src_w;
        let s1 = (dx + 1) * src_w;
        let sx0 = s0 / dst_w;
        let sx1 = ((s1 + dst_w - 1) / dst_w).min(src_w);
        let mut acc = 0usize;
        for sx in sx0..sx1 {
            let ov = s1.min((sx + 1) * dst_w) - s0.max(sx * dst_w);
            acc += src[sx] as usize * ov;
        }
        dst[dx] = ((acc + src_w / 2) / src_w).min(255) as u8;
    }
}

/// Render one ASCII cell glyph using scaled anti-aliased `vector.rs` outlines when `!one() && vector_on()`,
/// clipped strictly inside the physical cell `[u(cx), u(cx+6)) x [u(cell_top), u(cell_top+cell_h))`.
/// Keeps one uniform `cap` across every glyph so x-height and baseline match across a line.
fn cell_vector_glyph(cx: i32, cell_top: i32, cell_h: i32, cap_top: i32, ch: u8, c: u32) -> bool {
    if one() || !vector_on() || ch < 33 || ch > 126 {
        return false;
    }
    let px0 = u(cx);
    let px1 = u(cx + 6);
    let cell_pw = px1 - px0;
    let py0 = u(cell_top);
    let py1 = u(cell_top + cell_h);
    if cell_pw <= 0 || py1 <= py0 {
        return false;
    }
    let cap = ((sz(face::CAP) * 5 + 3) / 7).clamp(vector::MIN_CAP, vector::MAX_CAP);
    let Some(g) = vector::lookup_at(ch as u32, cap) else {
        return false;
    };
    let base = u(cap_top) + cap;
    let gamma = vector::gamma_for(c);
    vector::glyph(g, cap, 0, &mut |_, t, gw, gh, cov| {
        if gw == 0 || gh == 0 {
            return;
        }
        let gy = base + t;
        let iy0 = gy.max(py0);
        let iy1 = (gy + gh as i32).min(py1);
        if iy1 <= iy0 {
            return;
        }
        if gw as i32 <= cell_pw {
            let gx = px0 + (cell_pw - gw as i32) / 2;
            let ix0 = gx.max(px0);
            let ix1 = (gx + gw as i32).min(px1);
            if ix1 > ix0 {
                let off = ((iy0 - gy) as usize) * gw + (ix0 - gx) as usize;
                cover_stride(ix0, iy0, (ix1 - ix0) as usize, (iy1 - iy0) as usize, &cov[off..], gw, c, gamma);
            }
        } else {
            let dst_w = (cell_pw as usize).min(64);
            let mut row_buf = [0u8; 64];
            for py in iy0..iy1 {
                let src_row = &cov[((py - gy) as usize) * gw..];
                resample_cov_row(src_row, gw, &mut row_buf, dst_w);
                cover_stride(px0, py, dst_w, 1, &row_buf[..dst_w], dst_w, c, gamma);
            }
        }
    });
    true
}

/// Monospace text (the Terminal, the file preview), clipped to `cols` cells of 6 px: every
/// glyph of the face is at most 5 wide, centred in its cell, so the columns stay aligned.
fn mono(x: i32, y: i32, s: &[u8], c: u32, cols: usize) {
    // SAFETY: mainline only.
    let (_, dy, _, dh) = unsafe { DCLIP };
    if y >= dy + dh || y + face::LINE_H <= dy {
        return; // a line outside the box being redrawn
    }
    for (i, &b) in s.iter().take(cols).enumerate() {
        let cx = x + i as i32 * 6;
        if cell_vector_glyph(cx, y, face::LINE_H, y, b, c) {
            continue;
        }
        let (w, rows) = face::glyph(b);
        glyph_at(cx + (5 - w) / 2, y, rows, w, c, 1);
    }
}

fn monument(cx: i32, top: i32, h: i32, c_top: u32, c_bot: u32) {
    if !one() {
        flagship::monument_aa(cx, top, h, c_top, c_bot);
        return;
    }
    for t in 0..h {
        let f = t * 100 / h.max(1);
        let outer = (6 + (128 * f * f) / 10000 + (30 * f) / 100) * h / 288;
        let outer = outer.max(1);
        let seam = (10 * (100 - f) / 100) * h / 288;
        let c = lerp(c_top, c_bot, f);
        let y = top + t;
        if cx - seam > cx - outer {
            rect(cx - outer, y, outer - seam, 1, c);
        }
        if cx + outer > cx + seam {
            rect(cx + seam, y, outer - seam, 1, c);
        }
    }
    let pw = (300 * h / 288).max(6);
    let ph = (6 * h / 288).max(1);
    rect(cx - pw / 2, top + h, pw, ph, c_top);
}

/// Andika's tile (section 32): the editor's indigo cloth, three short lines of cells and a gold cursor block. Dim: the
/// same drawing in the dark tones, while the shell is busy.
fn andika_icon(x: i32, y: i32, s: i32, dim: bool) {
    let u = |v: i32| v * s / 28;
    let r = (s / 7).max(2);
    let (ground, line, cursor) = if dim { (0x22_2A_40, 0x4A_50_60, 0x6A_5A_34) } else { (INDIGO, 0xB8_C0_E0, GOLD) };
    chip(x, y, s, s, r, ground);
    let t = u(2).max(1);
    for (k, w) in [(0, 16), (1, 11), (2, 7)] {
        rect(x + u(5), y + u(8) + k * u(5), u(w), t, line);
    }
    let ch = u(4).max(3);
    rect(x + u(14), y + u(18) + t - ch, u(3).max(2), ch, cursor); // the cursor after the last line
}

/// Hati's tile (OPEN_WITH_PLAN.md): a page of shea on laterite, a bold heading and three lines of text. Dim: the
/// same drawing in the dark tones, while the shell is busy.
fn hati_icon(x: i32, y: i32, s: i32, dim: bool) {
    let u = |v: i32| v * s / 28;
    let r = (s / 7).max(2);
    let (ground, page, ink, head) =
        if dim { (0x3A_24_1C, 0x5A_50_46, 0x3A_32_2C, 0x6A_5A_34) } else { (0x9A_3E_22, TEXT, 0x6A_5C_50, GOLD_DEEP) };
    chip(x, y, s, s, r, ground);
    let k = (s / 9).max(1); // the page's folded corner
    cut(x + u(7), y + u(4), u(14), u(20), 0, k, 0, 0, page);
    let t = u(2).max(1);
    rect(x + u(9), y + u(8), u(8), t + 1, head); // the heading
    for (j, w) in [(0, 10), (1, 10), (2, 6)] {
        rect(x + u(9), y + u(13) + j * u(3), u(w), t.min(u(1).max(1)), ink);
    }
}

/// Hesabu's tile (OPEN_WITH_PLAN.md): malachite with a three by three grid of cells, the chosen cell in gold. Dim:
/// the same drawing in the dark tones, while the shell is busy.
fn hesabu_icon(x: i32, y: i32, s: i32, dim: bool) {
    let u = |v: i32| v * s / 28;
    let r = (s / 7).max(2);
    let (ground, cell, chosen) = if dim { (0x1C_36_2A, 0x4A_50_48, 0x6A_5A_34) } else { (0x1F_6E_4A, 0xD6_EF_E0, GOLD) };
    chip(x, y, s, s, r, ground);
    let g = u(1).max(1); // the gap between cells
    let c = (u(18) - 2 * g) / 3;
    let (x0, y0) = (x + (s - (3 * c + 2 * g)) / 2, y + (s - (3 * c + 2 * g)) / 2);
    for j in 0..3 {
        for k in 0..3 {
            let col = if j == 1 && k == 1 { chosen } else { cell };
            rect(x0 + k * (c + g), y0 + j * (c + g), c, c, col);
        }
    }
}

/// Dira's tile (Dira = compass in Swahili): deep ocean blue with a globe grid and a gold compass needle.
fn dira_icon(x: i32, y: i32, s: i32) {
    let u = |v: i32| v * s / 28;
    let r = (s / 7).max(2);
    chip(x, y, s, s, r, 0x16_3A_56);
    cut_frame(x + u(5), y + u(5), u(18), u(18), u(5), u(5), u(5), u(5), 0x7E_B8_E6);
    rect(x + u(6), y + s / 2, u(16), u(1).max(1), 0x7E_B8_E6);
    rect(x + s / 2, y + u(6), u(1).max(1), u(16), 0x7E_B8_E6);
    // gold compass diamond at the centre
    chip(x + s / 2 - u(2), y + s / 2 - u(2), u(5).max(3), u(5).max(3), 1, GOLD);
}

/// A bundled app's tile by its CIRCLE_APPS index.
fn app_icon(k: usize, x: i32, y: i32, s: i32, dim: bool) {
    match CIRCLE_APPS[k].0 {
        "hati.wasm" => hati_icon(x, y, s, dim),
        "hesabu.wasm" => hesabu_icon(x, y, s, dim),
        _ => andika_icon(x, y, s, dim),
    }
}

fn icon(app: Option<App>, x: i32, y: i32, s: i32) {
    let u = |v: i32| v * s / 28; // design units on a 28 px grid
    let r = (s / 7).max(2); // the tile's cut corners
    match app {
        None => {
            // the Circle button: the monument on night, in a gold-dark cut frame
            chip(x, y, s, s, r, NIGHT);
            cut_frame(x, y, s, s, r, r, r, r, GOLD_DARK);
            monument(x + s / 2, y + u(4), u(17), GOLD_PALE, GOLD_DEEP);
        }
        Some(App::Files) => {
            chip(x, y, s, s, r, 0x33_22_12);
            rect(x + u(4), y + u(7), u(9), u(3), OCHRE); // tab
            cut(x + u(4), y + u(9), u(20), u(13), 0, (s / 14).max(1), (s / 14).max(1), 0, OCHRE);
            rect(x + u(4), y + u(12), u(20), u(1).max(1), 0xE8_A8_52); // fold highlight
        }
        Some(App::Terminal) => {
            if !one() {
                flagship::icon_terminal_aa(x, y, s);
                return;
            }
            chip(x, y, s, s, r, CHARCOAL);
            rect(x + u(3), y + u(4), u(22), u(1).max(1), LINE);
            // ">" then "_"
            let t = u(2).max(1);
            for k in 0..u(5).max(2) {
                rect(x + u(6) + k, y + u(10) + k, t, t, GOLD);
                rect(x + u(6) + k, y + u(10) + 2 * u(5).max(2) - k - 1, t, t, GOLD);
            }
            rect(x + u(14), y + u(19), u(8), t, GOLD);
        }
        Some(App::Settings) if s < 20 => {
            // at title-bar size: two bold sliders (three thin ones turn to mush, review D1)
            chip(x, y, s, s, r, INDIGO);
            rect(x + 2, y + s / 3, s - 4, 1, 0xB8_C0_E0);
            rect(x + 2, y + 2 * s / 3, s - 4, 1, 0xB8_C0_E0);
            rect(x + s / 4, y + s / 3 - 2, 3, 5, GOLD);
            rect(x + s - s / 4 - 3, y + 2 * s / 3 - 2, 3, 5, GOLD);
        }
        Some(App::Settings) => {
            chip(x, y, s, s, r, INDIGO);
            for (k, at) in [(0, 9), (1, 16), (2, 6)] {
                let yy = y + u(7) + k * u(7);
                rect(x + u(5), yy, u(18), u(1).max(1), 0xB8_C0_E0);
                rect(x + u(5) + u(at), yy - u(2), u(3).max(2), u(5).max(3), GOLD);
            }
        }
        Some(App::Cell) => {
            // an app's cell window: a charcoal tile with three rows of cells, the middle one gold
            chip(x, y, s, s, r, CHARCOAL);
            for (k, c) in [(0, DIM), (1, GOLD), (2, DIM)] {
                let yy = y + u(8) + k * u(5);
                rect(x + u(5), yy, u(18 - 4 * (k % 2)), u(2).max(1), c);
            }
        }
        Some(App::About) => {
            // the About tile wears the brand's kente cloth along its foot
            chip(x, y, s, s, r, 0x1A_14_10);
            monument(x + s / 2, y + u(4), u(15), GOLD_PALE, GOLD_DEEP);
            if s >= 20 {
                let k = r;
                weave(x, y + s - u(5), s, 1, &CLOTH[3], &|j: i32| {
                    let h = u(5);
                    cut_inset(j + s - h, s, k, k, k, k)
                });
            }
        }
    }
}

fn wallpaper() {
    flagship::wallpaper_layered();
}

#[allow(dead_code)]
fn wallpaper_legacy() {
    let sw = spine_w();
    // SAFETY: mainline only.
    let (cx0, cy0, cw, ch) = unsafe { DCLIP };
    let (y0, y1) = (cy0.max(0), (cy0 + ch).min(H()));
    for y in y0..y1 {
        rect(sw, y, W() - sw, 1, lerp(WALL_TOP, WALL_BOT, y * 100 / H()));
    }
    if st().wallpaper {
        // mud cloth (bogolanfini): a grid of small marks, a dot and a chevron in turn, one
        // shade above the soil, so they are felt more than seen (afriui.md section 6);
        // only the marks near the clip (a partial frame) are visited
        let (jy0, ix0) = (((y0 - 12 - 4) / 24).max(0), ((cx0 - sw - 12 - 4) / 24).max(0));
        let (mut y, mut j) = (12 + jy0 * 24, jy0);
        while y < (H() - 8).min(y1 + 4) {
            let (mut x, mut i) = (sw + 12 + ix0 * 24, ix0);
            while x < (W() - 8).min(cx0 + cw + 4) {
                if (i + j) % 2 == 0 {
                    rect(x, y, 2, 2, MUD);
                } else {
                    for k in 0..4 {
                        rect(x - 3 + k, y - 1 + k, 1, 1, MUD);
                        rect(x + 3 - k, y - 1 + k, 1, 1, MUD);
                    }
                }
                x += 24;
                i += 1;
            }
            y += 24;
            j += 1;
        }
        // the monument, faint, standing behind the windows; a warm glow at its foot
        let cx = sw + (W() - sw) / 2;
        let mh = (H() * 55 / 100).max(60);
        let top = (H() - mh) / 2 - 4;
        for k in 0..24 {
            let c = lerp(0x24_18_0E, WALL_BOT, k * 100 / 24);
            rect(cx - 200 + k * 4, top + mh + 6 + k / 3, 400 - k * 8, 1, c);
        }
        monument(cx, top, mh, 0x40_30_17, 0x20_17_0C);
        let word = b"AfriSovera";
        let tw = text_w(word, 2);
        text(cx - tw / 2, top + mh + 14, word, 0x33_27_15, 2);
    }
}

/// The Spine: the Circle button, the app tiles with their beads, then at the foot the
/// network, power, the bell and the clock; a woven edge on its right (section 6).
fn spine() {
    let s = st();
    if lying() {
        return bar();
    }
    let body = spine_w() - WEAVE;
    // the Spine stays opaque: it is the desk's edge, the wallpaper is not drawn under it, so a see-through Spine
    // would mix again over itself on every partial frame (found by desk verify on the first build)
    rect(0, 0, body, H(), NIGHT);
    flagship::spine_edge_polish(body);
    weave_v(body, 0, H(), 2, &KENTE);
    // the Circle button
    let (tx, ty, ts) = dock_tile(0);
    if s.launcher {
        chip(tx - 2, ty - 2, ts + 4, ts + 4, 5, GOLD_DEEP);
    }
    icon(None, tx, ty, ts);
    rect(8, ty + ts + 6, body - 16, 1, LINE);
    // the apps, each with a bead on the left edge: long and gold with focus, short when
    // open, a dot when minimised
    let foc = focused();
    for i in 1..=NTILES {
        let (tx, ty, ts) = dock_tile(i);
        let a = i - 1;
        let w = s.wins[a];
        let focus = foc == Some(a);
        if !one() {
            if focus {
                flagship::dock_glass_pill(tx - 3, ty - 3, ts + 6, ts + 6, true);
            } else if w.open {
                flagship::dock_glass_pill(tx - 2, ty - 2, ts + 4, ts + 4, false);
            }
        } else if focus {
            chip(tx - 2, ty - 2, ts + 4, ts + 4, 5, SURFACE2);
        }
        icon(Some(APPS[a]), tx, ty, ts);
        flagship::tile_bevel(tx, ty, ts, focus);
        if w.open {
            let bh = if focus { ts - 8 } else if w.min { 4 } else { 10 };
            if !one() {
                flagship::dock_bead_polish(0, ty + (ts - bh) / 2, 3, bh, focus, false);
            } else {
                chip(0, ty + (ts - bh) / 2, 3, bh, 1, if focus { GOLD } else { GOLD_DEEP });
            }
            if w.min {
                // minimised: a gold dot on the tile's corner says the window is kept here (section 33)
                chip(tx + ts - 6, ty + ts - 6, 7, 7, 2, NIGHT);
                chip(tx + ts - 5, ty + ts - 5, 5, 5, 1, GOLD);
            }
        }
    }
    let (dx, dy, ds) = dock_tile(NTILES + 1);
    dira_icon(dx, dy, ds);
    #[cfg(target_arch = "x86_64")]
    if !lying() {
        let (sx, sy, ss) = dock_tile(NTILES + 2);
        if sy + ss + 4 < H() - 190 {
            studio_icon(sx, sy, ss, super::studio_snap().0);
        }
    }

    // the foot, bottom up: clock, bell, power, network
    let mid = body / 2;
    let secs = clock_secs();
    let (hh, mm) = ((secs / 3600) % 24, (secs / 60) % 60);
    let mut l = Line::new();
    let mut under = Line::new();
    if s.clock24 {
        l.two(hh).s(b":").two(mm);
        under.s(lang::t(lang::Msg::ClockUtc));
    } else {
        let h12 = if hh % 12 == 0 { 12 } else { hh % 12 };
        l.u(h12).s(b":").two(mm);
        under.s(if hh < 12 { locale::am(lang::current()) } else { locale::pm(lang::current()) });
    }
    // the time in the language's own digits (stage 7: Marathi, Nepali), drawn for people, never parsed
    let l = {
        let mut n = Line::new();
        locale::native(lang::current(), l.get(), &mut |b: &[u8]| {
            n.s(b);
        });
        n
    };
    rect(8, H() - 30, body - 16, 1, LINE);
    text(mid - text_w(l.get(), 1) / 2, H() - 23, l.get(), GOLD, 1);
    text(mid - text_w(under.get(), 1) / 2, H() - 12, under.get(), DIM, 1);

    // bell, with the count of unread notices
    let (_, by, _, _) = bell_box();
    let gx = mid - 13;
    let gy = by - 3;
    let bc = if s.notes_open { GOLD } else { TEXT };
    rect(gx + 9, gy + 6, 8, 7, bc);
    rect(gx + 8, gy + 12, 10, 2, bc);
    rect(gx + 11, gy + 15, 4, 2, bc);
    if s.unread > 0 {
        chip(gx + 17, gy + 2, 10, 11, 2, RED);
        let mut t = [0u8; 20];
        text(gx + 20, gy + 3, num(s.unread as u64, &mut t), TEXT, 1);
    }
    power_net(mid - 11, H() - 78, mid - 10, H() - 100);
    // the power button: a ring broken at the top with a bar through the gap
    let (_, py, _, ph) = power_btn_box();
    let (cx, cy) = (mid, py + ph / 2);
    let c = if s.power > 0 { GOLD } else { DIM };
    cut_frame(cx - 7, cy - 6, 14, 14, 4, 4, 4, 4, c);
    rect(cx - 2, cy - 7, 4, 3, NIGHT); // the ring's gap
    rect(cx - 1, cy - 9, 2, 8, c); // the bar
    if super::recording() {
        let rw = (body - 6).max(24);
        let ry = H() - 180;
        chip(3, ry, rw, 14, 3, RED);
        let rb = lang::t(lang::Msg::RecBadgeShort);
        text(3 + (rw - text_w(rb, 1)) / 2, ry + 3, rb, TEXT, 1);
    }
}

// ---- The trial mark (safe updates U4; the architect's note 1 and the desk designer's look, 15 Nov 2026) ----
//
// While a new version runs on trial, nothing is saved: the Spine says so for as long as the trial runs. A flat OCHRE
// band with TERM_BG text (6.9:1), square corners, no hover or pressed change, a 2 px edge of diagonal caution stripes,
// "TRIAL" alone on the upright Spine (the designer and the architect, 22 Nov: "unsaved" never fits its 36 px; the tap
// says the rest); on the lying bar the phrase "TRIAL unsaved" (one string, so a right-to-left language keeps its own
// order), left of the network and power glyphs when it fits there, else a strip the screen's width just above the bar, which the free
// space gives up (`foot_h`), so it never covers a tile, a window or a panel. A sign, never a button. Opaque, drawn
// after every see-through panel (the Spine, the Circle, a toast, the notifications list) and before the power panel.

/// The room the phrase has on the lying bar on a screen w wide, from the app tiles to TRIAL_GLYPH_GAP before the
/// network and power glyphs, less 6 px a side (shared with `fit_report`).
pub(super) fn trial_bell_room(w: i32) -> i32 {
    bar_right_at(w) - TRIAL_GLYPH_GAP - lying_tiles_end_at(w) - 12
}

/// The room the phrase has in the strip above the lying bar on a screen w wide: less the stripes and 6 px a side.
pub(super) fn trial_strip_room(w: i32) -> i32 {
    w - 2 * 2 - 2 * 6
}

/// Where the mark is: the upright band, beside the bell (the strip's height 0), or the strip above the bar.
enum TrialPlace {
    Upright,
    Bell,
    Strip,
}

fn trial_place() -> Option<TrialPlace> {
    if trial_version() == 0 {
        return None;
    }
    if !lying() {
        return Some(TrialPlace::Upright);
    }
    if !trial_strip_forced() && text_w(lang::t(lang::Msg::TrialPhrase), 1) <= trial_bell_room(W()) {
        Some(TrialPlace::Bell)
    } else {
        Some(TrialPlace::Strip)
    }
}

/// The strip's height above the lying bar while it shows, else 0 (desk.rs `foot_h`).
pub(super) fn trial_strip_h() -> i32 {
    match trial_place() {
        Some(TrialPlace::Strip) => TRIAL_STRIP_H,
        _ => 0,
    }
}

/// The mark's box: the upright band above the power button (30 px, the Spine's width), the run left of the bell, or
/// the strip above the bar. The tap target is the whole box.
fn trial_layout() -> Option<Rect> {
    Some(match trial_place()? {
        TrialPlace::Upright => {
            let (_, py, _, _) = power_btn_box();
            (0, py - 30, spine_w() - WEAVE, 30)
        }
        TrialPlace::Bell => {
            // on the bar's row, ending TRIAL_GLYPH_GAP before the network and power glyphs (never over them or the bell)
            let (_, by, _, bh) = bell_box();
            let w = text_w(lang::t(lang::Msg::TrialPhrase), 1) + 12;
            (bar_right_x() - TRIAL_GLYPH_GAP - w, by, w, bh)
        }
        TrialPlace::Strip => (0, H() - bar_h() - TRIAL_STRIP_H, W(), TRIAL_STRIP_H),
    })
}

/// The mark's box, for the tap and the damage.
pub(super) fn trial_box() -> Option<Rect> {
    trial_layout()
}

fn trial_mark() {
    let Some((x, y, w, h)) = trial_layout() else { return };
    rect(x, y, w, h, OCHRE);
    if !lying() {
        // caution stripes along the top and bottom edges
        for r in 0..2 {
            let mut xx = x + r;
            while xx < x + w {
                rect(xx, y + r, 2, 1, TERM_BG);
                rect(xx, y + h - 2 + r, 2, 1, TERM_BG);
                xx += 5;
            }
        }
        let a = lang::t(lang::Msg::TrialMark);
        text(x + (w - text_w(a, 1)) / 2, y + (h - face::CAP) / 2, a, TERM_BG, 1);
    } else {
        // the stripes at the strip's two ends
        for r in 0..2 {
            let mut yy = y + r;
            while yy < y + h {
                rect(x + r, yy, 1, 2, TERM_BG);
                rect(x + w - 2 + r, yy, 1, 2, TERM_BG);
                yy += 5;
            }
        }
        // the phrase centred as one line, in the order the language gives it
        let p = lang::t(lang::Msg::TrialPhrase);
        text(x + (w - text_w(p, 1)) / 2, y + (h - face::CAP) / 2, p, TERM_BG, 1);
    }
}

/// The power panel: the menu (Shut down, Restart) or its confirm, beside the Spine's foot.
fn power_panel() {
    let s = st();
    let (x, y, w, h) = power_box();
    shadow(x, y, w, h, CUT, 0, CUT, 0, 4, look::REACH); // soft, as every panel (opaque itself)
    cut(x, y, w, h, CUT, 0, CUT, 0, 0x16_11_0E);
    cut_frame(x, y, w, h, CUT, 0, CUT, 0, GOLD_DARK);
    let (b1, b2) = power_buttons();
    let button = |b: (i32, i32, i32, i32), label: &[u8], c: u32, tc: u32| {
        chip(b.0, b.1, b.2, b.3, 3, c);
        text(b.0 + (b.2 - text_w(label, 1)) / 2, b.1 + (b.3 - face::CAP) / 2, label, tc, 1);
    };
    match s.power {
        1 => {
            text(x + 14, y + 10, lang::t(lang::Msg::PowerTitle), GOLD, 1);
            button(b1, lang::t(lang::Msg::PowerOff), SURFACE2, TEXT);
            button(b2, lang::t(lang::Msg::PowerRestart), SURFACE2, TEXT);
        }
        _ => {
            let off = s.power == 2;
            text(x + 14, y + 10, lang::t(if off { lang::Msg::PowerOffAsk } else { lang::Msg::PowerRestartAsk }), GOLD, 1);
            text(x + 14, y + 28, lang::t(lang::Msg::PowerUnsaved), DIM, 1);
            button(b1, lang::t(if off { lang::Msg::PowerOff } else { lang::Msg::PowerRestart }), RED, TEXT);
            button(b2, lang::t(lang::Msg::PowerCancel), SURFACE2, TEXT);
        }
    }
}

/// The Spine lying down as a bar along the bottom (a phone held upright, afriui-phone-plan.md
/// P1): the woven edge on top, the Circle button and the apps in a row with their beads along
/// the bottom edge, then network, power, the bell and the clock at the right end.
fn bar() {
    let s = st();
    let top = H() - bar_h();
    rect(0, top, W(), bar_h(), NIGHT);
    weave(0, top, W(), 2, &KENTE, &|_| (0, 0));
    let (tx, ty, ts) = dock_tile(0);
    if s.launcher {
        chip(tx - 2, ty - 2, ts + 4, ts + 4, 5, GOLD_DEEP);
    }
    icon(None, tx, ty, ts);
    let (t1, _, _) = dock_tile(1);
    rect((tx + ts + t1) / 2, ty + 6, 1, ts - 12, LINE);
    let foc = focused();
    for i in 1..=dock_shown() {
        let (tx, ty, ts) = dock_tile(i);
        let a = i - 1;
        let w = s.wins[a];
        let focus = foc == Some(a);
        if !one() {
            if focus {
                flagship::dock_glass_pill(tx - 3, ty - 3, ts + 6, ts + 6, true);
            } else if w.open {
                flagship::dock_glass_pill(tx - 2, ty - 2, ts + 4, ts + 4, false);
            }
        } else if focus {
            chip(tx - 2, ty - 2, ts + 4, ts + 4, 5, SURFACE2);
        }
        icon(Some(APPS[a]), tx, ty, ts);
        flagship::tile_bevel(tx, ty, ts, focus);
        if w.open {
            let bw = if focus { ts - 8 } else if w.min { 4 } else { 10 };
            if !one() {
                flagship::dock_bead_polish(tx + (ts - bw) / 2, H() - 4, bw, 3, focus, true);
            } else {
                chip(tx + (ts - bw) / 2, H() - 4, bw, 3, 1, if focus { GOLD } else { GOLD_DEEP });
            }
        }
    }
    // the clock at the right end, hours and minutes over UTC (or am/pm)
    let secs = clock_secs();
    let (hh, mm) = ((secs / 3600) % 24, (secs / 60) % 60);
    let (mut l, mut under) = (Line::new(), Line::new());
    if s.clock24 {
        l.two(hh).s(b":").two(mm);
        under.s(lang::t(lang::Msg::ClockUtc));
    } else {
        let h12 = if hh % 12 == 0 { 12 } else { hh % 12 };
        l.u(h12).s(b":").two(mm);
        under.s(if hh < 12 { locale::am(lang::current()) } else { locale::pm(lang::current()) });
    }
    // the time in the language's own digits (stage 7: Marathi, Nepali), drawn for people, never parsed
    let l = {
        let mut n = Line::new();
        locale::native(lang::current(), l.get(), &mut |b: &[u8]| {
            n.s(b);
        });
        n
    };
    let (cx, cy, cw, _) = clock_box();
    let mid = cx + cw / 2;
    rect(cx, cy + WEAVE + 8, 1, 36, LINE);
    text(mid - text_w(l.get(), 1) / 2, cy + WEAVE + 10, l.get(), GOLD, 1);
    text(mid - text_w(under.get(), 1) / 2, cy + WEAVE + 23, under.get(), DIM, 1);
    // the bell with its count, left of the clock
    let (bx, by, bw, bh) = bell_box();
    let (gx, gy) = (bx + bw / 2 - 13, by + bh / 2 - 11);
    let bc = if s.notes_open { GOLD } else { TEXT };
    rect(gx + 9, gy + 6, 8, 7, bc);
    rect(gx + 8, gy + 12, 10, 2, bc);
    rect(gx + 11, gy + 15, 4, 2, bc);
    if s.unread > 0 {
        chip(gx + 17, gy + 2, 10, 11, 2, RED);
        let mut t = [0u8; 20];
        text(gx + 20, gy + 3, num(s.unread as u64, &mut t), TEXT, 1);
    }
    let mid_y = top + WEAVE + (bar_h() - WEAVE) / 2;
    if bar_narrow() {
        // one column by the bell: the network glyph over power (the narrow bar, 22 Nov)
        let x = bar_right_x();
        power_net(x + 2, mid_y + 3, x + 4, mid_y - 15);
    } else {
        power_net(W() - 150, mid_y - 6, W() - 190, mid_y - 6);
    }
    if super::recording() {
        let rw = 30;
        let rx = match trial_layout() {
            Some((tx, _, _, _)) if matches!(trial_place(), Some(TrialPlace::Bell)) => (tx - rw - 4).max(4),
            _ => (bar_right_x() - rw - 4).max(4),
        };
        let ry = top + WEAVE + 2;
        chip(rx, ry, rw, 12, 2, RED);
        let rb = lang::t(lang::Msg::RecBadgeShort);
        text(rx + (rw - text_w(rb, 1)) / 2, ry + 2, rb, TEXT, 1);
    }
}

/// The power glyph at (px, py) and the network glyph at (nx, ny), on the Spine or the bar.
fn power_net(px: i32, py: i32, nx: i32, ny: i32) {
    // power: no battery driver yet, so a plug and "AC" (no fake levels)
    rect(px, py + 3, 7, 6, TEXT);
    rect(px + 1, py, 1, 3, TEXT);
    rect(px + 5, py, 1, 3, TEXT);
    rect(px + 3, py + 9, 1, 3, TEXT);
    text(px + 10, py + 2, lang::t(lang::Msg::PowerAc), DIM, 1);
    // network: a link glyph, gold with a lease, dim without, crossed without a device
    let (present, ip) = (crate::virtio::net_present(), crate::virtio::dhcp_ip());
    let c = if !present {
        LINE
    } else if ip != [0u8; 4] {
        GOLD
    } else {
        DIM
    };
    rect(nx, ny + 1, 8, 6, c);
    rect(nx + 12, ny + 7, 8, 6, c);
    rect(nx + 3, ny + 7, 2, 4, c);
    rect(nx + 3, ny + 10, 12, 2, c);
    rect(nx + 15, ny + 4, 2, 4, c);
    if !present {
        for k in 0..14 {
            rect(nx + 3 + k, ny + k, 2, 1, RED);
        }
    }
}

fn window(a: usize) {
    // motion (afriui.md section 17): while it unfolds, the window is clipped to its lintel and
    // a third of its body per frame; what lies below (wallpaper, lower windows) is already drawn
    if let Some(rows) = unfold_rows(a) {
        let (x, y, w, _) = win_rect(a);
        // SAFETY: mainline only; restored right after.
        let keep = unsafe { DCLIP };
        let (x0, y0) = (keep.0.max(x), keep.1.max(y));
        let (x1, y1) = ((keep.0 + keep.2).min(x + w + 4), (keep.1 + keep.3).min(y + rows));
        if x1 > x0 && y1 > y0 {
            // SAFETY: as above.
            unsafe { DCLIP = (x0, y0, x1 - x0, y1 - y0) };
            window_whole(a);
        }
        // SAFETY: as above.
        unsafe { DCLIP = keep };
        return;
    }
    window_whole(a);
}

fn window_whole(a: usize) {
    let s = st();
    let (x, y, w, h) = win_rect(a);
    let th = title_h();
    let focus = focused() == Some(a);
    let k = win_cut(a);
    let ins = |j: i32| cut_inset(j, h, k, 0, k, 0);
    // the shadow (soft, or the hard relief of a carving), then the window over it
    // the focused window casts the full shadow; the others a short one (afriui.md section 30: they sink back, and
    // their shadows were most of the ARM frame's cost)
    if win_fit(a) == 0 {
        // a window filling the space or a half casts no shadow: it lies flat on the desk (section 33)
        shadow(x, y, w, h, k, 0, k, 0, 4, if focus { look::REACH } else { 3 });
    }
    cut(x, y, w, h, k, 0, k, 0, if focus { SURFACE } else { SURFACE_OFF });
    // the lintel (title bar), with its corner's edge pixels in the lintel's colour
    if q() == 4 {
        for j in 0..th {
            let (l, r) = ins(j);
            let c = if focus { TITLE_ON } else { TITLE_OFF };
            rect(x + l, y + j, w - l - r, 1, c);
            look::edges(x, y, w, h, j, k, 0, k, 0, c, 255);
        }
    } else {
        // above 1x: the window's own shape in the lintel's colour, clipped to the lintel's rows, so its corner is
        // the same curve as the window's at the physical size (section 29)
        // SAFETY: mainline only; restored below.
        let keep = unsafe { DCLIP };
        let (y0, y1) = (keep.1.max(y), (keep.1 + keep.3).min(y + th));
        if y1 > y0 {
            // SAFETY: mainline only.
            unsafe { DCLIP = (keep.0, y0, keep.2, y1 - y0) };
            cut(x, y, w, h, k, 0, k, 0, if focus { TITLE_ON } else { TITLE_OFF });
            // SAFETY: mainline only.
            unsafe { DCLIP = keep };
        }
    }
    rect(x, y + th, w, 1, LINE);
    let band = 6; // the cloth: three woven rows (4 px was too thin to read focus at a glance, review S1)
    let isz = if s.touch { 16 } else { 12 };
    icon(Some(APPS[a]), x + 12, y + band + (th - band - isz) / 2, isz);
    let ts = title_ts(a);
    // an app's cell window wears its file name, and "unsigned" when it is not bundled or verified: the desk draws
    // both, and the app cannot set or cover them (afriui.md section 25, security-model.md section 4)
    let (name, signed) = match (APPS[a], cell_owner()) {
        (App::Cell, Some(o)) => o,
        _ => (APPS[a].name(), true),
    };
    let ty = y + band + (th - band - face::CAP * ts) / 2;
    // the name gets what is left of the lintel after the "unsigned" mark, the Close anyway button and the title
    // buttons: the mark always shows whole, and a name too long for the rest is cut with ".."
    let nx = x + 12 + isz + 8;
    let uw = if signed { 0 } else { text_w(lang::t(lang::Msg::TitleUnsigned), ts) + 10 * ts };
    let (tcl, tmn) = title_buttons(a);
    let right = if APPS[a] == App::Cell && cell_offer() { anyway_box(a).0 } else if s.touch { tcl.0 } else { tmn.0 };
    let room = right - 6 * ts - nx - if signed { 0 } else { uw + 8 * ts };
    let (shown, cut) = fit(name, room, ts);
    let mut end = text(nx, ty, shown, if focus { TEXT } else { DIM }, ts);
    if cut {
        end = text(end + ts, ty, b"..", DIM, ts);
    }
    let mut ux = 0;
    if !signed {
        ux = if shown.is_empty() && !cut { nx } else { end + 8 * ts };
        chip(ux, ty - 3 * ts, uw, (face::CAP + 6) * ts, 2, OCHRE);
        text(ux + 5 * ts, ty, lang::t(lang::Msg::TitleUnsigned), TERM_BG, ts);
    }
    if APPS[a] == App::Cell {
        let (ax, _, aw, _) = if cell_offer() { anyway_box(a) } else { (right, 0, 0, 0) };
        // SAFETY: mainline only.
        unsafe { LINTEL = (x, w, ux, uw, ax, aw, if s.touch { tcl.0 } else { tmn.0 }, cut) };
    }
    if APPS[a] == App::Cell && cell_offer() {
        let (ax, ay, aw, ah) = anyway_box(a);
        chip(ax, ay, aw, ah, 3, RED);
        let ca = lang::t(lang::Msg::TitleAnyway);
        text(ax + (aw - text_w(ca, ts)) / 2, ay + (ah - face::CAP * ts) / 2, ca, TEXT, ts);
    }
    // buttons: minimise (pointer only) and close, cut-corner chips
    let (cl, mn) = title_buttons(a);
    let hot = s.hover_close == Some(a);
    if hot {
        chip(cl.0, cl.1, cl.2, cl.3, 3, RED);
    }
    let c = if focus || hot { TEXT } else { DIM };
    let (cx, cy) = (cl.0 + cl.2 / 2, cl.1 + cl.3 / 2);
    let arm = if s.touch { 6 } else { 4 };
    for k in -arm..=arm {
        rect(cx + k, cy + k, 2, 1, c);
        rect(cx + k, cy - k, 2, 1, c);
    }
    rect(mn.0 + mn.2 / 2 - 4, mn.1 + mn.3 / 2 + 2, 9, 2, c);
    if let Some(mb) = max_button(a) {
        // maximise: one square; restore (the window fills the space or a half): two squares, one behind the other
        let (cx, cy) = (mb.0 + mb.2 / 2, mb.1 + mb.3 / 2);
        let sq = |x: i32, y: i32, w: i32, h: i32| {
            rect(x, y, w, 2, c);
            rect(x, y + h - 1, w, 1, c);
            rect(x, y, 1, h, c);
            rect(x + w - 1, y, 1, h, c);
        };
        if win_fit(a) == 0 {
            sq(cx - 4, cy - 4, 9, 9);
        } else {
            sq(cx - 2, cy - 5, 7, 7);
            rect(cx - 5, cy - 2, 7, 7, if focus { TITLE_ON } else { TITLE_OFF });
            sq(cx - 5, cy - 2, 7, 7);
        }
    }
    // body: whatever the app draws stays inside the window and keeps its cut corner
    let (bx, by, bw, bh) = (x + 1, y + th + 1, w - 2, h - th - 2);
    // SAFETY: mainline only; cleared right after the body is drawn.
    unsafe { CLIP = Some((bx, by, bw, bh, (k - 1).max(0))) };
    match APPS[a] {
        App::Files => files_app(a, bx, by, bw, bh),
        App::Terminal => terminal_app(bx, by, bw, bh),
        App::Settings => settings_app(a, bx, by, bw, bh),
        App::About => about_app(bx, by, bw, bh),
        App::Cell => cell_app(bx, by, bw, bh),
    }
    // SAFETY: as above.
    unsafe { CLIP = None };
    // the outline, then the cloth along the top of the focused window's lintel
    cut_frame(x, y, w, h, k, 0, k, 0, if focus { GOLD_DEEP } else { LINE }); // review S1: gold-dark was too muddy
    if !one() {
        flagship::window_chrome_polish(x, y, w, h, th, k, band, focus);
    }
    flagship::window_lintel_polish(x, y, w, k, band, focus);
    if focus {
        weave(x, y, w, band / 2, &CLOTH[a], &ins);
    }
}

/// The 16 colour roles of a cell window (afriui.md section 24), in Andika's order: text, dim, keyword, string,
/// comment, number, punct, gutter, gutter-current, selection, status, status-dim, cursor-line, error, ok,
/// accent. As a background, role 0 is the body itself. The contrast review is stage 4.
/// Every text role reads at 4.5:1 or more on the body (TERM_BG), the cursor line (12) and the selection (9): the
/// architect's floor (section 32, 14 Nov), graded by desk-cell from `desk cell roles`. Dim, string, punct, gutter and
/// error were lifted in lightness with their hues kept; the selection stays as it was (the native apps engineer's
/// choice: it is the ground people steer by while editing).
const CELL_ROLES: [u32; 16] = [
    TERM_TEXT,   // 0 text
    0xA3_98_8B,  // 1 dim (was 8A7E6E)
    GOLD,        // 2 keyword
    0x33_AE_75,  // 3 string, malachite lifted (was GREEN 2E9E6A)
    DIM,         // 4 comment
    OCHRE,       // 5 number
    0xDC_81_5D,  // 6 punct, terracotta lifted (was C4562B)
    0xA5_98_89,  // 7 gutter (was 6E6254)
    GOLD_DEEP,   // 8 gutter-current
    0x3A_2E_22,  // 9 selection
    TEXT,        // 10 status
    DIM,         // 11 status-dim
    0x1C_16_12,  // 12 cursor-line
    0xE8_79_6F,  // 13 error (was E04A3C)
    0x4F_C0_8A,  // 14 ok
    0x7A_9C_E0,  // 15 accent
];

/// `desk cell roles`: the colours the contrast grade reads (the body, the 16 roles, and the title's two marks on
/// their own grounds).
pub(super) fn cell_roles_report() {
    crate::kprint!("[desk] cell roles: body {:06X};", TERM_BG);
    for (i, c) in CELL_ROLES.iter().enumerate() {
        crate::kprint!(" {}={:06X}", i, c);
    }
    crate::kprintln!("; unsigned {:06X} on {:06X}, close anyway {:06X} on {:06X}", TERM_BG, OCHRE, TEXT, RED);
}

/// A cell window's body: role 0 behind, then each row's cells (only the rows inside the box being redrawn),
/// then the cursor in gold. On PC, if the app submitted a Section 7.10 display list, composite it instead.
fn cell_app(x: i32, y: i32, w: i32, h: i32) {
    #[cfg(target_arch = "x86_64")]
    if super::cell_gfx::active() {
        cell_app_gfx(x, y, w, h);
        return;
    }
    rect(x, y, w, h, TERM_BG);
    let (cols, rows) = cell_grid();
    let g = cell_cells();
    let (cc, cr, shape) = cell_cursor_at();
    // SAFETY: mainline only.
    let (_, dy, _, dh) = unsafe { DCLIP };
    for r in 0..rows {
        let (_, top, _, _) = cell_box(0, r);
        if top >= dy + dh || top + CELL_H <= dy {
            continue; // a row outside the box being redrawn
        }
        for c in 0..cols {
            let (cx, _, _, _) = cell_box(c, r);
            let at = (r * CELL_COLS + c) * 2;
            let (ch, attr) = (g[at], g[at + 1]);
            let bg = (attr >> 4) as usize;
            if bg != 0 {
                rect(cx, top, CELL_W, CELL_H, CELL_ROLES[bg]);
            }
            let mut fg = CELL_ROLES[(attr & 15) as usize];
            let here = c == cc && r == cr;
            if here && shape == 2 {
                rect(cx, top, CELL_W, CELL_H, GOLD);
                fg = TERM_BG;
            }
            let (off, len) = cell_side(c, r);
            if len == CELL_CONT {
                // the second half of a wide cluster: its first cell draws it
            } else if len > 0 {
                let wide = c + 1 < cols && cell_side(c + 1, r).1 == CELL_CONT;
                let cw = CELL_W * if wide { 2 } else { 1 };
                let o = off as usize;
                cell_cluster(cx, top, cw, &cell_pool(r)[o..o + len as usize], fg);
            } else {
                cell_glyph(cx, top + 1, ch, fg);
            }
            if here && shape == 1 {
                rect(cx, top + 1, 1, face::CAP, GOLD);
            } else if here && shape == 3 {
                rect(cx, top + 1 + face::CAP + 1, CELL_W, 1, GOLD);
            }
        }
    }
}

/// The smallest cap a text cell's cluster is shrunk to (the architect's floor), and room above the cap for marks.
const CELL_FIT_CAP: i32 = 8;

/// Composite a validated AFR-0001 Section 7.10 display list inside the Cell window interior `(x, y, w, h)`.
/// `CLIP` is already set by `window_whole()`, and each `OP_CLIP` intersects with `(x, y, w, h)`.
#[cfg(target_arch = "x86_64")]
fn gfx_fill_a(x: i32, y: i32, w: i32, h: i32, c: u32, a: u8) {
    if w <= 0 || h <= 0 || a == 0 {
        return;
    }
    if a == 255 {
        rect(x, y, w, h, c);
        return;
    }
    let (px0, py0, px1, py1) = if one() {
        (x, y, x.saturating_add(w), y.saturating_add(h))
    } else {
        (u(x), u(y), u(x.saturating_add(w)), u(y.saturating_add(h)))
    };
    let (pw_i, ph_i) = (px1 - px0, py1 - py0);
    if pw_i <= 0 || ph_i <= 0 {
        return;
    }
    let row = [a; 64];
    let mut cx = px0;
    while cx < px1 {
        let n = (px1 - cx).min(64);
        cover_stride(cx, py0, n as usize, ph_i as usize, &row[..n as usize], 0, c, &look::IDENT);
        cx += n;
    }
}

#[cfg(target_arch = "x86_64")]
fn gfx_vtext_face(x0: i32, y0: i32, s: &[u8], c: u32, cap: i32, face: u8) {
    if face == 0 || shape::needed(s) {
        let _ = vtext(x0, y0, s, c, cap);
        return;
    }
    let (px0, py0, pcall) = if q() == 4 {
        (x0, y0, vector::clamp_cap(cap))
    } else {
        (u(x0), u(y0), vector::clamp_cap(sz(cap)))
    };
    let base = py0 + pcall;
    let gamma = vector::gamma_for(c);
    let mut pen = px0 * 256;
    let mut i = 0;
    while i < s.len() {
        let cp = vector::next_char(s, &mut i);
        let picked = match face {
            1 => vector::lookup_arabic(cp).map(|g| (1u8, g)).or_else(|| vector::lookup(cp).map(|g| (0u8, g))),
            2 => vector::lookup_deva(cp).map(|g| (2u8, g)).or_else(|| vector::lookup(cp).map(|g| (0u8, g))),
            _ => vector::lookup_at(cp, pcall).map(|g| (0u8, g)),
        };
        match picked {
            Some((uf, g)) => {
                let px = pen >> 8;
                vector::glyph_in(uf, g, pcall, (pen >> 6) & 3, &mut |l, t, w, h, cov| {
                    cover(px + l, base + t, w, h, cov, c, gamma)
                });
                pen += vector::advance_in(uf, g, pcall);
            }
            None => {
                let (bw, adv) = vector::box_size(pcall);
                let bx = (pen >> 8) + (adv - bw) / 2;
                prect(bx, py0, bw, 1, c);
                prect(bx, base - 1, bw, 1, c);
                prect(bx, py0, 1, pcall, c);
                prect(bx + bw - 1, py0, 1, pcall, c);
                pen += adv * 256;
            }
        }
    }
}

#[cfg(target_arch = "x86_64")]
fn cell_app_gfx(x: i32, y: i32, w: i32, h: i32) {
    use super::cell_gfx as cg;
    let slen = cg::stream_len();
    if slen == 0 {
        rect(x, y, w, h, TERM_BG);
        return;
    }
    // SAFETY: mainline only; restored before return.
    let saved_clip = unsafe { CLIP };
    let (ox0, oy0, ox1, oy1, base_k) = match saved_clip {
        Some((sx, sy, sw, sh, sk)) => (sx, sy, sx + sw, sy + sh, sk),
        None => (x, y, x + w, y + h, 0),
    };
    let mut off = 0usize;
    let mut cmd = [0u8; 20];
    let mut txt = [0u8; cg::MAX_TEXT_BYTES];
    while off + 4 <= slen {
        if !cg::stream_bytes(off, &mut cmd[..4]) {
            break;
        }
        let op = cmd[0];
        let n = u16::from_le_bytes([cmd[2], cmd[3]]) as usize;
        if n < 8 || off + n > slen {
            break;
        }
        match op {
            cg::OP_CLIP => {
                if n != 12 || !cg::stream_bytes(off, &mut cmd[..12]) {
                    break;
                }
                let cx = u16::from_le_bytes([cmd[4], cmd[5]]) as i32;
                let cy = u16::from_le_bytes([cmd[6], cmd[7]]) as i32;
                let cw = u16::from_le_bytes([cmd[8], cmd[9]]) as i32;
                let ch = u16::from_le_bytes([cmd[10], cmd[11]]) as i32;
                let x0 = x.saturating_add(cx).max(ox0).min(ox1);
                let y0 = y.saturating_add(cy).max(oy0).min(oy1);
                let x1 = x.saturating_add(cx.saturating_add(cw)).max(x0).min(ox1);
                let y1 = y.saturating_add(cy.saturating_add(ch)).max(y0).min(oy1);
                let dx_br = ox1 - x1;
                let dy_br = oy1 - y1;
                let nk = (base_k - dx_br - dy_br).max(0).min(x1 - x0).min(y1 - y0);
                // SAFETY: mainline only.
                unsafe { CLIP = Some((x0, y0, x1 - x0, y1 - y0, nk)) };
            }
            cg::OP_FILL => {
                if n != 16 || !cg::stream_bytes(off, &mut cmd[..16]) {
                    break;
                }
                let rx = u16::from_le_bytes([cmd[4], cmd[5]]) as i32;
                let ry = u16::from_le_bytes([cmd[6], cmd[7]]) as i32;
                let rw = u16::from_le_bytes([cmd[8], cmd[9]]) as i32;
                let rh = u16::from_le_bytes([cmd[10], cmd[11]]) as i32;
                let rgba = u32::from_le_bytes([cmd[12], cmd[13], cmd[14], cmd[15]]);
                let a = (rgba >> 24) as u8;
                if a != 0 {
                    gfx_fill_a(x + rx, y + ry, rw, rh, rgba & 0x00FF_FFFF, a);
                }
            }
            cg::OP_BORDER => {
                if n != 20 || !cg::stream_bytes(off, &mut cmd[..20]) {
                    break;
                }
                let rx = u16::from_le_bytes([cmd[4], cmd[5]]) as i32;
                let ry = u16::from_le_bytes([cmd[6], cmd[7]]) as i32;
                let rw = u16::from_le_bytes([cmd[8], cmd[9]]) as i32;
                let rh = u16::from_le_bytes([cmd[10], cmd[11]]) as i32;
                let th = (cmd[12] as i32).max(1);
                let rgba = u32::from_le_bytes([cmd[16], cmd[17], cmd[18], cmd[19]]);
                let a = (rgba >> 24) as u8;
                if a != 0 && rw > 0 && rh > 0 {
                    let c = rgba & 0x00FF_FFFF;
                    let tx = th.min(rw);
                    let ty = th.min(rh);
                    gfx_fill_a(x + rx, y + ry, rw, ty, c, a);
                    let bot_h = if rh > ty { ty.min(rh - ty) } else { 0 };
                    if bot_h > 0 {
                        gfx_fill_a(x + rx, y + ry + rh - bot_h, rw, bot_h, c, a);
                    }
                    let mid_h = rh.saturating_sub(ty + bot_h);
                    if mid_h > 0 {
                        gfx_fill_a(x + rx, y + ry + ty, tx, mid_h, c, a);
                        if rw > tx {
                            let rw_side = tx.min(rw - tx);
                            gfx_fill_a(x + rx + rw - rw_side, y + ry + ty, rw_side, mid_h, c, a);
                        }
                    }
                }
            }
            cg::OP_TEXT => {
                if n < 20 || !cg::stream_bytes(off, &mut cmd[..16]) {
                    break;
                }
                let tx = u16::from_le_bytes([cmd[4], cmd[5]]) as i32;
                let ty = u16::from_le_bytes([cmd[6], cmd[7]]) as i32;
                let nbytes = u16::from_le_bytes([cmd[8], cmd[9]]) as usize;
                let face = cmd[10];
                let cap = (cmd[11] as i32).clamp(4, 45);
                let rgba = u32::from_le_bytes([cmd[12], cmd[13], cmd[14], cmd[15]]);
                let a = (rgba >> 24) as u8;
                if a != 0 && nbytes > 0 && nbytes <= cg::MAX_TEXT_BYTES && off + 16 + nbytes <= slen {
                    if cg::stream_bytes(off + 16, &mut txt[..nbytes]) {
                        gfx_vtext_face(x + tx, y + ty, &txt[..nbytes], rgba & 0x00FF_FFFF, cap, face);
                    }
                }
            }
            cg::OP_IMAGE => {
                if n != 20 || !cg::stream_bytes(off, &mut cmd[..20]) {
                    break;
                }
                let id = u16::from_le_bytes([cmd[4], cmd[5]]);
                let dx = u16::from_le_bytes([cmd[8], cmd[9]]) as i32;
                let dy = u16::from_le_bytes([cmd[10], cmd[11]]) as i32;
                let sx = u16::from_le_bytes([cmd[12], cmd[13]]) as usize;
                let sy = u16::from_le_bytes([cmd[14], cmd[15]]) as usize;
                let sw = u16::from_le_bytes([cmd[16], cmd[17]]) as usize;
                let sh = u16::from_le_bytes([cmd[18], cmd[19]]) as usize;
                if let Some(slot) = cg::image(id) {
                    let iw = slot.w as usize;
                    let ih = slot.h as usize;
                    if sx < iw && sy < ih {
                        let draw_w = sw.min(iw - sx);
                        let draw_h = sh.min(ih - sy);
                        let (cx0, cy0, cw0, ch0) = match unsafe { CLIP } {
                            Some((cx, cy, cw, ch, _)) => (cx, cy, cw, ch),
                            None => (x, y, w, h),
                        };
                        let r_start = (cy0 - (y + dy)).max(0) as usize;
                        let r_end = ((cy0 + ch0) - (y + dy)).max(0).min(draw_h as i32) as usize;
                        let c_start = (cx0 - (x + dx)).max(0) as usize;
                        let c_end = ((cx0 + cw0) - (x + dx)).max(0).min(draw_w as i32) as usize;
                        for r in r_start..r_end {
                            let mut c = c_start;
                            while c < c_end {
                                let seg = slot.row_segment(sy + r, sx + c, c_end - c);
                                if seg.is_empty() {
                                    break;
                                }
                                let mut s_off = 0usize;
                                while s_off < seg.len() {
                                    let col = seg[s_off];
                                    let run0 = s_off;
                                    s_off += 1;
                                    while s_off < seg.len() && seg[s_off] == col {
                                        s_off += 1;
                                    }
                                    rect(
                                        x + dx + (c + run0) as i32,
                                        y + dy + r as i32,
                                        (s_off - run0) as i32,
                                        1,
                                        col,
                                    );
                                }
                                c += seg.len();
                            }
                        }
                    }
                }
            }
            _ => break,
        }
        off += n;
    }
    // SAFETY: restore outer window clip.
    unsafe { CLIP = saved_clip };
}

/// A text cell's grapheme cluster (call 69): shaped through the face chain inside `vtext` (shape::layout's lookup, so
/// a mark stays in its base's face), at the desk's cap with the capitals' top one row down as `cell_glyph` draws, so
/// Latin in a text cell matches the bitmap cells beside it. Wider than its cell (or two), it shrinks down to cap 8,
/// then is clipped; it is always clipped to its own cell box (13 rows), so a mark above the cap or ink past the edge
/// never reaches a neighbour. A cluster no face has is the box, as `vtext` draws it.
fn cell_cluster(cx: i32, top: i32, cw: i32, s: &[u8], c: u32) {
    let mut cap = face::CAP;
    let mut w = vtext_w(s, cap);
    while w > cw && cap > CELL_FIT_CAP {
        cap -= 1;
        w = vtext_w(s, cap);
    }
    let x = if w < cw { cx + (cw - w) / 2 } else { cx };
    // SAFETY: mainline only; the window's clip is put back right after.
    let keep = unsafe { CLIP };
    let (bx, by, bw, bh) = (cx, top, cw, CELL_H);
    let cell = match keep {
        Some((kx, ky, kw, kh, _)) => {
            let (x0, y0) = (bx.max(kx), by.max(ky));
            let (x1, y1) = ((bx + bw).min(kx + kw), (by + bh).min(ky + kh));
            (x0, y0, (x1 - x0).max(0), (y1 - y0).max(0), 0)
        }
        None => (bx, by, bw, bh, 0),
    };
    // SAFETY: as above.
    unsafe { CLIP = Some(cell) };
    vtext(x, top + 1 + (face::CAP - cap), s, c, cap);
    // SAFETY: as above.
    unsafe { CLIP = keep };
}

/// One cell's character: 33 to 126 from the face, centred in the 6 px cell as `mono` does; a space nothing;
/// every other byte (0x80, the letter the font lacks, and the rest) a hollow box the size of a capital.
fn cell_glyph(cx: i32, y: i32, ch: u8, c: u32) {
    match ch {
        b' ' => {}
        33..=126 => {
            if !cell_vector_glyph(cx, y - 1, CELL_H, y, ch, c) {
                let (w, rows) = face::glyph(ch);
                glyph_at(cx + (5 - w) / 2, y, rows, w, c, 1);
            }
        }
        _ => {
            rect(cx, y, 5, 1, c);
            rect(cx, y + face::CAP - 1, 5, 1, c);
            rect(cx, y, 1, face::CAP, c);
            rect(cx + 4, y, 1, face::CAP, c);
        }
    }
}

#[cfg(target_arch = "x86_64")]
fn draw_x_mark(cx: i32, cy: i32, color: u32) {
    for d in -2..=2 {
        rect(cx + d, cy + d, 1, 1, color);
        rect(cx + d, cy - d, 1, 1, color);
    }
}

#[cfg(target_arch = "x86_64")]
fn kazi_panel_w18d_controls() {
    let s = st();
    let (x, y, w, h) = super::kazi_box();
    let bot_y = y + h - 34;
    rect(x + 2, bot_y, w - 4, 32, SURFACE);
    rect(x + 10, bot_y, w - 20, 1, LINE);
    let max_rows = super::kazi_max_rows();
    super::kazi_for_each_visible(s.kazi_filter, max_rows, &mut |row, _done, prio, _txt| {
        let pr = super::kazi_row_prio_rect(row);
        chip(pr.0, pr.1, pr.2, pr.3, 2, if prio { GOLD_DARK } else { SURFACE2 });
        cut_frame(pr.0, pr.1, pr.2, pr.3, 2, 2, 2, 2, if prio { GOLD } else { LINE });
        text(pr.0 + (pr.2 - text_w(b"!", 1)) / 2, pr.1 + 4, b"!", if prio { GOLD_PALE } else { DIM }, 1);
        let dr = super::kazi_row_del_rect(row);
        chip(dr.0, dr.1, dr.2, dr.3, 2, SURFACE2);
        cut_frame(dr.0, dr.1, dr.2, dr.3, 2, 2, 2, 2, RED);
        draw_x_mark(dr.0 + dr.2 / 2, dr.1 + dr.3 / 2, RED);
    });
    let (draft, typing, prio) = super::kazi_input_snap();
    let ir = super::kazi_input_rect();
    rect(ir.0, ir.1, ir.2, ir.3, TERM_BG);
    cut_frame(ir.0, ir.1, ir.2, ir.3, 2, 2, 2, 2, if typing { GOLD } else { LINE });
    if draft.is_empty() && !typing {
        let (hint, _) = fit(lang::t(lang::Msg::KaziHintShort), (ir.2 - 12).max(16), 1);
        text(ir.0 + 6, ir.1 + 6, hint, DIM, 1);
    } else {
        let (lbl, _) = fit(draft, (ir.2 - 18).max(16), 1);
        text(ir.0 + 6, ir.1 + 6, lbl, TEXT, 1);
        if typing {
            let cx = (ir.0 + 6 + text_w(lbl, 1) + 1).min(ir.0 + ir.2 - 5);
            rect(cx, ir.1 + 4, 2, 12, GOLD);
        }
    }
    let pr = super::kazi_prio_rect();
    chip(pr.0, pr.1, pr.2, pr.3, 3, if prio { GOLD_DARK } else { SURFACE2 });
    cut_frame(pr.0, pr.1, pr.2, pr.3, 3, 3, 3, 3, if prio { GOLD } else { LINE });
    text(pr.0 + (pr.2 - text_w(b"!", 1)) / 2, pr.1 + 6, b"!", if prio { GOLD_PALE } else { TEXT }, 1);
    let ar = super::kazi_add_rect();
    chip(ar.0, ar.1, ar.2, ar.3, 3, GOLD_DARK);
    cut_frame(ar.0, ar.1, ar.2, ar.3, 3, 3, 3, 3, GOLD);
    let (albl, _) = fit(lang::t(lang::Msg::KaziAddShort), (ar.2 - 8).max(16), 1);
    text(ar.0 + (ar.2 - text_w(albl, 1)) / 2, ar.1 + 6, albl, GOLD_PALE, 1);
}

fn files_app(a: usize, x: i32, y: i32, w: i32, _h: i32) {
    let s = st();
    let split = files_split(a);
    let foot = y + files_foot_y(a); // the status line's row
    rect(x, y, split, 20, SURFACE2);
    if !one() {
        flagship::files_header_polish(x, y, split, foot);
    }
    text(x + 10, y + 6, lang::t(lang::Msg::FilesName), DIM, 1);
    let sz = lang::t(lang::Msg::FilesSize);
    let sz_x = x + split - 10 - text_w(sz, 1).max(34);
    text(sz_x, y + 6, sz, if super::files_sort_size() { GOLD } else { DIM }, 1);
    if super::files_sort_size() {
        for d in 0..3 {
            rect(sz_x - 8 + d, y + 8 + d, 5 - 2 * d, 1, GOLD);
        }
    }
    rect(x + split, y, 1, foot - y, LINE);
    let rows_bot = y + super::files_rows_bottom(a).min(foot - y);
    let mut order = [0usize; crate::vfs::MAX_FILES];
    let total = super::files_ordered(&mut order);
    let top = super::files_top().min(total);
    let mut row = 0;
    for &i in &order[top..total] {
        let left = file_left_over(i);
        let rh = file_row_h();
        let ry = y + 22 + row * rh;
        if ry + rh > rows_bot {
            break;
        }
        let sel = s.files_sel == Some(i);
        if sel {
            if !one() {
                flagship::files_row_pill(x, ry, split, rh);
            } else {
                rect(x + 2, ry, split - 4, rh - 1, 0x2C_25_14);
                rect(x + 2, ry, 2, rh - 1, GOLD);
            }
        }
        let name = crate::vfs::name_of(i).as_bytes();
        let wasm = name.ends_with(b".wasm");
        // a small page icon, ochre for data, gold for programs (semantic HiDPI badges at !one())
        let cy = ry + (rh - 16) / 2; // the row's content, centred in a touch row
        if st().touch && !sel && row > 0 {
            rect(x + 10, ry, split - 20, 1, LINE); // touch rows are separated, as on a phone list
        }
        if !one() {
            flagship::file_badge(x + 9, cy + 2, name, sel, left);
        } else {
            rect(x + 10, cy + 3, 7, 9, if left { LINE } else if wasm { GOLD_DEEP } else { OCHRE });
            rect(x + 14, cy + 3, 3, 3, if sel { 0x2C_25_14 } else { SURFACE });
        }
        text(x + 23, cy + 4, name, if sel { GOLD } else if left { DIM } else { TEXT }, 1);
        let mut t = [0u8; 20];
        let n = if left { lang::t(lang::Msg::FilesLeftOver) } else { num(crate::vfs::size_of(i) as u64, &mut t) };
        text(x + split - 10 - text_w(n, 1), cy + 4, n, DIM, 1);
        row += 1;
    }
    // the foot: the status line (why a file did not open, a delete's question) and the slots used, hidden files too
    rect(x, foot, w, 1, LINE);
    let mut l = Line::new();
    l.f(lang::Msg::FilesUsed, &[lang::Arg::G(files_used() as u64), lang::Arg::G(crate::vfs::MAX_FILES as u64)]);
    let uw = text_w(l.get(), 1);
    text(x + w - 10 - uw, foot + 6, l.get(), DIM, 1);
    if let Some(m) = s.files_note {
        let mut n = Line::new();
        n.f(m, &[lang::Arg::S(&s.files_arg[..s.files_arg_n])]);
        let warn = !matches!(m, lang::Msg::FilesDeleted);
        text(x + 10, foot + 6, n.get(), if warn { GOLD } else { TEXT }, 1);
    }
    if row == 0 {
        text(x + 10, y + 30, lang::t(lang::Msg::FilesNone), DIM, 1);
    }
    #[cfg(target_arch = "x86_64")]
    {
        let sr = super::files_search_rect(a);
        let (sx, sy, sw, sh) = (x + sr.0, y + sr.1, sr.2, sr.3);
        let (q, active) = super::files_search_snap();
        rect(sx, sy, sw, sh, TERM_BG);
        cut_frame(sx, sy, sw, sh, 2, 2, 2, 2, if active { GOLD } else { LINE });
        if q.is_empty() && !active {
            let (hint, _) = fit(lang::t(lang::Msg::FilesSearchShort), (sw - 12).max(16), 1);
            text(sx + 6, sy + 5, hint, DIM, 1);
        } else {
            let (lbl, _) = fit(q, (sw - 26).max(16), 1);
            text(sx + 6, sy + 5, lbl, TEXT, 1);
            if active {
                let cx = (sx + 6 + text_w(lbl, 1) + 1).min(sx + sw - 18);
                rect(cx, sy + 3, 2, 12, GOLD);
            }
            if !q.is_empty() {
                draw_x_mark(sx + sw - 10, sy + sh / 2, DIM);
            }
        }
    }
    // the preview pane, above the foot
    let (px, pw) = (x + split + 1, w - split - 1);
    let h = foot - y;
    match s.files_sel {
        Some(i) if file_listed(i) => {
            let name = crate::vfs::name_of(i);
            text(px + 10, y + 8, name.as_bytes(), GOLD, 1);
            let mut l = Line::new();
            l.f(lang::Msg::FilesBytes, &[lang::Arg::G(crate::vfs::size_of(i) as u64)]);
            text(px + 10, y + 20, l.get(), DIM, 1);
            // Open and Delete (files_buttons: the same boxes the click tests)
            let (ob, db) = files_buttons(a);
            for (b, m, lit) in [(ob, lang::Msg::FilesOpen, true), (db, lang::Msg::FilesDelete, false)] {
                if let Some((bx, by, bw, bh)) = b {
                    let (bx, by) = (x + bx, y + by);
                    chip(bx, by, bw, bh, 3, if lit { GOLD_DARK } else { SURFACE2 });
                    let t = lang::t(m);
                    text(bx + (bw - text_w(t, 1)) / 2, by + (bh - 8) / 2, t, if lit { GOLD_PALE } else { TEXT }, 1);
                }
            }
            let rule = y + if s.touch || pw < 195 { 54 } else { 38 };
            rect(px + 10, rule, pw - 20, 1, LINE);
            // the text below starts 10 px under the rule, as it did under the old one
            let shift = rule - 32 - y;
            let (y, h) = (y + shift, h - shift);
            let data = crate::vfs::read_raw(name).unwrap_or(&[]);
            let printable = data.iter().take(512).all(|&c| c == b'\n' || c == b'\r' || c == b'\t' || (0x20..0x7f).contains(&c));
            if name.ends_with(".wasm") {
                text(px + 10, y + 42, lang::t(lang::Msg::FilesWasm), TEXT, 1);
                text(px + 10, y + 56, lang::t(lang::Msg::FilesRunIt), DIM, 1);
                let mut l = Line::new();
                l.s(b"wasm ").s(name.as_bytes());
                text(px + 10, y + 70, l.get(), GOLD_DEEP, 1);
            } else if printable {
                let cols = ((pw - 20) / 6).max(1) as usize;
                let mut yy = y + 42;
                'lines: for line in data.split(|&c| c == b'\n') {
                    // wrapped at the pane's width, at a space when there is one
                    let mut rest = line;
                    loop {
                        if yy + face::LINE_H > y + h {
                            break 'lines;
                        }
                        let mut cut = rest.len().min(cols);
                        if cut < rest.len() {
                            if let Some(sp) = rest[..cut].iter().rposition(|&c| c == b' ') {
                                if sp > 0 {
                                    cut = sp + 1;
                                }
                            }
                        }
                        mono(px + 10, yy, &rest[..cut], TEXT, cols);
                        yy += 13;
                        rest = &rest[cut..];
                        if rest.is_empty() {
                            break;
                        }
                    }
                }
            } else {
                #[cfg(target_arch = "x86_64")]
                let drew_img = {
                    let nb = name.as_bytes();
                    let is_img = nb.len() >= 4
                        && (nb[nb.len() - 4..].eq_ignore_ascii_case(b".png")
                            || nb[nb.len() - 4..].eq_ignore_ascii_case(b".gif")
                            || nb[nb.len() - 4..].eq_ignore_ascii_case(b".jpg")
                            || (nb.len() >= 5 && nb[nb.len() - 5..].eq_ignore_ascii_case(b".jpeg")));
                    if is_img {
                        let full = crate::vfs::read_full(name).unwrap_or(data);
                        if let Some((img_px, tw, th, ow, oh)) = crate::picha::preview_for(i, full) {
                            let max_w = (pw - 20).max(24);
                            let max_h = (y + h - (y + 56)).max(24);
                            let (mut dw, mut dh) = (tw as i32, th as i32);
                            if dw > max_w {
                                dh = (dh * max_w / dw.max(1)).max(1);
                                dw = max_w;
                            }
                            if dh > max_h {
                                dw = (dw * max_h / dh.max(1)).max(1);
                                dh = max_h;
                            }
                            let ox = px + (pw - dw) / 2;
                            let oy = y + 40;
                            cut_frame(ox - 1, oy - 1, dw + 2, dh + 2, 0, 0, 0, 0, LINE);
                            for dy in 0..dh {
                                let sy = ((dy as usize * th) / dh.max(1) as usize).min(th - 1);
                                let row = &img_px[sy * tw..(sy + 1) * tw];
                                let mut dx = 0i32;
                                while dx < dw {
                                    let sx0 = ((dx as usize * tw) / dw.max(1) as usize).min(tw - 1);
                                    let col = row[sx0] & 0x00FF_FFFF;
                                    let mut end = dx + 1;
                                    while end < dw {
                                        let sx1 = ((end as usize * tw) / dw.max(1) as usize).min(tw - 1);
                                        if (row[sx1] & 0x00FF_FFFF) != col {
                                            break;
                                        }
                                        end += 1;
                                    }
                                    rect(ox + dx, oy + dy, end - dx, 1, col);
                                    dx = end;
                                }
                            }
                            let mut dl = Line::new();
                            dl.f(lang::Msg::SetPixels, &[lang::Arg::N(ow as u64), lang::Arg::N(oh as u64)]);
                            let (cap, _) = prose(|| fit(dl.get(), (pw - 12).max(20), 1));
                            let cx_cap = px + (pw - prose(|| text_w(cap, 1))).max(0) / 2;
                            prose(|| text(cx_cap, oy + dh + 5, cap, DIM, 1));
                            true
                        } else {
                            false
                        }
                    } else {
                        false
                    }
                };
                #[cfg(not(target_arch = "x86_64"))]
                let drew_img = false;
                if !drew_img {
                    text(px + 10, y + 42, lang::t(lang::Msg::FilesBinary), TEXT, 1);
                }
            }
        }
        _ => {
            let m = lang::t(lang::Msg::FilesSelect);
            text(px + (pw - text_w(m, 1)) / 2, y + h / 2 - 4, m, DIM, 1);
        }
    }
}

fn terminal_app(x: i32, y: i32, w: i32, h: i32) {
    rect(x, y, w, h, TERM_BG);
    let rows = ((h - 12) / 13).max(1) as usize;
    let total_nd = super::term_non_desk_count();
    let has_sb = total_nd > rows;
    let cols = ((w - if has_sb { 22 } else { 16 }) / 6).max(1) as usize;
    // the newest lines that are not desktop log lines, bottom up, from the view (afriui.md section 28)
    let view = term_view();
    let mut shown = [0usize; 128];
    let rows = rows.min(128);
    let mut n = 0;
    let mut k = view;
    while n < rows && k < TL {
        let l = term_line(k);
        if !l.starts_with(b"[desk]") {
            shown[n] = k;
            n += 1;
        }
        k += 1;
    }
    for j in 0..n {
        let line = term_line(shown[j]);
        let yy = y + 6 + (n - 1 - j) as i32 * 13;
        let prompt = line.starts_with(b"afrisovera>");
        if prompt {
            mono(x + 8, yy, &line[..11], GOLD, cols);
            mono(x + 8 + 12 * 6, yy, &line[11.min(line.len())..], TEXT, cols.saturating_sub(12));
        } else {
            flagship::mono_ansi(x + 8, yy, line, TERM_TEXT, cols);
        }
        if j == 0 && view == 0 {
            // the cursor after the line being typed
            let cx = x + 8 + (line.len().min(cols) as i32) * 6;
            rect(cx + 1, yy, 5, face::CAP, GOLD);
        }
    }
    if has_sb {
        let track_h = (h - 8).max(4);
        rect(x + w - 6, y + 4, 3, track_h, SURFACE2);
        let th_sb = (track_h * rows as i32 / total_nd.max(1) as i32).clamp(10.min(track_h), track_h);
        let max_v = total_nd.saturating_sub(rows);
        let clamped_v = view.min(max_v);
        let thumb_y = y + 4 + ((track_h - th_sb) * (max_v - clamped_v) as i32) / max_v.max(1) as i32;
        rect(x + w - 6, thumb_y, 3, th_sb, if view > 0 { GOLD } else { DIM });
    }
    if view > 0 {
        // scrolled back: say how far, and how to come back, at the top right
        let mut l = Line::new();
        l.f(lang::Msg::TermBack, &[lang::Arg::G(view as u64)]);
        let tw = text_w(l.get(), 1);
        let (cx, cy) = (x + w - tw - 22, y + 4);
        chip(cx, cy, tw + 14, face::CAP + 8, 3, GOLD_DEEP);
        text(cx + 7, cy + 4, l.get(), NIGHT, 1);
    }
}

fn switch(x: i32, y: i32, on: bool) {
    chip(x, y, 30, 14, 3, if on { GOLD_DEEP } else { LINE });
    chip(if on { x + 17 } else { x + 3 }, y + 2, 10, 10, 2, if on { NIGHT } else { DIM });
}

fn ssid_renderable(s: &[u8]) -> bool {
    if !vector_on() {
        return s.iter().all(|&b| (0x20..=0x7E).contains(&b));
    }
    let Ok(st) = core::str::from_utf8(s) else { return false };
    shape::needed(s)
        || st.chars().all(|c| !c.is_control() && ((c as u32) < 0x80 || vector::lookup_at(c as u32, face::CAP).is_some()))
}

fn push_ssid_label(raw: &[u8], out: &mut Line) {
    let mut prev_len = 0usize;
    if let Ok(st) = core::str::from_utf8(raw) {
        let mut buf = [0u8; 4];
        for c in st.trim().chars() {
            if !c.is_control() && ((c as u32) < 0x80 || (vector_on() && vector::lookup_at(c as u32, face::CAP).is_some())) {
                let s = c.encode_utf8(&mut buf);
                if !(prev_len == 0 && c == ' ') {
                    out.s(s.as_bytes());
                    prev_len = out.get().len();
                }
            }
        }
    } else {
        for &b in raw.trim_ascii() {
            if (0x20..=0x7E).contains(&b) && !(prev_len == 0 && b == b' ') {
                out.s(&[b]);
                prev_len = out.get().len();
            }
        }
    }
    if prev_len == 0 {
        out.s(b"Hotspot #");
    } else {
        out.s(b" #");
    }
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let b0 = raw[0];
    let b1 = raw[1 % raw.len()];
    out.s(&[HEX[(b0 >> 4) as usize], HEX[(b0 & 15) as usize], HEX[(b1 >> 4) as usize], HEX[(b1 & 15) as usize]]);
}

fn settings_app(a: usize, x: i32, y: i32, w: i32, h: i32) {
    let s = st();
    let label = |yy: i32, t: &[u8]| {
        text(x + 14, yy, t, TEXT, 1);
    };
    let head = |yy: i32, t: &[u8]| {
        text(x + 14, yy, t, GOLD_DEEP, 1);
        rect(x + 14 + text_w(t, 1) + 6, yy + 4, w - 40 - text_w(t, 1), 1, LINE);
    };
    if s.cloud_open {
        if s.cloud_setup_open {
            let title_lbl = lang::t(lang::Msg::CloudSetupTitle);
            text(x + 14, y + 13, title_lbl, GOLD_DEEP, 1);
            let tw = text_w(title_lbl, 1);
            let l_w = (w - 110 - tw).max(0);
            if l_w > 0 {
                rect(x + 14 + tw + 6, y + 17, l_w, 1, LINE);
            }
            chip(x + w - 86, y + 8, 72, 18, 4, SURFACE2);
            cut_frame(x + w - 86, y + 8, 72, 18, 4, 4, 4, 4, LINE);
            let bk = lang::t(lang::Msg::CloudBack);
            let (bk_fit, _) = fit(bk, 64, 1);
            text(x + w - 86 + (72 - text_w(bk_fit, 1)) / 2, y + 13, bk_fit, TEXT, 1);

            let (st_msg, st_col) = match s.cloud_setup_state {
                2 => (lang::Msg::CloudSetupApplied, GREEN),
                3 => (lang::Msg::CloudSetupRolledBack, GOLD_PALE),
                4 => (lang::Msg::CloudSetupRefused, RED),
                _ => (lang::Msg::CloudSetupPreview, GOLD_DEEP),
            };
            text(x + 14, y + 38, lang::t(st_msg), st_col, 1);

            let mut sy = y + 60;
            for line in super::cloud_setup_summary().lines().take(6) {
                let (lfit, _) = fit(line.as_bytes(), (w - 28).max(40), 1);
                text(x + 14, sy, lfit, TEXT, 1);
                sy += 20;
            }

            for (idx, (bx_off, bg, bd, msg)) in [
                (14, GOLD_DARK, GOLD, lang::Msg::CloudConfirm),
                (122, SURFACE2, LINE, lang::Msg::CloudCancel),
                (230, SURFACE2, GOLD_DEEP, lang::Msg::CloudRollback),
            ]
            .iter()
            .enumerate()
            {
                let _ = idx;
                chip(x + *bx_off, y + 200, 98, 22, 4, *bg);
                cut_frame(x + *bx_off, y + 200, 98, 22, 4, 4, 4, 4, *bd);
                let lbl = lang::t(*msg);
                let (lbl_fit, _) = fit(lbl, 90, 1);
                text(x + *bx_off + (98 - text_w(lbl_fit, 1)) / 2, y + 207, lbl_fit, TEXT, 1);
            }

            let mut l = Line::new();
            l.f(lang::Msg::SetBooted, &[lang::Arg::G(crate::config::boots() as u64), lang::Arg::G(now_ticks() / 100)]);
            text(x + 14, y + 245, l.get(), DIM, 1);
            note_uptime(a, y + 245);
            return;
        }
        let title_lbl = lang::t(lang::Msg::CloudTitle);
        text(x + 14, y + 13, title_lbl, GOLD_DEEP, 1);
        let tw = text_w(title_lbl, 1);
        let l_w = (w - 110 - tw).max(0);
        if l_w > 0 {
            rect(x + 14 + tw + 6, y + 17, l_w, 1, LINE);
        }
        chip(x + w - 86, y + 8, 72, 18, 4, SURFACE2);
        cut_frame(x + w - 86, y + 8, 72, 18, 4, 4, 4, 4, LINE);
        let bk = lang::t(lang::Msg::CloudBack);
        let (bk_fit, _) = fit(bk, 64, 1);
        text(x + w - 86 + (72 - text_w(bk_fit, 1)) / 2, y + 13, bk_fit, TEXT, 1);

        // Wave 16C: 4 compact portrait-safe selectable tabs (Overview, Pair, Web, Net & AI)
        let tab_msgs = [
            lang::Msg::CloudTabOverview,
            lang::Msg::CloudTabPairSync,
            lang::Msg::CloudTabWebMail,
            lang::Msg::CloudTabNetAi,
        ];
        let tab_rects = super::cloud_tab_rects(w);
        for (ti, (&(tx, ty, tw_t, th_t), &tm)) in tab_rects.iter().zip(tab_msgs.iter()).enumerate() {
            let active = s.cloud_tab == ti as u8;
            let (bg, bd, tc) = if active { (GOLD_DARK, GOLD, GOLD_PALE) } else { (SURFACE2, LINE, DIM) };
            chip(x + tx, y + ty, tw_t, th_t, 3, bg);
            cut_frame(x + tx, y + ty, tw_t, th_t, 3, 3, 3, 3, bd);
            let lbl = lang::t(tm);
            let (lf, _) = fit(lbl, (tw_t - 6).max(20), 1);
            text(x + tx + (tw_t - text_w(lf, 1)) / 2, y + ty + 5, lf, tc, 1);
        }

        let peers_n = (s.cloud_peers as u64).max(super::cloud_paired_peers() as u64);
        let host_up = super::cloud_host_active();
        let wall_up = super::cloud_wall_active();
        let link_up = super::cloud_link_active();
        let sync_up = super::cloud_sync_active();
        let spot_up = super::cloud_spot_active();
        let ai_live = super::cloud_ai_worker_active();
        let draw_svc_row = |ry: i32, svc_msg: lang::Msg, active: bool| {
            let (dot_col, st_msg, st_col) = if active {
                (GREEN, lang::Msg::CloudOn, GREEN)
            } else if s.cloud_enabled {
                (GOLD_DEEP, lang::Msg::CloudStandby, GOLD_PALE)
            } else {
                (DIM, lang::Msg::CloudOff, DIM)
            };
            rect(x + 14, ry + 3, 5, 5, dot_col);
            text(x + 26, ry, lang::t(svc_msg), TEXT, 1);
            let st_txt = lang::t(st_msg);
            text(x + w - 14 - text_w(st_txt, 1), ry, st_txt, st_col, 1);
        };
        let draw_action_btn = |by_off: i32, bg: u32, bd: u32, tc: u32, msg: lang::Msg| {
            let sw = (w - 28).max(96);
            chip(x + 14, y + by_off, sw, 22, 4, bg);
            cut_frame(x + 14, y + by_off, sw, 22, 4, 4, 4, 4, bd);
            let lbl = lang::t(msg);
            let (lf, _) = fit(lbl, sw - 12, 1);
            text(x + 14 + (sw - text_w(lf, 1)) / 2, y + by_off + 7, lf, tc, 1);
        };

        match s.cloud_tab {
            0 => {
                label(y + 64, lang::t(lang::Msg::CloudEnable));
                switch(x + w - 50, y + 61, s.cloud_enabled);

                let mut pl = Line::new();
                pl.f(lang::Msg::CloudPeers, &[lang::Arg::G(peers_n)]);
                let p_end = text(x + 14, y + 84, pl.get(), DIM, 1);
                let mut jl = Line::new();
                jl.f(lang::Msg::CloudAiJobs, &[lang::Arg::G(super::cloud_ai_jobs() as u64)]);
                let j_w = text_w(jl.get(), 1);
                if p_end + 8 + j_w <= x + w - 14 {
                    text(x + w - 14 - j_w, y + 84, jl.get(), DIM, 1);
                }

                head(y + 104, lang::t(lang::Msg::CloudServices));
                draw_svc_row(y + 122, lang::Msg::CloudSvcHost, host_up);
                draw_svc_row(y + 139, lang::Msg::CloudSvcWall, wall_up);
                draw_svc_row(y + 156, lang::Msg::CloudSvcLink, link_up);
                draw_svc_row(y + 173, lang::Msg::CloudSvcSync, sync_up);
                draw_action_btn(212, GOLD_DARK, GOLD, GOLD_PALE, lang::Msg::CloudSetup);
            }
            1 => {
                head(y + 64, lang::t(lang::Msg::CloudTabPairSync));
                let mut pl = Line::new();
                pl.f(lang::Msg::CloudPeers, &[lang::Arg::G(peers_n)]);
                text(x + 14, y + 86, pl.get(), TEXT, 1);
                draw_svc_row(y + 106, lang::Msg::CloudSvcLink, link_up);
                draw_svc_row(y + 124, lang::Msg::CloudSvcSync, sync_up);
                draw_action_btn(152, GOLD_DARK, GOLD, GOLD_PALE, lang::Msg::CloudPairNow);
                draw_action_btn(182, SURFACE2, GOLD_DEEP, TEXT, lang::Msg::CloudSyncNow);
                if let Some(nm) = s.cloud_notice {
                    let (nf, _) = fit(lang::t(nm), (w - 28).max(80), 1);
                    text(x + 14, y + 214, nf, GOLD_PALE, 1);
                }
            }
            2 => {
                head(y + 62, lang::t(lang::Msg::CloudTabWebMail));
                draw_svc_row(y + 82, lang::Msg::CloudSvcHost, host_up);
                draw_svc_row(y + 102, lang::Msg::CloudSvcLink, link_up);
                let draw_web_btn = |by_off: i32, bg: u32, bd: u32, tc: u32, msg: lang::Msg| {
                    let sw = (w - 28).max(96);
                    chip(x + 14, y + by_off, sw, 20, 4, bg);
                    cut_frame(x + 14, y + by_off, sw, 20, 4, 4, 4, 4, bd);
                    let lbl = lang::t(msg);
                    let (lf, _) = fit(lbl, sw - 12, 1);
                    text(x + 14 + (sw - text_w(lf, 1)) / 2, y + by_off + 6, lf, tc, 1);
                };
                draw_web_btn(128, GOLD_DARK, GOLD, GOLD_PALE, lang::Msg::CloudSetup);
                draw_web_btn(154, SURFACE2, GOLD_DEEP, TEXT, lang::Msg::CloudOpenMail);
                draw_web_btn(180, SURFACE2, GOLD_DEEP, TEXT, lang::Msg::CloudMailStatus);
                if let Some(nm) = s.cloud_notice {
                    let (nf, _) = fit(lang::t(nm), (w - 28).max(80), 1);
                    text(x + 14, y + 208, nf, GOLD_PALE, 1);
                }
            }
            _ => {
                head(y + 62, lang::t(lang::Msg::CloudTabNetAi));
                draw_svc_row(y + 84, lang::Msg::CloudSvcWall, wall_up);
                rect(x + 14, y + 109, 5, 5, if spot_up { GREEN } else if s.cloud_enabled { GOLD_DEEP } else { DIM });
                text(x + 26, y + 106, lang::t(lang::Msg::CloudSvcSpot), TEXT, 1);
                switch(x + w - 50, y + 103, spot_up);
                let vpn_up = super::cloud_vpn_active();
                rect(x + 14, y + 134, 5, 5, if vpn_up { GREEN } else { DIM });
                text(x + 26, y + 131, lang::t(lang::Msg::CloudSvcVpn), TEXT, 1);
                switch(x + w - 50, y + 128, vpn_up);
                label(y + 157, lang::t(lang::Msg::CloudAiWorker));
                switch(x + w - 50, y + 154, s.cloud_ai_worker || ai_live);
                draw_action_btn(182, SURFACE2, GOLD_DEEP, TEXT, lang::Msg::CloudAiStatus);
                let mut jl = Line::new();
                jl.f(lang::Msg::CloudAiJobs, &[lang::Arg::G(super::cloud_ai_jobs() as u64)]);
                text(x + 14, y + 206, jl.get(), DIM, 1);
                if let Some(nm) = s.cloud_notice {
                    let (nf, _) = fit(lang::t(nm), (w - 28).max(80), 1);
                    text(x + 14, y + 220, nf, GOLD_PALE, 1);
                }
            }
        }
        let mut l = Line::new();
        l.f(lang::Msg::SetBooted, &[lang::Arg::G(crate::config::boots() as u64), lang::Arg::G(now_ticks() / 100)]);
        text(x + 14, y + 243, l.get(), DIM, 1);
        note_uptime(a, y + 243);
        return;
    }
    if s.wifi_open && super::wifi_present() {
        let rows = super::wifi_rows_for(h);
        let pw_y = 34 + rows as i32 * 22 + 30;
        chip(x + 10, y + 8, 48, 18, 4, GOLD_DARK);
        cut_frame(x + 10, y + 8, 48, 18, 4, 4, 4, 4, GOLD);
        let sc_lbl = b"Scan";
        text(x + 10 + (48 - text_w(sc_lbl, 1)) / 2, y + 13, sc_lbl, GOLD_PALE, 1);
        let kb_lbl: &[u8] = if super::wifi_uk_kb() { b"KB: UK" } else { b"KB: US" };
        chip(x + 62, y + 8, 56, 18, 4, SURFACE2);
        cut_frame(x + 62, y + 8, 56, 18, 4, 4, 4, 4, GOLD_DEEP);
        text(x + 62 + (56 - text_w(kb_lbl, 1)) / 2, y + 13, kb_lbl, GOLD_PALE, 1);
        let ip = crate::virtio::dhcp_ip();
        if w >= 280 {
            let mut ipl = Line::new();
            if ip != [0u8; 4] {
                ipl.s(b"IP ");
                for (k, o) in ip.iter().enumerate() {
                    if k > 0 {
                        ipl.s(b".");
                    }
                    ipl.u(*o as u64);
                }
            } else {
                ipl.s(b"No IP");
            }
            let ip_room = if s.wifi_n > rows { (w - 260).max(52) } else { (w - 188).max(52) };
            let (shown_ip, _) = fit(ipl.get(), ip_room, 1);
            text(x + 122, y + 13, shown_ip, if ip != [0u8; 4] { GREEN } else { DIM }, 1);
        }
        if s.wifi_n > rows {
            let pages = s.wifi_n.div_ceil(rows);
            let mut pg = Line::new();
            pg.s(b"More ");
            pg.u((s.wifi_page + 1) as u64);
            pg.s(b"/");
            pg.u(pages as u64);
            chip(x + w - 134, y + 8, 68, 18, 4, SURFACE2);
            cut_frame(x + w - 134, y + 8, 68, 18, 4, 4, 4, 4, GOLD_DEEP);
            let (pg_fit, _) = fit(pg.get(), 62, 1);
            let pw = text_w(pg_fit, 1);
            text(x + w - 134 + (68 - pw) / 2, y + 13, pg_fit, GOLD_PALE, 1);
        }
        chip(x + w - 62, y + 8, 50, 18, 4, SURFACE2);
        cut_frame(x + w - 62, y + 8, 50, 18, 4, 4, 4, 4, LINE);
        let bk_lbl = b"Back";
        text(x + w - 62 + (50 - text_w(bk_lbl, 1)) / 2, y + 13, bk_lbl, TEXT, 1);
        for row in 0..rows {
            let ry = y + 34 + row as i32 * 22;
            let idx = s.wifi_page * rows + row;
            if idx < s.wifi_n {
                let picked = s.wifi_sel == Some(idx);
                let saved = super::wifi_is_saved(idx);
                if picked {
                    chip(x + 14, ry, w - 28, 20, 4, SURFACE2);
                    cut_frame(x + 14, ry, w - 28, 20, 4, 4, 4, 4, GOLD_DEEP);
                }
                let mut sig = Line::new();
                if saved {
                    sig.s(b"SAVED ");
                }
                if s.wifi_ssids[idx].4 >= 36 {
                    sig.s(b"5G ");
                } else if s.wifi_ssids[idx].4 > 0 {
                    sig.s(b"2G ");
                }
                if s.wifi_ssids[idx].3 {
                    sig.s(b"WPA ");
                }
                sig.u(s.wifi_ssids[idx].2.unsigned_abs() as u64);
                let sig_w = text_w(sig.get(), 1);
                text(x + w - 18 - sig_w, ry + 6, sig.get(), if saved { GREEN } else { DIM }, 1);
                let len = s.wifi_ssids[idx].1.min(32);
                let raw_ssid = &s.wifi_ssids[idx].0[..len];
                let room = (w - 46 - sig_w).max(60);
                if ssid_renderable(raw_ssid) {
                    let (shown, _) = fit(raw_ssid, room, 1);
                    text(x + 20, ry + 6, shown, if picked { GOLD } else { TEXT }, 1);
                } else {
                    let mut lbl = Line::new();
                    push_ssid_label(raw_ssid, &mut lbl);
                    let (shown, _) = fit(lbl.get(), room, 1);
                    text(x + 20, ry + 6, shown, if picked { GOLD } else { TEXT }, 1);
                }
            } else if row == 0 && s.wifi_n == 0 {
                text(x + 14, ry + 6, b"Click Scan to list Wi-Fi networks", DIM, 1);
            }
        }
        if s.wifi_diag_edit {
            text(x + 14, y + pw_y - 18, b"Main PC IP (tools/report-receiver.py):", GOLD_PALE, 1);
            let ip_w = (w - 168).max(80);
            chip(x + 14, y + pw_y, ip_w, 22, 4, 0x0E_0B_09);
            cut_frame(x + 14, y + pw_y, ip_w, 22, 4, 4, 4, 4, GOLD);
            if s.wifi_diag_ip_n > 0 {
                let raw = &s.wifi_diag_ip[..s.wifi_diag_ip_n];
                let end_x = text(x + 20, y + pw_y + 7, raw, GOLD_PALE, 1);
                rect(end_x + 1, y + pw_y + 5, 2, 11, GOLD);
            } else {
                let end_x = text(x + 20, y + pw_y + 7, b"e.g. 192.168.1.20", DIM, 1);
                rect(end_x + 1, y + pw_y + 5, 2, 11, GOLD);
            }
            chip(x + w - 148, y + pw_y, 54, 22, 4, SURFACE2);
            cut_frame(x + w - 148, y + pw_y, 54, 22, 4, 4, 4, 4, LINE);
            text(x + w - 137, y + pw_y + 7, b"Clear", TEXT, 1);
            chip(x + w - 88, y + pw_y, 76, 22, 4, GOLD_DARK);
            cut_frame(x + w - 88, y + pw_y, 76, 22, 4, 4, 4, 4, GOLD);
            text(x + w - 65, y + pw_y + 7, b"Send", GOLD_PALE, 1);
        } else {
            text(x + 14, y + pw_y - 18, b"Password (click network above, then type):", if s.wifi_sel.is_some() { GOLD_PALE } else { DIM }, 1);
            let sel_saved = s.wifi_sel.is_some_and(super::wifi_is_saved);
            let pw_w = if sel_saved { (w - 230).max(60) } else { (w - 168).max(80) };
            chip(x + 14, y + pw_y, pw_w, 22, 4, 0x0E_0B_09);
            cut_frame(x + 14, y + pw_y, pw_w, 22, 4, 4, 4, 4, if s.wifi_sel.is_some() { GOLD } else { LINE });
            if s.wifi_sel.is_some() {
                let stars = [b'*'; 64];
                let raw = if s.wifi_show_pass { &s.wifi_pass[..s.wifi_pass_n] } else { &stars[..s.wifi_pass_n] };
                let mut start = 0usize;
                while start < raw.len() && text_w(&raw[start..], 1) > pw_w - 20 {
                    start += 1;
                }
                let end_x = text(x + 20, y + pw_y + 7, &raw[start..], if s.wifi_show_pass { GOLD_PALE } else { TEXT }, 1);
                rect(end_x + 1, y + pw_y + 5, 2, 11, GOLD);
            } else {
                text(x + 20, y + pw_y + 7, b"Select Wi-Fi above, or click Send Diag IP", DIM, 1);
            }
            if sel_saved {
                chip(x + w - 210, y + pw_y, 56, 22, 4, SURFACE2);
                cut_frame(x + w - 210, y + pw_y, 56, 22, 4, 4, 4, 4, RED);
                text(x + w - 199, y + pw_y + 7, b"Forget", GOLD_PALE, 1);
            }
            let sh_lbl: &[u8] = if s.wifi_show_pass { b"Hide" } else { b"Show" };
            chip(x + w - 148, y + pw_y, 54, 22, 4, if s.wifi_show_pass { GOLD_DARK } else { SURFACE2 });
            cut_frame(x + w - 148, y + pw_y, 54, 22, 4, 4, 4, 4, if s.wifi_show_pass { GOLD } else { LINE });
            text(x + w - 134, y + pw_y + 7, sh_lbl, if s.wifi_show_pass { GOLD_PALE } else { TEXT }, 1);
            let can_conn = s.wifi_sel.is_some();
            chip(x + w - 88, y + pw_y, 76, 22, 4, if can_conn { GOLD_DARK } else { SURFACE2 });
            cut_frame(x + w - 88, y + pw_y, 76, 22, 4, 4, 4, 4, if can_conn { GOLD } else { LINE });
            text(x + w - 75, y + pw_y + 7, b"Connect", if can_conn { GOLD_PALE } else { DIM }, 1);
        }
        chip(x + 14, y + pw_y + 28, 128, 18, 4, SURFACE2);
        cut_frame(x + 14, y + pw_y + 28, 128, 18, 4, 4, 4, 4, GOLD_DEEP);
        let u_lbl = b"Save Diag USB";
        text(x + 14 + (128 - text_w(u_lbl, 1)) / 2, y + pw_y + 33, u_lbl, GOLD_PALE, 1);
        chip(x + 148, y + pw_y + 28, 126, 18, 4, if s.wifi_diag_edit { GOLD_DARK } else { SURFACE2 });
        cut_frame(x + 148, y + pw_y + 28, 126, 18, 4, 4, 4, 4, if s.wifi_diag_edit { GOLD } else { GOLD_DEEP });
        let l_lbl = b"Send Diag IP";
        text(x + 148 + (126 - text_w(l_lbl, 1)) / 2, y + pw_y + 33, l_lbl, GOLD_PALE, 1);
        if w >= 380 && ip != [0u8; 4] {
            let dns = crate::virtio::dhcp_dns();
            let mut dl = Line::new();
            dl.s(b"DNS ");
            for (k, o) in dns.iter().enumerate() {
                if k > 0 {
                    dl.s(b".");
                }
                dl.u(*o as u64);
            }
            dl.s(b" RX ");
            dl.u(crate::virtio::net_rx_raw_count() as u64);
            let (dfit, _) = fit(dl.get(), (w - 294).max(20), 1);
            text(x + 282, y + pw_y + 33, dfit, DIM, 1);
        }
        let (msg_fit, _) = fit(s.wifi_msg.as_bytes(), w - 28, 1);
        text(x + 14, y + pw_y + 52, msg_fit, GOLD_PALE, 1);
        note_uptime(a, y + (pw_y + 72).max(250));
        return;
    }
    let two_col = super::settings_two_col(w);
    let col_w = if two_col { super::settings_col_w(w) } else { w - 28 };
    let sw_x = x + 14 + col_w - 36;
    let head_w = |hx: i32, hw: i32, yy: i32, t: &[u8]| {
        text(hx, yy, t, GOLD_DEEP, 1);
        let rw_line = (hw - text_w(t, 1) - 12).max(0);
        if rw_line > 0 {
            rect(hx + text_w(t, 1) + 6, yy + 4, rw_line, 1, LINE);
        }
    };
    let label_fit = |yy: i32, t: &[u8], lim: i32| {
        if two_col {
            let (lf, _) = fit(t, lim.max(24), 1);
            text(x + 14, yy, lf, TEXT, 1);
        } else {
            label(yy, t);
        }
    };
    if two_col {
        rect(x + 21 + col_w, y + 6, 1, (h - 14).max(1), LINE);
        head_w(x + 14, col_w, y + 6, lang::t(lang::Msg::SetDisplay));
    } else {
        head(y + 6, lang::t(lang::Msg::SetDisplay));
    }
    let rows = settings_rows();
    let rows2 = super::settings_rows_2col();
    let r_input = if two_col { rows2[0] } else { rows[0] };
    let r_wall = if two_col { rows2[1] } else { rows[1] };
    let r_clk = if two_col { rows2[2] } else { rows[2] };
    let r_mot = if two_col { rows2[3] } else { rows[3] };
    let r_lang = if two_col { rows2[4] } else { rows[4] };
    let mut l = Line::new();
    l.f(lang::Msg::SetPixels, &[lang::Arg::N(W() as u64), lang::Arg::N(H() as u64)]);
    text(x + 14, y + 17, l.get(), DIM, 1);
    label_fit(y + if two_col { 29 } else { 31 }, lang::t(lang::Msg::SetScale), col_w);
    let cur_scale = super::screen_ui_choice();
    let scale_rects = if two_col { super::scale_pill_rects_2col() } else { super::scale_pill_rects(w) };
    let scale_choices: [(u8, Option<&[u8]>); 5] = [
        (0, None),
        (1, Some(b"1x")),
        (2, Some(b"1.25x")),
        (3, Some(b"1.5x")),
        (5, Some(b"2x")),
    ];
    for (&(sx_p, sy_p, sw_p, sh_p), &(cid, tag)) in scale_rects.iter().zip(scale_choices.iter()) {
        let active = cur_scale == cid;
        let (bg, bd, tc) = if active { (GOLD_DARK, GOLD, GOLD_PALE) } else { (SURFACE2, LINE, DIM) };
        chip(x + sx_p, y + sy_p, sw_p, sh_p, 3, bg);
        cut_frame(x + sx_p, y + sy_p, sw_p, sh_p, 3, 3, 3, 3, bd);
        let lbl = tag.unwrap_or_else(|| lang::t(lang::Msg::SetScaleAuto));
        let (lf, _) = fit(lbl, (sw_p - 4).max(16), 1);
        text(x + sx_p + (sw_p - text_w(lf, 1)) / 2, y + sy_p + 4, lf, tc, 1);
    }
    // input profile: a two-part switch
    // the language: its own name on a chip (a click moves to the next), and an ochre "draft" mark while any of its
    // strings is a machine draft not yet checked by a fluent speaker (LANGUAGES_PLAN.md)
    let lx = x + settings_seg_x(a);
    let cur = lang::current();
    let has_draft = lang::counts(cur).1 > 0;
    let draft_dw = if has_draft { text_w(lang::t(lang::Msg::SetDraft), 1) + 10 } else { 0 };
    let lang_lim = lx - (x + 14) - if has_draft { draft_dw + 12 } else { 6 };
    label_fit(y + r_lang + 5, lang::t(lang::Msg::SetLanguage), lang_lim);
    // one chip with the current language's own name and a down chevron; gold under the pointer or while its list
    // is open; a click or Enter opens the list (the designer's spec, 14 Nov)
    let hot = s.lang_hover || s.lang_list;
    chip(lx, y + r_lang, 128, 20, 4, if hot { GOLD_DEEP } else { SURFACE2 });
    let own = cur.own_name().as_bytes();
    let (shown, cut_) = fit(own, 128 - 10 - 7 - 14, 1);
    let end = text(lx + 10, y + r_lang + 6, shown, if hot { NIGHT } else { TEXT }, 1);
    if cut_ {
        text(end + 1, y + r_lang + 6, b"..", if hot { NIGHT } else { DIM }, 1);
    }
    let (vx, vy, vc) = (lx + 128 - 10 - 7, y + r_lang + 8, if hot { NIGHT } else { DIM });
    for k in 0..4 {
        rect(vx + k, vy + k, 7 - 2 * k, 1, vc);
    }
    if has_draft {
        let d = lang::t(lang::Msg::SetDraft);
        chip(lx - draft_dw - 6, y + r_lang + 3, draft_dw, 14, 2, OCHRE);
        text(lx - draft_dw - 1, y + r_lang + 6, d, TERM_BG, 1);
    }
    let sx = x + settings_seg_x(a);
    label_fit(y + r_input + 5, lang::t(lang::Msg::SetInput), sx - (x + 14) - 6);
    chip(sx, y + r_input, 128, 20, 4, SURFACE2);
    let on = if s.touch { 64 } else { 0 };
    chip(sx + on + 2, y + r_input + 2, 60, 16, 3, GOLD_DARK);
    cut_frame(sx + on + 2, y + r_input + 2, 60, 16, 3, 3, 3, 3, GOLD);
    text(sx + 10, y + r_input + 6, lang::t(lang::Msg::SetPointer), if s.touch { DIM } else { GOLD_PALE }, 1);
    text(sx + 64 + 14, y + r_input + 6, lang::t(lang::Msg::SetTouch), if s.touch { GOLD_PALE } else { DIM }, 1);

    if two_col {
        head_w(x + 14, col_w, y + 112, lang::t(lang::Msg::SetDesktop));
    } else {
        head(y + 90, lang::t(lang::Msg::SetDesktop));
    }
    label_fit(y + if two_col { 125 } else { 103 }, lang::t(lang::Msg::SetLook), col_w);
    let look_rects = if two_col { super::look_pill_rects_2col() } else { super::look_pill_rects(w) };
    let look_items = [
        (lang::Msg::SetLookCut, look::corners() == look::Corners::Cut),
        (lang::Msg::SetLookRound, look::corners() == look::Corners::Round),
        (lang::Msg::SetLookGlass, look::glass_switch()),
    ];
    for (&(lx_p, ly_p, lw_p, lh_p), &(msg, active)) in look_rects.iter().zip(look_items.iter()) {
        let (bg, bd, tc) = if active { (GOLD_DARK, GOLD, GOLD_PALE) } else { (SURFACE2, LINE, DIM) };
        chip(x + lx_p, y + ly_p, lw_p, lh_p, 3, bg);
        cut_frame(x + lx_p, y + ly_p, lw_p, lh_p, 3, 3, 3, 3, bd);
        let lbl = lang::t(msg);
        let (lf, _) = fit(lbl, (lw_p - 4).max(16), 1);
        text(x + lx_p + (lw_p - text_w(lf, 1)) / 2, y + ly_p + 4, lf, tc, 1);
    }
    label_fit(y + r_wall + 2, lang::t(lang::Msg::SetWallpaper), col_w - 44);
    switch(sw_x, y + r_wall, s.wallpaper);
    label_fit(y + r_clk + 2, lang::t(lang::Msg::SetClock24), col_w - 44);
    switch(sw_x, y + r_clk, s.clock24);
    label_fit(y + r_mot + 2, lang::t(lang::Msg::SetMotion), col_w - 44);
    switch(sw_x, y + r_mot, s.motion);

    let rx = if two_col { x + 28 + col_w } else { x + 14 };
    let ny0 = if two_col { y + 6 } else { y + 179 };
    let sy0 = if two_col { y + 68 } else { y + 216 };
    let ip = crate::virtio::dhcp_ip();
    if super::wifi_present() {
        let nw_lbl = lang::t(lang::Msg::SetNetwork);
        text(rx, ny0, nw_lbl, GOLD_DEEP, 1);
        let nw_w = text_w(nw_lbl, 1);
        let line_w = if two_col { (col_w - nw_w - 8).max(0) } else { (w - 156 - nw_w).max(0) };
        if line_w > 0 {
            rect(rx + nw_w + 6, ny0 + 4, line_w, 1, LINE);
        }
        let (scan_x, wifi_x, btn_y) = if two_col { (rx, rx + 68, ny0 + 14) } else { (x + w - 144, x + w - 76, y + 175) };
        chip(scan_x, btn_y, 62, 18, 4, GOLD_DARK);
        cut_frame(scan_x, btn_y, 62, 18, 4, 4, 4, 4, GOLD);
        let scan_lbl = b"Scan";
        text(scan_x + (62 - text_w(scan_lbl, 1)) / 2, btn_y + 5, scan_lbl, GOLD_PALE, 1);
        chip(wifi_x, btn_y, 64, 18, 4, SURFACE2);
        cut_frame(wifi_x, btn_y, 64, 18, 4, 4, 4, 4, GOLD_DEEP);
        let wifi_lbl = b"Wi-Fi";
        text(wifi_x + (64 - text_w(wifi_lbl, 1)) / 2, btn_y + 5, wifi_lbl, GOLD_PALE, 1);
        let st_y = if two_col { ny0 + 38 } else { ny0 + 16 };
        if crate::virtio::net_present() && ip != [0u8; 4] {
            let mut l = Line::new();
            rect(rx, st_y + 3, 5, 5, GREEN);
            let mut dotted = Line::new();
            for (k, o) in ip.iter().enumerate() {
                if k > 0 {
                    dotted.s(b".");
                }
                dotted.u(*o as u64);
            }
            l.f(lang::Msg::SetConnected, &[lang::Arg::S(dotted.get())]);
            let (shown, _) = fit(l.get(), col_w - 12, 1);
            text(rx + 9, st_y, shown, TEXT, 1);
        } else if super::wifi_ready() {
            let (shown, _) = fit(b"Wi-Fi ready (click Scan to join a network)", col_w, 1);
            text(rx, st_y, shown, TEXT, 1);
        } else {
            let mut l = Line::new();
            l.s(b"Wi-Fi: ").s(super::wifi_last_step().as_bytes());
            let (shown, _) = fit(l.get(), col_w, 1);
            text(rx, st_y, shown, TEXT, 1);
        }
    } else {
        head_w(rx, col_w, ny0, lang::t(lang::Msg::SetNetwork));
        let mut l = Line::new();
        let net_up = if !crate::virtio::net_present() {
            l.s(lang::t(lang::Msg::SetNoDevice));
            false
        } else if ip == [0u8; 4] {
            l.s(lang::t(lang::Msg::SetNoAddress));
            false
        } else {
            rect(rx, ny0 + 19, 5, 5, GREEN);
            let mut dotted = Line::new();
            for (k, o) in ip.iter().enumerate() {
                if k > 0 {
                    dotted.s(b".");
                }
                dotted.u(*o as u64);
            }
            l.f(lang::Msg::SetConnected, &[lang::Arg::S(dotted.get())]);
            true
        };
        let (shown, _) = fit(l.get(), col_w - if net_up { 12 } else { 0 }, 1);
        text(rx + if net_up { 9 } else { 0 }, ny0 + 16, shown, TEXT, 1);
    }

    let has_app = super::running_app_name().is_some();
    let (cx, cy, cw, ch) = super::cloud_trigger_rect(w, has_app);
    let sys_row_end: i32;
    let sys_lbl = lang::t(lang::Msg::SetSystem);
    text(rx, sy0, sys_lbl, GOLD_DEEP, 1);
    let sys_w = text_w(sys_lbl, 1);
    let sline_w = if two_col { (col_w - sys_w - 8).max(0) } else { (cx - 22 - sys_w).max(0) };
    if sline_w > 0 {
        rect(rx + sys_w + 6, sy0 + 4, sline_w, 1, LINE);
    }
    chip(x + cx, y + cy, cw, ch, 4, SURFACE2);
    cut_frame(x + cx, y + cy, cw, ch, 4, 4, 4, 4, GOLD_DEEP);
    let cl_lbl = lang::t(lang::Msg::SetCloud);
    let (cl_fit, _) = fit(cl_lbl, cw - 8, 1);
    text(x + cx + (cw - text_w(cl_fit, 1)) / 2, y + cy + 5, cl_fit, GOLD_PALE, 1);
    let cores_y = if two_col { y + 106 } else { y + 231 };
    let boot_y = if two_col { y + 120 } else { y + 243 };
    if let Some(app_name) = super::running_app_name() {
        let ex = if two_col { rx + col_w - 72 } else { x + w - 84 };
        let ey = if two_col { y + 82 } else { y + 212 };
        chip(ex, ey, 72, 18, 4, SURFACE2);
        cut_frame(ex, ey, 72, 18, 4, 4, 4, 4, RED);
        let end_lbl = b"End Task";
        text(ex + (72 - text_w(end_lbl, 1)) / 2, ey + 5, end_lbl, GOLD_PALE, 1);
        let mut rl = Line::new();
        rl.s(b"Running: ").s(app_name.as_bytes());
        let (shown, _) = fit(rl.get(), col_w, 1);
        text(rx, cores_y, shown, TEXT, 1);
        sys_row_end = rx + text_w(shown, 1);
    } else {
        let mut l = Line::new();
        l.f(lang::Msg::SetCores, &[lang::Arg::G(crate::cores_found() as u64), lang::Arg::Mem(crate::ram_mib())]);
        let (shown, _) = fit(l.get(), col_w, 1);
        let cores_w = text_w(shown, 1);
        text(rx, cores_y, shown, TEXT, 1);
        sys_row_end = rx + cores_w;
    }
    let mut l = Line::new();
    l.f(lang::Msg::SetBooted, &[lang::Arg::G(crate::config::boots() as u64), lang::Arg::G(now_ticks() / 100)]);
    let (boot_fit, _) = fit(l.get(), col_w, 1);
    let boot_end = text(rx, boot_y, boot_fit, DIM, 1);
    note_uptime(a, boot_y);
    if !one() {
        let (ram_pct, peak_mode, zl_pct) = super::scheduler_health();
        if two_col {
            let meter_w = col_w.min(196);
            flagship::system_ram_meter(rx, y + 136, meter_w, ram_pct);
            flagship::system_zl_meter(rx, y + 152, meter_w, peak_mode, zl_pct);
        } else {
            let meter_w = 96;
            if sys_row_end + 10 + meter_w <= x + w - 14 {
                flagship::system_ram_meter(x + w - 14 - meter_w, y + 232, meter_w, ram_pct);
            }
            if boot_end + 10 + meter_w <= x + w - 14 {
                flagship::system_zl_meter(x + w - 14 - meter_w, y + 244, meter_w, peak_mode, zl_pct);
            }
        }
    }
    let sm_y = if two_col { y + 172 } else { y + rows[5] };
    let sm_lbl = lang::t(lang::Msg::SetSpeedMode);
    let (sm_fit, _) = fit(sm_lbl, col_w, 1);
    text(rx, sm_y + if two_col { 0 } else { 3 }, sm_fit, TEXT, 1);
    let chip_rect = if two_col {
        (rx, y + 186, 166.min(col_w), 16)
    } else {
        (rx + col_w - 166, y + rows[5], 166, 16)
    };
    let peak = s.perf_mode == super::PERF_PEAK;
    adviser_chip(
        chip_rect,
        if peak { lang::Msg::SpeedPeak } else { lang::Msg::SpeedTogether },
        peak,
        s.settings_speed_sel,
    );
    let _ = (w, a);
}

/// The line where Settings or About shows the uptime (it changes every second), as a box on
/// the desktop; the model damages only that line once a second (afriui.md section 15).
/// Each app records where it last drew its uptime line, as rows below its window's top
/// (architect's note N6: the place comes from the drawing, not a copy of its layout); -1 until
/// the app has been drawn, and then the whole window is the line's box.
static mut UPTIME_DY: [i32; NWIN] = [-1; NWIN];

fn note_uptime(a: usize, line_y: i32) {
    // SAFETY: mainline only.
    unsafe { UPTIME_DY[a] = line_y - win_rect(a).1 };
}

pub(super) fn uptime_box(a: usize) -> Rect {
    let (x, y, w, _) = win_rect(a);
    // SAFETY: mainline only.
    match unsafe { UPTIME_DY[a] } {
        dy if dy >= 0 => (x + 1, y + dy - 1, w - 2, face::LINE_H + 2),
        _ => win_box(a),
    }
}

fn about_app(x: i32, y: i32, w: i32, h: i32) {
    rect(x, y, w, h, 0x0C_09_07);
    let mh = (h * 38 / 100).max(40);
    monument(x + w / 2, y + 16, mh, GOLD_PALE, 0x9A_67_18);
    let mut yy = y + 16 + mh + 14;
    let t = b"AfriSovera OS";
    text(x + (w - text_w(t, 2)) / 2, yy, t, GOLD, 2);
    yy += 22;
    let sub = lang::t(lang::Msg::AboutMotto);
    text(x + (w - text_w(sub, 1)) / 2, yy, sub, GOLD_DEEP, 1);
    yy += 18;
    rect(x + 24, yy, w - 48, 1, LINE);
    yy += 10;
    let arch = lang::t(if cfg!(target_arch = "aarch64") { lang::Msg::AboutArm } else { lang::Msg::AboutPc });
    let mut rows: [(&[u8], Line); 4] = [
        (lang::t(lang::Msg::AboutKernel), Line::new()),
        (lang::t(lang::Msg::AboutDesktop), Line::new()),
        (lang::t(lang::Msg::AboutDevice), Line::new()),
        (lang::t(lang::Msg::AboutMemory), Line::new()),
    ];
    rows[0].1.s(lang::t(lang::Msg::AboutKernelIs));
    rows[1].1.s(lang::t(lang::Msg::AboutDesktopIs));
    rows[2].1.f(lang::Msg::AboutDeviceIs, &[lang::Arg::S(arch), lang::Arg::G(crate::cores_found() as u64)]);
    // the machine's memory, as Settings shows it (it showed the kernel's 64 MiB page pool here; the owner's HP, 14 Nov)
    rows[3].1.f(lang::Msg::AboutMemoryIs, &[lang::Arg::Mem(crate::ram_mib()), lang::Arg::G(now_ticks() / 100)]);
    let vx = rows.iter().map(|(k, _)| 30 + text_w(k, 1) + 14).max().unwrap_or(100).max(100);
    for (r, (k, v)) in rows.iter().enumerate() {
        if yy + face::LINE_H > y + h {
            break;
        }
        text(x + 30, yy, k, DIM, 1);
        text(x + vx, yy, v.get(), TEXT, 1);
        if r == 3 {
            note_uptime(App::About as usize, yy); // the uptime is on this row
        }
        yy += 14;
    }
    if !one() && yy + 22 <= y + h - 4 {
        let (ram_pct, peak_mode, zl_pct) = super::scheduler_health();
        flagship::about_system_strip(x + 24, yy + 3, w - 48, ram_pct, peak_mode, zl_pct);
    }
}

/// `desk lang fit` (LANGUAGES_PLAN.md stage 2): every string of language `l` measured against the room its place on
/// the desk gives it, at the windows' home sizes and with the widest numbers it can show. Each string wider than its
/// room goes to `bad(id, width, room)`. The rooms follow the drawing code above; a change there changes them here.
pub(super) fn fit_report(l: lang::Lang, bad: &mut dyn FnMut(&str, i32, i32)) {
    let name = |m: lang::Msg| lang::IDS[m as usize];
    let w_of = |m: lang::Msg| text_w(lang::text_in(l, m), 1);
    // the widest of the text's plural forms (stage 5), each filled with the same numbers
    let filled = |m: lang::Msg, args: &[lang::Arg]| {
        let mut widest = 0;
        for i in 0..lang::form_count(l, m) {
            let mut line = Line::new();
            lang::fill_form_in(l, m, i, args, &mut |b: &[u8]| {
                line.s(b);
            });
            widest = widest.max(text_w(line.get(), 1));
        }
        widest
    };
    let mut check = |id: &str, w: i32, room: i32| {
        if w > room {
            bad(id, w, room);
        }
    };
    // the trial mark (safe updates U4), each word where it is drawn (the architect, 22 Nov): "TRIAL" in the upright
    // band (the pointer Spine less its weave and 2 px a side); the phrase beside the lying bar's bell at the portrait
    // width (768: past it, the strip takes over), and in the strip above the bar at the narrowest width the desk lays
    // out. The rooms are the drawing code's own functions.
    check(name(lang::Msg::TrialMark), w_of(lang::Msg::TrialMark), SPINE_P - WEAVE - 4);
    check(name(lang::Msg::TrialPhrase), w_of(lang::Msg::TrialPhrase), trial_bell_room(768));
    check(name(lang::Msg::TrialPhrase), w_of(lang::Msg::TrialPhrase), trial_strip_room(MIN_LOGICAL_W));
    // Settings (home width; the chip and the switches as settings_app draws them)
    let sw = HOME[App::Settings as usize].2;
    let seg = sw - 150;
    let dw = w_of(lang::Msg::SetDraft) + 10;
    check(name(lang::Msg::SetDraft), dw, 40);
    check(name(lang::Msg::SetLanguage), w_of(lang::Msg::SetLanguage), seg - dw - 6 - 14 - 6);
    check(name(lang::Msg::SetInput), w_of(lang::Msg::SetInput), seg - 14 - 6);
    for m in [lang::Msg::SetWallpaper, lang::Msg::SetClock24, lang::Msg::SetMotion] {
        check(name(m), w_of(m), sw - 50 - 14 - 6);
    }
    for m in [lang::Msg::SetPointer, lang::Msg::SetTouch] {
        check(name(m), w_of(m), 60 - 12);
    }
    // the language list's rows: every language's own name whole beside the draft chip (200 - 14 - 8 - the chip); the
    // closed chip cuts a long name with ".." beside its chevron, so it is not a fit error there
    let dmark = text_w(lang::text_in(l, lang::Msg::SetDraft), 1) + 10;
    for &o in lang::LANGS.iter() {
        check(o.code(), text_w(o.own_name().as_bytes(), 1), 200 - 14 - 8 - dmark - 6);
    }
    for m in [lang::Msg::SetDisplay, lang::Msg::SetDesktop, lang::Msg::SetNetwork, lang::Msg::SetSystem] {
        check(name(m), w_of(m), sw - 60);
    }
    for m in [lang::Msg::SetNoDevice, lang::Msg::SetNoAddress] {
        check(name(m), w_of(m), sw - 28);
    }
    check(name(lang::Msg::SetPixels), filled(lang::Msg::SetPixels, &[lang::Arg::N(3840), lang::Arg::N(2160)]), sw - 28);
    check(name(lang::Msg::SetConnected), filled(lang::Msg::SetConnected, &[lang::Arg::S(b"255.255.255.255")]), sw - 28);
    check(name(lang::Msg::SetCores), filled(lang::Msg::SetCores, &[lang::Arg::G(64), lang::Arg::Mem(1046118)]), sw - 28);
    check(name(lang::Msg::SetBooted), filled(lang::Msg::SetBooted, &[lang::Arg::G(99999), lang::Arg::G(9999999)]), sw - 28);
    // About
    let aw = HOME[App::About as usize].2;
    check(name(lang::Msg::AboutMotto), w_of(lang::Msg::AboutMotto), aw - 20);
    let keys = [lang::Msg::AboutKernel, lang::Msg::AboutDesktop, lang::Msg::AboutDevice, lang::Msg::AboutMemory];
    let vx = keys.iter().map(|&m| 30 + w_of(m) + 14).max().unwrap_or(100).max(100);
    check(name(lang::Msg::AboutKernelIs), w_of(lang::Msg::AboutKernelIs), aw - vx - 10);
    check(name(lang::Msg::AboutDesktopIs), w_of(lang::Msg::AboutDesktopIs), aw - vx - 10);
    for arch in [lang::Msg::AboutArm, lang::Msg::AboutPc] {
        let a = lang::text_in(l, arch);
        check(name(lang::Msg::AboutDeviceIs), filled(lang::Msg::AboutDeviceIs, &[lang::Arg::S(a), lang::Arg::G(64)]), aw - vx - 10);
    }
    check(name(lang::Msg::AboutMemoryIs), filled(lang::Msg::AboutMemoryIs, &[lang::Arg::Mem(1046118), lang::Arg::G(999999)]), aw - vx - 10);
    // Files: the header and the preview pane
    let fw = HOME[App::Files as usize].2;
    let split = (fw * 46 / 100).max(150);
    check(name(lang::Msg::FilesName), w_of(lang::Msg::FilesName), split - 10 - w_of(lang::Msg::FilesSize).max(34) - 10 - 6);
    check(name(lang::Msg::FilesSize), w_of(lang::Msg::FilesSize), split - 60);
    check(name(lang::Msg::FilesNone), w_of(lang::Msg::FilesNone), split - 14);
    let pane = fw - split - 1 - 20;
    for m in [lang::Msg::FilesWasm, lang::Msg::FilesRunIt, lang::Msg::FilesBinary, lang::Msg::FilesSelect] {
        check(name(m), w_of(m), pane);
    }
    check(name(lang::Msg::FilesBytes), filled(lang::Msg::FilesBytes, &[lang::Arg::G(99999999)]), pane);
    // the title bar's red button, the window names under the Circle's tiles and on the lintel
    // the narrowest app title (icon, a cut name, the unsigned mark, Close anyway, the buttons) in this language fits
    // the cell window's home width, so the window can always be made wide enough for the mark to stay whole
    // (upright on a phone the window fills the width, so that is its room)
    check(name(lang::Msg::TitleUnsigned), lintel_min_w_in(l), if lying() { W() } else { HOME[App::Cell as usize].2 });
    for m in [lang::Msg::AppFiles, lang::Msg::AppTerminal, lang::Msg::AppSettings, lang::Msg::AppAbout] {
        check(name(m), w_of(m), 84);
    }
    // the clock's second line on the Spine
    check(name(lang::Msg::ClockUtc), w_of(lang::Msg::ClockUtc), SPINE_P - 6);
    for (what, t) in [("am", locale::am(l)), ("pm", locale::pm(l))] {
        check(what, text_w(t, 1), SPINE_P - 6);
    }
    // the Circle's information box (on the current screen)
    let (_, _, iw, _) = circle_info_box();
    let sum = filled(lang::Msg::CircleSummary, &[lang::Arg::S(b"192.168.10.200"), lang::Arg::Mem(1046118), lang::Arg::G(64)]);
    // the summary is cut with ".." when it is too wide (launcher), so only the label is a fit error here; the
    // widest line is printed by `desk lang fit` as a note
    let _ = sum;
    check(name(lang::Msg::CircleDevice), w_of(lang::Msg::CircleDevice), iw - 28 - 60);
    check(name(lang::Msg::CircleUp), filled(lang::Msg::CircleUp, &[lang::Arg::G(999999)]), iw - 28);
    // the power panel (the designer's sizes, 14 Nov: power_box and power_buttons at UI scale 1): 240 px, text 14 px
    // in, so 212 px a line; the menu's buttons are 212 px with the word centred; the confirm's two are 101 px
    for m in [lang::Msg::PowerTitle, lang::Msg::PowerOffAsk, lang::Msg::PowerRestartAsk, lang::Msg::PowerUnsaved] {
        check(name(m), w_of(m), 240 - 28);
    }
    for m in [lang::Msg::PowerOff, lang::Msg::PowerRestart] {
        check(name(m), w_of(m), 240 - 28 - 8);
    }
    let pbw = (240 - 28 - 10) / 2;
    for m in [lang::Msg::PowerOff, lang::Msg::PowerRestart, lang::Msg::PowerCancel] {
        check(name(m), w_of(m), pbw - 8);
    }
    // the Terminal's scrolled-back chip (top right, sized to its text) within the body at its home width
    let tw = HOME[App::Terminal as usize].2 - 120;
    check(name(lang::Msg::TermBack), filled(lang::Msg::TermBack, &[lang::Arg::G(2048)]) + 12, tw);
    // the notices panel (accounts for the 16x16 Clear button on the right)
    let nw = 280;
    check(name(lang::Msg::NotesTitle), w_of(lang::Msg::NotesTitle), nw - 46);
    for m in [lang::Msg::NotesNone, lang::Msg::NoteWelcome] {
        check(name(m), w_of(m), nw - 38);
    }
    // Hardware Speed Adviser (SC-7a): Settings row 5 at narrow 360 px and banner at narrow 340 px
    check(name(lang::Msg::SetSpeedMode), w_of(lang::Msg::SetSpeedMode), 158);
    for m in [lang::Msg::SpeedPeak, lang::Msg::SpeedTogether] {
        check(name(m), w_of(m), 141);
    }
    check(name(lang::Msg::AdviserTitle), filled(lang::Msg::AdviserTitle, &[lang::Arg::N(100), lang::Arg::N(999)]), 312);
    check(name(lang::Msg::AdviserBody), w_of(lang::Msg::AdviserBody), 312);
    // Settings -> Cloud (fits both 380 px landscape and 358 px portrait body)
    let cw_narrow = 358;
    check(name(lang::Msg::SetCloud), w_of(lang::Msg::SetCloud), 84);
    check(name(lang::Msg::CloudTitle), w_of(lang::Msg::CloudTitle), cw_narrow - 110);
    check(name(lang::Msg::CloudBack), w_of(lang::Msg::CloudBack), 64);
    for m in [lang::Msg::CloudEnable, lang::Msg::CloudAiWorker] {
        check(name(m), w_of(m), cw_narrow - 78);
    }
    check(name(lang::Msg::CloudPeers), filled(lang::Msg::CloudPeers, &[lang::Arg::G(255)]), cw_narrow - 28);
    check(name(lang::Msg::CloudAiJobs), filled(lang::Msg::CloudAiJobs, &[lang::Arg::G(999)]), cw_narrow - 28);
    check(name(lang::Msg::CloudServices), w_of(lang::Msg::CloudServices), cw_narrow - 60);
    let max_st = [lang::Msg::CloudOn, lang::Msg::CloudOff, lang::Msg::CloudStandby]
        .iter()
        .map(|&m| w_of(m))
        .max()
        .unwrap_or(0);
    for m in [
        lang::Msg::CloudSvcHost,
        lang::Msg::CloudSvcWall,
        lang::Msg::CloudSvcLink,
        lang::Msg::CloudSvcSync,
        lang::Msg::CloudSvcSpot,
        lang::Msg::CloudSvcVpn,
    ] {
        check(name(m), w_of(m), cw_narrow - 48 - max_st);
    }
    check(name(lang::Msg::AfrifindLocked), w_of(lang::Msg::AfrifindLocked), (afrifind_lock_box().2 - 20).max(16));
    check(name(lang::Msg::CloudAiJobs), w_of(lang::Msg::CloudAiJobs), cw_narrow - 40);
    let sr = super::scale_pill_rects(cw_narrow);
    check(name(lang::Msg::SetScale), w_of(lang::Msg::SetScale), sr[0].0 - 20);
    check(name(lang::Msg::SetScaleAuto), w_of(lang::Msg::SetScaleAuto), sr[0].2 - 4);
    let lr = super::look_pill_rects(cw_narrow);
    check(name(lang::Msg::SetLook), w_of(lang::Msg::SetLook), lr[0].0 - 20);
    for m in [lang::Msg::SetLookCut, lang::Msg::SetLookRound, lang::Msg::SetLookGlass] {
        check(name(m), w_of(m), lr[0].2 - 4);
    }
    // Responsive 2-column Settings (bw >= 560 -> col2_min = 259 px) stacked controls + labels
    let col2_min = super::settings_col_w(560);
    for m in [lang::Msg::SetScale, lang::Msg::SetLook, lang::Msg::SetSpeedMode] {
        check(name(m), w_of(m), col2_min);
    }
    for m in [lang::Msg::SetWallpaper, lang::Msg::SetClock24, lang::Msg::SetMotion] {
        check(name(m), w_of(m), col2_min - 44);
    }
    let ctabs = super::cloud_tab_rects(cw_narrow);
    for (ti, &m) in [
        lang::Msg::CloudTabOverview,
        lang::Msg::CloudTabPairSync,
        lang::Msg::CloudTabWebMail,
        lang::Msg::CloudTabNetAi,
    ]
    .iter()
    .enumerate()
    {
        check(name(m), w_of(m), ctabs[ti].2 - 6);
    }
    for m in [
        lang::Msg::CloudSetup,
        lang::Msg::CloudPairNow,
        lang::Msg::CloudSyncNow,
        lang::Msg::CloudOpenMail,
        lang::Msg::CloudMailStatus,
        lang::Msg::CloudAiStatus,
    ] {
        check(name(m), w_of(m), cw_narrow - 40);
    }
    check(name(lang::Msg::CloudSetupTitle), w_of(lang::Msg::CloudSetupTitle), cw_narrow - 110);
    for m in [lang::Msg::CloudConfirm, lang::Msg::CloudCancel, lang::Msg::CloudRollback] {
        check(name(m), w_of(m), 90);
    }
    for m in [
        lang::Msg::CloudSetupPreview,
        lang::Msg::CloudSetupApplied,
        lang::Msg::CloudSetupRolledBack,
        lang::Msg::CloudSetupRefused,
        lang::Msg::CloudQueued,
        lang::Msg::CloudBusy,
    ] {
        check(name(m), w_of(m), cw_narrow - 28);
    }
    // W17-D desktop utilities (fits 360px portrait and upright 36px Spine)
    check(name(lang::Msg::RecBadgeShort), w_of(lang::Msg::RecBadgeShort), SPINE_P - WEAVE - 6);
    check(name(lang::Msg::ShotNone), w_of(lang::Msg::ShotNone), 312);
    let (_, _, kw, _) = super::kazi_box();
    check(name(lang::Msg::KaziTitle), w_of(lang::Msg::KaziTitle), kw - 72);
    for m in [lang::Msg::KaziAll, lang::Msg::KaziOpen, lang::Msg::KaziDone] {
        check(name(m), w_of(m), (kw - 36) / 3 - 6);
    }
    check(name(lang::Msg::KaziNone), w_of(lang::Msg::KaziNone), kw - 28);
    check(name(lang::Msg::KaziClose), w_of(lang::Msg::KaziClose), (super::kazi_close_rect().2 - 6).max(16));
    check(name(lang::Msg::KaziAddShort), w_of(lang::Msg::KaziAddShort), (super::kazi_add_rect().2 - 8).max(16));
    check(name(lang::Msg::KaziHintShort), w_of(lang::Msg::KaziHintShort), (super::kazi_input_rect().2 - 12).max(16));
    check(
        name(lang::Msg::FilesSearchShort),
        w_of(lang::Msg::FilesSearchShort),
        (super::files_search_rect(App::Files as usize).2 - 12).max(16),
    );
    check(name(lang::Msg::PichaTitle), w_of(lang::Msg::PichaTitle), 56);
    let ptool_w = (super::picha_tool_rects()[0].2 - 4).max(16);
    for m in [
        lang::Msg::PichaBrush,
        lang::Msg::PichaBox,
        lang::Msg::PichaRedact,
        lang::Msg::PichaFlipShort,
        lang::Msg::PichaInvertShort,
        lang::Msg::PichaSave,
    ] {
        check(name(m), w_of(m), ptool_w);
    }
    check(name(lang::Msg::PichaClose), w_of(lang::Msg::PichaClose), (super::picha_close_rect().2 - 6).max(16));
}

/// The Circle (the launcher): an octagon with the monument at its centre and the apps
/// standing in a ring round it; under it, this device and how to close (section 6).
fn launcher() {
    let s = st();
    let (lx, ly, lw, lh) = launcher_box();
    if let Some(step) = grow_step() {
        // motion: the octagon at a third, then two thirds, of its size, centred where it will
        // stand; no tiles yet (taps already hit the final ones)
        let (gw, gh) = (lw * step / 3, lh * step / 3);
        let (gx, gy) = (lx + (lw - gw) / 2, ly + (lh - gh) / 2);
        let k = gw * 29 / 100;
        cut(gx, gy, gw, gh, k, k, k, k, 0x16_11_0E);
        cut_frame(gx, gy, gw, gh, k, k, k, k, GOLD_DARK);
        return;
    }
    let k = lw * 29 / 100; // a regular octagon cuts about 29% off each corner
    shadow(lx, ly, lw, lh, k, k, k, k, 4, look::REACH);
    if !within(unsafe { DCLIP }, info_opaque()) {
        blur_cut(lx, ly, lw, lh, k, k, k, k);
    }
    cut_a(lx, ly, lw, lh, k, k, k, k, 0x16_11_0E, if look::glass() { look::GLASS_ALPHA } else { 255 });
    cut_frame(lx, ly, lw, lh, k, k, k, k, GOLD_DARK);
    cut_frame(lx + 3, ly + 3, lw - 6, lh - 6, k - 1, k - 1, k - 1, k - 1, LINE);
    let (cx, cy) = (lx + lw / 2, ly + lh / 2 - 6);
    // the ring: sixteen beads, the apps stand on it
    let r = lw * 33 / 100;
    for (c, si) in DIRS {
        chip(cx + r * c / 1000 - 2, cy + r * si / 1000 - 2, 5, 5, 1, GOLD_DARK);
    }
    let mh = lh * 16 / 100;
    monument(cx, cy - mh / 2 - 6, mh, GOLD_PALE, GOLD_DEEP);
    let word = b"AfriSovera";
    text(cx - text_w(word, 1) / 2, cy + mh / 2 + 6, word, GOLD, 1);
    let busy = circle_busy();
    for i in 0..ntile() {
        let (tx, ty, ts) = launcher_tile(i);
        if i == s.sel {
            // the keyboard walk's choice: a gold cut frame round the tile (section 14)
            cut_frame(tx - 4, ty - 4, ts + 8, ts + 8, 6, 6, 6, 6, GOLD);
            cut_frame(tx - 3, ty - 3, ts + 6, ts + 6, 5, 5, 5, 5, GOLD);
        }
        if let Some(k) = circle_app(i) {
            // a bundled app's tile (section 32): dim while the shell is busy
            app_icon(k, tx, ty, ts, busy);
            let n = CIRCLE_APPS[k].1;
            text(tx + (ts - text_w(n, 1)) / 2, ty + ts + 6, n, if busy { DIM } else { TEXT }, 1);
            continue;
        }
        icon(Some(APPS[i]), tx, ty, ts);
        let n = APPS[i].name();
        text(tx + (ts - text_w(n, 1)) / 2, ty + ts + 6, n, if s.wins[i].open { GOLD } else { TEXT }, 1);
    }
    // honest use of the space: what this device is doing now (review D2)
    let (ix, iy, iw, ih) = circle_info_box();
    chip(ix, iy, iw, ih, 6, 0x16_11_0E);
    cut_frame(ix, iy, iw, ih, 6, 6, 6, 6, LINE);
    let ip = crate::virtio::dhcp_ip();
    let mut l = Line::new();
    if !crate::virtio::net_present() {
        l.s(lang::t(lang::Msg::CircleNoNet));
    } else if ip == [0u8; 4] {
        l.s(lang::t(lang::Msg::CircleNoAddress));
    } else {
        for (k, o) in ip.iter().enumerate() {
            if k > 0 {
                l.s(b".");
            }
            l.u(*o as u64);
        }
    }
    let files = (0..crate::vfs::MAX_FILES).filter(|&i| crate::vfs::is_used(i)).count() as u64;
    let mut sum = Line::new();
    sum.f(lang::Msg::CircleSummary, &[lang::Arg::S(l.get()), lang::Arg::Mem(crate::ram_mib()), lang::Arg::G(files)]);
    let l = sum;
    let x0 = text(ix + 14, iy + 10, lang::t(lang::Msg::CircleDevice), GOLD_DEEP, 1);
    // a long address and a big memory can be wider than the box on a small screen (desk lang fit found it in
    // English at 640x480): then the line is cut with "..", never drawn past the box's edge
    let (shown, cut) = fit(l.get(), ix + iw - 14 - (x0 + 10), 1);
    let end = text(x0 + 10, iy + 10, shown, TEXT, 1);
    if cut {
        text(end + 1, iy + 10, b"..", DIM, 1);
    }
    let mut l = Line::new();
    l.f(lang::Msg::CircleUp, &[lang::Arg::G(now_ticks() / 100)]);
    text(ix + 14, iy + 26, l.get(), DIM, 1);
    let (bx, by, bw, bh) = super::circle_dira_box();
    chip(bx, by, bw, bh, 4, if busy { SURFACE2 } else { GOLD_DARK });
    cut_frame(bx, by, bw, bh, 4, 4, 4, 4, if busy { LINE } else { GOLD });
    let lbl = b"Dira Web Browser";
    text(bx + (bw - text_w(lbl, 1)) / 2, by + 6, lbl, if busy { DIM } else { GOLD_PALE }, 1);
}

/// The language list (the designer's spec, 14 Nov): the notes panel's shape and shadow, a row a language in its own
/// name, the current one on a gold chip, the keyboard's row in a gold outline, the ochre draft mark on a draft
/// language's row, and a 2 px bar at the right edge when the list scrolls. Mirrored in a right-to-left language.
fn lang_list() {
    let s = st();
    let (x, y, w, h) = lang_list_box();
    shadow(x, y, w, h, CUT, 0, CUT, 0, 4, look::REACH); // soft, as every panel
    cut(x, y, w, h, CUT, 0, CUT, 0, 0x16_11_0E);
    cut_frame(x, y, w, h, CUT, 0, CUT, 0, GOLD_DARK);
    let rtl = lang::current().dir() == lang::Dir::Rtl;
    let cur = lang::current();
    let (top, shown) = lang_list_rows();
    let d = lang::t(lang::Msg::SetDraft);
    let dw = text_w(d, 1) + 10;
    for r in 0..shown {
        let i = top + r;
        let l = lang::LANGS[i];
        let ry = y + 8 + r as i32 * 22;
        if l == cur {
            chip(x + 6, ry + 2, w - 12, 18, 3, GOLD_DEEP);
        }
        if i == s.lang_sel {
            cut_frame(x + 6, ry + 2, w - 12, 18, 3, 3, 3, 3, GOLD);
        }
        let name = l.own_name().as_bytes();
        let nx = if rtl { x + w - 14 - text_w(name, 1) } else { x + 14 };
        text(nx, ry + 7, name, if l == cur { NIGHT } else { TEXT }, 1);
        if lang::counts(l).1 > 0 {
            // the designer's review (14 Nov): a NIGHT chip with OCHRE text on the current (gold) row, the ochre chip on
            // the keyboard's row, and plain DIM text on the others, so the names read before the marks
            let dx = if rtl { x + 8 } else { x + w - 8 - dw };
            if l == cur {
                chip(dx, ry + 4, dw, 14, 2, NIGHT);
                text(dx + 5, ry + 7, d, OCHRE, 1);
            } else if i == s.lang_sel {
                chip(dx, ry + 4, dw, 14, 2, OCHRE);
                text(dx + 5, ry + 7, d, TERM_BG, 1);
            } else {
                let tx = if rtl { x + 8 } else { x + w - 8 - text_w(d, 1) };
                text(tx, ry + 7, d, DIM, 1);
            }
        }
    }
    let n = lang::LANGS.len();
    if n > shown && n > 0 {
        let track = h - 16;
        let bx = if rtl { x + 2 } else { x + w - 4 };
        rect(bx, y + 8 + track * top as i32 / n as i32, 2, (track * shown as i32 / n as i32).max(4), DIM);
    }
}

fn notes_panel() {
    let s = st();
    let (nx, ny, nw, nh) = notes_box();
    shadow(nx, ny, nw, nh, CUT, 0, CUT, 0, 4, look::REACH);
    blur_cut(nx, ny, nw, nh, CUT, 0, CUT, 0);
    cut_a(nx, ny, nw, nh, CUT, 0, CUT, 0, 0x16_11_0E, if look::glass() { look::GLASS_ALPHA } else { 255 });
    cut_frame(nx, ny, nw, nh, CUT, 0, CUT, 0, GOLD_DARK);
    text(nx + 14, ny + 10, lang::t(lang::Msg::NotesTitle), GOLD, 1);
    if s.nnotes > 0 {
        let (cx, cy, cw, ch) = super::notes_clear_rect();
        chip(cx, cy, cw, ch, 3, SURFACE2);
        cut_frame(cx, cy, cw, ch, 3, 3, 3, 3, GOLD_DARK);
        for d in 0..6 {
            rect(cx + 5 + d, cy + 5 + d, 2, 1, GOLD_PALE);
            rect(cx + 10 - d, cy + 5 + d, 2, 1, GOLD_PALE);
        }
    }
    let kept = s.nnotes.min(NNOTE);
    if kept == 0 {
        text(nx + 14, ny + 32, lang::t(lang::Msg::NotesNone), DIM, 1);
    }
    let mut yy = ny + 28;
    for k in 0..kept {
        let i = (s.nnotes - 1 - k) % NNOTE;
        let msg = note_text(i);
        let (l1, l2, rh) = super::notes_row_lines(msg, nw - 48);
        if yy + rh > ny + nh - 4 {
            break;
        }
        chip(nx + 14, yy + 3, 4, 4, 1, GOLD_DEEP);
        prose(|| text(nx + 24, yy, l1, TEXT, 1));
        if !l2.is_empty() {
            prose(|| text(nx + 24, yy + 12, l2, DIM, 1));
        }
        let rx = nx + nw - 18;
        let ry = yy + 2;
        for d in 0..5 {
            rect(rx + d, ry + d, 1, 1, DIM);
            rect(rx + 4 - d, ry + d, 1, 1, DIM);
        }
        yy += rh;
    }
}

fn kazi_panel() {
    let s = st();
    let (x, y, w, h) = super::kazi_box();
    shadow(x, y, w, h, CUT, 0, CUT, 0, 4, look::REACH);
    blur_cut(x, y, w, h, CUT, 0, CUT, 0);
    cut_a(x, y, w, h, CUT, 0, CUT, 0, 0x16_11_0E, if look::glass() { look::GLASS_ALPHA } else { 255 });
    cut_frame(x, y, w, h, CUT, 0, CUT, 0, GOLD_DARK);
    text(x + 14, y + 10, lang::t(lang::Msg::KaziTitle), GOLD, 1);
    let (cx, cy, cw, ch) = super::kazi_close_rect();
    chip(cx, cy, cw, ch, 3, SURFACE2);
    cut_frame(cx, cy, cw, ch, 3, 3, 3, 3, LINE);
    let (clbl, _) = fit(lang::t(lang::Msg::KaziClose), (cw - 6).max(16), 1);
    text(cx + (cw - text_w(clbl, 1)) / 2, cy + 4, clbl, TEXT, 1);

    let filters = [lang::Msg::KaziAll, lang::Msg::KaziOpen, lang::Msg::KaziDone];
    let frects = super::kazi_filter_rects();
    for (i, &fr) in frects.iter().enumerate() {
        let sel = s.kazi_filter as usize == i;
        chip(fr.0, fr.1, fr.2, fr.3, 3, if sel { GOLD_DARK } else { SURFACE2 });
        cut_frame(fr.0, fr.1, fr.2, fr.3, 3, 3, 3, 3, if sel { GOLD } else { LINE });
        let (lbl, _) = fit(lang::t(filters[i]), (fr.2 - 6).max(16), 1);
        text(fr.0 + (fr.2 - text_w(lbl, 1)) / 2, fr.1 + 4, lbl, if sel { GOLD_PALE } else { TEXT }, 1);
    }

    let max_rows = ((h - 62) / 22).max(1) as usize;
    let mut drawn = 0usize;
    super::kazi_for_each_visible(s.kazi_filter, max_rows, &mut |row, done, prio, txt| {
        let ry = y + 54 + row as i32 * 22;
        cut_frame(x + 14, ry + 2, 10, 10, 2, 2, 2, 2, if done { GREEN } else { LINE });
        if done {
            rect(x + 16, ry + 4, 6, 6, GREEN);
        }
        if prio {
            rect(x + 28, ry + 1, 3, 12, GOLD);
        }
        let (shown, _) = fit(txt, (w - 50).max(40), 1);
        text(x + 36, ry + 2, shown, if done { DIM } else { TEXT }, 1);
        rect(x + 14, ry + 19, w - 28, 1, LINE);
        drawn += 1;
    });
    if drawn == 0 {
        text(x + 14, y + 60, lang::t(lang::Msg::KaziNone), DIM, 1);
    }
}

fn picha_panel() {
    let (ps_open, _, tool, color, pw_img, ph_img) = super::picha_snap();
    if !ps_open {
        return;
    }
    let (x, y, w, h) = super::picha_box();
    shadow(x, y, w, h, CUT, 0, CUT, 0, 4, look::REACH);
    blur_cut(x, y, w, h, CUT, 0, CUT, 0);
    cut_a(x, y, w, h, CUT, 0, CUT, 0, 0x16_11_0E, if look::glass() { look::GLASS_ALPHA } else { 255 });
    cut_frame(x, y, w, h, CUT, 0, CUT, 0, GOLD_DARK);
    let (pt, _) = fit(lang::t(lang::Msg::PichaTitle), 56, 1);
    text(x + 12, y + 11, pt, GOLD, 1);

    let sw_rects = super::picha_swatch_rects();
    for (i, &sr) in sw_rects.iter().enumerate() {
        #[cfg(target_arch = "x86_64")]
        let c = crate::picha::PALETTE[i];
        #[cfg(not(target_arch = "x86_64"))]
        let c = TEXT;
        rect(sr.0, sr.1, sr.2, sr.3, c);
        cut_frame(sr.0, sr.1, sr.2, sr.3, 1, 1, 1, 1, if color as usize == i { GOLD_PALE } else { LINE });
    }

    let (cx, cy, cw, ch) = super::picha_close_rect();
    chip(cx, cy, cw, ch, 3, SURFACE2);
    cut_frame(cx, cy, cw, ch, 3, 3, 3, 3, LINE);
    let (clbl, _) = fit(lang::t(lang::Msg::PichaClose), (cw - 6).max(16), 1);
    text(cx + (cw - text_w(clbl, 1)) / 2, cy + 4, clbl, TEXT, 1);

    let tools = [
        lang::Msg::PichaBrush,
        lang::Msg::PichaBox,
        lang::Msg::PichaRedact,
        lang::Msg::PichaFlipShort,
        lang::Msg::PichaInvertShort,
        lang::Msg::PichaSave,
    ];
    let trects = super::picha_tool_rects();
    for (i, &tr) in trects.iter().enumerate() {
        let sel = i < 3 && tool as usize == i;
        chip(tr.0, tr.1, tr.2, tr.3, 3, if sel { GOLD_DARK } else { SURFACE2 });
        cut_frame(tr.0, tr.1, tr.2, tr.3, 3, 3, 3, 3, if sel { GOLD } else { LINE });
        let (lbl, _) = fit(lang::t(tools[i]), (tr.2 - 4).max(12), 1);
        text(tr.0 + (tr.2 - text_w(lbl, 1)) / 2, tr.1 + 4, lbl, if sel { GOLD_PALE } else { TEXT }, 1);
    }

    let (vx, vy, vw, vh) = super::picha_canvas_rect();
    rect(vx, vy, vw, vh, TERM_BG);
    cut_frame(vx - 1, vy - 1, vw + 2, vh + 2, 0, 0, 0, 0, LINE);
    let _ = (pw_img, ph_img);
    #[cfg(target_arch = "x86_64")]
    if let Some((px, iw, ih)) = crate::picha::pixels_ref() {
        let zoom = crate::picha::zoom().max(1) as usize;
        let sw = (iw / zoom).max(1);
        let sh = (ih / zoom).max(1);
        let sx0 = (iw.saturating_sub(sw)) / 2;
        let sy0 = (ih.saturating_sub(sh)) / 2;
        for dy in 0..vh {
            let iy = sy0 + ((dy as usize * sh) / vh.max(1) as usize).min(sh - 1);
            let row = &px[iy * iw..(iy + 1) * iw];
            let mut dx = 0i32;
            while dx < vw {
                let ix0 = sx0 + ((dx as usize * sw) / vw.max(1) as usize).min(sw - 1);
                let col = row[ix0] & 0x00FF_FFFF;
                let mut end = dx + 1;
                while end < vw {
                    let ix1 = sx0 + ((end as usize * sw) / vw.max(1) as usize).min(sw - 1);
                    if (row[ix1] & 0x00FF_FFFF) != col {
                        break;
                    }
                    end += 1;
                }
                rect(vx + dx, vy + dy, end - dx, 1, col);
                dx = end;
            }
        }
    }
}

#[cfg(target_arch = "x86_64")]
fn studio_icon(x: i32, y: i32, s: i32, active: bool) {
    chip(x, y, s, s, 6, SURFACE2);
    cut_frame(x, y, s, s, 6, 6, 6, 6, if active { GOLD } else { LINE });
    let my = y + s / 2;
    let lx = x + s / 4;
    let rx = x + s - s / 4;
    for d in 0..4 {
        rect(lx + d, my - d, 2, 2, GOLD_PALE);
        rect(lx + d, my + d, 2, 2, GOLD_PALE);
        rect(rx - d - 1, my - d, 2, 2, GOLD);
        rect(rx - d - 1, my + d, 2, 2, GOLD);
    }
    rect(x + s / 2 - 3, my + 5, 7, 2, GOLD);
}

#[cfg(target_arch = "x86_64")]
fn studio_line_color(line: &[u8]) -> u32 {
    let mut i = 0;
    while i < line.len() && line[i] == b' ' {
        i += 1;
    }
    let trimmed = &line[i..];
    if trimmed.starts_with(b";;") || trimmed.starts_with(b"(;") {
        GREEN
    } else if trimmed.starts_with(b"(module")
        || trimmed.starts_with(b"(perm")
        || trimmed.starts_with(b"(cap")
        || trimmed.starts_with(b"(data")
        || trimmed.starts_with(b"(fn")
        || trimmed.starts_with(b"(func")
    {
        GOLD
    } else if trimmed.starts_with(b"(call")
        || trimmed.starts_with(b"(loop")
        || trimmed.starts_with(b"(block")
        || trimmed.starts_with(b"(br")
        || trimmed.starts_with(b"(if")
    {
        GOLD_PALE
    } else {
        TEXT
    }
}

#[cfg(target_arch = "x86_64")]
fn studio_panel() {
    let (open, tpl, valid, editing, _) = super::studio_snap();
    if !open {
        return;
    }
    let (x, y, w, h) = super::studio_box();
    shadow(x, y, w, h, CUT, 0, CUT, 0, 4, look::REACH);
    blur_cut(x, y, w, h, CUT, 0, CUT, 0);
    cut_a(x, y, w, h, CUT, 0, CUT, 0, 0x16_11_0E, if look::glass() { look::GLASS_ALPHA } else { 255 });
    cut_frame(x, y, w, h, CUT, 0, CUT, 0, GOLD_DARK);
    let (st_title, _) = fit(lang::t(lang::Msg::StudioTitle), (w - 86).max(60), 1);
    text(x + 12, y + 9, st_title, GOLD, 1);

    let (cx, cy, cw, ch) = super::studio_close_rect();
    chip(cx, cy, cw, ch, 3, SURFACE2);
    cut_frame(cx, cy, cw, ch, 3, 3, 3, 3, LINE);
    let (clbl, _) = fit(lang::t(lang::Msg::StudioClose), (cw - 6).max(16), 1);
    text(cx + (cw - text_w(clbl, 1)) / 2, cy + 4, clbl, TEXT, 1);

    let brects = super::studio_btn_rects();
    let nums: [&[u8]; 3] = [b"1", b"2", b"3"];
    let actions = [
        lang::Msg::StudioBuildShort,
        lang::Msg::StudioRunShort,
        lang::Msg::StudioSave,
    ];
    for (i, &br) in brects.iter().enumerate() {
        let sel = i < 3 && tpl as usize == i + 1;
        let run_hi = i == 4 && valid;
        let bg = if sel || run_hi { GOLD_DARK } else { SURFACE2 };
        let bd = if sel || run_hi { GOLD } else { LINE };
        let fg = if sel || run_hi { GOLD_PALE } else { TEXT };
        chip(br.0, br.1, br.2, br.3, 3, bg);
        cut_frame(br.0, br.1, br.2, br.3, 3, 3, 3, 3, bd);
        let raw = if i < 3 { nums[i] } else { lang::t(actions[i - 3]) };
        let (lbl, _) = fit(raw, (br.2 - 4).max(10), 1);
        text(br.0 + (br.2 - text_w(lbl, 1)) / 2, br.1 + 4, lbl, fg, 1);
    }

    let (ex, ey, ew, eh) = super::studio_editor_rect();
    rect(ex, ey, ew, eh, TERM_BG);
    cut_frame(ex - 1, ey - 1, ew + 2, eh + 2, 0, 0, 0, 0, if editing { GOLD } else { LINE });
    let max_lines = ((eh - 8) / 11).max(1) as usize;
    let mut drawn = 0usize;
    let mut last_y = ey + 5;
    let mut last_x = ex + 26;
    crate::studio::for_each_src_line(max_lines, &mut |ln, bytes| {
        let ly = ey + 5 + drawn as i32 * 11;
        let mut nb = [0u8; 20];
        let ns = num(ln as u64, &mut nb);
        text(ex + 6, ly, ns, DIM, 1);
        let (code_fit, _) = fit(bytes, (ew - 34).max(40), 1);
        text(ex + 26, ly, code_fit, studio_line_color(bytes), 1);
        last_y = ly;
        last_x = ex + 26 + text_w(code_fit, 1) + 2;
        drawn += 1;
    });
    if editing && last_x < ex + ew - 4 {
        rect(last_x, last_y, 2, 9, GOLD);
    }

    let (ox, oy, ow, oh) = super::studio_output_rect();
    let (olbl, _) = fit(lang::t(lang::Msg::StudioOutShort), 72, 1);
    text(ox, oy - 13, olbl, GOLD, 1);
    let mut sbuf = [0u8; 48];
    let slen = crate::studio::status_line(&mut sbuf);
    let st_slice = if slen > 0 { &sbuf[..slen] } else { lang::t(lang::Msg::StudioReady) };
    let (sfit, _) = fit(st_slice, (ow - 82).max(40), 1);
    text(ox + 76, oy - 13, sfit, if valid { GREEN } else { GOLD_PALE }, 1);

    rect(ox, oy, ow, oh, TERM_BG);
    cut_frame(ox - 1, oy - 1, ow + 2, oh + 2, 0, 0, 0, 0, LINE);
    let max_out = ((oh - 8) / 11).max(1) as usize;
    let mut odrawn = 0usize;
    crate::studio::for_each_out_line(max_out, &mut |bytes| {
        let ly = oy + 5 + odrawn as i32 * 11;
        let (ofit, _) = fit(bytes, (ow - 12).max(40), 1);
        let col = if ofit.starts_with(b"TRAP") || ofit.starts_with(b"build error") {
            RED
        } else if ofit.starts_with(b"build ok") || ofit.starts_with(b"saved") {
            GREEN
        } else {
            TEXT
        };
        text(ox + 6, ly, ofit, col, 1);
        odrawn += 1;
    });
}

#[cfg(not(target_arch = "x86_64"))]
fn studio_panel() {}

/// A panel's box with what its shadow can touch (the notifications list, the Circle).
pub(super) fn panel_box(b: Rect) -> Rect {
    if look::soft() && !st().touch {
        look::shadow_box(b.0, b.1, b.2, b.3)
    } else {
        grow(b, 4)
    }
}

/// The toast's box while it shows (shadow included), else None. Paint follows the model: the toast shows while it
/// is set, and `settle` clears it when its time runs out and damages its box, so two draws with no settle between
/// them (as `desk verify` makes) never disagree about it.
pub(super) fn toast_box() -> Option<Rect> {
    toast_place()
}

/// The toast's box while it is set, whether or not its time has run out yet: the model's
/// snapshot uses this, so a toast that expires between two snapshots still damages its box
/// (a partial frame for something else could otherwise leave a strip of it on the screen).
pub(super) fn toast_place() -> Option<Rect> {
    let (x, y, w, h) = toast_rect()?;
    Some(if look::soft() && !st().touch { look::shadow_box(x, y, w, h) } else { (x, y, w + 3, h + 3) })
}

/// The toast itself, without its shadow.
fn toast_rect() -> Option<Rect> {
    let s = st();
    if s.nnotes == 0 || s.notes_open || s.toast_until == 0 {
        return None;
    }
    let i = (s.nnotes - 1) % NNOTE;
    let sw = spine_w();
    let max_w = (W() - sw - 16).max(80);
    let w = (prose(|| text_w(note_text(i), 1)) + 40).min(max_w);
    // pointer: the top right corner; touch: a snackbar at the foot, never over a lintel
    // (design review D2)
    let adviser_h = if s.adviser_open { 74 } else { 0 };
    let (x, y) = if s.touch { (sw + (W() - sw - w) / 2, H() - foot_h() - adviser_h - 46) } else { (W() - w - 10, TOP + 10) };
    Some((x, y, w, 28))
}

fn toast() {
    let s = st();
    let Some((x, y, w, _)) = toast_rect() else { return };
    let i = (s.nnotes - 1) % NNOTE;
    let msg = note_text(i);
    shadow(x, y, w, 28, 6, 0, 6, 0, 3, look::REACH);
    blur_cut(x, y, w, 28, 6, 0, 6, 0);
    cut_a(x, y, w, 28, 6, 0, 6, 0, SURFACE2, if look::glass() { look::GLASS_ALPHA } else { 255 });
    cut_frame(x, y, w, 28, 6, 0, 6, 0, GOLD_DARK);
    chip(x + 12, y + 10, 8, 8, 2, GOLD);
    let (shown, _) = prose(|| fit(msg, (w - 40).max(20), 1));
    prose(|| text(x + 28, y + 10, shown, TEXT, 1));
}

fn adviser_chip(r: Rect, msg: lang::Msg, primary: bool, sel: bool) {
    chip(r.0, r.1, r.2, r.3, 4, if primary { GOLD_DARK } else { SURFACE2 });
    cut_frame(r.0, r.1, r.2, r.3, 4, 4, 4, 4, if sel { GOLD_PALE } else if primary { GOLD } else { LINE });
    let (shown, _) = fit(lang::t(msg), r.2 - 10, 1);
    let lw = text_w(shown, 1);
    text(r.0 + (r.2 - lw) / 2, r.1 + (r.3 - 8) / 2, shown, if primary { GOLD_PALE } else { TEXT }, 1);
}

fn adviser_banner() {
    let s = st();
    let Some(r) = super::adviser_rect() else { return };
    let (x, y, w, h) = r;
    shadow(x, y, w, h, CUT, 0, CUT, 0, 4, look::REACH);
    blur_cut(x, y, w, h, CUT, 0, CUT, 0);
    cut_a(x, y, w, h, CUT, 0, CUT, 0, 0x16_11_0E, if look::glass() { look::GLASS_ALPHA } else { 255 });
    cut_frame(x, y, w, h, CUT, 0, CUT, 0, GOLD_DARK);
    let (ram, ms) = (s.adviser_shown_ram, s.adviser_shown_ms as u64);
    let mut tl = Line::new();
    tl.f(lang::Msg::AdviserTitle, &[lang::Arg::N(ram as u64), lang::Arg::N(ms)]);
    let (tshown, _) = fit(tl.get(), w - 28, 1);
    let (bshown, _) = fit(lang::t(lang::Msg::AdviserBody), w - 28, 1);
    prose(|| {
        text(x + 14, y + 8, tshown, GOLD, 1);
        text(x + 14, y + 22, bshown, TEXT, 1);
    });
    adviser_chip(super::adviser_btn(r, 0), lang::Msg::SpeedPeak, true, s.adviser_btn == 0);
    adviser_chip(super::adviser_btn(r, 1), lang::Msg::SpeedTogether, false, s.adviser_btn == 1);
}

/// Draw the whole desktop into the shared framebuffer.
pub(super) fn draw() {
    let s = st();
    let t0 = crate::timer::cycles();
    wallpaper();
    for k in 0..s.nz {
        window(s.z[k]);
    }
    spine();
    toast();
    adviser_banner();
    if s.notes_open {
        notes_panel();
    }
    if s.kazi_open {
        kazi_panel();
        #[cfg(target_arch = "x86_64")]
        kazi_panel_w18d_controls();
    }
    if super::picha_snap().0 {
        picha_panel();
    }
    if super::studio_snap().0 {
        studio_panel();
    }
    if s.launcher {
        launcher();
    }
    if s.lang_list {
        lang_list();
    }
    // the resize or snap outline (section 33): where the window goes on release
    if let Some(g) = ghost() {
        cut_a(g.0 + 2, g.1 + 2, (g.2 - 4).max(0), (g.3 - 4).max(0), 0, 0, 0, 0, GOLD, 28);
        cut_frame(g.0, g.1, g.2, g.3, 0, 0, 0, 0, GOLD);
        cut_frame(g.0 + 1, g.1 + 1, g.2 - 2, g.3 - 2, 0, 0, 0, 0, GOLD);
    }
    // the trial mark over every see-through panel; the power panel may cover it
    trial_mark();
    // the power panel last, opaque: its words are never under glass (the architect, 14 Nov)
    if s.power > 0 {
        power_panel();
    }
    marks_on_top();
    afrifind_lock_banner();
    s.frames += 1;
    let us = crate::timer::cycles().wrapping_sub(t0) * 1_000_000 / crate::timer::hz().max(1);
    // SAFETY: mainline only.
    unsafe { DRAW_US = (us, DRAW_US.1.max(us)) };
    crate::canvas::mark();
}

pub(super) fn afrifind_lock_box() -> Rect {
    let w = (W() - 60).clamp(240, 360);
    ((W() - w) / 2, 16, w, 34)
}

fn afrifind_lock_banner() {
    if !super::afrifind_locked() {
        return;
    }
    let (x, y, w, h) = afrifind_lock_box();
    shadow(x, y, w, h, CUT, 0, CUT, 0, 4, look::REACH);
    blur_cut(x, y, w, h, CUT, 0, CUT, 0);
    cut_a(x, y, w, h, CUT, 0, CUT, 0, 0x22_0D_0D, if look::glass() { look::GLASS_ALPHA } else { 255 });
    cut_frame(x, y, w, h, CUT, 0, CUT, 0, RED);
    let (lbl, _) = fit(lang::t(lang::Msg::AfrifindLocked), (w - 20).max(40), 1);
    text(x + (w - text_w(lbl, 1)) / 2, y + 12, lbl, GOLD_PALE, 1);
}

/// The last and the worst whole-desktop draw, in microseconds (`desk perf`).
pub(super) static mut DRAW_US: (u64, u64) = (0, 0);
/// Partial frames (only the damaged boxes): last and worst time in microseconds, and how many.
pub(super) static mut PART_US: (u64, u64, u64) = (0, 0, 0);

fn touches(a: Rect, b: Rect) -> bool {
    a.0 < b.0 + b.2 && b.0 < a.0 + a.2 && a.1 < b.1 + b.3 && b.1 < a.1 + a.3
}

/// Redraw only the damaged boxes (afriui.md section 15): each box on its own, every fill
/// clipped to it, and whatever does not touch it skipped whole.
pub(super) fn draw_damage(boxes: &[Rect]) {
    let s = st();
    let t0 = crate::timer::cycles();
    for &r in boxes {
        // SAFETY: mainline only; reset below.
        unsafe { DCLIP = r };
        let mut layers = 0;
        // a box wholly inside the Circle's opaque info strip (its uptime line, once a second) shows only the strip:
        // nothing under it is drawn first. The phone draws straight into the screen it shows (no back buffer), so
        // what was drawn under the strip showed for an instant: the Terminal's rows through "Up N s" (22 Nov)
        let hidden = s.launcher && within(r, info_opaque());
        if !hidden {
            wallpaper();
            layers += 1;
            for k in 0..s.nz {
                let a = s.z[k];
                if touches(win_box(a), r) {
                    window(a);
                    layers += 1;
                }
            }
            if touches(dock_box(), r) {
                spine();
                layers += 1;
            }
            if toast_box().is_some_and(|b| touches(b, r)) {
                toast();
                layers += 1;
            }
            if let Some(b) = super::adviser_box() {
                if touches(b, r) {
                    adviser_banner();
                    layers += 1;
                }
            }
            if s.notes_open && touches(panel_box(notes_box()), r) {
                notes_panel();
                layers += 1;
            }
            if s.kazi_open && touches(panel_box(kazi_box()), r) {
                kazi_panel();
                #[cfg(target_arch = "x86_64")]
                kazi_panel_w18d_controls();
                layers += 1;
            }
            if super::picha_snap().0 && touches(panel_box(picha_box()), r) {
                picha_panel();
                layers += 1;
            }
            if super::studio_snap().0 && touches(panel_box(super::studio_box()), r) {
                studio_panel();
                layers += 1;
            }
        }
        if s.launcher && (touches(panel_box(launcher_box()), r) || touches(grow(circle_info_box(), 4), r)) {
            launcher();
            layers += 1;
        }
        // SAFETY: mainline only.
        unsafe { LAST_LAYERS = layers };
        if s.lang_list && touches(panel_box(lang_list_box()), r) {
            lang_list();
        }
        // the resize or snap outline (section 33): where the window goes on release
        if let Some(g) = ghost() {
            cut_a(g.0 + 2, g.1 + 2, (g.2 - 4).max(0), (g.3 - 4).max(0), 0, 0, 0, 0, GOLD, 28);
            cut_frame(g.0, g.1, g.2, g.3, 0, 0, 0, 0, GOLD);
            cut_frame(g.0 + 1, g.1 + 1, g.2 - 2, g.3 - 2, 0, 0, 0, 0, GOLD);
        }
        if trial_box().is_some_and(|b| touches(b, r)) {
            trial_mark();
        }
        // the power panel last, opaque: its words are never under glass (the architect, 14 Nov)
        if s.power > 0 && touches(panel_box(power_box()), r) {
            power_panel();
        }
        if super::afrifind_locked() && touches(panel_box(afrifind_lock_box()), r) {
            afrifind_lock_banner();
        }
        marks_on_top();
    }
    // SAFETY: as above.
    unsafe { DCLIP = (0, 0, i32::MAX / 2, i32::MAX / 2) };
    s.frames += 1;
    let us = crate::timer::cycles().wrapping_sub(t0) * 1_000_000 / crate::timer::hz().max(1);
    // SAFETY: mainline only.
    unsafe { PART_US = (us, PART_US.1.max(us), PART_US.2 + 1) };
    crate::canvas::mark();
}

/// How many layers the last damaged box drew (`desk tick`: the Circle's uptime line must draw only the Circle).
pub(super) static mut LAST_LAYERS: u32 = 0;

/// Where the Circle's info strip is opaque: its whole width (the frame is the strip's own), less the cut corners'
/// rows at the top and the bottom. draw_damage skips the layers under this box, which is right only while the strip
/// is drawn opaque here (its chip and frame): a see-through strip, or a wider corner, must change this box, and
/// desk-circletick's `desk verify` after the tick catches it if it does not.
pub(super) fn info_opaque() -> Rect {
    let (x, y, w, h) = circle_info_box();
    (x, y + 6, w, h - 12)
}

/// Box `r` lies wholly inside box `o`.
fn within(r: Rect, o: Rect) -> bool {
    r.0 >= o.0 && r.1 >= o.1 && r.0 + r.2 <= o.0 + o.2 && r.1 + r.3 <= o.1 + o.3
}

/// FNV-1a over bytes, for the probe's hashes.
fn fnv(h: u64, b: &[u8]) -> u64 {
    b.iter().fold(h, |h, &x| (h ^ x as u64).wrapping_mul(0x100_0000_01b3))
}

/// A hash of the screen's pixels in (x, y, w, h), leaving out those `skip` says.
fn screen_hash(x: i32, y: i32, w: i32, h: i32, skip: &dyn Fn(i32, i32) -> bool) -> u64 {
    let (cw, ch) = (pw(), ph()); // physical pixels: the probes' boxes are the same at 1x
    let p = crate::canvas::pixels();
    let mut hsh = 0xcbf2_9ce4_8422_2325u64;
    if !crate::canvas::ready() {
        return hsh;
    }
    for yy in y.max(0)..(y + h).min(ch) {
        for xx in x.max(0)..(x + w).min(cw) {
            if !skip(xx, yy) {
                // SAFETY: (xx, yy) is on the canvas, which is W() pixels a row.
                let v = unsafe { *p.add(yy as usize * cw as usize + xx as usize) };
                hsh = fnv(hsh, &v.to_le_bytes());
            }
        }
    }
    hsh
}

/// The visual order of a line as `desk shape hex` prints it (SHAPING_PLAN.md C1): characters after the explicit
/// controls are dropped, the paragraph level, each character's level (x for a boundary-neutral one), the order left
/// to right, the width at cap 9 and the oracle hash.
pub(super) fn shape_report(b: &[u8], kind: shape::Text) {
    let mut cps = [0u32; bidi::MAX];
    let (mut n, mut i, mut dropped) = (0, 0, 0);
    while i < b.len() {
        let cp = vector::next_char(b, &mut i);
        if kind == shape::Text::Identity && bidi::is_embedding(cp) {
            dropped += 1;
        } else if n < bidi::MAX {
            cps[n] = cp;
            n += 1;
        }
    }
    let mut levels = [0u8; bidi::MAX];
    let para = bidi::resolve(&cps[..n], None, &mut levels[..n]);
    let mut order = [0u16; bidi::MAX];
    let m = bidi::reorder_by(&levels[..n], &mut order[..n], &|k| bidi::class(cps[k]) == bidi::B);
    crate::kprint!("[desk] shape: {} chars, {} dropped, paragraph {}, levels", n, dropped, para);
    for &lv in &levels[..n] {
        if lv == bidi::REMOVED {
            crate::kprint!(" x");
        } else {
            crate::kprint!(" {}", lv);
        }
    }
    crate::kprint!(", order");
    for &k in &order[..m] {
        crate::kprint!(" {}", k);
    }
    crate::kprintln!(", width {}, needed {}", vtext_w(b, 9), if shape::needed(b) { "yes" } else { "no" });
    crate::kprintln!("[desk] shape: oracle {:016x}", shape::oracle_hash(b));
}

/// `desk shape probe` (SHAPING_PLAN.md C1): the oracle hashes of every test string, the coverage hash of the sample
/// line (the same on ARM and PC), widths drawn against measured, the limits, the fast test, and the speed. Draws
/// over the desk, then redraws it whole.
pub(super) fn shape_probe() {
    let s = st();
    let hz = crate::timer::hz().max(1);
    let us = |t0: u64| crate::timer::cycles().wrapping_sub(t0) * 1_000_000 / hz;
    // SAFETY: mainline only; put back at the end.
    let (keep_draw, keep_part, keep_frames) = unsafe { (DRAW_US, PART_US, s.frames) };
    let was = vector_on();
    VECTOR.store(true, core::sync::atomic::Ordering::Relaxed);
    // 1. the oracle: every test string, hashed as tools/face/shape_expected.txt hashes HarfBuzz's answer
    for (k, t) in shape_data::TESTS.iter().enumerate() {
        crate::kprintln!("[desk] shape oracle {} {:016x}", k, shape::oracle_hash(t.as_bytes()));
    }
    // and Devanagari's (tools/face/shape_expected_deva.txt)
    for (k, t) in shape_data_deva::TESTS.iter().enumerate() {
        crate::kprintln!("[desk] shape deva oracle {} {:016x}", k, shape::oracle_hash_face(t.as_bytes(), vector::DEVA));
    }
    // 2. the sample line's coverage at cap 9 and 18, hashed with each glyph's place: the same bytes on ARM and PC
    let sample = "\u{627}\u{644}\u{633}\u{644}\u{627}\u{645} \u{639}\u{644}\u{64A}\u{643}\u{645} AfriSovera \u{662}\u{660}\u{662}\u{666}".as_bytes();
    let mut hs = [0u64; 2];
    for (k, cap) in [9, 18].into_iter().enumerate() {
        let mut h = 0xcbf2_9ce4_8422_2325u64;
        shape::layout(sample, cap, None, &mut |g, pen, y| {
            h = fnv(h, &[g.face, g.boxed as u8]);
            h = fnv(h, &g.g.to_le_bytes());
            h = fnv(h, &pen.to_le_bytes());
            h = fnv(h, &y.to_le_bytes());
            if !g.boxed {
                vector::glyph_in(g.face, g.g, cap, (pen >> 6) & 3, &mut |lf, tp, w, hh, cov| {
                    h = fnv(fnv(h, &[lf as u8, tp as u8, w as u8, hh as u8]), cov);
                });
            }
        });
        hs[k] = h;
    }
    crate::kprintln!("[desk] shape: coverage hash cap 9 {:016x}, cap 18 {:016x}", hs[0], hs[1]);
    // 3. drawn width against measured width, for Latin, Arabic, mixed, bad UTF-8 and explicit controls
    let lines: [&[u8]; 8] = [
        b"Settings: AfriSovera desk, a window title",
        "\u{1EB9}\u{1ECD}\u{1E63} \u{25B}\u{254}".as_bytes(),
        sample,
        "\u{644}\u{627} \u{644}\u{623} (\u{628}\u{643}) [x] 12.5%".as_bytes(),
        "abc \u{202E}\u{645}\u{631}\u{62D}\u{628}\u{627}\u{202C} def".as_bytes(),
        &[0xD8, 0xA8, 0xD8, 0x20, 0xFF, 0xD9, 0x84, 0xD8],
        "\u{5D0}\u{5D1} \u{200F}x\u{200E} \u{61C}".as_bytes(),
        "\u{645}\u{64E}\u{631}\u{652}\u{62D}\u{64E}\u{628}\u{64B}\u{627}".as_bytes(),
    ];
    let mut same = 0;
    for l in lines {
        rect(10, 30, W() - 20, 40, SURFACE);
        let end = vtext(14, 40, l, TEXT, 9);
        same += (end - 14 == vtext_w(l, 9)) as usize;
    }
    crate::kprintln!("[desk] shape: widths: {} of {} drawn as measured", same, lines.len());
    // 4. limits: a line of 300 characters (cut to 256, 44 counted), two explicit controls dropped
    let mut long = [0u8; 600];
    for p in long.chunks_mut(2) {
        p.copy_from_slice(&[0xD8, 0xA8]);
    }
    shape::reset_cache(); // the lines above are cached; measure the cut and the drop on fresh shaping
    // SAFETY: scalar reads.
    let (d0, c0) = unsafe { (shape::STATS.0, shape::STATS.1) };
    let lw = vtext_w(&long, 9);
    let _ = vtext_w(lines[4], 9);
    // SAFETY: scalar reads.
    let (d1, c1) = unsafe { (shape::STATS.0, shape::STATS.1) };
    crate::kprintln!("[desk] shape: limits: 300 characters gave {} cut and width {}, controls dropped {}", c1 - c0, lw, d1 - d0);
    // 5. the fast test: Latin and Yoruba stay on the old path; Arabic, Hebrew and a lone control do not
    let yn = |b: bool| if b { "yes" } else { "no" };
    crate::kprintln!(
        "[desk] shape: needed: latin {}, yoruba {}, arabic {}, hebrew {}, control {}",
        yn(shape::needed(lines[0])),
        yn(shape::needed(lines[1])),
        yn(shape::needed(sample)),
        yn(shape::needed(lines[6])),
        yn(shape::needed("abc\u{202E}".as_bytes()))
    );
    // 6. speed: a 40-character Arabic line and the 40-character Latin title, cold, then warm (best and worst of 20)
    let arabic40: &str = "\u{627}\u{644}\u{633}\u{644}\u{627}\u{645} \u{639}\u{644}\u{64A}\u{643}\u{645} \u{645}\u{631}\u{62D}\u{628}\u{627} \u{628}\u{643} \u{641}\u{64A} \u{627}\u{644}\u{625}\u{639}\u{62F}\u{627}\u{62F}\u{627}\u{62A} \u{627}\u{644}\u{645} \u{648}";
    for (name, line) in [("arabic", arabic40.as_bytes()), ("latin", &lines[0][..40])] {
        let mut t = [[0u64; 3]; 2];
        for (si, scale) in [1, 2].into_iter().enumerate() {
            rect(10, 30, W() - 20, 60, SURFACE);
            vector::reset();
            shape::reset_cache();
            let t0 = crate::timer::cycles();
            text(14, 40, line, TEXT, scale);
            let cold = us(t0);
            let (mut warm, mut worst) = (u64::MAX, 0);
            for _ in 0..20 {
                let t0 = crate::timer::cycles();
                text(14, 40, line, TEXT, scale);
                let t = us(t0);
                warm = warm.min(t);
                worst = worst.max(t);
            }
            t[si] = [cold, warm, worst];
        }
        crate::kprintln!(
            "[desk] shape: {} {} characters: cap 9 cold {} us, warm {} us (worst of 20 {} us); cap 18 cold {} us, warm {} us (worst of 20 {} us)",
            name,
            core::str::from_utf8(line).map_or(0, |v| v.chars().count()),
            t[0][0],
            t[0][1],
            t[0][2],
            t[1][0],
            t[1][1],
            t[1][2]
        );
    }
    // the Arabic line shaped every time (no line cache), warm glyphs: what a line costs the first frame it is seen
    let mut every = [0u64; 2];
    for (si, scale) in [1, 2].into_iter().enumerate() {
        let mut best = u64::MAX;
        for _ in 0..8 {
            shape::reset_cache();
            let t0 = crate::timer::cycles();
            text(14, 40, arabic40.as_bytes(), TEXT, scale);
            best = best.min(us(t0));
        }
        every[si] = best;
    }
    crate::kprintln!("[desk] shape: arabic 40 characters shaped every time: cap 9 {} us, cap 18 {} us", every[0], every[1]);
    // a Hindi paragraph of 1,000 characters (the architect's C3 measure): four lines of 250, shaped from nothing
    // (the line cache emptied), then drawn warm. A line is at most 256 characters; breaking lines is C5's.
    {
        let words = "\u{0939}\u{093F}\u{0928}\u{094D}\u{0926}\u{0940} \u{092E}\u{0947}\u{0902} \u{0938}\u{0947}\u{091F}\u{093F}\u{0902}\u{0917}\u{094D}\u{0938} \u{0914}\u{0930} \u{092B}\u{093C}\u{093E}\u{0907}\u{0932}\u{0947}\u{0902} \u{0915}\u{094D}\u{0937}\u{092E}\u{093E} \u{0930}\u{094D}\u{0915} \u{0938}\u{094D}\u{0935}\u{093E}\u{0917}\u{0924} ";
        let mut para = [0u8; 3200];
        let mut lines = [(0usize, 0usize); 4];
        let mut len = 0;
        for l in lines.iter_mut() {
            let start = len;
            let mut chars = 0;
            'fill: while chars < 250 {
                for ch in words.chars() {
                    if chars >= 250 || len + 4 > para.len() {
                        break 'fill;
                    }
                    len += ch.encode_utf8(&mut para[len..]).len();
                    chars += 1;
                }
            }
            *l = (start, len);
        }
        let mut shaped = 0u64;
        for &(a, b) in &lines {
            shape::reset_cache();
            let t0 = crate::timer::cycles();
            let _ = vtext_w(&para[a..b], 9);
            shaped += us(t0);
        }
        let mut drawn = u64::MAX;
        for _ in 0..4 {
            rect(10, 30, W() - 20, 60, SURFACE);
            let t0 = crate::timer::cycles();
            for &(a, b) in &lines {
                vtext(14, 40, &para[a..b], TEXT, 1);
            }
            drawn = drawn.min(us(t0));
        }
        crate::kprintln!(
            "[desk] shape: hindi 1000 characters in 4 lines: shaped from nothing {} us, drawn warm {} us",
            shaped,
            drawn
        );
        // a keystroke (C3b): an 80-character Hindi line with one more character each time, so every measure is a line
        // the cache has not seen, as when someone types; the worst of 8 and the median
        let (a, _) = lines[0];
        let mut key = [0u8; 400];
        let mut kl = 0;
        let mut chars = 0;
        let mut it = core::str::from_utf8(&para[a..lines[0].1]).unwrap_or("").chars();
        while chars < 80 {
            match it.next() {
                Some(ch) if kl + 4 <= key.len() => {
                    kl += ch.encode_utf8(&mut key[kl..]).len();
                    chars += 1;
                }
                _ => break,
            }
        }
        let typed = ['\u{0915}', '\u{093F}', '\u{0930}', '\u{094D}', '\u{0937}', '\u{0902}', '\u{0928}', '\u{0947}'];
        let mut times = [0u64; 8];
        for (n, ch) in typed.iter().enumerate() {
            let mut line = key;
            let mut ll = kl;
            ll += ch.encode_utf8(&mut line[ll..]).len();
            let t0 = crate::timer::cycles();
            let _ = vtext_w(&line[..ll], 9);
            times[n] = us(t0);
        }
        times.sort_unstable();
        crate::kprintln!(
            "[desk] shape: hindi keystroke on an 80-character line: reshaped in {} us (median), worst of 8 {} us",
            times[4],
            times[7]
        );
    }
    // SAFETY: scalar reads.
    let cs = unsafe { shape::CSTATS };
    crate::kprintln!("[desk] shape: line cache hits {}, misses {}, emptied {}", cs.0, cs.1, cs.2);
    // SAFETY: scalar reads.
    let st3 = unsafe { shape::STATS };
    crate::kprintln!("[desk] shape: lines shaped {}, controls dropped {}, characters cut {}", st3.2, st3.0, st3.1);
    VECTOR.store(was, core::sync::atomic::Ordering::Relaxed);
    draw();
    // SAFETY: mainline only.
    unsafe {
        DRAW_US = keep_draw;
        PART_US = keep_part;
    }
    s.frames = keep_frames;
}

/// `desk font probe` (afriui.md section 26): the outline face's speed against the bitmap face's, and its checks.
/// Draws over the desk, then redraws it whole; leaves the face as it was.
pub(super) fn font_probe() {
    let s = st();
    let hz = crate::timer::hz().max(1);
    let us = |t0: u64| crate::timer::cycles().wrapping_sub(t0) * 1_000_000 / hz;
    let was = vector_on();
    // SAFETY: mainline only; put back at the end.
    let (keep_draw, keep_part, keep_frames) = unsafe { (DRAW_US, PART_US, s.frames) };
    let set = |v: bool| VECTOR.store(v, core::sync::atomic::Ordering::Relaxed);
    let az: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZ";
    let title: &[u8] = b"Settings: AfriSovera desk, a window title";
    // 1. text speed: the bitmap face, then the outline face from an empty cache, then warm (fastest of 8)
    for (name, line) in [("A to Z", az), ("40-character title", &title[..40])] {
        let mut t = [[0u64; 4]; 2];
        for (si, scale) in [1, 2].into_iter().enumerate() {
            rect(10, 30, W() - 20, 40, SURFACE);
            set(false);
            let mut bm = u64::MAX;
            for _ in 0..8 {
                let t0 = crate::timer::cycles();
                text(14, 40, line, TEXT, scale);
                bm = bm.min(us(t0));
            }
            set(true);
            vector::reset();
            let t0 = crate::timer::cycles();
            text(14, 40, line, TEXT, scale);
            let cold = us(t0);
            let (mut warm, mut worst) = (u64::MAX, 0);
            for _ in 0..20 {
                let t0 = crate::timer::cycles();
                text(14, 40, line, TEXT, scale);
                let t = us(t0);
                warm = warm.min(t);
                worst = worst.max(t);
            }
            t[si] = [bm, cold, warm, worst];
        }
        crate::kprintln!(
            "[desk] font: {} at cap 9: bitmap {} us, outline cold {} us, warm {} us (worst of 20 {} us); at cap 18: bitmap {} us, outline cold {} us, warm {} us (worst of 20 {} us)",
            name, t[0][0], t[0][1], t[0][2], t[0][3], t[1][0], t[1][1], t[1][2], t[1][3]
        );
    }
    // 2. the coverage of a fixed word, hashed: the same bytes on ARM and PC
    let word = "AfriSovera \u{25B}\u{254}\u{14B} \u{1EB9}\u{1ECD}\u{1E63} \u{14A}\u{190}\u{186}".as_bytes();
    let mut hs = [0u64; 2];
    for (k, cap) in [9, 18].into_iter().enumerate() {
        let mut h = 0xcbf2_9ce4_8422_2325u64;
        let mut i = 0;
        while i < word.len() {
            if let Some(g) = vector::lookup(vector::next_char(word, &mut i)) {
                h = fnv(h, &vector::advance(g, cap).to_le_bytes());
                vector::glyph(g, cap, 0, &mut |lf, tp, w, hh, cov| {
                    h = fnv(fnv(h, &[lf as u8, tp as u8, w as u8, hh as u8]), cov);
                });
            }
        }
        hs[k] = h;
    }
    crate::kprintln!("[desk] font: coverage hash cap 9 {:016x}, cap 18 {:016x}", hs[0], hs[1]);
    // 3. half a pixel moves only the edges: no pixel full in both changes much, and the ink stays about the same
    let o = vector::lookup(0x6F).unwrap_or(0);
    let mut a = [0u8; 400];
    let mut b = [0u8; 400];
    let (mut sa, mut sb, mut dims) = (0u32, 0u32, (0, 0, 0, 0));
    vector::glyph(o, 18, 0, &mut |lf, tp, w, h, cov| {
        dims = (lf, tp, w, h);
        let n = cov.len().min(400);
        a[..n].copy_from_slice(&cov[..n]);
        sa = cov.iter().map(|&v| v as u32).sum();
    });
    let mut same_box = false;
    vector::glyph(o, 18, 2, &mut |lf, tp, w, h, cov| {
        same_box = (lf, tp, w, h) == dims;
        let n = cov.len().min(400);
        b[..n].copy_from_slice(&cov[..n]);
        sb = cov.iter().map(|&v| v as u32).sum();
    });
    let n = dims.2 * dims.3;
    let differ = (0..n.min(400)).filter(|&k| a[k] != b[k]).count();
    let full = (0..n.min(400)).filter(|&k| a[k] == 255 && b[k] == 255).count();
    crate::kprintln!(
        "[desk] font: half pixel 'o' at cap 18: ink {} and {} ({}), {} of {} pixels differ, {} full in both, same box {}",
        sa,
        sb,
        if sa.abs_diff(sb) * 50 <= sa.max(1) { "within 2%" } else { "NOT within 2%" },
        differ,
        n,
        full,
        if same_box { "yes" } else { "no" }
    );
    // 4. a character the font does not have is the box
    let pua = "\u{E000}".as_bytes();
    crate::kprintln!(
        "[desk] font: U+E000 is {} and {} pixels wide (the box is {})",
        if vector::lookup(0xE000).is_none() { "not in the font" } else { "IN the font" },
        vtext_w(pua, 9),
        vector::box_size(9).1
    );
    // 5. UTF-8: six African letters, spaces, and a sequence cut short at the very end
    let mut u = [0u8; 32];
    let src = "\u{25B} \u{254} \u{14B} \u{1EB9} \u{1ECD} \u{1E63}".as_bytes();
    u[..src.len()].copy_from_slice(src);
    u[src.len()] = 0xE1;
    u[src.len() + 1] = 0xBA;
    let ul = src.len() + 2;
    let (mut chars, mut bad, mut i, mut known) = (0, 0, 0, 0);
    while i < ul {
        let cp = vector::next_char(&u[..ul], &mut i);
        chars += 1;
        bad += (cp == 0xFFFD) as usize;
        known += vector::lookup(cp).is_some() as usize;
    }
    crate::kprintln!("[desk] font: utf-8: {} characters, {} in the font, {} bad, ended at byte {} of {}", chars, known, bad, i, ul);
    // 6. the cache: fill it until it empties itself, then the same text draws the same pixels
    let probe_line = "Files \u{2022} Settings \u{1EB9}\u{1ECD}".as_bytes();
    let runs_were = RUN_ON.swap(false, core::sync::atomic::Ordering::Relaxed);
    rect(10, 80, 300, 30, SURFACE);
    vtext(14, 88, probe_line, GOLD, 9);
    let h1 = screen_hash(10, 80, 300, 30, &|_, _| false);
    let r0 = vector::stats().4;
    let mut asked = 0u32;
    'fill: for cap in vector::MIN_CAP..=vector::MAX_CAP {
        for sub in 0..4 {
            for g in 0..400u16 {
                vector::glyph(g, cap, sub, &mut |_, _, _, _, _| {});
                asked += 1;
                if vector::stats().4 > r0 + 1 {
                    break 'fill;
                }
            }
        }
    }
    rect(10, 80, 300, 30, SURFACE);
    vtext(14, 88, probe_line, GOLD, 9);
    let h2 = screen_hash(10, 80, 300, 30, &|_, _| false);
    RUN_ON.store(runs_were, core::sync::atomic::Ordering::Relaxed);
    crate::kprintln!(
        "[desk] font: cache: {} glyphs asked for, emptied {} time(s), the same text after: {}",
        asked,
        vector::stats().4 - r0,
        if h1 == h2 { "same pixels" } else { "DIFFERENT pixels" }
    );
    // 7. the largest size, and a size past it clamped
    let drop0 = vector::stats().5;
    let mut big = (0, 0, 0usize);
    for ch in [0x57u32, 0x1EB8, 0x14A] {
        if let Some(g) = vector::lookup(ch) {
            vector::glyph(g, 1000, 0, &mut |_, _, w, h, cov| {
                big = (big.0.max(w), big.1.max(h), big.2 + cov.iter().filter(|&&v| v == 255).count());
            });
        }
    }
    crate::kprintln!(
        "[desk] font: largest: cap {} when 1000 is asked, boxes up to {}x{}, {} full pixels, lines dropped {}",
        vector::clamp_cap(1000),
        big.0,
        big.1,
        big.2,
        vector::stats().5 - drop0
    );
    // 8. clipping: text across a window's right edge and its cut corner draws nothing outside
    let (bx, by, bw, bh, k) = (100, 200, 60, 40, 8);
    let zone = by + bh - k;
    let outside = move |x: i32, y: i32| x < bx || x >= bx + bw || y < by || y >= by + bh || (y >= zone && x >= bx + bw - (y - zone));
    rect(90, 190, 200, 60, SURFACE);
    let before = screen_hash(90, 190, 200, 60, &|x, y| !outside(x, y));
    // SAFETY: mainline only; cleared below.
    unsafe { CLIP = Some((bx, by, bw, bh, k)) };
    vtext(130, 206, b"Clipped text", TEXT, 9);
    vtext(140, 224, b"Wg", TEXT, 18);
    // SAFETY: as above.
    unsafe { CLIP = None };
    let after = screen_hash(90, 190, 200, 60, &|x, y| !outside(x, y));
    let mut lit = 0;
    let p = crate::canvas::pixels();
    if crate::canvas::ready() {
        for y in by..by + bh {
            for x in bx..bx + bw {
                // SAFETY: on the canvas (every desk canvas is at least 640x480).
                lit += (unsafe { *p.add(y as usize * W() as usize + x as usize) } != SURFACE) as usize;
            }
        }
    }
    crate::kprintln!(
        "[desk] font: clip: outside the window and its cut corner {}, {} pixels drawn inside",
        if before == after { "unchanged" } else { "CHANGED" },
        lit
    );
    // 9. frames: a full frame with each face, the first after an empty cache, and a title-bar sized partial frame
    let part: Rect = (W() / 2 - 150, H() / 2 - 12, 300, 24);
    let frame = |v: bool, cold: bool| -> (u64, u64) {
        set(v);
        let (mut f, mut pt) = (u64::MAX, u64::MAX);
        for k in 0..3 {
            if cold {
                vector::reset();
                let t0 = crate::timer::cycles();
                draw();
                return (us(t0), 0);
            }
            let _ = k;
            let t0 = crate::timer::cycles();
            draw();
            f = f.min(us(t0));
            let t0 = crate::timer::cycles();
            draw_damage(&[part]);
            pt = pt.min(us(t0));
        }
        (f, pt)
    };
    let (bf, bp) = frame(false, false);
    let (first, _) = frame(true, true);
    let (vf, vp) = frame(true, false);
    crate::kprintln!(
        "[desk] font: frames at {}x{}: full bitmap {} us, outline {} us ({}%), the first after an empty cache {} us; partial 300x24 bitmap {} us, outline {} us",
        W(),
        H(),
        bf,
        vf,
        vf * 100 / bf.max(1),
        first,
        bp,
        vp
    );
    let (used, slots, made, hits, resets, _) = vector::stats();
    crate::kprintln!("[desk] font: cache {} bytes in {} glyphs; made {}, hits {}, emptied {}", used, slots, made, hits, resets);
    set(was);
    draw();
    // SAFETY: mainline only.
    unsafe {
        DRAW_US = keep_draw;
        PART_US = keep_part;
    }
    s.frames = keep_frames;
}


/// `desk look probe` (afriui.md section 30): the corner table, the see-through mix, the shadow profile, frames with
/// each switch, the mixed pixels of a frame, the run cache and its collision test. Leaves the switches as they were.
pub(super) fn look_probe() {
    let s = st();
    let hz = crate::timer::hz().max(1);
    let us = |t0: u64| crate::timer::cycles().wrapping_sub(t0) * 1_000_000 / hz;
    // SAFETY: mainline only; put back at the end.
    let (keep_draw, keep_part, keep_frames) = unsafe { (DRAW_US, PART_US, s.frames) };
    let was = (look::corners(), look::soft(), look::glass_switch(), RUN_ON.load(core::sync::atomic::Ordering::Relaxed));
    let set = |c: look::Corners, soft: bool, glass: bool| {
        look::set_corners(c);
        look::set_soft(soft);
        look::set_glass(glass);
    };
    // 1. the corner table, made at build time
    let cut_mid = look::cov(look::Corners::Cut, 8, 3, 4);
    crate::kprintln!(
        "[desk] look: round corner table r8 {:016x}, r16 {:016x}; a cut corner's diagonal pixel {}",
        look::round_hash(8),
        look::round_hash(16),
        cut_mid
    );
    // 2. see-through: white at 220 over black
    rect(20, 40, 10, 10, 0);
    look::fill(20, 40, 10, 10, 0xFF_FF_FF, look::GLASS_ALPHA);
    let p = crate::canvas::pixels();
    // SAFETY: (24, 44) is on every desk canvas.
    let v = if crate::canvas::ready() {
        (unsafe { *p.add(44 * W() as usize + 24) }) & 0xFF_FF_FF
    } else {
        0
    };
    crate::kprintln!("[desk] look: see-through white at {} over black gives {:06x} (expected dcdcdc)", look::GLASS_ALPHA, v);
    // 3. the shadow's profile
    crate::kprintln!(
        "[desk] look: shadow alpha {} under the edge, {} at {} px out, 0 past it; damage reaches {} px out and {} down",
        look::PROFILE[0],
        look::PROFILE[look::REACH as usize],
        look::REACH,
        look::REACH,
        look::DROP
    );
    // 4. frames: flat (before step 2), each part alone, everything (smooth cut and round); the partial frame is a
    // title-bar sized box; mixed pixels counted over one full frame
    let part: Rect = (W() / 2 - 150, H() / 2 - 12, 300, 24);
    let frame = |c: look::Corners, soft: bool, glass: bool| -> (u64, u64, u64) {
        set(c, soft, glass);
        let (mut f, mut pt, mut mixed) = (u64::MAX, u64::MAX, 0);
        for k in 0..3 {
            // SAFETY: a scalar read and write, mainline only.
            let m0 = unsafe { crate::framebuffer::MIXED };
            let t0 = crate::timer::cycles();
            draw();
            f = f.min(us(t0));
            if k == 0 {
                // SAFETY: as above.
                mixed = unsafe { crate::framebuffer::MIXED } - m0;
            }
            let t0 = crate::timer::cycles();
            draw_damage(&[part]);
            pt = pt.min(us(t0));
        }
        (f, pt, mixed)
    };
    let flat = frame(look::Corners::Hard, false, false);
    let corners = frame(look::Corners::Cut, false, false);
    let shadows = frame(look::Corners::Hard, true, false);
    let glass = frame(look::Corners::Hard, false, true);
    let all = frame(look::Corners::Cut, true, true);
    let round = frame(look::Corners::Round, true, true);
    let pct = |t: u64| t * 100 / flat.0.max(1);
    let ppct = |t: u64| t * 100 / flat.1.max(1);
    crate::kprintln!(
        "[desk] look: full frames at {}x{}: flat {} us; smooth corners {}%, soft shadows {}%, see-through {}%; all on {} us ({}%), round {} us ({}%)",
        W(), H(), flat.0, pct(corners.0), pct(shadows.0), pct(glass.0), all.0, pct(all.0), round.0, pct(round.0)
    );
    crate::kprintln!(
        "[desk] look: partial 300x24: flat {} us, all on {} us ({}%), round {} us ({}%); mixed pixels in a full frame: flat {}, all on {}, round {}",
        flat.1, all.1, ppct(all.1), round.1, ppct(round.1), flat.2, all.2, round.2
    );
    // the perf engineer's fixed lines (perf, pc-perf, perf-release grade ARM touch mode and track pointer mode, the
    // architect's step 2 verdict): one per mode and look, timed as `desk perf` times frames. Fields and order fixed.
    let was_touch = s.touch;
    for (touch, mode) in [(true, "touch"), (false, "pointer")] {
        s.touch = touch;
        for (premium, name) in [(false, "flat"), (true, "premium")] {
            let r = if premium { frame(look::Corners::Cut, true, true) } else { frame(look::Corners::Hard, false, false) };
            crate::kprintln!("[desk] probe: mode {} look {} {}x{}: full {} us, partial {} us", mode, name, W(), H(), r.0, r.1);
        }
    }
    s.touch = was_touch;
    // the first frame after both caches are emptied, everything on
    set(look::Corners::Cut, true, true);
    vector::reset();
    run_reset();
    let t0 = crate::timer::cycles();
    draw();
    crate::kprintln!("[desk] look: the first frame after empty caches, all on: {} us", us(t0));
    // 5. the run cache: the 40-character title, best and worst of 20, cache on and off
    let title: &[u8] = b"Settings: AfriSovera desk, a window title";
    let mut t = [[0u64; 2]; 2];
    for (k, on) in [true, false].into_iter().enumerate() {
        RUN_ON.store(on, core::sync::atomic::Ordering::Relaxed);
        rect(10, 30, W() - 20, 40, SURFACE);
        text(14, 40, &title[..40], TEXT, 1);
        let (mut best, mut worst) = (u64::MAX, 0);
        for _ in 0..20 {
            let t0 = crate::timer::cycles();
            text(14, 40, &title[..40], TEXT, 1);
            let v = us(t0);
            best = best.min(v);
            worst = worst.max(v);
        }
        t[k] = [best, worst];
    }
    RUN_ON.store(true, core::sync::atomic::Ordering::Relaxed);
    crate::kprintln!(
        "[desk] look: 40-character title at cap 9, warm: run cache on {} us (worst of 20 {} us), off {} us (worst of 20 {} us)",
        t[0][0], t[0][1], t[1][0], t[1][1]
    );
    crate::kprintln!("[desk] probe: title worst of 20: {} us", t[0][1]); // the perf engineer's fixed line
    // 6. collisions: with every hash colliding, two strings still draw as themselves (compared with the cache off)
    let words: [&[u8]; 2] = [b"Alpha one", b"Bravo two"];
    let mut with = [0u64; 2];
    let mut without = [0u64; 2];
    for (k, wd) in words.iter().enumerate() {
        RUN_ON.store(false, core::sync::atomic::Ordering::Relaxed);
        rect(10, 80, 200, 30, SURFACE);
        text(14, 88, wd, TEXT, 1);
        without[k] = screen_hash(10, 80, 200, 30, &|_, _| false);
    }
    RUN_ON.store(true, core::sync::atomic::Ordering::Relaxed);
    RUN_WEAK.store(true, core::sync::atomic::Ordering::Relaxed);
    run_reset();
    // SAFETY: a scalar read, mainline only.
    let hits0 = unsafe { RUN_STATS.0 };
    for _ in 0..2 {
        for (k, wd) in words.iter().enumerate() {
            rect(10, 80, 200, 30, SURFACE);
            text(14, 88, wd, TEXT, 1);
            with[k] = screen_hash(10, 80, 200, 30, &|_, _| false);
        }
    }
    // SAFETY: as above.
    let hits = unsafe { RUN_STATS.0 } - hits0;
    RUN_WEAK.store(false, core::sync::atomic::Ordering::Relaxed);
    run_reset();
    crate::kprintln!(
        "[desk] look: run cache with every hash colliding: {} hit(s), each string drew as itself: {}",
        hits,
        if with == without && without[0] != without[1] { "yes" } else { "NO" }
    );
    // SAFETY: scalar reads, mainline only.
    let (h, m, e) = unsafe { RUN_STATS };
    crate::kprintln!("[desk] look: run cache {} bytes in {} runs; hits {}, made {}, emptied {}", unsafe { RUN_USED }, unsafe { RUN_N }, h, m, e);
    set(was.0, was.1, was.2);
    RUN_ON.store(was.3, core::sync::atomic::Ordering::Relaxed);
    draw();
    // SAFETY: mainline only.
    unsafe {
        DRAW_US = keep_draw;
        PART_US = keep_part;
    }
    s.frames = keep_frames;
}

/// The run cache's arena on the PC: 256 KiB, where native resolution at 2x makes each run's coverage four times the
/// bytes (the performance engineer's speed plan, 15 Nov: sized by S squared, so the cache holds as many runs at 2x as
/// at 1x and the text numbers measure drawing, not refills). The phone keeps 64 KiB (1x always). It sits here, at the
/// end, so no line above moves and the ARM debug image (its panic locations carry line numbers) stays byte-identical.
#[cfg(target_arch = "x86_64")]
const RUN_ARENA: usize = 256 * 1024;
