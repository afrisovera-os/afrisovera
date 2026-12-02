//! Clean-room `simple-framebuffer` driver for Apple Silicon Retina (`x2r10g10b10`) and 32-bit
//! (`x8r8g8b8` / `a8r8g8b8`) linear framebuffers (`board-m1`).
//!
//! Reads `/chosen/framebuffer` (parsed by `#![forbid(unsafe_code)]` [`crate::fdt_parse`]),
//! converts `crate::framebuffer::pixels()` to native display pixel format cleanly, and provides a
//! deterministic self-test (`simplefb selftest`).

use crate::fdt_parse::{FbFormat, FdtFramebuffer};
use core::ptr::write_volatile;
use core::sync::atomic::{AtomicBool, Ordering};

static ACTIVE: AtomicBool = AtomicBool::new(false);
static mut FB_INFO: Option<FdtFramebuffer> = None;

/// Convert a standard 8-bit `0x00RRGGBB` pixel into Apple 10-bit `x2r10g10b10`.
#[inline]
pub const fn rgb8_to_x2r10g10b10(rgb: u32) -> u32 {
    let r = (rgb >> 16) & 0xFF;
    let g = (rgb >> 8) & 0xFF;
    let b = rgb & 0xFF;
    let r10 = (r << 2) | (r >> 6);
    let g10 = (g << 2) | (g >> 6);
    let b10 = (b << 2) | (b >> 6);
    (r10 << 20) | (g10 << 10) | b10
}

pub fn init(fb_opt: Option<FdtFramebuffer>) -> bool {
    let Some(fb) = fb_opt else {
        ACTIVE.store(false, Ordering::Release);
        return false;
    };
    if fb.base == 0 || fb.width == 0 || fb.height == 0 || fb.stride < fb.width.saturating_mul(4) {
        ACTIVE.store(false, Ordering::Release);
        return false;
    }
    let need_bytes = (fb.stride as u64).saturating_mul(fb.height as u64);
    if fb.size != 0 && need_bytes > fb.size {
        ACTIVE.store(false, Ordering::Release);
        return false;
    }
    #[cfg(feature = "board-m1")]
    crate::paging::ensure_fb_mapped(fb.base, need_bytes);
    // SAFETY: single-threaded init writes once before `flush_from` reads.
    unsafe { FB_INFO = Some(fb) };
    ACTIVE.store(true, Ordering::Release);
    true
}

pub fn is_active() -> bool {
    ACTIVE.load(Ordering::Acquire)
}

#[inline]
fn blit_rows_raw(
    dst_base: u64,
    dst_w: usize,
    dst_h: usize,
    dst_stride: usize,
    fmt: FbFormat,
    src: &[u32],
    src_w: usize,
    src_h: usize,
    y0: usize,
    y1: usize,
) {
    let copy_w = src_w.min(dst_w);
    let y_end = y1.min(src_h).min(dst_h);
    let y_start = y0.min(y_end);
    if copy_w == 0 || y_start >= y_end {
        return;
    }
    let ten_bit = fmt == FbFormat::X2R10G10B10;
    for y in y_start..y_end {
        let row_dst = dst_base + (y as u64) * (dst_stride as u64);
        let row_src = &src[y * src_w..y * src_w + copy_w];
        for (x, &px) in row_src.iter().enumerate() {
            let enc = if ten_bit {
                rgb8_to_x2r10g10b10(px)
            } else {
                px | 0xFF00_0000
            };
            // SAFETY: caller ensures `[dst_base, dst_base + dst_stride * dst_h)` is mapped and valid.
            unsafe { write_volatile((row_dst as usize + x * 4) as *mut u32, enc) };
        }
        // Flush WB-cached scanline out to Point of Coherency for Apple DCP / scanout engine.
        crate::cpu::clean_dcache_range(row_dst as usize, copy_w * 4);
    }
}

/// Blit rows `[y0, y1)` of our `0x00RRGGBB` software framebuffer onto `simple-framebuffer`.
pub fn present_rows(src: &[u32], src_w: usize, src_h: usize, y0: usize, y1: usize) -> bool {
    if !is_active() {
        return false;
    }
    // SAFETY: `FB_INFO` is immutable once `ACTIVE` is true.
    let Some(fb) = (unsafe { FB_INFO }) else { return false };
    blit_rows_raw(
        fb.base,
        fb.width as usize,
        fb.height as usize,
        fb.stride as usize,
        fb.format,
        src,
        src_w,
        src_h,
        y0,
        y1,
    );
    true
}

/// Blit our 640x480 `0x00RRGGBB` software framebuffer centered/top-left onto `simple-framebuffer`.
pub fn present(src: &[u32], src_w: usize, src_h: usize) -> bool {
    present_rows(src, src_w, src_h, 0, src_h)
}

pub fn describe() {
    if !is_active() {
        crate::kprintln!("simplefb: inactive (using ramfb/headless fallback)");
        return;
    }
    // SAFETY: immutable once ACTIVE.
    if let Some(fb) = unsafe { FB_INFO } {
        let fmt = match fb.format {
            FbFormat::X2R10G10B10 => "x2r10g10b10",
            FbFormat::A8R8G8B8 => "a8r8g8b8",
            FbFormat::X8R8G8B8 => "x8r8g8b8",
            FbFormat::Unknown => "rgb32",
        };
        crate::kprintln!(
            "simplefb: active {:#010x} ({}x{}, stride {}, {})",
            fb.base, fb.width, fb.height, fb.stride, fmt
        );
    }
}

pub fn selftest() {
    assert_eq!(rgb8_to_x2r10g10b10(0x00FF_FFFF), 0x3FFF_FFFF, "white 10-bit max");
    assert_eq!(rgb8_to_x2r10g10b10(0x0000_0000), 0x0000_0000, "black 10-bit zero");
    assert_eq!(rgb8_to_x2r10g10b10(0x00FF_0000), 0x3FF0_0000, "pure red 10-bit");
    assert_eq!(rgb8_to_x2r10g10b10(0x0000_FF00), 0x000F_FC00, "pure green 10-bit");
    assert_eq!(rgb8_to_x2r10g10b10(0x0000_00FF), 0x0000_03FF, "pure blue 10-bit");

    let mut scratch = [0u32; 8];
    let src = [0x00FF_0000, 0x0000_FF00, 0x0000_00FF, 0x00FF_FFFF, 0, 0, 0, 0];
    blit_rows_raw(
        scratch.as_mut_ptr() as u64,
        4,
        2,
        16,
        FbFormat::X2R10G10B10,
        &src,
        4,
        2,
        0,
        2,
    );
    assert_eq!(scratch[0], 0x3FF0_0000);
    assert_eq!(scratch[1], 0x000F_FC00);
    assert_eq!(scratch[2], 0x0000_03FF);
    assert_eq!(scratch[3], 0x3FFF_FFFF);
    crate::kprintln!("simplefb selftest: 5/5 PASS (x2r10g10b10 Retina + dc cvac present_rows)");
}
