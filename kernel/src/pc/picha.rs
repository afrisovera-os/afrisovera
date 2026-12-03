//! Picha: native image viewer & lightweight pixel editor on the PC (W17-D).
//!
//! Zero static `.bss` pixel buffers: allocates canvas pages lazily from `frame::alloc_run` on
//! `open`/`new` and frees every page back on `close` (`frame::free_run`).
//! Reuses `kernel/src/dira/img.rs` directly via `#[path]` for PNG/JPEG decoding and
//! `desk::png_enc` for capped lossless PNG export (`<= 16_384` B for `vfs::write_full`).

extern crate alloc;

#[allow(dead_code)]
#[path = "../dira/img.rs"]
mod img;

use core::sync::atomic::{AtomicBool, AtomicU16, AtomicU64, AtomicU8, AtomicUsize, Ordering};

pub const MAX_PICHA_W: usize = 512;
pub const MAX_PICHA_H: usize = 512;
const MAX_PREVIEW_W: usize = 160;
const MAX_PREVIEW_H: usize = 120;

pub const PALETTE: [u32; 8] = [
    0xF2_EA_DC, // 0: Shea White
    0x10_0C_0A, // 1: Night Black
    0xF2_C1_4E, // 2: Gold
    0xC1_12_1F, // 3: Crimson
    0x2E_9E_6A, // 4: Malachite Green
    0x34_50_8F, // 5: Adire Indigo
    0xD0_8A_2E, // 6: Ochre
    0x2A_9D_8F, // 7: Teal
];

static OPEN: AtomicBool = AtomicBool::new(false);
static PA: AtomicUsize = AtomicUsize::new(0);
static PAGES: AtomicUsize = AtomicUsize::new(0);
static CAP_PX: AtomicUsize = AtomicUsize::new(0);
static WIDTH: AtomicUsize = AtomicUsize::new(0);
static HEIGHT: AtomicUsize = AtomicUsize::new(0);
static UNDO_PA: AtomicUsize = AtomicUsize::new(0);
static UNDO_PAGES: AtomicUsize = AtomicUsize::new(0);
static UNDO_W: AtomicUsize = AtomicUsize::new(0);
static UNDO_H: AtomicUsize = AtomicUsize::new(0);
static ZOOM: AtomicU8 = AtomicU8::new(1);
static PREV_PA: AtomicUsize = AtomicUsize::new(0);
static PREV_PAGES: AtomicUsize = AtomicUsize::new(0);
static PREV_W: AtomicUsize = AtomicUsize::new(0);
static PREV_H: AtomicUsize = AtomicUsize::new(0);
static PREV_SRC_W: AtomicUsize = AtomicUsize::new(0);
static PREV_SRC_H: AtomicUsize = AtomicUsize::new(0);
static PREV_SLOT: AtomicUsize = AtomicUsize::new(usize::MAX);
static PREV_SIZE: AtomicUsize = AtomicUsize::new(0);
static PREV_HASH: AtomicU64 = AtomicU64::new(0);
static PREV_FAIL: AtomicBool = AtomicBool::new(false);
static TOOL: AtomicU8 = AtomicU8::new(0); // 0=Brush, 1=Box, 2=Redact
static COLOR: AtomicU8 = AtomicU8::new(2); // Gold default
static GEN: AtomicU16 = AtomicU16::new(0);
static mut NAME: [u8; 32] = *b"picha-out.png\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0";
static NAME_LEN: AtomicUsize = AtomicUsize::new(13);

fn touch() {
    GEN.fetch_add(1, Ordering::Relaxed);
}

fn set_name(name: &str) {
    let b = name.as_bytes();
    let n = b.len().min(32);
    // SAFETY: single-core mainline access only.
    unsafe {
        let dst = &mut *core::ptr::addr_of_mut!(NAME);
        dst.fill(0);
        dst[..n].copy_from_slice(&b[..n]);
    }
    NAME_LEN.store(n, Ordering::Relaxed);
}

pub fn current_name() -> &'static str {
    let n = NAME_LEN.load(Ordering::Relaxed).min(32);
    // SAFETY: single-core mainline access only.
    let s = unsafe { &(&*core::ptr::addr_of!(NAME))[..n] };
    core::str::from_utf8(s).unwrap_or("picha-out.png")
}

fn free_undo() {
    let pa = UNDO_PA.swap(0, Ordering::Relaxed);
    let pages = UNDO_PAGES.swap(0, Ordering::Relaxed);
    if pa != 0 && pages > 0 {
        crate::frame::free_run(pa, pages);
    }
    UNDO_W.store(0, Ordering::Relaxed);
    UNDO_H.store(0, Ordering::Relaxed);
}

fn free_buf() {
    free_undo();
    let pa = PA.swap(0, Ordering::Relaxed);
    let pages = PAGES.swap(0, Ordering::Relaxed);
    if pa != 0 && pages > 0 {
        crate::frame::free_run(pa, pages);
    }
    CAP_PX.store(0, Ordering::Relaxed);
    WIDTH.store(0, Ordering::Relaxed);
    HEIGHT.store(0, Ordering::Relaxed);
    ZOOM.store(1, Ordering::Relaxed);
}

fn fnv1a64(data: &[u8]) -> u64 {
    let mut h = 0xCBF2_9CE4_8422_2325u64;
    for &b in data {
        h ^= b as u64;
        h = h.wrapping_mul(0x0100_0000_01B3);
    }
    h
}

/// Free any cached Files inline thumbnail preview buffer.
pub fn preview_clear() {
    let pa = PREV_PA.swap(0, Ordering::Relaxed);
    let pages = PREV_PAGES.swap(0, Ordering::Relaxed);
    if pa != 0 && pages > 0 {
        crate::frame::free_run(pa, pages);
    }
    PREV_W.store(0, Ordering::Relaxed);
    PREV_H.store(0, Ordering::Relaxed);
    PREV_SRC_W.store(0, Ordering::Relaxed);
    PREV_SRC_H.store(0, Ordering::Relaxed);
    PREV_SLOT.store(usize::MAX, Ordering::Relaxed);
    PREV_SIZE.store(0, Ordering::Relaxed);
    PREV_HASH.store(0, Ordering::Relaxed);
    PREV_FAIL.store(false, Ordering::Relaxed);
}

/// Decode and cache a downsampled thumbnail (`<= 160x120`) for Files Quick-Look preview.
pub fn preview_for(slot: usize, data: &[u8]) -> Option<(&'static [u32], usize, usize, usize, usize)> {
    let hash = fnv1a64(data);
    if PREV_SLOT.load(Ordering::Relaxed) == slot
        && PREV_SIZE.load(Ordering::Relaxed) == data.len()
        && PREV_HASH.load(Ordering::Relaxed) == hash
    {
        if PREV_FAIL.load(Ordering::Relaxed) {
            return None;
        }
        let pa = PREV_PA.load(Ordering::Relaxed);
        let w = PREV_W.load(Ordering::Relaxed);
        let h = PREV_H.load(Ordering::Relaxed);
        let sw = PREV_SRC_W.load(Ordering::Relaxed);
        let sh = PREV_SRC_H.load(Ordering::Relaxed);
        if pa != 0 && w > 0 && h > 0 {
            let ptr = crate::mem::virt_of(pa as u64).cast::<u32>();
            // SAFETY: `pa` holds valid allocated frames covering `w * h` u32 pixels.
            let slice = unsafe { core::slice::from_raw_parts(ptr, w * h) };
            return Some((slice, w, h, sw, sh));
        }
    }
    preview_clear();
    PREV_SLOT.store(slot, Ordering::Relaxed);
    PREV_SIZE.store(data.len(), Ordering::Relaxed);
    PREV_HASH.store(hash, Ordering::Relaxed);
    let Ok(dec) = img::decode(data) else {
        PREV_FAIL.store(true, Ordering::Relaxed);
        return None;
    };
    let sw = dec.width as usize;
    let sh = dec.height as usize;
    if sw == 0 || sh == 0 || dec.rgbx.len() < sw * sh {
        PREV_FAIL.store(true, Ordering::Relaxed);
        return None;
    }
    let step = sw.div_ceil(MAX_PREVIEW_W).max(sh.div_ceil(MAX_PREVIEW_H)).max(1);
    let tw = sw.div_ceil(step).clamp(1, MAX_PREVIEW_W);
    let th = sh.div_ceil(step).clamp(1, MAX_PREVIEW_H);
    let pages = (tw * th * 4).div_ceil(crate::frame::FRAME_SIZE);
    let Some(pa) = crate::frame::alloc_run(pages, crate::frame::FRAME_SIZE) else {
        PREV_FAIL.store(true, Ordering::Relaxed);
        return None;
    };
    let ptr = crate::mem::virt_of(pa as u64).cast::<u32>();
    // SAFETY: newly allocated `pages` contiguous frames writable via kernel linear map.
    let dst = unsafe { core::slice::from_raw_parts_mut(ptr, tw * th) };
    for y in 0..th {
        let sy = (y * step).min(sh - 1);
        for x in 0..tw {
            let sx = (x * step).min(sw - 1);
            dst[y * tw + x] = dec.rgbx[sy * sw + sx] & 0x00FF_FFFF;
        }
    }
    PREV_PA.store(pa, Ordering::Relaxed);
    PREV_PAGES.store(pages, Ordering::Relaxed);
    PREV_W.store(tw, Ordering::Relaxed);
    PREV_H.store(th, Ordering::Relaxed);
    PREV_SRC_W.store(sw, Ordering::Relaxed);
    PREV_SRC_H.store(sh, Ordering::Relaxed);
    Some((dst, tw, th, sw, sh))
}

fn snapshot_undo() {
    let pa = PA.load(Ordering::Relaxed);
    let pages = PAGES.load(Ordering::Relaxed);
    let w = WIDTH.load(Ordering::Relaxed);
    let h = HEIGHT.load(Ordering::Relaxed);
    if pa == 0 || pages == 0 || w == 0 || h == 0 {
        return;
    }
    if UNDO_PA.load(Ordering::Relaxed) == 0 || UNDO_PAGES.load(Ordering::Relaxed) < pages {
        free_undo();
        let Some(upa) = crate::frame::alloc_run(pages, crate::frame::FRAME_SIZE) else {
            return;
        };
        UNDO_PA.store(upa, Ordering::Relaxed);
        UNDO_PAGES.store(pages, Ordering::Relaxed);
    }
    let upa = UNDO_PA.load(Ordering::Relaxed);
    let src_ptr = crate::mem::virt_of(pa as u64).cast::<u32>();
    let dst_ptr = crate::mem::virt_of(upa as u64).cast::<u32>();
    // SAFETY: both `pa` and `upa` hold at least `w * h` u32 pixels.
    unsafe {
        let src = core::slice::from_raw_parts(src_ptr, w * h);
        let dst = core::slice::from_raw_parts_mut(dst_ptr, w * h);
        dst.copy_from_slice(src);
    }
    UNDO_W.store(w, Ordering::Relaxed);
    UNDO_H.store(h, Ordering::Relaxed);
}

pub fn undo() -> bool {
    let upa = UNDO_PA.load(Ordering::Relaxed);
    let uw = UNDO_W.load(Ordering::Relaxed);
    let uh = UNDO_H.load(Ordering::Relaxed);
    let pa = PA.load(Ordering::Relaxed);
    let cap = CAP_PX.load(Ordering::Relaxed);
    if upa == 0 || uw == 0 || uh == 0 || pa == 0 || uw * uh > cap {
        crate::kprintln!("[picha] nothing to undo");
        return false;
    }
    let src_ptr = crate::mem::virt_of(upa as u64).cast::<u32>();
    let dst_ptr = crate::mem::virt_of(pa as u64).cast::<u32>();
    // SAFETY: `uw * uh <= cap` fits in both buffers.
    unsafe {
        let src = core::slice::from_raw_parts(src_ptr, uw * uh);
        let dst = core::slice::from_raw_parts_mut(dst_ptr, uw * uh);
        dst.copy_from_slice(src);
    }
    WIDTH.store(uw, Ordering::Relaxed);
    HEIGHT.store(uh, Ordering::Relaxed);
    UNDO_W.store(0, Ordering::Relaxed);
    UNDO_H.store(0, Ordering::Relaxed);
    touch();
    crate::kprintln!("[picha] undone ({}x{})", uw, uh);
    true
}

pub fn zoom() -> u8 {
    ZOOM.load(Ordering::Relaxed).clamp(1, 2)
}

fn alloc_buf(w: usize, h: usize) -> bool {
    free_buf();
    let need_px = w.saturating_mul(h);
    if need_px == 0 {
        return false;
    }
    let pages = (need_px * 4).div_ceil(crate::frame::FRAME_SIZE);
    let Some(pa) = crate::frame::alloc_run(pages, crate::frame::FRAME_SIZE) else {
        crate::kprintln!("[picha] out of frames for {}x{} image ({} pages)", w, h, pages);
        return false;
    };
    PA.store(pa, Ordering::Relaxed);
    PAGES.store(pages, Ordering::Relaxed);
    CAP_PX.store(pages * (crate::frame::FRAME_SIZE / 4), Ordering::Relaxed);
    WIDTH.store(w, Ordering::Relaxed);
    HEIGHT.store(h, Ordering::Relaxed);
    true
}

fn pixels_mut() -> Option<(&'static mut [u32], usize, usize)> {
    let pa = PA.load(Ordering::Relaxed);
    let w = WIDTH.load(Ordering::Relaxed);
    let h = HEIGHT.load(Ordering::Relaxed);
    let cap = CAP_PX.load(Ordering::Relaxed);
    if pa == 0 || w == 0 || h == 0 || w * h > cap {
        return None;
    }
    let ptr = crate::mem::virt_of(pa as u64).cast::<u32>();
    // SAFETY: `pa` points to `PAGES` contiguous frame-pool pages owned by Picha, mapped by `mem::virt_of`.
    let sl = unsafe { core::slice::from_raw_parts_mut(ptr, w * h) };
    Some((sl, w, h))
}

pub fn pixels_ref() -> Option<(&'static [u32], usize, usize)> {
    let pa = PA.load(Ordering::Relaxed);
    let w = WIDTH.load(Ordering::Relaxed);
    let h = HEIGHT.load(Ordering::Relaxed);
    let cap = CAP_PX.load(Ordering::Relaxed);
    if !OPEN.load(Ordering::Relaxed) || pa == 0 || w == 0 || h == 0 || w * h > cap {
        return None;
    }
    let ptr = crate::mem::virt_of(pa as u64).cast::<u32>();
    // SAFETY: as `pixels_mut`.
    let sl = unsafe { core::slice::from_raw_parts(ptr, w * h) };
    Some((sl, w, h))
}

pub fn is_open() -> bool {
    OPEN.load(Ordering::Relaxed)
}

/// Snapshot metadata for `desk::Snap`: `(open, gen, tool, color, w, h)`.
pub fn ui_snap() -> (bool, u16, u8, u8, u16, u16) {
    (
        OPEN.load(Ordering::Relaxed),
        GEN.load(Ordering::Relaxed),
        TOOL.load(Ordering::Relaxed),
        COLOR.load(Ordering::Relaxed),
        WIDTH.load(Ordering::Relaxed) as u16,
        HEIGHT.load(Ordering::Relaxed) as u16,
    )
}

pub fn set_tool(t: u8) {
    TOOL.store(t.min(2), Ordering::Relaxed);
    touch();
}

pub fn set_color(c: u8) {
    COLOR.store(c.min((PALETTE.len() - 1) as u8), Ordering::Relaxed);
    touch();
}

pub fn new_blank(w: usize, h: usize) -> bool {
    OPEN.store(false, Ordering::Relaxed);
    let cw = w.clamp(16, MAX_PICHA_W);
    let ch = h.clamp(16, MAX_PICHA_H);
    if !alloc_buf(cw, ch) {
        touch();
        return false;
    }
    if let Some((px, _, _)) = pixels_mut() {
        px.fill(0x16_12_10);
    }
    set_name("picha-out.png");
    OPEN.store(true, Ordering::Relaxed);
    touch();
    crate::kprintln!("[picha] new {}x{} canvas (pages={})", cw, ch, PAGES.load(Ordering::Relaxed));
    true
}

pub fn open_file(name: &str) -> bool {
    OPEN.store(false, Ordering::Relaxed);
    let Some(raw) = crate::vfs::read_full(name) else {
        touch();
        crate::kprintln!("[picha] no file '{}'", name);
        return false;
    };
    let dec = match img::decode(raw) {
        Ok(d) => d,
        Err(_) => {
            touch();
            crate::kprintln!("[picha] '{}' is not a supported PNG or JPEG image", name);
            return false;
        }
    };
    let sw = dec.width as usize;
    let sh = dec.height as usize;
    if sw == 0 || sh == 0 || dec.rgbx.len() < sw * sh {
        touch();
        crate::kprintln!("[picha] corrupt decoded dimensions in '{}'", name);
        return false;
    }
    let step = sw.div_ceil(MAX_PICHA_W).max(sh.div_ceil(MAX_PICHA_H)).max(1);
    let cw = sw.div_ceil(step).clamp(1, MAX_PICHA_W);
    let ch = sh.div_ceil(step).clamp(1, MAX_PICHA_H);
    if !alloc_buf(cw, ch) {
        touch();
        return false;
    }
    if let Some((px, _, _)) = pixels_mut() {
        for y in 0..ch {
            let sy = (y * step).min(sh - 1);
            for x in 0..cw {
                let sx = (x * step).min(sw - 1);
                px[y * cw + x] = dec.rgbx[sy * sw + sx] & 0x00FF_FFFF;
            }
        }
    }
    set_name(name);
    OPEN.store(true, Ordering::Relaxed);
    touch();
    crate::kprintln!(
        "[picha] opened '{}' ({}x{} -> {}x{}, pages={})",
        name, sw, sh, cw, ch, PAGES.load(Ordering::Relaxed)
    );
    true
}

pub fn close() {
    let pages = PAGES.load(Ordering::Relaxed) + UNDO_PAGES.load(Ordering::Relaxed);
    OPEN.store(false, Ordering::Relaxed);
    free_buf();
    touch();
    crate::kprintln!("[picha] closed (freed_pages={})", pages);
}

pub fn brush(cidx: u8, cx: i32, cy: i32, r: i32) -> bool {
    snapshot_undo();
    let Some((px, w, h)) = pixels_mut() else {
        crate::kprintln!("[picha] no image open");
        return false;
    };
    let col = PALETTE[(cidx as usize).min(PALETTE.len() - 1)];
    let r = r.clamp(1, 24);
    let y0 = cy.saturating_sub(r).clamp(0, h as i32) as usize;
    let y1 = cy.saturating_add(r).saturating_add(1).clamp(0, h as i32) as usize;
    let x0 = cx.saturating_sub(r).clamp(0, w as i32) as usize;
    let x1 = cx.saturating_add(r).saturating_add(1).clamp(0, w as i32) as usize;
    let r2 = (r as i64) * (r as i64);
    for y in y0..y1 {
        let dy = y as i64 - cy as i64;
        for x in x0..x1 {
            let dx = x as i64 - cx as i64;
            if dx * dx + dy * dy <= r2 {
                px[y * w + x] = col;
            }
        }
    }
    touch();
    true
}

pub fn draw_box(cidx: u8, bx: i32, by: i32, bw: i32, bh: i32) -> bool {
    snapshot_undo();
    let Some((px, w, h)) = pixels_mut() else {
        crate::kprintln!("[picha] no image open");
        return false;
    };
    let col = PALETTE[(cidx as usize).min(PALETTE.len() - 1)];
    let x0 = bx.clamp(0, w as i32 - 1) as usize;
    let y0 = by.clamp(0, h as i32 - 1) as usize;
    let x1 = bx.saturating_add(bw.max(1)).clamp(0, w as i32) as usize;
    let y1 = by.saturating_add(bh.max(1)).clamp(0, h as i32) as usize;
    for y in y0..y1 {
        for x in x0..x1 {
            let edge = x < x0 + 2 || x + 2 >= x1 || y < y0 + 2 || y + 2 >= y1;
            if edge {
                px[y * w + x] = col;
            }
        }
    }
    touch();
    true
}

pub fn redact(rx: i32, ry: i32, rw: i32, rh: i32) -> bool {
    snapshot_undo();
    let Some((px, w, h)) = pixels_mut() else {
        crate::kprintln!("[picha] no image open");
        return false;
    };
    let x0 = rx.clamp(0, w as i32) as usize;
    let y0 = ry.clamp(0, h as i32) as usize;
    let x1 = rx.saturating_add(rw.max(1)).clamp(0, w as i32) as usize;
    let y1 = ry.saturating_add(rh.max(1)).clamp(0, h as i32) as usize;
    let mut by = y0;
    while by < y1 {
        let bh = (by + 8).min(y1) - by;
        let mut bx = x0;
        while bx < x1 {
            let bw = (bx + 8).min(x1) - bx;
            let (mut sr, mut sg, mut sb, mut cnt) = (0u64, 0u64, 0u64, 0u64);
            for yy in by..by + bh {
                for xx in bx..bx + bw {
                    let v = px[yy * w + xx];
                    sr += ((v >> 16) & 0xFF) as u64;
                    sg += ((v >> 8) & 0xFF) as u64;
                    sb += (v & 0xFF) as u64;
                    cnt += 1;
                }
            }
            let avg = if cnt > 0 {
                (((sr / cnt) as u32) << 16) | (((sg / cnt) as u32) << 8) | ((sb / cnt) as u32)
            } else {
                0
            };
            for yy in by..by + bh {
                for xx in bx..bx + bw {
                    px[yy * w + xx] = avg;
                }
            }
            bx += 8;
        }
        by += 8;
    }
    touch();
    true
}

pub fn crop(cx: i32, cy: i32, cw_in: i32, ch_in: i32) -> bool {
    snapshot_undo();
    let Some((px, w, h)) = pixels_mut() else {
        crate::kprintln!("[picha] no image open");
        return false;
    };
    if w < 8 || h < 8 {
        crate::kprintln!("[picha] image too small to crop ({}x{})", w, h);
        return false;
    }
    let x0 = cx.clamp(0, (w - 8) as i32) as usize;
    let y0 = cy.clamp(0, (h - 8) as i32) as usize;
    let max_w = (w - x0).max(8) as i32;
    let max_h = (h - y0).max(8) as i32;
    let nw = cw_in.clamp(8, max_w) as usize;
    let nh = ch_in.clamp(8, max_h) as usize;
    for y in 0..nh {
        let src_row = (y0 + y) * w + x0;
        let dst_row = y * nw;
        for x in 0..nw {
            px[dst_row + x] = px[src_row + x];
        }
    }
    WIDTH.store(nw, Ordering::Relaxed);
    HEIGHT.store(nh, Ordering::Relaxed);
    touch();
    crate::kprintln!("[picha] cropped to {}x{}", nw, nh);
    true
}

pub fn flip(horiz: bool) -> bool {
    snapshot_undo();
    let Some((px, w, h)) = pixels_mut() else {
        crate::kprintln!("[picha] no image open");
        return false;
    };
    if horiz {
        for y in 0..h {
            px[y * w..(y + 1) * w].reverse();
        }
    } else {
        for y in 0..(h / 2) {
            let oy = h - 1 - y;
            for x in 0..w {
                px.swap(y * w + x, oy * w + x);
            }
        }
    }
    touch();
    true
}

pub fn invert() -> bool {
    snapshot_undo();
    let Some((px, _, _)) = pixels_mut() else {
        crate::kprintln!("[picha] no image open");
        return false;
    };
    for p in px.iter_mut() {
        *p = (!*p) & 0x00FF_FFFF;
    }
    touch();
    true
}

pub fn save(out_name: Option<&str>) -> bool {
    let Some((px, w, h)) = pixels_ref() else {
        crate::kprintln!("[picha] no image open");
        return false;
    };
    let mut name_buf = [0u8; 32];
    let raw_bytes = match out_name {
        Some(s) => s.as_bytes(),
        None => current_name().as_bytes(),
    };
    let n = raw_bytes.len().min(name_buf.len());
    name_buf[..n].copy_from_slice(&raw_bytes[..n]);
    let name = core::str::from_utf8(&name_buf[..n]).unwrap_or("picha-out.png");
    let Some((png, ow, oh)) = crate::desk::png_enc::encode_region_capped(
        px,
        w,
        0,
        0,
        w,
        h,
        crate::vfs::MAX_BIG_FILE_BYTES,
    ) else {
        crate::kprintln!("[picha] failed to encode PNG <= {} bytes", crate::vfs::MAX_BIG_FILE_BYTES);
        return false;
    };
    if !crate::vfs::write_full(name, &png) {
        crate::kprintln!("[picha] failed to write '{}'", name);
        return false;
    }
    set_name(name);
    touch();
    crate::kprintln!("[picha] saved {} ({}x{}, {} bytes)", name, ow, oh, png.len());
    true
}

/// Apply current interactive canvas tool click at normalized canvas pixel `(ix, iy)`.
pub fn canvas_click(ix: i32, iy: i32) {
    let c = COLOR.load(Ordering::Relaxed);
    match TOOL.load(Ordering::Relaxed) {
        0 => {
            let _ = brush(c, ix, iy, 3);
        }
        1 => {
            let _ = draw_box(c, ix - 8, iy - 8, 16, 16);
        }
        _ => {
            let _ = redact(ix - 8, iy - 8, 16, 16);
        }
    }
}

pub fn status() {
    crate::kprintln!(
        "[picha] open={} w={} h={} tool={} color={} name={} pages={}",
        OPEN.load(Ordering::Relaxed),
        WIDTH.load(Ordering::Relaxed),
        HEIGHT.load(Ordering::Relaxed),
        TOOL.load(Ordering::Relaxed),
        COLOR.load(Ordering::Relaxed),
        current_name(),
        PAGES.load(Ordering::Relaxed)
    );
}

pub fn cmd(rest: &str) {
    let mut it = rest.split_whitespace();
    let sub = it.next().unwrap_or("status");
    let pn = |s: Option<&str>| s.and_then(|v| v.parse::<i32>().ok());
    match sub {
        "open" => {
            if let Some(name) = it.next() {
                if open_file(name) {
                    crate::desk::notify_picha_changed();
                }
            } else {
                let _ = new_blank(160, 120);
                crate::desk::notify_picha_changed();
            }
        }
        "new" => {
            let w = pn(it.next()).unwrap_or(160).max(16) as usize;
            let h = pn(it.next()).unwrap_or(120).max(16) as usize;
            if new_blank(w, h) {
                crate::desk::notify_picha_changed();
            }
        }
        "brush" => {
            if let (Some(c), Some(x), Some(y)) = (pn(it.next()), pn(it.next()), pn(it.next())) {
                let r = pn(it.next()).unwrap_or(3);
                if brush(c.clamp(0, 7) as u8, x, y, r) {
                    crate::desk::notify_picha_changed();
                }
            } else {
                crate::kprintln!("usage: picha brush <color 0..7> <x> <y> [r]");
            }
        }
        "box" => {
            if let (Some(c), Some(x), Some(y), Some(bw), Some(bh)) =
                (pn(it.next()), pn(it.next()), pn(it.next()), pn(it.next()), pn(it.next()))
            {
                if draw_box(c.clamp(0, 7) as u8, x, y, bw, bh) {
                    crate::desk::notify_picha_changed();
                }
            } else {
                crate::kprintln!("usage: picha box <color 0..7> <x> <y> <w> <h>");
            }
        }
        "redact" => {
            if let (Some(x), Some(y), Some(rw), Some(rh)) =
                (pn(it.next()), pn(it.next()), pn(it.next()), pn(it.next()))
            {
                if redact(x, y, rw, rh) {
                    crate::desk::notify_picha_changed();
                }
            } else {
                crate::kprintln!("usage: picha redact <x> <y> <w> <h>");
            }
        }
        "crop" => {
            if let (Some(x), Some(y), Some(cw), Some(ch)) =
                (pn(it.next()), pn(it.next()), pn(it.next()), pn(it.next()))
            {
                if crop(x, y, cw, ch) {
                    crate::desk::notify_picha_changed();
                }
            } else {
                crate::kprintln!("usage: picha crop <x> <y> <w> <h>");
            }
        }
        "flip" => match it.next() {
            Some("h") => {
                if flip(true) {
                    crate::desk::notify_picha_changed();
                }
            }
            Some("v") => {
                if flip(false) {
                    crate::desk::notify_picha_changed();
                }
            }
            _ => crate::kprintln!("usage: picha flip h|v"),
        },
        "invert" => {
            if invert() {
                crate::desk::notify_picha_changed();
            }
        }
        "undo" => {
            if undo() {
                crate::desk::notify_picha_changed();
            }
        }
        "zoom" => {
            let nz = match it.next() {
                Some("1") => 1,
                Some("2") => 2,
                _ => if zoom() == 1 { 2 } else { 1 },
            };
            ZOOM.store(nz, Ordering::Relaxed);
            touch();
            crate::kprintln!("[picha] zoom={}x", nz);
            crate::desk::notify_picha_changed();
        }
        "save" => {
            let _ = save(it.next());
            crate::desk::notify_picha_changed();
        }
        "close" => {
            close();
            crate::desk::notify_picha_changed();
        }
        "status" => status(),
        _ => crate::kprintln!("usage: picha open|new|brush|box|redact|crop|flip|invert|undo|zoom|save|status|close"),
    }
}
