//! AfriRec: bounded 8x8 tile-RLE screen recorder on the PC (W17-D).
//!
//! Zero static `.bss` pixel buffers: allocates its shadow + `AFRIREC1` frame stream lazily
//! from the physical frame pool (`frame::alloc_run`) on `record start`, and returns every page
//! on `record clear` (`frame::free_run`) so idle builds keep exact baseline memory.

extern crate alloc;

use alloc::vec;
use core::sync::atomic::{AtomicBool, AtomicU16, AtomicU32, AtomicU64, AtomicUsize, Ordering};

const HEADER_LEN: usize = 16;
const MAGIC: &[u8; 8] = b"AFRIREC1";
const CAPTURE_INTERVAL_NS: u64 = 100_000_000; // 10 Hz

static ACTIVE: AtomicBool = AtomicBool::new(false);
static PA: AtomicUsize = AtomicUsize::new(0);
static PAGES: AtomicUsize = AtomicUsize::new(0);
static CAP_BYTES: AtomicUsize = AtomicUsize::new(0);
static PREV_BYTES: AtomicUsize = AtomicUsize::new(0);
static STREAM_USED: AtomicUsize = AtomicUsize::new(0);
static CW: AtomicUsize = AtomicUsize::new(0);
static CH: AtomicUsize = AtomicUsize::new(0);
static STEP: AtomicUsize = AtomicUsize::new(1);
static NFRAMES: AtomicU16 = AtomicU16::new(0);
static DROPPED: AtomicU32 = AtomicU32::new(0);
static LAST_NS: AtomicU64 = AtomicU64::new(0);
static START_NS: AtomicU64 = AtomicU64::new(0);

pub fn is_recording() -> bool {
    ACTIVE.load(Ordering::Relaxed)
}

fn free_backing() {
    let pa = PA.swap(0, Ordering::Relaxed);
    let pages = PAGES.swap(0, Ordering::Relaxed);
    if pa != 0 && pages > 0 {
        crate::frame::free_run(pa, pages);
    }
    CAP_BYTES.store(0, Ordering::Relaxed);
    PREV_BYTES.store(0, Ordering::Relaxed);
    STREAM_USED.store(0, Ordering::Relaxed);
    CW.store(0, Ordering::Relaxed);
    CH.store(0, Ordering::Relaxed);
    NFRAMES.store(0, Ordering::Relaxed);
    DROPPED.store(0, Ordering::Relaxed);
}

fn buf_slices_mut() -> Option<(&'static mut [u32], &'static mut [u8])> {
    let pa = PA.load(Ordering::Relaxed);
    let total = CAP_BYTES.load(Ordering::Relaxed);
    let prev_b = PREV_BYTES.load(Ordering::Relaxed);
    if pa == 0 || prev_b == 0 || prev_b >= total {
        return None;
    }
    let base = crate::mem::virt_of(pa as u64);
    // SAFETY: `pa..pa+total` is a frame-pool run mapped 1:1 by `mem::virt_of`;
    // `prev_b` is a multiple of 4 and `< total`; accessed in single-core mainline context only.
    unsafe {
        let prev = core::slice::from_raw_parts_mut(base.cast::<u32>(), prev_b / 4);
        let stream = core::slice::from_raw_parts_mut(base.add(prev_b), total - prev_b);
        Some((prev, stream))
    }
}

fn write_u16_le(dst: &mut [u8], off: usize, v: u16) {
    dst[off..off + 2].copy_from_slice(&v.to_le_bytes());
}

fn write_u32_le(dst: &mut [u8], off: usize, v: u32) {
    dst[off..off + 4].copy_from_slice(&v.to_le_bytes());
}

fn read_u16_le(src: &[u8], off: usize) -> u16 {
    u16::from_le_bytes([src[off], src[off + 1]])
}

fn read_u32_le(src: &[u8], off: usize) -> u32 {
    u32::from_le_bytes([src[off], src[off + 1], src[off + 2], src[off + 3]])
}

pub fn start() -> bool {
    if ACTIVE.load(Ordering::Relaxed) {
        crate::kprintln!("[record] already recording (frames={})", NFRAMES.load(Ordering::Relaxed));
        return true;
    }
    if !crate::canvas::ready() {
        crate::kprintln!("[record] canvas not ready (open the desktop with `desk` first)");
        return false;
    }
    let w = crate::canvas::width();
    let h = crate::canvas::height();
    if w == 0 || h == 0 {
        crate::kprintln!("[record] invalid canvas size");
        return false;
    }
    free_backing();

    let step = (w.div_ceil(320)).max(h.div_ceil(180)).max(1);
    let cw = w.div_ceil(step).clamp(1, 320);
    let ch = h.div_ceil(step).clamp(1, 180);
    let prev_b = cw * ch * 4;

    let mut chosen = None;
    for pages in [256usize, 128usize, 64usize] {
        let cap = pages * crate::frame::FRAME_SIZE;
        if cap <= prev_b + HEADER_LEN + 4096 {
            continue;
        }
        if let Some(pa) = crate::frame::alloc_run(pages, crate::frame::FRAME_SIZE) {
            chosen = Some((pa, pages, cap));
            break;
        }
    }
    let Some((pa, pages, cap)) = chosen else {
        crate::kprintln!("[record] out of frames for recording buffer");
        return false;
    };

    PA.store(pa, Ordering::Relaxed);
    PAGES.store(pages, Ordering::Relaxed);
    CAP_BYTES.store(cap, Ordering::Relaxed);
    PREV_BYTES.store(prev_b, Ordering::Relaxed);
    CW.store(cw, Ordering::Relaxed);
    CH.store(ch, Ordering::Relaxed);
    STEP.store(step, Ordering::Relaxed);

    if let Some((prev, stream)) = buf_slices_mut() {
        prev.fill(0xFF00_0001); // sentinel so frame 0 emits all tiles
        stream[..8].copy_from_slice(MAGIC);
        write_u16_le(stream, 8, cw as u16);
        write_u16_le(stream, 10, ch as u16);
        write_u16_le(stream, 12, 0);
        write_u16_le(stream, 14, step as u16);
        STREAM_USED.store(HEADER_LEN, Ordering::Relaxed);
    }

    let now = crate::timer::monotonic_ns();
    START_NS.store(now, Ordering::Relaxed);
    LAST_NS.store(0, Ordering::Relaxed);
    NFRAMES.store(0, Ordering::Relaxed);
    DROPPED.store(0, Ordering::Relaxed);
    ACTIVE.store(true, Ordering::Relaxed);
    let _ = capture_now();
    crate::kprintln!(
        "[record] started ({}x{} step={}, {} pages, stream_cap={} bytes)",
        cw, ch, step, pages, cap - prev_b
    );
    true
}

pub fn stop() {
    if ACTIVE.swap(false, Ordering::Relaxed) {
        crate::kprintln!(
            "[record] stopped (frames={}, stream_bytes={}, dropped={})",
            NFRAMES.load(Ordering::Relaxed),
            STREAM_USED.load(Ordering::Relaxed),
            DROPPED.load(Ordering::Relaxed)
        );
    } else {
        crate::kprintln!("[record] not recording (frames={})", NFRAMES.load(Ordering::Relaxed));
    }
}

pub fn clear() {
    let was = ACTIVE.swap(false, Ordering::Relaxed);
    let pages = PAGES.load(Ordering::Relaxed);
    free_backing();
    crate::kprintln!("[record] cleared (was_active={}, freed_pages={})", was, pages);
}

/// Capture current desktop frame into the `AFRIREC1` tile-RLE stream.
pub fn capture_now() -> bool {
    if !ACTIVE.load(Ordering::Relaxed) || !crate::canvas::ready() {
        return false;
    }
    let w = crate::canvas::width();
    let h = crate::canvas::height();
    let cw = CW.load(Ordering::Relaxed);
    let ch = CH.load(Ordering::Relaxed);
    let step = STEP.load(Ordering::Relaxed).max(1);
    if w == 0 || h == 0 || cw == 0 || ch == 0 {
        return false;
    }
    let need = w.saturating_mul(h);
    if need == 0 || need > crate::canvas::cap_pixels() {
        return false;
    }
    let px_ptr = crate::canvas::pixels();
    // SAFETY: checked `need <= canvas::cap_pixels()`, guaranteeing `w * h` pixels live in the canvas buffer.
    let src = unsafe { core::slice::from_raw_parts(px_ptr, need) };
    let Some((prev, stream)) = buf_slices_mut() else {
        return false;
    };
    let used = STREAM_USED.load(Ordering::Relaxed);
    if used + 10 > stream.len() {
        DROPPED.fetch_add(1, Ordering::Relaxed);
        return false;
    }

    let nframes = NFRAMES.load(Ordering::Relaxed);
    if nframes == u16::MAX {
        DROPPED.fetch_add(1, Ordering::Relaxed);
        return false;
    }

    let tiles_x = cw.div_ceil(8);
    let tiles_y = ch.div_ceil(8);
    let frame_hdr_off = used;
    let mut cur = frame_hdr_off + 10;
    let mut changed_tiles = 0u16;

    for ty in 0..tiles_y {
        let y0 = ty * 8;
        let th = (ch - y0).min(8);
        for tx in 0..tiles_x {
            let x0 = tx * 8;
            let tw = (cw - x0).min(8);

            let mut dirty = nframes == 0;
            if !dirty {
                'scan: for dy in 0..th {
                    let sy = (y0 + dy) * step;
                    let dst_row = (y0 + dy) * cw + x0;
                    let src_row = sy.min(h - 1) * w;
                    for dx in 0..tw {
                        let sx = ((x0 + dx) * step).min(w - 1);
                        let p = src[src_row + sx] & 0x00FF_FFFF;
                        if prev[dst_row + dx] != p {
                            dirty = true;
                            break 'scan;
                        }
                    }
                }
            }
            if !dirty {
                continue;
            }

            // Encode 8x8 tile cleanly first without mutating `prev` so mid-frame stream overflow is atomic.
            let mut tile_buf = [0u8; 3 + 64 * 4];
            tile_buf[0] = tx as u8;
            tile_buf[1] = ty as u8;
            let mut tpos = 3usize;
            let mut nruns = 0u8;
            let mut run_col = 0u32;
            let mut run_len = 0u8;

            for dy in 0..th {
                let sy = (y0 + dy) * step;
                let src_row = sy.min(h - 1) * w;
                for dx in 0..tw {
                    let sx = ((x0 + dx) * step).min(w - 1);
                    let p = src[src_row + sx] & 0x00FF_FFFF;
                    if run_len == 0 {
                        run_col = p;
                        run_len = 1;
                    } else if p == run_col && run_len < 64 {
                        run_len += 1;
                    } else {
                        tile_buf[tpos] = run_len;
                        tile_buf[tpos + 1] = ((run_col >> 16) & 0xFF) as u8;
                        tile_buf[tpos + 2] = ((run_col >> 8) & 0xFF) as u8;
                        tile_buf[tpos + 3] = (run_col & 0xFF) as u8;
                        tpos += 4;
                        nruns += 1;
                        run_col = p;
                        run_len = 1;
                    }
                }
            }
            if run_len > 0 {
                tile_buf[tpos] = run_len;
                tile_buf[tpos + 1] = ((run_col >> 16) & 0xFF) as u8;
                tile_buf[tpos + 2] = ((run_col >> 8) & 0xFF) as u8;
                tile_buf[tpos + 3] = (run_col & 0xFF) as u8;
                tpos += 4;
                nruns += 1;
            }
            tile_buf[2] = nruns;
            if cur + tpos > stream.len() {
                DROPPED.fetch_add(1, Ordering::Relaxed);
                return false;
            }
            stream[cur..cur + tpos].copy_from_slice(&tile_buf[..tpos]);
            cur += tpos;
            changed_tiles = changed_tiles.saturating_add(1);
        }
    }

    // Commit changed tiles into `prev` shadow only now that all tiles fit inside `stream`.
    let mut cpos = frame_hdr_off + 10;
    for _ in 0..changed_tiles {
        let tx = stream[cpos] as usize;
        let ty = stream[cpos + 1] as usize;
        let nruns = stream[cpos + 2] as usize;
        cpos += 3;
        let x0 = tx * 8;
        let y0 = ty * 8;
        let tw = cw.saturating_sub(x0).min(8);
        let th = ch.saturating_sub(y0).min(8);
        let total_px = tw * th;
        let mut pix_i = 0usize;
        for _ in 0..nruns {
            let rlen = stream[cpos] as usize;
            let rgb = ((stream[cpos + 1] as u32) << 16)
                | ((stream[cpos + 2] as u32) << 8)
                | (stream[cpos + 3] as u32);
            cpos += 4;
            for _ in 0..rlen {
                if pix_i >= total_px {
                    break;
                }
                let dy = pix_i / tw;
                let dx = pix_i % tw;
                prev[(y0 + dy) * cw + (x0 + dx)] = rgb;
                pix_i += 1;
            }
        }
    }

    let now = crate::timer::monotonic_ns();
    let t_ms = (now.saturating_sub(START_NS.load(Ordering::Relaxed)) / 1_000_000) as u32;
    let payload_len = (cur - (frame_hdr_off + 10)) as u32;
    write_u32_le(stream, frame_hdr_off, t_ms);
    write_u32_le(stream, frame_hdr_off + 4, payload_len);
    write_u16_le(stream, frame_hdr_off + 8, changed_tiles);
    let next_n = nframes + 1;
    write_u16_le(stream, 12, next_n);
    NFRAMES.store(next_n, Ordering::Relaxed);
    STREAM_USED.store(cur, Ordering::Relaxed);
    LAST_NS.store(now, Ordering::Relaxed);
    true
}

/// Periodic hook called from `desk::idle()`.
pub fn tick_capture() {
    if !ACTIVE.load(Ordering::Relaxed) {
        return;
    }
    let now = crate::timer::monotonic_ns();
    let last = LAST_NS.load(Ordering::Relaxed);
    if last == 0 || now.saturating_sub(last) >= CAPTURE_INTERVAL_NS {
        let _ = capture_now();
    }
}

pub fn export_frame(idx: Option<usize>, name: &str) -> bool {
    let nframes = NFRAMES.load(Ordering::Relaxed) as usize;
    if nframes == 0 {
        crate::kprintln!("[record] no captured frames to export");
        return false;
    }
    let target = idx.unwrap_or(nframes - 1);
    if target >= nframes {
        crate::kprintln!("[record] frame {} out of range (have 0..{})", target, nframes - 1);
        return false;
    }
    let Some((_, stream)) = buf_slices_mut() else {
        crate::kprintln!("[record] recording buffer not allocated");
        return false;
    };
    let used = STREAM_USED.load(Ordering::Relaxed);
    if used < HEADER_LEN || &stream[..8] != MAGIC {
        crate::kprintln!("[record] invalid stream header");
        return false;
    }
    let cw = read_u16_le(stream, 8) as usize;
    let ch = read_u16_le(stream, 10) as usize;
    let mut fb = vec![0u32; cw * ch];

    let mut pos = HEADER_LEN;
    for f in 0..=target {
        if pos + 10 > used {
            crate::kprintln!("[record] truncated stream at frame {}", f);
            return false;
        }
        let payload_len = read_u32_le(stream, pos + 4) as usize;
        let tile_count = read_u16_le(stream, pos + 8) as usize;
        pos += 10;
        let end = pos.saturating_add(payload_len);
        if end > used {
            crate::kprintln!("[record] corrupt frame {} length", f);
            return false;
        }
        let mut tpos = pos;
        for _ in 0..tile_count {
            if tpos + 3 > end {
                break;
            }
            let tx = stream[tpos] as usize;
            let ty = stream[tpos + 1] as usize;
            let nruns = stream[tpos + 2] as usize;
            tpos += 3;
            let x0 = tx * 8;
            let y0 = ty * 8;
            let tw = cw.saturating_sub(x0).min(8);
            let th = ch.saturating_sub(y0).min(8);
            let total_px = tw * th;
            let mut pix_i = 0usize;
            for _ in 0..nruns {
                if tpos + 4 > end {
                    break;
                }
                let rlen = stream[tpos] as usize;
                let rgb = ((stream[tpos + 1] as u32) << 16)
                    | ((stream[tpos + 2] as u32) << 8)
                    | (stream[tpos + 3] as u32);
                tpos += 4;
                for _ in 0..rlen {
                    if pix_i >= total_px {
                        break;
                    }
                    let dy = pix_i / tw;
                    let dx = pix_i % tw;
                    fb[(y0 + dy) * cw + (x0 + dx)] = rgb;
                    pix_i += 1;
                }
            }
        }
        pos = end;
    }

    let Some((png, ow, oh)) = crate::desk::png_enc::encode_region_capped(
        &fb,
        cw,
        0,
        0,
        cw,
        ch,
        crate::vfs::MAX_BIG_FILE_BYTES,
    ) else {
        crate::kprintln!("[record] failed to encode PNG <= {} bytes", crate::vfs::MAX_BIG_FILE_BYTES);
        return false;
    };
    if !crate::vfs::write_full(name, &png) {
        crate::kprintln!("[record] failed to write '{}' to VFS", name);
        return false;
    }
    crate::kprintln!(
        "[record] exported frame {} to {} ({}x{}, {} bytes)",
        target, name, ow, oh, png.len()
    );
    true
}

pub fn status() {
    crate::kprintln!(
        "[record] active={} frames={} stream_bytes={} max_bytes={} pages={} dropped={}",
        ACTIVE.load(Ordering::Relaxed),
        NFRAMES.load(Ordering::Relaxed),
        STREAM_USED.load(Ordering::Relaxed),
        CAP_BYTES.load(Ordering::Relaxed).saturating_sub(PREV_BYTES.load(Ordering::Relaxed)),
        PAGES.load(Ordering::Relaxed),
        DROPPED.load(Ordering::Relaxed)
    );
}

pub fn cmd(rest: &str) {
    let mut it = rest.split_whitespace();
    match it.next().unwrap_or("status") {
        "start" => {
            if start() {
                crate::desk::notify_rec_changed();
            }
        }
        "stop" => {
            stop();
            crate::desk::notify_rec_changed();
        }
        "frame" => {
            if capture_now() {
                crate::kprintln!("[record] captured frame {}", NFRAMES.load(Ordering::Relaxed).saturating_sub(1));
            } else {
                crate::kprintln!("[record] capture skipped (not recording or stream full)");
            }
        }
        "export" => {
            let a = it.next();
            let b = it.next();
            match (a, b) {
                (Some(idx_s), Some(name)) => match idx_s.parse::<usize>() {
                    Ok(i) => {
                        let _ = export_frame(Some(i), name);
                    }
                    Err(_) => crate::kprintln!("usage: record export [frame_idx] <file.png>"),
                },
                (Some(name), None) => {
                    let _ = export_frame(None, name);
                }
                _ => crate::kprintln!("usage: record export [frame_idx] <file.png>"),
            }
        }
        "clear" => {
            clear();
            crate::desk::notify_rec_changed();
        }
        "status" => status(),
        _ => crate::kprintln!("usage: record start|stop|frame|status|export [idx] <file.png>|clear"),
    }
}
