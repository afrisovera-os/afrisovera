//! Wave 16A Flagship AfriUI Desktop Visual Refinements (A1, A2, A3, and W16-A+).
//!
//! Zero static .bss overhead (keeps `arm-rel` at 6.05 MiB). Uses physical-pixel `prect` / `cut_a`
//! primitives from `paint.rs` while keeping 1x bit-for-bit identical on legacy pixel probes and
//! preserving `Cut` default corners, `desk look` switches, and all hitboxes.
#![allow(dead_code)]

use super::*;

const WALL_ZENITH: u32 = 0x1E_16_12;
const WALL_HORIZON: u32 = 0x24_1A_13;
const WALL_ABYSS: u32 = 0x0A_08_07;
const MUD_FINE: u32 = 0x2B_21_1A;
const SHEEN_TOP: u32 = 0x4A_3B_2E;
const SHEEN_GOLD: u32 = 0x7A_5E_32;

/// A1: Layered physical-pixel wallpaper gradient + crisp bogolanfini marks + warm monument horizon.
pub(super) fn wallpaper_layered() {
    let sw = spine_w();
    let (dx, dy, dw, dh) = dclip_p();
    let px_sw = u(sw);
    let px_w = pw();
    let px_h = ph().max(1);
    let y0 = dy.max(0);
    let y1 = (dy + dh).min(px_h);
    let x0 = dx.max(px_sw);
    let x1 = (dx + dw).min(px_w);
    if x1 <= x0 || y1 <= y0 {
        return;
    }

    // 3-stop smooth per-physical-row gradient (eliminates banding at S > 1) coalesced into bands
    let split = (px_h * 62) / 100;
    let split_den = split.max(1);
    let bot_den = (px_h - split).max(1);
    let mut band_y = y0;
    let mut band_c = u32::MAX;
    for py in y0..y1 {
        let col = if py < split {
            let pct = (py * 100) / split_den;
            lerp(WALL_ZENITH, WALL_HORIZON, pct)
        } else {
            let pct = ((py - split) * 100) / bot_den;
            lerp(WALL_HORIZON, WALL_ABYSS, pct)
        };
        if band_c == u32::MAX {
            band_c = col;
        } else if col != band_c {
            prect(x0, band_y, x1 - x0, py - band_y, band_c);
            band_y = py;
            band_c = col;
        }
    }
    if band_c != u32::MAX {
        prect(x0, band_y, x1 - x0, y1 - band_y, band_c);
    }

    if !st().wallpaper {
        return;
    }

    // Crisp physical-pixel bogolanfini geometric marks (1 physical px hairlines at S > 1)
    let step = sz(28).max(20);
    let mark = 1;
    let jy0 = ((y0 - step) / step).max(0);
    let ix0 = ((x0 - px_sw - step) / step).max(0);
    let mut py = (step / 2) + jy0 * step;
    let mut j = jy0;
    while py < (px_h - 8).min(y1 + step) {
        let mut px = px_sw + (step / 2) + ix0 * step;
        let mut i = ix0;
        while px < (px_w - 8).min(x1 + step) {
            if (i + j) % 2 == 0 {
                prect(px, py, mark + 1, mark + 1, MUD_FINE);
            } else {
                let arm = sz(3).max(2);
                for k in 0..arm {
                    prect(px - arm + k, py - 1 + k, mark, mark, MUD_FINE);
                    prect(px + arm - k, py - 1 + k, mark, mark, MUD_FINE);
                }
            }
            px += step;
            i += 1;
        }
        py += step;
        j += 1;
    }

    // Warm layered horizon glow behind the Sovereign monument (clamped cleanly right of the Spine)
    let cx = sw + (W() - sw) / 2;
    let mh = (H() * 55 / 100).max(60);
    let top = (H() - mh) / 2 - 4;
    let glow_rows = 28;
    for k in 0..glow_rows {
        let c = lerp(0x2D_1E_12, WALL_ABYSS, k * 100 / glow_rows);
        let half = (210 - k * 4).max(32);
        let gx0 = (cx - half).max(sw);
        let gx1 = (cx + half).min(W());
        if gx1 > gx0 {
            rect(gx0, top + mh + 4 + k / 3, gx1 - gx0, 1, c);
        }
    }
    monument(cx, top, mh, 0x4A_38_1C, 0x24_1A_0E);
    let word = b"AfriSovera";
    let tw = text_w(word, 2);
    text((cx - tw / 2).max(sw), top + mh + 14, word, 0x3E_30_1B, 2);
}

/// A2: Crisp physical-pixel specular bevel and active rim on Spine/Bar/Circle tiles.
pub(super) fn tile_bevel(x: i32, y: i32, s: i32, active: bool) {
    let px = u(x);
    let py = u(y);
    let pw_t = u(x + s) - px;
    let ph_t = u(y + s) - py;
    let inset = sz((s / 7).max(2)).max(2);
    if pw_t > inset * 2 + 2 && ph_t > 4 {
        let top_col = if active { GOLD_PALE } else { SHEEN_TOP };
        prect(px + inset, py + 1, pw_t - inset * 2, 1, top_col);
        if active {
            prect(px + inset, py + ph_t - 2, pw_t - inset * 2, 1, SHEEN_GOLD);
        }
    }
}

/// A3: Elevated window lintel specular hairline below the woven cloth band and subtle divider polish.
pub(super) fn window_lintel_polish(x: i32, y: i32, w: i32, k: i32, band: i32, focus: bool) {
    let px = u(x);
    let py = u(y);
    let pw_w = u(x + w) - px;
    let pk = sz(k).max(1);
    let sheen = if focus { SHEEN_GOLD } else { SHEEN_TOP };
    let y_line = py + sz(band).max(2);
    if pw_w > pk + 4 {
        prect(px + pk, y_line, pw_w - pk - 2, 1, sheen);
    }
}

/// A3: Subtle right-edge inner depth line along the Spine beside the kente weave.
pub(super) fn spine_edge_polish(body: i32) {
    let px = u(body) - 1;
    if px > 0 {
        prect(px, 0, 1, ph(), 0x24_1C_16);
    }
}

/// W16-A+ HiDPI (!one()): physical-pixel frosted glass pill behind active or open dock tiles.
pub(super) fn dock_glass_pill(x: i32, y: i32, w: i32, h: i32, focus: bool) {
    if one() {
        return;
    }
    let fill = if focus { 0x36_2A_1D } else { 0x1D_17_13 };
    let alpha = if focus { 215 } else { 155 };
    let rim = if focus { GOLD_DEEP } else { LINE };
    cut_a(x, y, w, h, 5, 5, 5, 5, fill, alpha);
    cut_frame(x, y, w, h, 5, 5, 5, 5, rim);
    let px = u(x);
    let py = u(y);
    let pw_p = u(x + w) - px;
    let inset = sz(5).max(3);
    if pw_p > inset * 2 + 2 {
        prect(px + inset, py + 1, pw_p - inset * 2, 1, if focus { GOLD_PALE } else { SHEEN_TOP });
    }
}

/// W16-A+ HiDPI (!one()): beveled glowing active bead along the Spine or bottom Bar.
pub(super) fn dock_bead_polish(x: i32, y: i32, w: i32, h: i32, focus: bool, horizontal: bool) {
    if one() {
        return;
    }
    let px = u(x);
    let py = u(y);
    let pw_b = (u(x + w) - px).max(2);
    let ph_b = (u(y + h) - py).max(2);
    let base = if focus { GOLD } else { GOLD_DEEP };
    prect(px, py, pw_b, ph_b, base);
    if focus {
        if horizontal && pw_b > 4 {
            prect(px + 2, py, pw_b - 4, 1, GOLD_PALE);
        } else if !horizontal && ph_b > 4 {
            prect(px, py + 2, 1, ph_b - 4, GOLD_PALE);
        }
    }
}

/// W16-A+ HiDPI (!one()): sculpted focused titlebar depth and inner luminous rim inside `(x, y, w, h)`.
pub(super) fn window_chrome_polish(x: i32, y: i32, w: i32, h: i32, th: i32, k: i32, band: i32, focus: bool) {
    if one() {
        return;
    }
    let (px, py) = (u(x), u(y));
    let pw_w = u(x + w) - px;
    let ph_w = u(y + h) - py;
    let pth = u(y + th) - py;
    let pk = sz(k).max(1);
    let pband = sz(band).max(2);

    // Soft multi-step lower lintel bevel shading above the 1px divider
    if focus && pth > pband + 4 {
        let rows = ((pth - pband) / 3).clamp(2, 4);
        for i in 0..rows {
            let c = lerp(TITLE_ON, 0x1E_17_13, (i + 1) * 100 / (rows + 1));
            if pw_w > 2 {
                prect(px + 1, py + pth - rows + i, pw_w - 2, 1, c);
            }
        }
    }

    // Subtle inner bevel rim along left & bottom-edge contrast frame (stays strictly inside window box)
    let rim = if focus { 0x5A_46_2A } else { 0x2A_22_1C };
    if ph_w > pk * 2 + 2 {
        prect(px + 1, py + pk, 1, ph_w - pk * 2, rim);
    }
    if pw_w > pk + 4 {
        let bot_rim = if focus { 0x3D_2F_1E } else { 0x1A_15_11 };
        prect(px + 2, py + ph_w - 2, pw_w - pk - 3, 1, bot_rim);
    }
}

/// W16-A+ HiDPI (!one()): crisp column header sheen and vertical split contrast in Files.
pub(super) fn files_header_polish(x: i32, y: i32, split: i32, foot: i32) {
    if one() {
        return;
    }
    let (px, py) = (u(x), u(y));
    let pw_s = u(x + split) - px;
    let py_end = u(y + 20);
    if pw_s > 2 {
        prect(px, py, pw_s, 1, SHEEN_TOP);
        prect(px, py_end - 1, pw_s, 1, LINE);
    }
    let sx = u(x + split);
    let fy = u(foot);
    if fy > py {
        prect(sx + 1, py, 1, fy - py, 0x16_12_0F);
    }
}

/// W16-A+ HiDPI (!one()): modern cut-corner active row highlight pill in Files.
pub(super) fn files_row_pill(x: i32, ry: i32, split: i32, rh: i32) {
    if one() {
        return;
    }
    cut_a(x + 4, ry + 1, split - 8, rh - 2, 3, 3, 3, 3, 0x32_27_14, 235);
    cut_frame(x + 4, ry + 1, split - 8, rh - 2, 3, 3, 3, 3, GOLD_DEEP);
    let px = u(x + 6);
    let py0 = u(ry + 3);
    let py1 = u(ry + rh - 3);
    if py1 > py0 {
        let aw = sz(2).max(2);
        prect(px, py0, aw, py1 - py0, GOLD);
        if py1 - py0 > 2 {
            prect(px, py0 + 1, 1, py1 - py0 - 2, GOLD_PALE);
        }
    }
}

/// W16-A+ HiDPI (!one()): crisp file-type badges (.md Gold, .csv Malachite, .txt/.nia Indigo, .wasm App).
pub(super) fn file_badge(x: i32, y: i32, name: &[u8], sel: bool, left: bool) {
    if one() {
        return;
    }
    let px = u(x);
    let py = u(y);
    let pw_b = (u(x + 9) - px).max(9);
    let ph_b = (u(y + 11) - py).max(11);
    let fold_bg = if sel { 0x2E_24_13 } else { SURFACE };

    if left {
        prect(px, py, pw_b, ph_b, 0x22_1C_17);
        cut_frame_p(px, py, pw_b, ph_b, LINE);
        let f = (pw_b / 3).max(3);
        prect(px + pw_b - f, py, f, f, fold_bg);
        return;
    }

    if name.ends_with(b".wasm") {
        // Gold runnable Wasm app badge with crisp play diamond
        prect(px, py, pw_b, ph_b, GOLD_DARK);
        cut_frame_p(px, py, pw_b, ph_b, GOLD);
        let mx = px + pw_b / 2 - 1;
        let my = py + ph_b / 2;
        prect(mx - 1, my - 2, 2, 5, GOLD_PALE);
        prect(mx + 1, my - 1, 2, 3, GOLD_PALE);
        prect(mx + 3, my, 1, 1, GOLD_PALE);
    } else if name.ends_with(b".md") {
        // Gold Markdown note badge
        prect(px, py, pw_b, ph_b, 0x33_26_10);
        cut_frame_p(px, py, pw_b, ph_b, GOLD_DEEP);
        let f = (pw_b / 3).max(3);
        prect(px + pw_b - f, py, f, f, fold_bg);
        prect(px + 2, py + 4, pw_b - f - 2, 1, GOLD_PALE);
        prect(px + 2, py + 7, (pw_b - 4).max(3), 1, GOLD);
        if ph_b > 10 {
            prect(px + 2, py + 9, (pw_b / 2).max(2), 1, GOLD_DEEP);
        }
    } else if name.ends_with(b".csv") {
        // Malachite structured spreadsheet badge
        prect(px, py, pw_b, ph_b, 0x12_2E_20);
        cut_frame_p(px, py, pw_b, ph_b, GREEN);
        let bar_y = py + 3;
        prect(px + 1, bar_y, pw_b - 2, 1, 0x4F_C0_8A);
        prect(px + pw_b / 2, bar_y, 1, ph_b - 4, 0x4F_C0_8A);
        prect(px + 1, py + ph_b / 2 + 1, pw_b - 2, 1, GREEN);
    } else if name.ends_with(b".txt") || name.ends_with(b".nia") {
        // Indigo source/text badge
        prect(px, py, pw_b, ph_b, 0x19_23_3D);
        cut_frame_p(px, py, pw_b, ph_b, 0x7A_9C_E0);
        let f = (pw_b / 3).max(3);
        prect(px + pw_b - f, py, f, f, fold_bg);
        prect(px + 2, py + 4, (pw_b - f - 2).max(2), 1, 0xB8_C0_E0);
        prect(px + 3, py + 7, (pw_b - 5).max(2), 1, 0x7A_9C_E0);
        if ph_b > 10 {
            prect(px + 2, py + 9, (pw_b - 6).max(2), 1, 0xB8_C0_E0);
        }
    } else {
        // Classic Ochre document card
        prect(px, py, pw_b, ph_b, OCHRE);
        let f = (pw_b / 3).max(3);
        prect(px + pw_b - f, py, f, f, fold_bg);
        prect(px + 2, py + ph_b - 4, (pw_b - 4).max(2), 1, GOLD_PALE);
    }
}

fn cut_frame_p(px: i32, py: i32, w: i32, h: i32, c: u32) {
    prect(px, py, w, 1, c);
    prect(px, py + h - 1, w, 1, c);
    prect(px, py, 1, h, c);
    prect(px + w - 1, py, 1, h, c);
}

fn ram_color(pct_val: u8) -> u32 {
    if pct_val >= 85 {
        RED
    } else if pct_val >= 65 {
        GOLD
    } else {
        GREEN
    }
}

fn zl_color(zl_pct: u8) -> u32 {
    if zl_pct >= 90 {
        GREEN
    } else if zl_pct >= 60 {
        GOLD
    } else {
        RED
    }
}

fn draw_meter_bar(x: i32, y: i32, w: i32, h: i32, pct_val: u8, fill_col: u32) {
    cut_a(x, y, w, h, 2, 2, 2, 2, NIGHT, 225);
    cut_frame(x, y, w, h, 2, 2, 2, 2, LINE);
    let px0 = u(x + 1);
    let py0 = u(y + 1);
    let px1 = u(x + w - 1);
    let py1 = u(y + h - 1);
    let avail = (px1 - px0).max(0);
    let bh = (py1 - py0).max(1);
    let fw = (avail * pct_val.min(100) as i32 / 100).max(if pct_val > 0 && avail > 2 { 2 } else { 0 });
    if fw > 0 {
        prect(px0, py0, fw, bh, fill_col);
        if bh >= 3 {
            prect(px0, py0, fw, 1, lerp(fill_col, GOLD_PALE, 42));
        }
    }
}

fn pct_badge_text(x: i32, y: i32, pct_val: u8, col: u32) {
    let mut buf = [0u8; 20];
    let n = num(pct_val as u64, &mut buf);
    let mut line = Line::new();
    line.s(n).s(b"%");
    text(x, y, line.get(), col, 1);
}

/// W16-A+ HiDPI (!one()): compact RAM memory utilization meter with IC chip micro-icon.
pub(super) fn system_ram_meter(x: i32, y: i32, w: i32, ram_pct: u8) {
    if one() || w < 64 {
        return;
    }
    let col = ram_color(ram_pct);
    // Micro RAM IC icon (7x7 px centered vertically at y + 1..8)
    let (ix, iy) = (u(x), u(y + 1));
    let sz_i = sz(7).max(7);
    prect(ix + 1, iy + 1, sz_i - 2, sz_i - 2, SURFACE2);
    cut_frame_p(ix + 1, iy + 1, sz_i - 2, sz_i - 2, col);
    for p in 0..2 {
        let ox = ix + 2 + p * (sz_i - 5).max(2);
        prect(ox, iy, 1, 1, GOLD_DEEP);
        prect(ox, iy + sz_i - 1, 1, 1, GOLD_DEEP);
    }
    let bar_x = x + 11;
    let bar_w = (w - 42).max(24);
    draw_meter_bar(bar_x, y + 2, bar_w, 6, ram_pct, col);
    pct_badge_text(bar_x + bar_w + 5, y, ram_pct, TEXT);
}

/// W16-A+ HiDPI (!one()): compact Zero-Lag scheduler health meter with pulse badge.
pub(super) fn system_zl_meter(x: i32, y: i32, w: i32, peak: bool, zl_pct: u8) {
    if one() || w < 64 {
        return;
    }
    let col = zl_color(zl_pct);
    let badge_col = if peak { GOLD } else { GREEN };
    // Micro Zero-Lag pulse chevron/diamond (7x7 px)
    let (ix, iy) = (u(x), u(y + 1));
    let sz_i = sz(7).max(7);
    let mid = sz_i / 2;
    prect(ix + mid, iy + 1, 1, sz_i - 2, badge_col);
    prect(ix + 1, iy + mid, sz_i - 2, 1, badge_col);
    prect(ix + mid - 1, iy + mid - 1, 3, 3, col);
    let bar_x = x + 11;
    let bar_w = (w - 42).max(24);
    draw_meter_bar(bar_x, y + 2, bar_w, 6, zl_pct, col);
    pct_badge_text(bar_x + bar_w + 5, y, zl_pct, TEXT);
}

/// W16-A+ HiDPI (!one()): glass System Health & Zero-Lag strip for the About window foot.
pub(super) fn about_system_strip(x: i32, y: i32, w: i32, ram_pct: u8, peak: bool, zl_pct: u8) {
    if one() || w < 160 {
        return;
    }
    cut_a(x, y, w, 20, 4, 4, 4, 4, 0x16_12_0E, 215);
    cut_frame(x, y, w, 20, 4, 4, 4, 4, LINE);
    let half = (w - 22) / 2;
    system_ram_meter(x + 8, y + 6, half, ram_pct);
    let px_mid = u(x + w / 2);
    prect(px_mid, u(y + 4), 1, (u(y + 16) - u(y + 4)).max(6), LINE);
    system_zl_meter(x + w / 2 + 8, y + 6, half, peak, zl_pct);
}

fn aa_span_h(py: i32, x0_q8: i32, x1_q8: i32, c: u32) {
    if x1_q8 <= x0_q8 {
        return;
    }
    let lx = x0_q8.div_euclid(256);
    let rx = x1_q8.div_euclid(256);
    if lx == rx {
        let cov = (x1_q8 - x0_q8).clamp(0, 255) as u8;
        if cov == 255 {
            prect(lx, py, 1, 1, c);
        } else if cov > 0 {
            mix_p(lx, py, cov, c);
        }
        return;
    }
    let lcov = (256 - x0_q8.rem_euclid(256)).clamp(0, 255) as u8;
    let rcov = x1_q8.rem_euclid(256).clamp(0, 255) as u8;
    if lcov == 255 {
        prect(lx, py, 1, 1, c);
    } else if lcov > 0 {
        mix_p(lx, py, lcov, c);
    }
    if rx > lx + 1 {
        prect(lx + 1, py, rx - (lx + 1), 1, c);
    }
    if rcov == 255 {
        prect(rx, py, 1, 1, c);
    } else if rcov > 0 {
        mix_p(rx, py, rcov, c);
    }
}

/// W18-D2 Retina integer Q8 anti-aliased Sovereign monument (`!one()` only).
pub(super) fn monument_aa(cx: i32, top: i32, h: i32, c_top: u32, c_bot: u32) {
    let q = crate::canvas::q() as i64;
    let px_cx_q8 = (cx as i64 * q * 64) as i32; // cx * Q / 4 * 256
    let py0 = u(top);
    let py1 = u(top + h).max(py0 + 1);
    let ph = (py1 - py0).max(1) as i64;
    let mh = h.max(1) as i64;
    for py in py0..py1 {
        let t = (py - py0) as i64;
        let f_pct = (t * 100 / ph) as i32;
        let f_q8 = t * 256 / ph;
        let outer_logical_q8 = 6 * 256 + (128 * f_q8 * f_q8) / 256 + 30 * f_q8;
        let outer_q8 = ((outer_logical_q8 * mh * q) / (288 * 4)).max(256) as i32;
        let seam_logical_q8 = 10 * (256 - f_q8);
        let seam_q8 = ((seam_logical_q8 * mh * q) / (288 * 4)).max(0) as i32;
        let c = lerp(c_top, c_bot, f_pct);
        aa_span_h(py, px_cx_q8 - outer_q8, px_cx_q8 - seam_q8, c);
        aa_span_h(py, px_cx_q8 + seam_q8, px_cx_q8 + outer_q8, c);
    }
    let pw = (300 * h / 288).max(6);
    let pph = (6 * h / 288).max(1);
    rect(cx - pw / 2, top + h, pw, pph, c_top);
}

/// W18-D2 Retina anti-aliased Terminal tile chevron (`!one()` only).
pub(super) fn icon_terminal_aa(x: i32, y: i32, s: i32) {
    let r = (s / 7).max(2);
    chip(x, y, s, s, r, CHARCOAL);
    let uq = |v: i32| u(x) + ((u(x + s) - u(x)) * v) / 28;
    let yq = |v: i32| u(y) + ((u(y + s) - u(y)) * v) / 28;
    let pw_s = (u(x + s) - u(x)).max(12);
    prect(uq(3), yq(4), (uq(25) - uq(3)).max(4), 1, LINE);
    let x0 = uq(6) * 256;
    let ym = (yq(10) + yq(19)) / 2;
    let top_y = yq(10);
    let bot_y = yq(19).max(top_y + 4);
    let half = (ym - top_y).max(2);
    let reach = (pw_s * 5 / 28).max(3) * 256;
    let thick = (pw_s * 2 / 28).max(2) * 256;
    for py in top_y..=bot_y {
        let d = (py - ym).abs();
        let off = ((half - d) * reach) / half;
        aa_span_h(py, x0 + off, x0 + off + thick, GOLD);
    }
    let cur_w = (uq(22) - uq(14)).max(3);
    prect(uq(14), yq(18), cur_w, (pw_s / 12).max(2), GOLD);
}

fn sgr_color(code: u32) -> Option<u32> {
    match code {
        30 => Some(DIM),
        31 | 91 => Some(0xE8_79_6F),
        32 | 92 => Some(0x4F_C0_8A),
        33 | 93 => Some(GOLD),
        34 | 94 => Some(0x7A_9C_E0),
        35 | 95 => Some(0xC6_92_E8),
        36 | 96 => Some(0x56_C8_D8),
        37 | 97 => Some(TEXT),
        90 => Some(DIM),
        _ => None,
    }
}

fn byte_slice_contains(hay: &[u8], needle: &[u8]) -> bool {
    !needle.is_empty() && hay.windows(needle.len()).any(|w| w == needle)
}

/// W18-D4: Render a Terminal line with ANSI SGR color sequences (`\x1b[...m`) or semantic log highlights.
pub(super) fn mono_ansi(x: i32, y: i32, raw: &[u8], default_col: u32, max_cols: usize) {
    if max_cols == 0 {
        return;
    }
    if !raw.contains(&0x1B) {
        if raw.starts_with(b"[") {
            if let Some(end) = raw.iter().position(|&b| b == b']') {
                let tag_len = end + 1;
                let tag_col = if byte_slice_contains(raw, b"FAIL") || byte_slice_contains(raw, b"PANIC") {
                    0xE8_79_6F
                } else if byte_slice_contains(raw, b"PASS") {
                    0x4F_C0_8A
                } else {
                    GOLD_DEEP
                };
                let t_draw = tag_len.min(max_cols);
                mono(x, y, &raw[..t_draw], tag_col, max_cols);
                if t_draw < max_cols && tag_len < raw.len() {
                    let body_col = if byte_slice_contains(raw, b"PASSED") || byte_slice_contains(raw, b": PASS") {
                        0x4F_C0_8A
                    } else if byte_slice_contains(raw, b"FAIL") || byte_slice_contains(raw, b"PANIC") {
                        0xE8_79_6F
                    } else {
                        default_col
                    };
                    mono(x + t_draw as i32 * 6, y, &raw[tag_len..], body_col, max_cols - t_draw);
                }
                return;
            }
        }
        mono(x, y, raw, default_col, max_cols);
        return;
    }

    let mut cur_col = default_col;
    let mut cx = x;
    let mut rem_cols = max_cols;
    let mut i = 0usize;
    let mut run_start = 0usize;
    while i < raw.len() && rem_cols > 0 {
        if raw[i] == 0x1B && i + 1 < raw.len() && raw[i + 1] == b'[' {
            if i > run_start {
                let seg = &raw[run_start..i];
                let chars = seg.len().min(rem_cols);
                mono(cx, y, &seg[..chars], cur_col, rem_cols);
                cx += chars as i32 * 6;
                rem_cols = rem_cols.saturating_sub(chars);
            }
            let mut j = i + 2;
            while j < raw.len() && !raw[j].is_ascii_alphabetic() {
                j += 1;
            }
            if j < raw.len() && raw[j] == b'm' {
                let params = &raw[i + 2..j];
                if params.is_empty() {
                    cur_col = default_col;
                } else {
                    for part in params.split(|&b| b == b';') {
                        let code = core::str::from_utf8(part).ok().and_then(|s| s.parse::<u32>().ok()).unwrap_or(0);
                        if code == 0 {
                            cur_col = default_col;
                        } else if code == 1 {
                            if cur_col == default_col {
                                cur_col = GOLD_PALE;
                            }
                        } else if let Some(sc) = sgr_color(code) {
                            cur_col = sc;
                        }
                    }
                }
                i = j + 1;
                run_start = i;
                continue;
            }
        }
        i += 1;
    }
    if run_start < raw.len() && rem_cols > 0 {
        mono(cx, y, &raw[run_start..], cur_col, rem_cols);
    }
}
