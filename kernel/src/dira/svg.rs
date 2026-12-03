//! Dira pure-Rust bounded SVG 1.1 vector rasterizer (Wave 18 W18-B).
//!
//! `#![forbid(unsafe_code)]`, zero external crates, zero floating-point/SIMD, zero recursion.
//! Uses integer fixed-point Q8 arithmetic and emits `0x00RRGGBB` RGBX matching `dira/img.rs`.
#![forbid(unsafe_code)]
#![allow(dead_code)]

extern crate alloc;

use alloc::vec;
use alloc::vec::Vec;

use super::img::{DecodedImage, ImgError, MAX_DECODED_BYTES, MAX_DIM};

pub const MAX_SVG_BYTES: usize = 64 * 1024;
pub const MAX_SVG_SHAPES: usize = 256;
const MAX_GROUP_DEPTH: usize = 16;
const MAX_VERTS: usize = 256;

/// Check whether a raw payload begins with `<svg` or an XML declaration containing `<svg`.
pub fn looks_like_svg(data: &[u8]) -> bool {
    let s = skip_ws_bom(data);
    if starts_ci(s, b"<svg") {
        return true;
    }
    if starts_ci(s, b"<?xml") || starts_ci(s, b"<!doctype svg") || starts_ci(s, b"<!--") {
        let probe = &s[..s.len().min(512)];
        return find_ci(probe, b"<svg").is_some();
    }
    false
}

#[derive(Clone, Copy)]
struct PaintState {
    fill: Option<u32>,
    stroke: Option<u32>,
    stroke_w_q8: i32,
    tx_q8: i32,
    ty_q8: i32,
    sx_q8: i32,
    sy_q8: i32,
}

impl PaintState {
    const fn root() -> Self {
        Self {
            fill: Some(0x00_00_00),
            stroke: None,
            stroke_w_q8: 256,
            tx_q8: 0,
            ty_q8: 0,
            sx_q8: 256,
            sy_q8: 256,
        }
    }
}

struct Canvas {
    w: usize,
    h: usize,
    rgbx: Vec<u32>,
    sx_q16: i64,
    sy_q16: i64,
    vx0_q8: i64,
    vy0_q8: i64,
}

impl Canvas {
    fn map_pt(&self, st: &PaintState, x_q8: i32, y_q8: i32) -> (i32, i32) {
        let lx = ((x_q8 as i64 * st.sx_q8 as i64) >> 8) + st.tx_q8 as i64;
        let ly = ((y_q8 as i64 * st.sy_q8 as i64) >> 8) + st.ty_q8 as i64;
        let gx = ((lx - self.vx0_q8) * self.sx_q16) >> 24;
        let gy = ((ly - self.vy0_q8) * self.sy_q16) >> 24;
        (gx.clamp(-4096, 4096) as i32, gy.clamp(-4096, 4096) as i32)
    }

    fn scale_len(&self, st: &PaintState, v_q8: i32) -> i32 {
        let avg_scale = ((self.sx_q16 + self.sy_q16) / 2).max(1);
        let scaled = (((v_q8 as i64 * st.sx_q8 as i64) >> 8) * avg_scale) >> 24;
        scaled.clamp(0, 2048) as i32
    }

    fn plot(&mut self, x: i32, y: i32, col: u32, alpha: u8) {
        if x < 0 || y < 0 || x >= self.w as i32 || y >= self.h as i32 || alpha == 0 {
            return;
        }
        let idx = y as usize * self.w + x as usize;
        if alpha == 255 {
            self.rgbx[idx] = col & 0x00FF_FFFF;
        } else {
            let dst = self.rgbx[idx];
            let a = alpha as u32;
            let ia = 255 - a;
            let r = (((col >> 16) & 0xFF) * a + ((dst >> 16) & 0xFF) * ia + 127) / 255;
            let g = (((col >> 8) & 0xFF) * a + ((dst >> 8) & 0xFF) * ia + 127) / 255;
            let b = ((col & 0xFF) * a + (dst & 0xFF) * ia + 127) / 255;
            self.rgbx[idx] = (r << 16) | (g << 8) | b;
        }
    }

    fn fill_rect(&mut self, x0: i32, y0: i32, x1: i32, y1: i32, rx: i32, ry: i32, col: u32) {
        let px0 = x0.max(0);
        let py0 = y0.max(0);
        let px1 = x1.min(self.w as i32);
        let py1 = y1.min(self.h as i32);
        let r = rx.min(ry).max(0);
        for y in py0..py1 {
            for x in px0..px1 {
                if r > 0 {
                    let dx = if x < x0 + r {
                        (x0 + r) - x
                    } else if x >= x1 - r {
                        x - (x1 - r - 1)
                    } else {
                        0
                    };
                    let dy = if y < y0 + r {
                        (y0 + r) - y
                    } else if y >= y1 - r {
                        y - (y1 - r - 1)
                    } else {
                        0
                    };
                    if dx > 0 && dy > 0 && dx * dx + dy * dy > r * r {
                        continue;
                    }
                }
                self.plot(x, y, col, 255);
            }
        }
    }

    fn fill_ellipse(&mut self, cx: i32, cy: i32, rx: i32, ry: i32, col: u32) {
        if rx <= 0 || ry <= 0 {
            return;
        }
        let x0 = (cx - rx).max(0);
        let x1 = (cx + rx + 1).min(self.w as i32);
        let y0 = (cy - ry).max(0);
        let y1 = (cy + ry + 1).min(self.h as i32);
        let rx2 = (rx as i64) * (rx as i64);
        let ry2 = (ry as i64) * (ry as i64);
        let rhs = rx2 * ry2;
        for y in y0..y1 {
            let dy = (y - cy) as i64;
            let dy_term = dy * dy * rx2;
            for x in x0..x1 {
                let dx = (x - cx) as i64;
                if dx * dx * ry2 + dy_term <= rhs {
                    self.plot(x, y, col, 255);
                }
            }
        }
    }

    fn stroke_line(&mut self, x0: i32, y0: i32, x1: i32, y1: i32, col: u32, w: i32) {
        let rad = ((w - 1) / 2).max(0);
        let mut x = x0;
        let mut y = y0;
        let dx = (x1 - x0).abs();
        let dy = -(y1 - y0).abs();
        let sx = if x0 < x1 { 1 } else { -1 };
        let sy = if y0 < y1 { 1 } else { -1 };
        let mut err = dx + dy;
        let mut steps = 0usize;
        loop {
            if rad == 0 {
                self.plot(x, y, col, 255);
            } else {
                for oy in -rad..=rad {
                    for ox in -rad..=rad {
                        if ox * ox + oy * oy <= rad * rad + rad {
                            self.plot(x + ox, y + oy, col, 255);
                        }
                    }
                }
            }
            if x == x1 && y == y1 || steps >= 8192 {
                break;
            }
            steps += 1;
            let e2 = 2 * err;
            if e2 >= dy {
                err += dy;
                x += sx;
            }
            if e2 <= dx {
                err += dx;
                y += sy;
            }
        }
    }

    fn fill_polygon(&mut self, pts: &[(i32, i32)], col: u32) {
        if pts.len() < 3 {
            return;
        }
        let mut min_y = pts[0].1;
        let mut max_y = pts[0].1;
        for &(_, y) in pts {
            min_y = min_y.min(y);
            max_y = max_y.max(y);
        }
        let y0 = min_y.max(0);
        let y1 = (max_y + 1).min(self.h as i32);
        let mut xs = [0i32; 256];
        for y in y0..y1 {
            let mut n = 0usize;
            for i in 0..pts.len() {
                let (x1, y1e) = pts[i];
                let (x2, y2e) = pts[(i + 1) % pts.len()];
                if (y1e <= y && y2e > y) || (y2e <= y && y1e > y) {
                    let num = (y - y1e) as i64 * (x2 - x1) as i64;
                    let den = (y2e - y1e) as i64;
                    if den != 0 && n < xs.len() {
                        xs[n] = x1 + (num / den) as i32;
                        n += 1;
                    }
                }
            }
            xs[..n].sort_unstable();
            let mut j = 0usize;
            while j + 1 < n {
                let sx0 = xs[j].max(0);
                let sx1 = (xs[j + 1] + 1).min(self.w as i32);
                for x in sx0..sx1 {
                    self.plot(x, y, col, 255);
                }
                j += 2;
            }
        }
    }
}

/// Rasterize bounded SVG 1.1 markup into `DecodedImage` (`0x00RRGGBB`) using an explicit fallback background.
pub fn decode_svg_with_bg(data: &[u8], default_w: u16, default_h: u16, default_bg: u32) -> Result<DecodedImage, ImgError> {
    if data.len() > MAX_SVG_BYTES {
        return Err(ImgError::TooBig);
    }
    let Some(svg_off) = find_ci(data, b"<svg") else {
        return Err(ImgError::BadFormat);
    };
    let Some(tag_end) = find_tag_end(&data[svg_off..]).map(|e| svg_off + e) else {
        return Err(ImgError::Truncated);
    };
    let svg_attrs = &data[svg_off + 4..tag_end];

    let mut req_w = attr_len_px(svg_attrs, b"width").map(|v| v >> 8).unwrap_or(0);
    let mut req_h = attr_len_px(svg_attrs, b"height").map(|v| v >> 8).unwrap_or(0);
    let (vx, vy, vw, vh) = parse_viewbox(svg_attrs)
        .unwrap_or((0, 0, req_w.max(default_w as i32).max(24) * 256, req_h.max(default_h as i32).max(24) * 256));

    if req_w <= 0 {
        req_w = (vw >> 8).max(default_w as i32).max(16);
    }
    if req_h <= 0 {
        req_h = (vh >> 8).max(default_h as i32).max(16);
    }
    let w = (req_w as u32).clamp(1, MAX_DIM) as usize;
    let h = (req_h as u32).clamp(1, MAX_DIM) as usize;
    if w * h * 4 > MAX_DECODED_BYTES {
        return Err(ImgError::TooBig);
    }

    let bg = find_style_color(svg_attrs, b"background")
        .or_else(|| find_style_color(svg_attrs, b"background-color"))
        .unwrap_or(default_bg & 0x00FF_FFFF);
    let rgbx = vec![bg & 0x00FF_FFFF; w * h];

    let sx_q16 = ((w as i64) << 24) / vw.max(256) as i64;
    let sy_q16 = ((h as i64) << 24) / vh.max(256) as i64;
    let mut canvas = Canvas {
        w,
        h,
        rgbx,
        sx_q16,
        sy_q16,
        vx0_q8: vx as i64,
        vy0_q8: vy as i64,
    };

    let mut stack = [PaintState::root(); MAX_GROUP_DEPTH];
    let mut sp = 0usize;
    apply_paint_attrs(svg_attrs, &mut stack[0]);

    let mut pos = tag_end + 1;
    let mut shapes = 0usize;

    while pos < data.len() {
        let Some(rel_lt) = data[pos..].iter().position(|&b| b == b'<') else {
            break;
        };
        let tag_start = pos + rel_lt;
        if data[tag_start..].starts_with(b"<!--") {
            if let Some(end_c) = find_bytes(&data[tag_start + 4..], b"-->") {
                pos = tag_start + 4 + end_c + 3;
                continue;
            }
            break;
        }
        let Some(rel_gt) = find_tag_end(&data[tag_start..]) else {
            break;
        };
        let tag_end = tag_start + rel_gt;
        let inner = &data[tag_start + 1..tag_end];
        pos = tag_end + 1;

        let inner_t = trim_ws(inner);
        if inner_t.is_empty() {
            continue;
        }
        if inner_t[0] == b'/' {
            let cname = tag_name(&inner_t[1..]);
            if eq_ci(cname, b"svg") {
                break;
            }
            if eq_ci(cname, b"g") && sp > 0 {
                sp -= 1;
            }
            continue;
        }
        let self_close = inner_t.ends_with(b"/");
        let name_end = inner_t.iter().position(|&b| b.is_ascii_whitespace() || b == b'/').unwrap_or(inner_t.len());
        let tname = &inner_t[..name_end];
        let attrs = &inner_t[name_end..inner_t.len().saturating_sub(if self_close { 1 } else { 0 })];

        if eq_ci(tname, b"g") {
            if !self_close && sp + 1 < MAX_GROUP_DEPTH {
                stack[sp + 1] = stack[sp];
                sp += 1;
                apply_paint_attrs(attrs, &mut stack[sp]);
            }
            continue;
        }
        if shapes >= MAX_SVG_SHAPES {
            break;
        }
        let mut st = stack[sp];
        apply_paint_attrs(attrs, &mut st);

        if eq_ci(tname, b"rect") {
            shapes += 1;
            let x = attr_coord(attrs, b"x", vw, 0);
            let y = attr_coord(attrs, b"y", vh, 0);
            let rw = attr_coord(attrs, b"width", vw, 0);
            let rh = attr_coord(attrs, b"height", vh, 0);
            let rx = attr_len_px(attrs, b"rx").unwrap_or(0);
            let ry = attr_len_px(attrs, b"ry").unwrap_or(rx);
            let (px0, py0) = canvas.map_pt(&st, x, y);
            let (px1, py1) = canvas.map_pt(&st, x.saturating_add(rw), y.saturating_add(rh));
            let r_px = canvas.scale_len(&st, rx);
            let ry_px = canvas.scale_len(&st, ry);
            if let Some(fill) = st.fill {
                canvas.fill_rect(px0, py0, px1, py1, r_px, ry_px, fill);
            }
            if let Some(stroke) = st.stroke {
                let sw = canvas.scale_len(&st, st.stroke_w_q8).max(1);
                canvas.stroke_line(px0, py0, px1.saturating_sub(1), py0, stroke, sw);
                canvas.stroke_line(px1.saturating_sub(1), py0, px1.saturating_sub(1), py1.saturating_sub(1), stroke, sw);
                canvas.stroke_line(px1.saturating_sub(1), py1.saturating_sub(1), px0, py1.saturating_sub(1), stroke, sw);
                canvas.stroke_line(px0, py1.saturating_sub(1), px0, py0, stroke, sw);
            }
        } else if eq_ci(tname, b"circle") {
            shapes += 1;
            let cx = attr_coord(attrs, b"cx", vw, 0);
            let cy = attr_coord(attrs, b"cy", vh, 0);
            let r = attr_len_px(attrs, b"r").unwrap_or(0);
            let (px, py) = canvas.map_pt(&st, cx, cy);
            let prx = canvas.scale_len(&st, r);
            if let Some(fill) = st.fill {
                canvas.fill_ellipse(px, py, prx, prx, fill);
            }
            if let Some(stroke) = st.stroke {
                let sw = canvas.scale_len(&st, st.stroke_w_q8).max(1);
                stroke_ellipse(&mut canvas, px, py, prx, prx, stroke, sw);
            }
        } else if eq_ci(tname, b"ellipse") {
            shapes += 1;
            let cx = attr_coord(attrs, b"cx", vw, 0);
            let cy = attr_coord(attrs, b"cy", vh, 0);
            let rx = attr_len_px(attrs, b"rx").unwrap_or(0);
            let ry = attr_len_px(attrs, b"ry").unwrap_or(0);
            let (px, py) = canvas.map_pt(&st, cx, cy);
            let prx = canvas.scale_len(&st, rx);
            let pry = canvas.scale_len(&st, ry);
            if let Some(fill) = st.fill {
                canvas.fill_ellipse(px, py, prx, pry, fill);
            }
            if let Some(stroke) = st.stroke {
                let sw = canvas.scale_len(&st, st.stroke_w_q8).max(1);
                stroke_ellipse(&mut canvas, px, py, prx, pry, stroke, sw);
            }
        } else if eq_ci(tname, b"line") {
            shapes += 1;
            let x1 = attr_coord(attrs, b"x1", vw, 0);
            let y1 = attr_coord(attrs, b"y1", vh, 0);
            let x2 = attr_coord(attrs, b"x2", vw, 0);
            let y2 = attr_coord(attrs, b"y2", vh, 0);
            let (px0, py0) = canvas.map_pt(&st, x1, y1);
            let (px1, py1) = canvas.map_pt(&st, x2, y2);
            if let Some(stroke) = st.stroke.or(st.fill) {
                let sw = canvas.scale_len(&st, st.stroke_w_q8).max(1);
                canvas.stroke_line(px0, py0, px1, py1, stroke, sw);
            }
        } else if eq_ci(tname, b"polyline") || eq_ci(tname, b"polygon") {
            shapes += 1;
            let closed = eq_ci(tname, b"polygon");
            if let Some(p_val) = find_attr(attrs, b"points") {
                draw_points(&mut canvas, &st, p_val, closed);
            }
        } else if eq_ci(tname, b"path") {
            shapes += 1;
            if let Some(d_val) = find_attr(attrs, b"d") {
                draw_path(&mut canvas, &st, d_val);
            }
        }
    }

    Ok(DecodedImage {
        width: w as u16,
        height: h as u16,
        rgbx: canvas.rgbx,
    })
}

/// Rasterize bounded SVG 1.1 markup into `DecodedImage` (`0x00RRGGBB`) with a white default canvas.
pub fn decode_svg(data: &[u8], default_w: u16, default_h: u16) -> Result<DecodedImage, ImgError> {
    decode_svg_with_bg(data, default_w, default_h, 0x00_FF_FF_FF)
}

impl Canvas {
    fn vw_hint(&self) -> i32 {
        (self.w as i32) * 256
    }
    fn vh_hint(&self) -> i32 {
        (self.h as i32) * 256
    }
}

fn stroke_ellipse(c: &mut Canvas, cx: i32, cy: i32, rx: i32, ry: i32, col: u32, sw: i32) {
    if rx <= 0 || ry <= 0 {
        return;
    }
    let rx_in = (rx - sw).max(0);
    let ry_in = (ry - sw).max(0);
    let x0 = (cx - rx).max(0);
    let x1 = (cx + rx + 1).min(c.w as i32);
    let y0 = (cy - ry).max(0);
    let y1 = (cy + ry + 1).min(c.h as i32);
    let rx2 = (rx as i64) * (rx as i64);
    let ry2 = (ry as i64) * (ry as i64);
    let rxi2 = (rx_in as i64) * (rx_in as i64);
    let ryi2 = (ry_in as i64) * (ry_in as i64);
    for y in y0..y1 {
        let dy = (y - cy) as i64;
        for x in x0..x1 {
            let dx = (x - cx) as i64;
            let out_ok = dx * dx * ry2 + dy * dy * rx2 <= rx2 * ry2;
            let in_ok = rx_in > 0 && ry_in > 0 && dx * dx * ryi2 + dy * dy * rxi2 < rxi2 * ryi2;
            if out_ok && !in_ok {
                c.plot(x, y, col, 255);
            }
        }
    }
}

fn draw_points(c: &mut Canvas, st: &PaintState, raw: &[u8], closed: bool) {
    let mut pts = Vec::new();
    let mut i = 0usize;
    while pts.len() < MAX_VERTS {
        let Some(x) = next_num_q8(raw, &mut i) else { break };
        let Some(y) = next_num_q8(raw, &mut i) else { break };
        pts.push(c.map_pt(st, x, y));
    }
    if pts.len() < 2 {
        return;
    }
    if closed && pts.len() >= 3 {
        if let Some(fill) = st.fill {
            c.fill_polygon(&pts, fill);
        }
    }
    if let Some(stroke) = st.stroke {
        let sw = c.scale_len(st, st.stroke_w_q8).max(1);
        for k in 0..pts.len() - 1 {
            c.stroke_line(pts[k].0, pts[k].1, pts[k + 1].0, pts[k + 1].1, stroke, sw);
        }
        if closed {
            let last = pts[pts.len() - 1];
            c.stroke_line(last.0, last.1, pts[0].0, pts[0].1, stroke, sw);
        }
    }
}

fn draw_path(c: &mut Canvas, st: &PaintState, d: &[u8]) {
    const MAX_SUBPATHS: usize = 256;
    const MAX_PATH_CMDS: usize = 2048;
    let mut pts = Vec::new();
    let mut closed = false;
    let mut i = 0usize;
    let mut cmd = b'M';
    let mut cur_x = 0i32;
    let mut cur_y = 0i32;
    let mut start_x = 0i32;
    let mut start_y = 0i32;
    let mut subpaths = 0usize;
    let mut cmds = 0usize;

    while i < d.len() && cmds < MAX_PATH_CMDS && subpaths < MAX_SUBPATHS {
        cmds += 1;
        skip_sep(d, &mut i);
        if i >= d.len() {
            break;
        }
        if d[i].is_ascii_alphabetic() {
            cmd = d[i];
            i += 1;
            if cmd == b'Z' || cmd == b'z' {
                closed = true;
                cur_x = start_x;
                cur_y = start_y;
                if pts.len() < MAX_VERTS {
                    pts.push((cur_x, cur_y));
                }
                flush_subpath(c, st, &pts, closed);
                pts.clear();
                subpaths += 1;
                closed = false;
                continue;
            }
        }
        let rel = cmd.is_ascii_lowercase();
        match cmd.to_ascii_uppercase() {
            b'M' => {
                let Some(nx) = next_num_q8(d, &mut i) else { break };
                let Some(ny) = next_num_q8(d, &mut i) else { break };
                if !pts.is_empty() {
                    flush_subpath(c, st, &pts, closed);
                    pts.clear();
                    subpaths += 1;
                    closed = false;
                    if subpaths >= MAX_SUBPATHS {
                        break;
                    }
                }
                cur_x = if rel { cur_x.saturating_add(nx) } else { nx };
                cur_y = if rel { cur_y.saturating_add(ny) } else { ny };
                start_x = cur_x;
                start_y = cur_y;
                if pts.len() < MAX_VERTS {
                    pts.push((cur_x, cur_y));
                }
                cmd = if rel { b'l' } else { b'L' };
            }
            b'L' => {
                let Some(nx) = next_num_q8(d, &mut i) else { break };
                let Some(ny) = next_num_q8(d, &mut i) else { break };
                cur_x = if rel { cur_x.saturating_add(nx) } else { nx };
                cur_y = if rel { cur_y.saturating_add(ny) } else { ny };
                if pts.len() < MAX_VERTS {
                    pts.push((cur_x, cur_y));
                }
            }
            b'H' => {
                let Some(nx) = next_num_q8(d, &mut i) else { break };
                cur_x = if rel { cur_x.saturating_add(nx) } else { nx };
                if pts.len() < MAX_VERTS {
                    pts.push((cur_x, cur_y));
                }
            }
            b'V' => {
                let Some(ny) = next_num_q8(d, &mut i) else { break };
                cur_y = if rel { cur_y.saturating_add(ny) } else { ny };
                if pts.len() < MAX_VERTS {
                    pts.push((cur_x, cur_y));
                }
            }
            b'Q' => {
                let (Some(x1), Some(y1), Some(x2), Some(y2)) = (
                    next_num_q8(d, &mut i),
                    next_num_q8(d, &mut i),
                    next_num_q8(d, &mut i),
                    next_num_q8(d, &mut i),
                ) else {
                    break;
                };
                let cx1 = if rel { cur_x.saturating_add(x1) } else { x1 };
                let cy1 = if rel { cur_y.saturating_add(y1) } else { y1 };
                let cx2 = if rel { cur_x.saturating_add(x2) } else { x2 };
                let cy2 = if rel { cur_y.saturating_add(y2) } else { y2 };
                for s in 1..=8i64 {
                    let t = (s * 256) / 8;
                    let it = 256 - t;
                    let qx = (it * it * cur_x as i64 + 2 * it * t * cx1 as i64 + t * t * cx2 as i64) >> 16;
                    let qy = (it * it * cur_y as i64 + 2 * it * t * cy1 as i64 + t * t * cy2 as i64) >> 16;
                    if pts.len() < MAX_VERTS {
                        pts.push((qx as i32, qy as i32));
                    }
                }
                cur_x = cx2;
                cur_y = cy2;
            }
            b'C' => {
                let (Some(x1), Some(y1), Some(x2), Some(y2), Some(x3), Some(y3)) = (
                    next_num_q8(d, &mut i),
                    next_num_q8(d, &mut i),
                    next_num_q8(d, &mut i),
                    next_num_q8(d, &mut i),
                    next_num_q8(d, &mut i),
                    next_num_q8(d, &mut i),
                ) else {
                    break;
                };
                let cx1 = if rel { cur_x.saturating_add(x1) } else { x1 };
                let cy1 = if rel { cur_y.saturating_add(y1) } else { y1 };
                let cx2 = if rel { cur_x.saturating_add(x2) } else { x2 };
                let cy2 = if rel { cur_y.saturating_add(y2) } else { y2 };
                let cx3 = if rel { cur_x.saturating_add(x3) } else { x3 };
                let cy3 = if rel { cur_y.saturating_add(y3) } else { y3 };
                for s in 1..=8i64 {
                    let t = (s * 256) / 8;
                    let it = 256 - t;
                    let px = (it * it * it * cur_x as i64
                        + 3 * it * it * t * cx1 as i64
                        + 3 * it * t * t * cx2 as i64
                        + t * t * t * cx3 as i64)
                        >> 24;
                    let py = (it * it * it * cur_y as i64
                        + 3 * it * it * t * cy1 as i64
                        + 3 * it * t * t * cy2 as i64
                        + t * t * t * cy3 as i64)
                        >> 24;
                    if pts.len() < MAX_VERTS {
                        pts.push((px as i32, py as i32));
                    }
                }
                cur_x = cx3;
                cur_y = cy3;
            }
            _ => break,
        }
    }
    if !pts.is_empty() && subpaths < MAX_SUBPATHS {
        flush_subpath(c, st, &pts, closed);
    }
}

fn flush_subpath(c: &mut Canvas, st: &PaintState, q8_pts: &[(i32, i32)], closed: bool) {
    if q8_pts.len() < 2 {
        return;
    }
    let mut mapped = Vec::with_capacity(q8_pts.len());
    for &(x, y) in q8_pts {
        mapped.push(c.map_pt(st, x, y));
    }
    if closed && mapped.len() >= 3 {
        if let Some(fill) = st.fill {
            c.fill_polygon(&mapped, fill);
        }
    }
    if let Some(stroke) = st.stroke {
        let sw = c.scale_len(st, st.stroke_w_q8).max(1);
        for k in 0..mapped.len() - 1 {
            c.stroke_line(mapped[k].0, mapped[k].1, mapped[k + 1].0, mapped[k + 1].1, stroke, sw);
        }
        if closed {
            let last = mapped[mapped.len() - 1];
            c.stroke_line(last.0, last.1, mapped[0].0, mapped[0].1, stroke, sw);
        }
    }
}

fn apply_paint_attrs(attrs: &[u8], st: &mut PaintState) {
    if let Some(v) = find_attr(attrs, b"fill") {
        st.fill = parse_paint_color(v);
    }
    if let Some(v) = find_attr(attrs, b"stroke") {
        st.stroke = parse_paint_color(v);
    }
    if let Some(v) = attr_len_px(attrs, b"stroke-width") {
        st.stroke_w_q8 = v.max(64);
    }
    if let Some(sv) = find_attr(attrs, b"style") {
        if let Some(v) = find_style_prop(sv, b"fill") {
            st.fill = parse_paint_color(v);
        }
        if let Some(v) = find_style_prop(sv, b"stroke") {
            st.stroke = parse_paint_color(v);
        }
    }
    if let Some(tr) = find_attr(attrs, b"transform") {
        if let Some(off) = find_ci(tr, b"translate(") {
            let mut k = off + 10;
            if let Some(tx) = next_num_q8(tr, &mut k) {
                let ty = next_num_q8(tr, &mut k).unwrap_or(0);
                st.tx_q8 = st.tx_q8.saturating_add(tx);
                st.ty_q8 = st.ty_q8.saturating_add(ty);
            }
        }
        if let Some(off) = find_ci(tr, b"scale(") {
            let mut k = off + 6;
            if let Some(sx) = next_num_q8(tr, &mut k) {
                let sy = next_num_q8(tr, &mut k).unwrap_or(sx);
                st.sx_q8 = (((st.sx_q8 as i64) * (sx as i64)) >> 8).clamp(-4096, 4096) as i32;
                st.sy_q8 = (((st.sy_q8 as i64) * (sy as i64)) >> 8).clamp(-4096, 4096) as i32;
            }
        }
    }
}

fn parse_viewbox(attrs: &[u8]) -> Option<(i32, i32, i32, i32)> {
    let v = find_attr(attrs, b"viewBox")?;
    let mut i = 0usize;
    let x = next_num_q8(v, &mut i)?;
    let y = next_num_q8(v, &mut i)?;
    let w = next_num_q8(v, &mut i)?;
    let h = next_num_q8(v, &mut i)?;
    if w <= 0 || h <= 0 {
        return None;
    }
    Some((x, y, w, h))
}

fn attr_coord(attrs: &[u8], name: &[u8], span_q8: i32, def_q8: i32) -> i32 {
    let Some(v) = find_attr(attrs, name) else {
        return def_q8;
    };
    let v = trim_ws(v);
    if let Some(pct_s) = v.strip_suffix(b"%") {
        let mut k = 0usize;
        if let Some(p) = next_num_q8(pct_s, &mut k) {
            return (((p as i64 * span_q8 as i64) / 25_600) as i32).clamp(-65_536, 65_536);
        }
    }
    let mut k = 0usize;
    next_num_q8(v, &mut k).unwrap_or(def_q8)
}

fn attr_len_px(attrs: &[u8], name: &[u8]) -> Option<i32> {
    let v = trim_ws(find_attr(attrs, name)?);
    let mut k = 0usize;
    next_num_q8(v, &mut k)
}

fn next_num_q8(s: &[u8], pos: &mut usize) -> Option<i32> {
    skip_sep(s, pos);
    if *pos >= s.len() {
        return None;
    }
    let mut neg = false;
    if s[*pos] == b'-' {
        neg = true;
        *pos += 1;
    } else if s[*pos] == b'+' {
        *pos += 1;
    }
    let mut whole = 0i64;
    let mut any = false;
    while *pos < s.len() && s[*pos].is_ascii_digit() {
        any = true;
        whole = whole.saturating_mul(10).saturating_add((s[*pos] - b'0') as i64);
        *pos += 1;
    }
    let mut frac = 0i64;
    let mut fdiv = 1i64;
    if *pos < s.len() && s[*pos] == b'.' {
        *pos += 1;
        while *pos < s.len() && s[*pos].is_ascii_digit() {
            any = true;
            if fdiv < 1_000_000 {
                frac = frac.saturating_mul(10).saturating_add((s[*pos] - b'0') as i64);
                fdiv *= 10;
            }
            *pos += 1;
        }
    }
    if !any {
        return None;
    }
    let q8 = whole.saturating_mul(256).saturating_add((frac * 256) / fdiv);
    let clamped = q8.clamp(0, 1_048_576) as i32;
    Some(if neg { -clamped } else { clamped })
}

fn skip_sep(s: &[u8], pos: &mut usize) {
    while *pos < s.len() && (s[*pos].is_ascii_whitespace() || s[*pos] == b',') {
        *pos += 1;
    }
}

fn find_attr<'a>(attrs: &'a [u8], name: &[u8]) -> Option<&'a [u8]> {
    let mut i = 0usize;
    while i < attrs.len() {
        while i < attrs.len() && attrs[i].is_ascii_whitespace() {
            i += 1;
        }
        let k0 = i;
        while i < attrs.len() && !attrs[i].is_ascii_whitespace() && attrs[i] != b'=' {
            i += 1;
        }
        let key = &attrs[k0..i];
        while i < attrs.len() && attrs[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= attrs.len() || attrs[i] != b'=' {
            i += 1;
            continue;
        }
        i += 1;
        while i < attrs.len() && attrs[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= attrs.len() {
            break;
        }
        let val = if attrs[i] == b'"' || attrs[i] == b'\'' {
            let q = attrs[i];
            i += 1;
            let v0 = i;
            while i < attrs.len() && attrs[i] != q {
                i += 1;
            }
            let s = &attrs[v0..i];
            if i < attrs.len() {
                i += 1;
            }
            s
        } else {
            let v0 = i;
            while i < attrs.len() && !attrs[i].is_ascii_whitespace() {
                i += 1;
            }
            &attrs[v0..i]
        };
        if eq_ci(key, name) {
            return Some(val);
        }
    }
    None
}

fn find_style_prop<'a>(style: &'a [u8], prop: &[u8]) -> Option<&'a [u8]> {
    for part in style.split(|&b| b == b';') {
        let Some(c) = part.iter().position(|&b| b == b':') else {
            continue;
        };
        if eq_ci(trim_ws(&part[..c]), prop) {
            return Some(trim_ws(&part[c + 1..]));
        }
    }
    None
}

fn find_style_color(attrs: &[u8], prop: &[u8]) -> Option<u32> {
    let sv = find_attr(attrs, b"style")?;
    parse_paint_color(find_style_prop(sv, prop)?)
}

fn parse_paint_color(raw: &[u8]) -> Option<u32> {
    let s = trim_ws(raw);
    if s.is_empty() || eq_ci(s, b"none") || eq_ci(s, b"transparent") {
        return None;
    }
    if s[0] == b'#' {
        let hex = &s[1..];
        if hex.len() == 3 || hex.len() == 4 {
            let r = hex_val(hex[0])? * 17;
            let g = hex_val(hex[1])? * 17;
            let b = hex_val(hex[2])? * 17;
            return Some(((r as u32) << 16) | ((g as u32) << 8) | (b as u32));
        }
        if hex.len() == 6 || hex.len() == 8 {
            let r = hex2(hex[0], hex[1])?;
            let g = hex2(hex[2], hex[3])?;
            let b = hex2(hex[4], hex[5])?;
            return Some(((r as u32) << 16) | ((g as u32) << 8) | (b as u32));
        }
        return None;
    }
    if starts_ci(s, b"rgb(") && s.ends_with(b")") {
        let inner = &s[4..s.len() - 1];
        let mut c = [0u32; 3];
        let mut idx = 0usize;
        for part in inner.split(|&b| b == b',') {
            if idx >= 3 {
                break;
            }
            let mut k = 0usize;
            c[idx] = (next_num_q8(part, &mut k)? >> 8).clamp(0, 255) as u32;
            idx += 1;
        }
        if idx == 3 {
            return Some((c[0] << 16) | (c[1] << 8) | c[2]);
        }
    }
    match_named_color(s)
}

fn match_named_color(s: &[u8]) -> Option<u32> {
    const NAMES: &[(&[u8], u32)] = &[
        (b"black", 0x00_00_00),
        (b"white", 0xFF_FF_FF),
        (b"red", 0xFF_00_00),
        (b"green", 0x00_80_00),
        (b"blue", 0x00_00_FF),
        (b"gold", 0xF2_C1_4E),
        (b"orange", 0xFF_A5_00),
        (b"yellow", 0xFF_FF_00),
        (b"gray", 0x80_80_80),
        (b"grey", 0x80_80_80),
        (b"silver", 0xC0_C0_C0),
        (b"navy", 0x00_00_80),
        (b"teal", 0x00_80_80),
        (b"cyan", 0x00_FF_FF),
        (b"purple", 0x80_00_80),
        (b"pink", 0xFF_C0_CB),
        (b"brown", 0xA5_2A_2A),
        (b"maroon", 0x80_00_00),
        (b"olive", 0x80_80_00),
        (b"lime", 0x00_FF_00),
    ];
    for &(n, c) in NAMES {
        if eq_ci(s, n) {
            return Some(c);
        }
    }
    None
}

fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

fn hex2(a: u8, b: u8) -> Option<u8> {
    Some((hex_val(a)? << 4) | hex_val(b)?)
}

fn tag_name(s: &[u8]) -> &[u8] {
    let e = s.iter().position(|&b| b.is_ascii_whitespace() || b == b'/').unwrap_or(s.len());
    &s[..e]
}

fn find_tag_end(s: &[u8]) -> Option<usize> {
    let mut q = 0u8;
    for (i, &b) in s.iter().enumerate() {
        if q != 0 {
            if b == q {
                q = 0;
            }
        } else if b == b'"' || b == b'\'' {
            q = b;
        } else if b == b'>' {
            return Some(i);
        }
    }
    None
}

fn skip_ws_bom(mut s: &[u8]) -> &[u8] {
    if s.starts_with(&[0xEF, 0xBB, 0xBF]) {
        s = &s[3..];
    }
    trim_ws(s)
}

fn trim_ws(s: &[u8]) -> &[u8] {
    let a = s.iter().position(|&b| !b.is_ascii_whitespace()).unwrap_or(s.len());
    let e = s.iter().rposition(|&b| !b.is_ascii_whitespace()).map(|i| i + 1).unwrap_or(a);
    &s[a..e.max(a)]
}

fn eq_ci(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && a.iter().zip(b).all(|(x, y)| x.to_ascii_lowercase() == y.to_ascii_lowercase())
}

fn starts_ci(s: &[u8], p: &[u8]) -> bool {
    s.len() >= p.len() && eq_ci(&s[..p.len()], p)
}

fn find_ci(hay: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.is_empty() || hay.len() < needle.len() {
        return None;
    }
    (0..=hay.len() - needle.len()).find(|&i| eq_ci(&hay[i..i + needle.len()], needle))
}

fn find_bytes(hay: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.is_empty() || hay.len() < needle.len() {
        return None;
    }
    hay.windows(needle.len()).position(|w| w == needle)
}
