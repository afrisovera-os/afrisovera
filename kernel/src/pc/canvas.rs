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
use core::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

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
static mut SPANS: [(usize, usize); NSPAN] = [(0, 0); NSPAN];
static mut NSPANS: usize = 0;

/// Rows y0..y1 were drawn.
fn add_span(y0: usize, y1: usize) {
    // SAFETY: mainline only.
    unsafe {
        let s = &mut *core::ptr::addr_of_mut!(SPANS);
        let (mut a, mut b) = (y0, y1);
        // fold in every span this one overlaps or nearly touches (4 rows), as often as it grows
        let mut k = 0;
        while k < NSPANS {
            let (t, u) = s[k];
            if a <= u + 4 && t <= b + 4 {
                a = a.min(t);
                b = b.max(u);
                NSPANS -= 1;
                s[k] = s[NSPANS];
                k = 0;
                continue;
            }
            k += 1;
        }
        if NSPANS < NSPAN {
            s[NSPANS] = (a, b);
            NSPANS += 1;
            return;
        }
        // full: join the nearest span
        let gap = |t: usize, u: usize| if b < t { t - b } else { a.saturating_sub(u) };
        let mut best = 0;
        for k in 1..NSPANS {
            if gap(s[k].0, s[k].1) < gap(s[best].0, s[best].1) {
                best = k;
            }
        }
        s[best] = (s[best].0.min(a), s[best].1.max(b));
    }
}

/// The rows drawn since the last call: fills `out` with up to NSPAN spans, returns how many
/// (screen.rs copies just those).
pub fn take_damage(out: &mut [(usize, usize); NSPAN]) -> usize {
    let h = height();
    // SAFETY: mainline only.
    unsafe {
        let n = core::mem::replace(&mut *core::ptr::addr_of_mut!(NSPANS), 0);
        for (k, o) in out.iter_mut().enumerate().take(n) {
            let (t, u) = (*core::ptr::addr_of!(SPANS))[k];
            *o = (t.min(h), u.min(h));
        }
        n
    }
}

/// Fill a rectangle, clipped to the canvas. Mainline only (the desktop draws outside interrupts).
pub fn fill_rect(x0: usize, y0: usize, w: usize, h: usize, rgb: u32) {
    let (cw, ch) = (width(), height());
    let (x1, y1) = ((x0 + w).min(cw), (y0 + h).min(ch));
    if x0 >= x1 || y0 >= y1 {
        return;
    }
    let Some((p, cap)) = ensure_buf() else {
        return;
    };
    if ch.saturating_mul(cw) > cap {
        return;
    }
    add_span(y0, y1);
    // SAFETY: indices are inside width() x height() <= cap; single writer (mainline).
    unsafe {
        for y in y0..y1 {
            core::slice::from_raw_parts_mut(p.add(y * cw + x0), x1 - x0).fill(rgb);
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
    add_span(y0, y0 + h);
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
    add_span(y0, y0 + h);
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
    add_span(y0, y0 + h);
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
        add_span(y, y + 1);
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

/// (last, worst) copy to the screen in microseconds, and the copy count (`desk perf`).
/// (last, worst) copy to the screen in microseconds, the copy count, and the rows the last
/// copy moved (`desk perf`).
pub fn copy_perf() -> (u64, u64, u64, u64) {
    crate::screen::copy_perf()
}
