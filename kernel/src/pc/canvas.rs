//! The desktop's canvas on the PC (10 Nov 2026, docs/design/afriui.md section 13, field
//! item F9): a buffer the size of the screen, so the Sovereign desktop fills a laptop's screen
//! at its own resolution instead of sitting as a 640x480 box in a dark frame.
//!
//! The text console keeps the shared 640x480 framebuffer (framebuffer.rs, the phone's too);
//! only the desktop (kernel/src/afriui/desk.rs, PC only) draws here, and screen.rs copies
//! this canvas to the screen while the desktop is shown. The canvas is the screen's size
//! divided by a whole-number UI scale, so the 8x8 font stays sharp: scale = min(width / 800,
//! height / 500), from 1 to 4 (1366x768 at 1x, 1920x1080 at 2x as 960x540).

use core::ptr::addr_of_mut;
use core::sync::atomic::{AtomicBool, AtomicU8, AtomicUsize, Ordering};

/// The largest canvas held, in logical pixels (9.2 MB); a bigger one is cut to this, centred.
pub const MAX_W: usize = 1920;
pub const MAX_H: usize = 1200;

/// Physical frame run holding the active desktop canvas (`0` until first desktop draw),
/// its allocated size in 4 KiB pages and pixels, and a 1-page fallback if OOM prevents
/// allocating a full canvas (so `pixels()` is never null).
static BUF_PA: AtomicUsize = AtomicUsize::new(0);
static BUF_PAGES: AtomicUsize = AtomicUsize::new(0);
static BUF_CAP_PIXELS: AtomicUsize = AtomicUsize::new(0);
static BUF_OOM: AtomicBool = AtomicBool::new(false);
static mut SCRATCH: [u32; 1024] = [0; 1024];

/// True once a real frame-backed canvas buffer is allocated for the current resolution.
pub fn ready() -> bool {
    BUF_PA.load(Ordering::Relaxed) != 0
}

fn ensure_buf() -> Option<(*mut u32, usize)> {
    let need_px = width().saturating_mul(height()).min(MAX_W * MAX_H);
    if need_px == 0 {
        return None;
    }
    let pa = BUF_PA.load(Ordering::Relaxed);
    let cap = BUF_CAP_PIXELS.load(Ordering::Relaxed);
    if pa != 0 && cap >= need_px {
        return Some((crate::mem::virt_of(pa as u64).cast::<u32>(), cap));
    }
    let pages = (need_px * 4).div_ceil(crate::frame::FRAME_SIZE);
    let Some(new_pa) = crate::frame::alloc_run(pages, crate::frame::FRAME_SIZE) else {
        BUF_OOM.store(true, Ordering::Relaxed);
        return if pa != 0 {
            Some((crate::mem::virt_of(pa as u64).cast::<u32>(), cap))
        } else {
            None
        };
    };
    let new_cap = pages * (crate::frame::FRAME_SIZE / 4);
    let old_pages = BUF_PAGES.load(Ordering::Relaxed);
    if pa != 0 {
        let copy_px = cap.min(new_cap);
        // SAFETY: both runs are distinct, page-aligned frame allocations mapped by `mem::virt_of`.
        unsafe {
            core::ptr::copy_nonoverlapping(
                crate::mem::virt_of(pa as u64).cast::<u32>(),
                crate::mem::virt_of(new_pa as u64).cast::<u32>(),
                copy_px,
            );
        }
        crate::frame::free_run(pa, old_pages);
    }
    BUF_PA.store(new_pa, Ordering::Relaxed);
    BUF_PAGES.store(pages, Ordering::Relaxed);
    BUF_CAP_PIXELS.store(new_cap, Ordering::Relaxed);
    BUF_OOM.store(false, Ordering::Relaxed);
    Some((crate::mem::virt_of(new_pa as u64).cast::<u32>(), new_cap))
}

/// Before a screen is attached (or with none) the canvas is the console's size.
static WIDTH: AtomicUsize = AtomicUsize::new(crate::framebuffer::WIDTH);
static HEIGHT: AtomicUsize = AtomicUsize::new(crate::framebuffer::HEIGHT);
static SCALE: AtomicUsize = AtomicUsize::new(1);
/// The desk's own scale S in quarters (afriui.md section 29): 4 is 1x (today's drawing: the canvas is the logical
/// size, copied in SCALE x SCALE blocks), 5 to 8 are 1.25x to 2x at the screen's own pixels (SCALE 1). The desk lays
/// out in logical pixels; its drawing primitives turn each logical edge into a physical one, ceil(v * Q / 4).
static Q: AtomicUsize = AtomicUsize::new(4);
/// The screen's mode, kept so `screen ui N` can lay the canvas out again.
static SCREEN_W: AtomicUsize = AtomicUsize::new(0);
static SCREEN_H: AtomicUsize = AtomicUsize::new(0);

/// The narrowest desk a phone held upright lays out (the touch profile on a screen taller than wide; the architect,
/// 22 Nov): 360 logical px wide, the width common phones report. Landscape and the pointer profile keep the 640x480
/// the desktop was designed at. desk.rs names the same width MIN_LOGICAL_W.
pub const MIN_PORTRAIT_W: usize = 360;
/// The automatic scale in portrait keeps at least this height too (a 1080x2400 phone gets 3x, 360x800).
const AUTO_PORTRAIT_H: usize = 640;
/// The touch profile is on (desk.rs `set_touch`): with a screen taller than wide, the floor is MIN_PORTRAIT_W.
static NARROW: AtomicBool = AtomicBool::new(false);
/// The last layout asked for, so a change of input profile can lay the canvas out again: the blocks scale (0 =
/// automatic) and the native scale in quarters (0 = blocks).
static REQ_S: AtomicUsize = AtomicUsize::new(0);
static REQ_Q: AtomicUsize = AtomicUsize::new(0);

/// A phone held upright: the touch profile on a screen taller than wide.
fn portrait(sw: usize, sh: usize) -> bool {
    NARROW.load(Ordering::Relaxed) && sh > sw
}

/// The narrowest logical width for this screen.
fn min_w(sw: usize, sh: usize) -> usize {
    if portrait(sw, sh) {
        MIN_PORTRAIT_W
    } else {
        crate::framebuffer::WIDTH
    }
}

/// The scale the screen's size calls for (section 13); upright, the largest that keeps 360x640 logical px.
pub fn auto_scale(sw: usize, sh: usize) -> usize {
    if portrait(sw, sh) {
        return (sw / MIN_PORTRAIT_W).min(sh / AUTO_PORTRAIT_H).clamp(1, 4);
    }
    (sw / 800).min(sh / 500).clamp(1, 4)
}

/// Lay the canvas out for a screen of sw x sh pixels at UI scale `s` (0 = automatic).
pub fn setup(sw: usize, sh: usize, s: usize) {
    REQ_S.store(s, Ordering::Relaxed);
    REQ_Q.store(0, Ordering::Relaxed);
    lay(sw, sh, s);
}

fn lay(sw: usize, sh: usize, s: usize) {
    let s = if s == 0 { auto_scale(sw, sh) } else { s.clamp(1, 4) };
    // never narrower than the floor (640x480, or 360 wide upright): a smaller screen gets a smaller scale instead
    let (fw, fh) = (min_w(sw, sh), crate::framebuffer::HEIGHT);
    let mut s = s;
    while s > 1 && (sw / s < fw || sh / s < fh) {
        s -= 1;
    }
    SCREEN_W.store(sw, Ordering::Relaxed);
    SCREEN_H.store(sh, Ordering::Relaxed);
    SCALE.store(s, Ordering::Relaxed);
    Q.store(4, Ordering::Relaxed);
    WIDTH.store((sw / s).clamp(fw, MAX_W), Ordering::Relaxed);
    HEIGHT.store((sh / s).clamp(fh, MAX_H), Ordering::Relaxed);
}

/// The input profile changed (desk.rs `set_touch`): lay the canvas out again with the last request, so an upright
/// screen gets (or leaves) its narrow floor. True when the desk's logical size or scale changed.
pub fn set_narrow(on: bool) -> bool {
    if NARROW.swap(on, Ordering::Relaxed) == on {
        return false;
    }
    let (sw, sh) = (SCREEN_W.load(Ordering::Relaxed), SCREEN_H.load(Ordering::Relaxed));
    if sw == 0 {
        return false;
    }
    let before = (logical_w(), logical_h(), SCALE.load(Ordering::Relaxed), q());
    match REQ_Q.load(Ordering::Relaxed) {
        0 => lay(sw, sh, REQ_S.load(Ordering::Relaxed)),
        q => {
            set_native(q);
        }
    }
    before != (logical_w(), logical_h(), SCALE.load(Ordering::Relaxed), q())
}

/// The canvas at the screen's own pixels with the desk at scale q / 4 (section 29; q is clamped to 4..8, and lowered
/// until the desk keeps at least its floor: 640x480 logical pixels, or 360 wide upright). False with no screen.
pub fn set_native(q: usize) -> bool {
    let (sw, sh) = (SCREEN_W.load(Ordering::Relaxed), SCREEN_H.load(Ordering::Relaxed));
    if sw == 0 {
        return false;
    }
    REQ_Q.store(q, Ordering::Relaxed);
    lay(sw, sh, 1);
    let (w, h) = (width(), height());
    let mut q = q.clamp(4, 8);
    while q > 4 && (w * 4 / q < min_w(sw, sh) || h * 4 / q < crate::framebuffer::HEIGHT) {
        q -= 1;
    }
    Q.store(q, Ordering::Relaxed);
    true
}

/// The desk's scale in quarters (4 = 1x).
pub fn q() -> usize {
    Q.load(Ordering::Relaxed)
}
/// The desk's size in logical pixels: the canvas over the scale, rounded up so the layout covers every pixel.
pub fn logical_w() -> usize {
    (width() * 4).div_ceil(q())
}
pub fn logical_h() -> usize {
    (height() * 4).div_ceil(q())
}
/// A logical coordinate's first physical pixel, ceil(v * Q / 4) (the one rounding rule).
pub fn to_phys(v: usize) -> usize {
    (v * q()).div_ceil(4)
}

/// `screen ui N`: a new UI scale for the attached screen (1..4, or 0 for automatic).
pub fn set_scale(s: usize) -> bool {
    let (sw, sh) = (SCREEN_W.load(Ordering::Relaxed), SCREEN_H.load(Ordering::Relaxed));
    if sw == 0 {
        return false;
    }
    setup(sw, sh, s);
    true
}

pub fn width() -> usize {
    WIDTH.load(Ordering::Relaxed)
}
pub fn height() -> usize {
    HEIGHT.load(Ordering::Relaxed)
}
pub fn scale() -> usize {
    SCALE.load(Ordering::Relaxed)
}

/// The canvas pixels, `width()` to a row (allocated on first use; falls back to a 1-page
/// scratch buffer on OOM so the returned pointer is never null).
pub fn pixels() -> *const u32 {
    match ensure_buf() {
        Some((p, _)) => p as *const u32,
        None => addr_of_mut!(SCRATCH) as *const u32,
    }
}

/// Allocated capacity of the active canvas buffer in pixels (`0` if backed only by the fallback page).
pub fn cap_pixels() -> usize {
    match ensure_buf() {
        Some((_, cap)) => cap,
        None => 0,
    }
}

/// The rows drawn since the screen last copied the canvas, as up to NSPAN separate spans
/// [top, bottom) (architect's notes, 10 Nov 2026: copy only what changed; N4: boxes far apart
/// must not copy every row between them). Spans that overlap or nearly touch merge; a span
/// past NSPAN merges into the one nearest it. Mainline only (the desktop draws, then copies).
pub const NSPAN: usize = 8;
pub const NRECT: usize = 16;
static mut RECTS: [(usize, usize, usize, usize); NRECT] = [(0, 0, 0, 0); NRECT];
static mut NRECTS: usize = 0;

/// Active desktop pointer shape (0 = Arrow, 1 = ResizeH, 2 = ResizeV, 3 = ResizeDiag).
static CURSOR_KIND: AtomicU8 = AtomicU8::new(0);

/// Sets the active pointer cursor glyph kind.
pub fn set_cursor_kind(kind: u8) {
    CURSOR_KIND.store(kind.min(3), Ordering::Relaxed);
}

/// Returns the active pointer cursor glyph kind.
pub fn cursor_kind() -> u8 {
    CURSOR_KIND.load(Ordering::Relaxed)
}

/// Static scratch buffers for separable integer 7x7 interior glass blur (PC canvas only, mainline only).
static mut BLUR_ROW: [u32; MAX_W] = [0; MAX_W];
static mut BLUR_COL: [u32; MAX_H] = [0; MAX_H];
static mut BLUR_SPAN: [(u16, u16); MAX_H] = [(0, 0); MAX_H];

/// Records physical pixel rectangle [x0..x1) x [y0..y1) into up to NRECT coalesced 2D damage boxes.
fn add_rect(x0: usize, y0: usize, x1: usize, y1: usize) {
    if x0 >= x1 || y0 >= y1 {
        return;
    }
    // SAFETY: mainline only (canvas drawing runs outside interrupts).
    unsafe {
        let r = &mut *addr_of_mut!(RECTS);
        let (mut ax0, mut ay0, mut ax1, mut ay1) = (x0, y0, x1, y1);
        let mut k = 0;
        while k < NRECTS {
            let (bx0, by0, bx1, by1) = r[k];
            if ax0 <= bx1 + 4 && bx0 <= ax1 + 4 && ay0 <= by1 + 4 && by0 <= ay1 + 4 {
                ax0 = ax0.min(bx0);
                ay0 = ay0.min(by0);
                ax1 = ax1.max(bx1);
                ay1 = ay1.max(by1);
                NRECTS -= 1;
                r[k] = r[NRECTS];
                k = 0;
                continue;
            }
            k += 1;
        }
        if NRECTS < NRECT {
            r[NRECTS] = (ax0, ay0, ax1, ay1);
            NRECTS += 1;
            return;
        }
        let area = |x0: usize, y0: usize, x1: usize, y1: usize| (x1 - x0).saturating_mul(y1 - y0);
        let mut best = 0usize;
        let mut best_growth = usize::MAX;
        for (idx, &(bx0, by0, bx1, by1)) in r[..NRECTS].iter().enumerate() {
            let ux0 = bx0.min(ax0);
            let uy0 = by0.min(ay0);
            let ux1 = bx1.max(ax1);
            let uy1 = by1.max(ay1);
            let growth = area(ux0, uy0, ux1, uy1).saturating_sub(area(bx0, by0, bx1, by1));
            if growth < best_growth {
                best_growth = growth;
                best = idx;
            }
        }
        let b = &mut r[best];
        *b = (b.0.min(ax0), b.1.min(ay0), b.2.max(ax1), b.3.max(ay1));
    }
}

/// Drains up to NRECT coalesced 2D damage rectangles in physical canvas coordinates.
pub fn take_damage_rects(out: &mut [(usize, usize, usize, usize); NRECT]) -> usize {
    let (cw, ch) = (width(), height());
    // SAFETY: mainline only.
    unsafe {
        let n = core::mem::replace(&mut *addr_of_mut!(NRECTS), 0);
        let r = &*core::ptr::addr_of!(RECTS);
        let mut m = 0;
        for &(x0, y0, x1, y1) in r[..n].iter() {
            let cx0 = x0.min(cw);
            let cy0 = y0.min(ch);
            let cx1 = x1.min(cw);
            let cy1 = y1.min(ch);
            if cx1 > cx0 && cy1 > cy0 {
                out[m] = (cx0, cy0, cx1, cy1);
                m += 1;
            }
        }
        m
    }
}

/// The rows drawn since the last call: fills `out` with up to NSPAN spans, returns how many.
#[allow(dead_code)]
pub fn take_damage(out: &mut [(usize, usize); NSPAN]) -> usize {
    let mut rects = [(0, 0, 0, 0); NRECT];
    let n = take_damage_rects(&mut rects);
    let mut spans = [(0usize, 0usize); NSPAN];
    let mut ns = 0usize;
    for &(_, y0, _, y1) in rects[..n].iter() {
        let (mut a, mut b) = (y0, y1);
        let mut k = 0;
        while k < ns {
            let (t, u) = spans[k];
            if a <= u + 4 && t <= b + 4 {
                a = a.min(t);
                b = b.max(u);
                ns -= 1;
                spans[k] = spans[ns];
                k = 0;
                continue;
            }
            k += 1;
        }
        if ns < NSPAN {
            spans[ns] = (a, b);
            ns += 1;
        } else {
            let gap = |t: usize, u: usize| if b < t { t - b } else { a.saturating_sub(u) };
            let best = (1..ns).min_by_key(|&i| gap(spans[i].0, spans[i].1)).unwrap_or(0);
            spans[best] = (spans[best].0.min(a), spans[best].1.max(b));
        }
    }
    out[..ns].copy_from_slice(&spans[..ns]);
    ns
}

/// Applies a separable integer 7x7 interior box blur across the masked panel rows inside `[gx..gx+gw, gy..gy+gh]`.
/// Read samples clamp strictly to each row/column span inside the panel, and writes stay inside `clip`.
pub fn blur_panel_spans(
    gx: usize,
    gy: usize,
    gw: usize,
    gh: usize,
    clip: (usize, usize, usize, usize),
    span_fn: &dyn Fn(usize) -> (usize, usize),
) {
    let (cw, ch) = (width().min(MAX_W), height().min(MAX_H));
    let (px0, py0) = (gx.min(cw), gy.min(ch));
    let (px1, py1) = (gx.saturating_add(gw).min(cw), gy.saturating_add(gh).min(ch));
    if px0 >= px1 || py0 >= py1 {
        return;
    }
    let (dx0, dy0, dx1, dy1) = (clip.0.max(px0), clip.1.max(py0), clip.2.min(px1), clip.3.min(py1));
    if dx0 >= dx1 || dy0 >= dy1 {
        return;
    }
    let Some((p, cap)) = ensure_buf() else {
        return;
    };
    if ch.saturating_mul(width()) > cap {
        return;
    }
    let stride = width();
    // SAFETY: mainline only; all row/col indices stay strictly inside `[px0..px1, py0..py1] <= [cw, ch]` and scratch fits MAX_W/MAX_H.
    unsafe {
        let buf = core::slice::from_raw_parts_mut(p, cap);
        let row_tmp = &mut *addr_of_mut!(BLUR_ROW);
        let col_tmp = &mut *addr_of_mut!(BLUR_COL);
        let spans = &mut *addr_of_mut!(BLUR_SPAN);
        let pan_h = py1 - py0;

        // Pass 1: horizontal R=3 box blur along `[dx0..dx1)` rows only so halo rows outside `[dy0..dy1)` stay raw.
        let mut y = py0;
        while y < py1 {
            let (rx0, rx1) = span_fn(y - gy);
            let mut xl = if rx0 > px0 { rx0 } else { px0 };
            if xl > px1 {
                xl = px1;
            }
            let mut xr = if rx1 > xl { rx1 } else { xl };
            if xr > px1 {
                xr = px1;
            }
            spans[y - py0] = (xl as u16, xr as u16);
            if xr <= xl || y < dy0 || y >= dy1 {
                y += 1;
                continue;
            }
            let base = y * stride;
            let last = xr - 1;
            let s0 = buf[base + xl];
            let mut sr = ((s0 >> 16) & 0xFF) * 4;
            let mut sg = ((s0 >> 8) & 0xFF) * 4;
            let mut sb = (s0 & 0xFF) * 4;
            let mut d = 1usize;
            while d <= 3 {
                let cx = if xl + d < last { xl + d } else { last };
                let s = buf[base + cx];
                sr += (s >> 16) & 0xFF;
                sg += (s >> 8) & 0xFF;
                sb += s & 0xFF;
                d += 1;
            }
            let mut x = xl;
            while x < xr {
                row_tmp[x] = (((sr * 9363) >> 16) << 16) | (((sg * 9363) >> 16) << 8) | ((sb * 9363) >> 16);
                if x + 1 < xr {
                    let out_x = if x >= xl + 3 { x - 3 } else { xl };
                    let in_x = if x + 4 < last { x + 4 } else { last };
                    let out_p = buf[base + out_x];
                    let in_p = buf[base + in_x];
                    sr = sr + ((in_p >> 16) & 0xFF) - ((out_p >> 16) & 0xFF);
                    sg = sg + ((in_p >> 8) & 0xFF) - ((out_p >> 8) & 0xFF);
                    sb = sb + (in_p & 0xFF) - (out_p & 0xFF);
                }
                x += 1;
            }
            let wx0 = if xl > dx0 { xl } else { dx0 };
            let wx1 = if xr < dx1 { xr } else { dx1 };
            if wx1 > wx0 {
                buf[base + wx0..base + wx1].copy_from_slice(&row_tmp[wx0..wx1]);
            }
            y += 1;
        }

        // Pass 2: vertical R=3 box blur along each column `x` inside contiguous `[yt..yb)` interior segments.
        let mut x = dx0;
        while x < dx1 {
            let mut y = 0usize;
            while y < pan_h {
                let (xl, xr) = (spans[y].0 as usize, spans[y].1 as usize);
                if x < xl || x >= xr {
                    y += 1;
                    continue;
                }
                let seg_start = py0 + y;
                while y < pan_h && (spans[y].0 as usize) <= x && x < (spans[y].1 as usize) {
                    y += 1;
                }
                let seg_end = py0 + y;
                let wy0 = if seg_start > dy0 { seg_start } else { dy0 };
                let wy1 = if seg_end < dy1 { seg_end } else { dy1 };
                if wy1 <= wy0 {
                    continue;
                }
                let last_y = seg_end - 1;
                if seg_start >= dy0 && seg_end <= dy1 {
                    let s0 = buf[seg_start * stride + x];
                    let mut sr = ((s0 >> 16) & 0xFF) * 4;
                    let mut sg = ((s0 >> 8) & 0xFF) * 4;
                    let mut sb = (s0 & 0xFF) * 4;
                    let mut d = 1usize;
                    while d <= 3 {
                        let sy = if seg_start + d < last_y { seg_start + d } else { last_y };
                        let s = buf[sy * stride + x];
                        sr += (s >> 16) & 0xFF;
                        sg += (s >> 8) & 0xFF;
                        sb += s & 0xFF;
                        d += 1;
                    }
                    let mut yy = seg_start;
                    while yy < seg_end {
                        col_tmp[yy] = (((sr * 9363) >> 16) << 16) | (((sg * 9363) >> 16) << 8) | ((sb * 9363) >> 16);
                        if yy + 1 < seg_end {
                            let oy = if yy >= seg_start + 3 { yy - 3 } else { seg_start };
                            let iy = if yy + 4 < last_y { yy + 4 } else { last_y };
                            let out_p = buf[oy * stride + x];
                            let in_p = buf[iy * stride + x];
                            sr = sr + ((in_p >> 16) & 0xFF) - ((out_p >> 16) & 0xFF);
                            sg = sg + ((in_p >> 8) & 0xFF) - ((out_p >> 8) & 0xFF);
                            sb = sb + (in_p & 0xFF) - (out_p & 0xFF);
                        }
                        yy += 1;
                    }
                } else {
                    let s0 = sample_v_rgb(buf, spans, stride, x, py0, dy0, dy1, seg_start, last_y, seg_start as isize);
                    let mut sr = s0.0 * 4;
                    let mut sg = s0.1 * 4;
                    let mut sb = s0.2 * 4;
                    let mut d = 1isize;
                    while d <= 3 {
                        let s = sample_v_rgb(buf, spans, stride, x, py0, dy0, dy1, seg_start, last_y, seg_start as isize + d);
                        sr += s.0;
                        sg += s.1;
                        sb += s.2;
                        d += 1;
                    }
                    let mut yy = seg_start;
                    while yy < seg_end {
                        col_tmp[yy] = (((sr * 9363) >> 16) << 16) | (((sg * 9363) >> 16) << 8) | ((sb * 9363) >> 16);
                        if yy + 1 < seg_end {
                            let out_p = sample_v_rgb(buf, spans, stride, x, py0, dy0, dy1, seg_start, last_y, yy as isize - 3);
                            let in_p = sample_v_rgb(buf, spans, stride, x, py0, dy0, dy1, seg_start, last_y, yy as isize + 4);
                            sr = sr + in_p.0 - out_p.0;
                            sg = sg + in_p.1 - out_p.1;
                            sb = sb + in_p.2 - out_p.2;
                        }
                        yy += 1;
                    }
                }
                let mut yy = wy0;
                while yy < wy1 {
                    buf[yy * stride + x] = col_tmp[yy];
                    yy += 1;
                }
            }
            x += 1;
        }
    }
    add_rect(dx0, dy0, dx1, dy1);
}

#[inline(always)]
#[allow(clippy::too_many_arguments)]
fn sample_v_rgb(
    buf: &[u32],
    spans: &[(u16, u16)],
    stride: usize,
    x: usize,
    py0: usize,
    dy0: usize,
    dy1: usize,
    seg_start: usize,
    last_y: usize,
    yy: isize,
) -> (u32, u32, u32) {
    let cy = if yy < seg_start as isize { seg_start } else if yy > last_y as isize { last_y } else { yy as usize };
    if cy >= dy0 && cy < dy1 {
        let px = buf[cy * stride + x];
        return ((px >> 16) & 0xFF, (px >> 8) & 0xFF, px & 0xFF);
    }
    let (sxl, sxr) = (spans[cy - py0].0 as usize, spans[cy - py0].1 as usize);
    let slast = sxr.saturating_sub(1);
    let base = cy * stride;
    let (mut sr, mut sg, mut sb) = (0u32, 0u32, 0u32);
    for d in -3isize..=3 {
        let cx = if (x as isize + d) < sxl as isize {
            sxl
        } else if (x as isize + d) > slast as isize {
            slast
        } else {
            (x as isize + d) as usize
        };
        let px = buf[base + cx];
        sr += (px >> 16) & 0xFF;
        sg += (px >> 8) & 0xFF;
        sb += px & 0xFF;
    }
    ((sr * 9363) >> 16, (sg * 9363) >> 16, (sb * 9363) >> 16)
}

/// Fill a rectangle, clipped to the canvas. Mainline only (the desktop draws outside interrupts).
pub fn fill_rect(x0: usize, y0: usize, w: usize, h: usize, rgb: u32) {
    let (cw, ch) = (width(), height());
    let (x1, y1) = (x0.saturating_add(w).min(cw), y0.saturating_add(h).min(ch));
    if x0 >= x1 || y0 >= y1 {
        return;
    }
    let Some((p, cap)) = ensure_buf() else {
        return;
    };
    if ch.saturating_mul(cw) > cap {
        return;
    }
    add_rect(x0, y0, x1, y1);
    // SAFETY: indices are inside width() x height() <= cap; single writer (mainline).
    unsafe {
        if x0 == 0 && x1 == cw {
            core::slice::from_raw_parts_mut(p.add(y0 * cw), (y1 - y0) * cw).fill(rgb);
        } else {
            let span = x1 - x0;
            let mut y = y0;
            while y < y1 {
                core::slice::from_raw_parts_mut(p.add(y * cw + x0), span).fill(rgb);
                y += 1;
            }
        }
    }
}

/// Text coverage mixed into the canvas (afriui.md section 26), clipped to it. Mainline only.
pub fn blend(x0: usize, y0: usize, w: usize, h: usize, a: &[u8], astride: usize, rgb: u32, gamma: &[u8; 256]) {
    let (cw, ch) = (width(), height());
    let (w, h) = (w.min(cw.saturating_sub(x0)), h.min(ch.saturating_sub(y0)));
    if w == 0 || h == 0 {
        return;
    }
    let Some((p, cap)) = ensure_buf() else {
        return;
    };
    if ch.saturating_mul(cw) > cap {
        return;
    }
    add_rect(x0, y0, x0 + w, y0 + h);
    // SAFETY: `p` covers `cap >= cw * ch` pixels; single writer (mainline).
    let buf = unsafe { core::slice::from_raw_parts_mut(p, cap) };
    crate::framebuffer::blend_into(buf, cw, x0, y0, w, h, a, astride, rgb, gamma);
}

/// Black at alphas over the canvas (soft shadows, afriui.md section 30), clipped to it. Mainline only.
pub fn shade(x0: usize, y0: usize, w: usize, h: usize, a: &[u8], astride: usize) {
    let (cw, ch) = (width(), height());
    let (w, h) = (w.min(cw.saturating_sub(x0)), h.min(ch.saturating_sub(y0)));
    if w == 0 || h == 0 {
        return;
    }
    let Some((p, cap)) = ensure_buf() else {
        return;
    };
    if ch.saturating_mul(cw) > cap {
        return;
    }
    add_rect(x0, y0, x0 + w, y0 + h);
    // SAFETY: `p` covers `cap >= cw * ch` pixels; single writer (mainline).
    let buf = unsafe { core::slice::from_raw_parts_mut(p, cap) };
    crate::framebuffer::shade_into(buf, cw, x0, y0, w, h, a, astride);
}

/// Black at one alpha over a block of the canvas, clipped to it. Mainline only.
pub fn shade_const(x0: usize, y0: usize, w: usize, h: usize, al: u32) {
    let (cw, ch) = (width(), height());
    let (w, h) = (w.min(cw.saturating_sub(x0)), h.min(ch.saturating_sub(y0)));
    if w == 0 || h == 0 {
        return;
    }
    let Some((p, cap)) = ensure_buf() else {
        return;
    };
    if ch.saturating_mul(cw) > cap {
        return;
    }
    add_rect(x0, y0, x0 + w, y0 + h);
    // SAFETY: `p` covers `cap >= cw * ch` pixels; single writer (mainline).
    let buf = unsafe { core::slice::from_raw_parts_mut(p, cap) };
    crate::framebuffer::shade_const_into(buf, cw, x0, y0, w, h, al);
}

/// One edge pixel mixed into the canvas. Mainline only.
pub fn mix(x: usize, y: usize, rgb: u32, al: u32) {
    let (cw, ch) = (width(), height());
    if x < cw && y < ch {
        let Some((p, cap)) = ensure_buf() else {
            return;
        };
        if ch.saturating_mul(cw) > cap {
            return;
        }
        add_rect(x, y, x + 1, y + 1);
        // SAFETY: `p` covers `cap >= cw * ch` pixels; single writer (mainline).
        let buf = unsafe { core::slice::from_raw_parts_mut(p, cap) };
        crate::framebuffer::mix_into(buf, y * cw + x, rgb, al);
    }
}

// The desktop's whole boundary to the screen (docs/design/afriui-phone-plan.md, step P1): the
// Sovereign model and paint call only `crate::canvas::*`, so the phone can give them its own
// canvas (P2) without either naming a PC module.

/// Something was drawn: the screen copies it at the next flush.
pub fn mark() {
    crate::screen::mark();
}

/// Copy what changed to the screen (mainline, from desk::idle).
pub fn flush() {
    crate::screen::flush();
}

/// (last, worst) copy to the screen in microseconds, the copy count, and the rows the last
/// copy moved (`desk perf`).
pub fn copy_perf() -> (u64, u64, u64, u64) {
    crate::screen::copy_perf()
}

/// Cumulative canvas pixels copied to GOP (`desk cursor` / `pc-compositor`).
pub fn copy_pixels() -> u64 {
    crate::screen::copy_pixels()
}
