//! AFR-0001 Section 7.10 PC-only graphical cell window state (Wave 16B G0 / W16-B+).
//!
//! Frame-backed display list (<= 64 KiB, up to 16 4-KiB frames) and strip-uploaded RGBX image store
//! (<= 8 MiB live, <= 32 slots, <= 4 MiB per image via 2-page physical frame directories). Zero static `.bss`
//! growth and zero kernel heap fragmentation when Dira is closed.
//! All physical frames are returned deterministically via `frame::free()` on `clear()`.
#![allow(dead_code)]

pub const MAX_STREAM_BYTES: usize = 65_536;
pub const MAX_COMMANDS: usize = 4_096;
pub const MAX_TEXT_BYTES: usize = 1_024;

pub const OP_CLIP: u8 = 1;
pub const OP_FILL: u8 = 2;
pub const OP_BORDER: u8 = 3;
pub const OP_TEXT: u8 = 4;
pub const OP_IMAGE: u8 = 5;

pub const MAX_IMG_SLOTS: usize = 32;
pub const MAX_IMG_DIM: u32 = 1024;
pub const MAX_IMG_BYTES: usize = 4 * 1024 * 1024;
pub const MAX_LIVE_BYTES: usize = 8 * 1024 * 1024;
pub const MAX_STRIP_BYTES: usize = 65_536;

pub const ERR_OK: i32 = 0;
pub const ERR_INVAL: i32 = -1;
pub const ERR_NOENT: i32 = -2;
pub const ERR_NOMEM: i32 = -3;

const FRAME_BYTES: usize = 4096;
const PX_PER_FRAME: usize = FRAME_BYTES / 4; // 1024 RGBX pixels per 4 KiB frame
const DIR_PER_FRAME: usize = FRAME_BYTES / 8; // 512 u64 physical frame addresses per directory frame
const MAX_IMG_PAGES: usize = MAX_IMG_BYTES / FRAME_BYTES; // 1024
const MAX_STREAM_FRAMES: usize = MAX_STREAM_BYTES / FRAME_BYTES; // 16
const RESERVE_FRAMES: usize = 64;

pub struct ImgSlot {
    pub w: u16,
    pub h: u16,
    n_pages: u16,
    /// Up to 2 directory frame physical addresses (512 u64s each -> 1024 pages = 4 MiB max).
    dir: [u64; 2],
}

impl ImgSlot {
    #[inline]
    fn dir_slice(pa: u64) -> &'static [u64] {
        // SAFETY: `pa` is a live 4 KiB directory frame from `frame::alloc()` while slot is alive.
        unsafe { core::slice::from_raw_parts(crate::mem::virt_of(pa) as *const u64, DIR_PER_FRAME) }
    }

    #[inline]
    fn dir_slice_mut(pa: u64) -> &'static mut [u64] {
        // SAFETY: single-core desk/mainline context; `pa` is a uniquely owned directory frame.
        unsafe { core::slice::from_raw_parts_mut(crate::mem::virt_of(pa) as *mut u64, DIR_PER_FRAME) }
    }

    #[inline]
    fn frame_pa(&self, page_idx: usize) -> Option<u64> {
        if page_idx >= self.n_pages as usize {
            return None;
        }
        let d_pa = self.dir[page_idx >> 9];
        if d_pa == 0 {
            return None;
        }
        let pa = Self::dir_slice(d_pa)[page_idx & (DIR_PER_FRAME - 1)];
        if pa == 0 { None } else { Some(pa) }
    }

    /// Borrow a contiguous slice of RGBX pixels starting at `(col, row)` inside one 4 KiB physical frame.
    pub fn row_segment(&self, row: usize, col: usize, max_cols: usize) -> &'static [u32] {
        if row >= self.h as usize || col >= self.w as usize || max_cols == 0 {
            return &[];
        }
        let px_idx = row * (self.w as usize) + col;
        let page_idx = px_idx / PX_PER_FRAME;
        let off = px_idx % PX_PER_FRAME;
        let Some(pa) = self.frame_pa(page_idx) else {
            return &[];
        };
        let avail = (self.w as usize - col).min(max_cols).min(PX_PER_FRAME - off);
        // SAFETY: `pa` points to a valid zeroed/written 4 KiB pixel frame; `off + avail <= 1024`.
        let frame_px = unsafe { core::slice::from_raw_parts(crate::mem::virt_of(pa) as *const u32, PX_PER_FRAME) };
        &frame_px[off..off + avail]
    }

    fn write_pixel(&mut self, px_idx: usize, val: u32) {
        let page_idx = px_idx / PX_PER_FRAME;
        let off = px_idx % PX_PER_FRAME;
        if let Some(pa) = self.frame_pa(page_idx) {
            // SAFETY: uniquely owned pixel frame for this slot.
            let frame_px = unsafe { core::slice::from_raw_parts_mut(crate::mem::virt_of(pa) as *mut u32, PX_PER_FRAME) };
            frame_px[off] = val;
        }
    }
}

fn free_slot_pages(mut slot: ImgSlot) {
    for p in 0..(slot.n_pages as usize) {
        if let Some(pa) = slot.frame_pa(p) {
            crate::frame::free(pa as usize);
        }
    }
    for d in &mut slot.dir {
        if *d != 0 {
            crate::frame::free(*d as usize);
            *d = 0;
        }
    }
    slot.n_pages = 0;
}

fn alloc_slot(w: u16, h: u16) -> Option<ImgSlot> {
    let total_px = (w as usize).checked_mul(h as usize)?;
    let total_bytes = total_px.checked_mul(4)?;
    let need_pages = (total_bytes + FRAME_BYTES - 1) / FRAME_BYTES;
    if need_pages == 0 || need_pages > MAX_IMG_PAGES {
        return None;
    }
    let need_dirs = if need_pages > DIR_PER_FRAME { 2 } else { 1 };
    let avail = crate::frame::total_frames().saturating_sub(crate::frame::used_frames());
    if avail < need_pages + need_dirs + RESERVE_FRAMES {
        return None;
    }
    let mut slot = ImgSlot { w, h, n_pages: 0, dir: [0; 2] };
    for d in 0..need_dirs {
        let Some(dpa) = crate::frame::alloc() else {
            free_slot_pages(slot);
            return None;
        };
        slot.dir[d] = dpa as u64;
    }
    for p in 0..need_pages {
        let Some(ppa) = crate::frame::alloc() else {
            free_slot_pages(slot);
            return None;
        };
        let d_pa = slot.dir[p >> 9];
        ImgSlot::dir_slice_mut(d_pa)[p & (DIR_PER_FRAME - 1)] = ppa as u64;
        slot.n_pages = (p + 1) as u16;
    }
    Some(slot)
}

struct GfxState {
    active: bool,
    stream_len: usize,
    stream_n_pages: usize,
    stream_pages: [u64; MAX_STREAM_FRAMES],
    images: [Option<ImgSlot>; MAX_IMG_SLOTS],
    live_bytes: usize,
}

const NONE_IMG: Option<ImgSlot> = None;

static mut GFX: GfxState = GfxState {
    active: false,
    stream_len: 0,
    stream_n_pages: 0,
    stream_pages: [0; MAX_STREAM_FRAMES],
    images: [NONE_IMG; MAX_IMG_SLOTS],
    live_bytes: 0,
};

fn gfx_mut() -> &'static mut GfxState {
    // SAFETY: mainline / single-core desk context only.
    unsafe { &mut *core::ptr::addr_of_mut!(GFX) }
}

fn gfx_ref() -> &'static GfxState {
    // SAFETY: mainline / single-core desk context only.
    unsafe { &*core::ptr::addr_of!(GFX) }
}

/// True once the current cell window owner has submitted a valid stream or image via calls 98 / 99.
pub fn active() -> bool {
    gfx_ref().active
}

fn free_stream_pages(pages: &mut [u64; MAX_STREAM_FRAMES], n_pages: usize) {
    for p in &mut pages[..n_pages.min(MAX_STREAM_FRAMES)] {
        if *p != 0 {
            crate::frame::free(*p as usize);
            *p = 0;
        }
    }
}

/// Free all display-list and image physical frames (called on open, close, force-close, EV_CLOSED, or exit).
pub fn clear() {
    let g = gfx_mut();
    g.active = false;
    free_stream_pages(&mut g.stream_pages, g.stream_n_pages);
    g.stream_len = 0;
    g.stream_n_pages = 0;
    for slot in &mut g.images {
        if let Some(old) = slot.take() {
            free_slot_pages(old);
        }
    }
    g.live_bytes = 0;
}

/// Byte length of the current validated display-list command stream.
pub fn stream_len() -> usize {
    gfx_ref().stream_len
}

/// Copy `dst.len()` bytes starting at `off` from the frame-backed command stream.
pub fn stream_bytes(off: usize, dst: &mut [u8]) -> bool {
    let g = gfx_ref();
    let Some(end) = off.checked_add(dst.len()) else {
        return false;
    };
    if end > g.stream_len {
        return false;
    }
    let mut done = 0usize;
    while done < dst.len() {
        let pos = off + done;
        let pg = pos / FRAME_BYTES;
        let in_pg = pos % FRAME_BYTES;
        let pa = g.stream_pages[pg];
        if pa == 0 {
            return false;
        }
        let take = (dst.len() - done).min(FRAME_BYTES - in_pg);
        // SAFETY: `pa` is a valid 4 KiB stream frame and `in_pg + take <= FRAME_BYTES`.
        let src = unsafe { core::slice::from_raw_parts(crate::mem::virt_of(pa) as *const u8, FRAME_BYTES) };
        dst[done..done + take].copy_from_slice(&src[in_pg..in_pg + take]);
        done += take;
    }
    true
}

/// Read-only lookup of a live uploaded image (`id` in 1..=32).
pub fn image(id: u16) -> Option<&'static ImgSlot> {
    if id == 0 || (id as usize) > MAX_IMG_SLOTS {
        return None;
    }
    gfx_ref().images[(id - 1) as usize].as_ref()
}

/// Upload a strip (`len > 0`, <= 64 KiB) or free (`len == 0`) image slot `id` (1..=32).
pub fn upload_strip(id: u16, row_start: u16, w: u16, h: u16, data: &[u8]) -> i32 {
    if id == 0 || (id as usize) > MAX_IMG_SLOTS {
        return ERR_INVAL;
    }
    let idx = (id - 1) as usize;
    let g = gfx_mut();

    if data.is_empty() {
        if let Some(old) = g.images[idx].take() {
            let bytes = (old.w as usize) * (old.h as usize) * 4;
            free_slot_pages(old);
            g.live_bytes = g.live_bytes.saturating_sub(bytes);
            g.active = g.stream_len > 0 || g.images.iter().any(|s| s.is_some());
            return ERR_OK;
        }
        return ERR_NOENT;
    }

    if data.len() > MAX_STRIP_BYTES || w == 0 || h == 0 || (w as u32) > MAX_IMG_DIM || (h as u32) > MAX_IMG_DIM {
        return ERR_INVAL;
    }
    let row_bytes = (w as usize) * 4;
    if data.len() % row_bytes != 0 {
        return ERR_INVAL;
    }
    let strip_rows = data.len() / row_bytes;
    let row_end = match (row_start as usize).checked_add(strip_rows) {
        Some(v) if v <= (h as usize) => v,
        _ => return ERR_INVAL,
    };

    if row_start == 0 {
        let total_px = (w as usize) * (h as usize);
        let total_bytes = total_px * 4;
        if total_bytes > MAX_IMG_BYTES {
            return ERR_NOMEM;
        }
        let old_bytes = g.images[idx].as_ref().map_or(0, |s| (s.w as usize) * (s.h as usize) * 4);
        let new_live = g.live_bytes.saturating_sub(old_bytes).saturating_add(total_bytes);
        if new_live > MAX_LIVE_BYTES {
            return ERR_NOMEM;
        }
        let Some(new_slot) = alloc_slot(w, h) else {
            return ERR_NOMEM;
        };
        if let Some(old) = g.images[idx].replace(new_slot) {
            free_slot_pages(old);
        }
        g.live_bytes = new_live;
    } else {
        match g.images[idx].as_ref() {
            None => return ERR_NOENT,
            Some(slot) if slot.w != w || slot.h != h => return ERR_INVAL,
            Some(_) => {}
        }
    }

    let slot = g.images[idx].as_mut().unwrap();
    for r in 0..strip_rows {
        let dst_row = ((row_start as usize) + r) * (w as usize);
        let src_row = r * row_bytes;
        for c in 0..(w as usize) {
            let b0 = data[src_row + c * 4];
            let b1 = data[src_row + c * 4 + 1];
            let b2 = data[src_row + c * 4 + 2];
            let b3 = data[src_row + c * 4 + 3];
            slot.write_pixel(dst_row + c, u32::from_le_bytes([b0, b1, b2, b3]) & 0x00FF_FFFF);
        }
    }
    let _ = row_end;
    g.active = true;
    ERR_OK
}

/// Validate the entire AFR-0001 Section 7.10 command stream; swap active frame-backed list only if 100% valid.
pub fn submit_stream(data: &[u8]) -> i32 {
    if data.is_empty() || data.len() > MAX_STREAM_BYTES || (data.len() & 3) != 0 {
        return ERR_INVAL;
    }
    let g = gfx_mut();
    let mut off = 0usize;
    let mut count = 0usize;
    while off < data.len() {
        if count >= MAX_COMMANDS || off + 4 > data.len() {
            return ERR_INVAL;
        }
        let op = data[off];
        let pad = data[off + 1];
        let n = u16::from_le_bytes([data[off + 2], data[off + 3]]) as usize;
        if pad != 0 || n < 8 || (n & 3) != 0 || off + n > data.len() {
            return ERR_INVAL;
        }
        match op {
            OP_CLIP => {
                if n != 12 { return ERR_INVAL; }
            }
            OP_FILL => {
                if n != 16 { return ERR_INVAL; }
            }
            OP_BORDER => {
                if n != 20 || data[off + 13] != 0 || data[off + 14] != 0 || data[off + 15] != 0 {
                    return ERR_INVAL;
                }
            }
            OP_TEXT => {
                if n < 20 { return ERR_INVAL; }
                let nbytes = u16::from_le_bytes([data[off + 8], data[off + 9]]) as usize;
                let face = data[off + 10];
                if face > 2 || nbytes == 0 || nbytes > MAX_TEXT_BYTES {
                    return ERR_INVAL;
                }
                if n != 16 + ((nbytes + 3) & !3) {
                    return ERR_INVAL;
                }
                if core::str::from_utf8(&data[off + 16..off + 16 + nbytes]).is_err() {
                    return ERR_INVAL;
                }
                for &p in &data[off + 16 + nbytes..off + n] {
                    if p != 0 { return ERR_INVAL; }
                }
            }
            OP_IMAGE => {
                if n != 20 || data[off + 6] != 0 || data[off + 7] != 0 {
                    return ERR_INVAL;
                }
                let id = u16::from_le_bytes([data[off + 4], data[off + 5]]);
                let sx = u16::from_le_bytes([data[off + 12], data[off + 13]]) as u32;
                let sy = u16::from_le_bytes([data[off + 14], data[off + 15]]) as u32;
                let sw = u16::from_le_bytes([data[off + 16], data[off + 17]]) as u32;
                let sh = u16::from_le_bytes([data[off + 18], data[off + 19]]) as u32;
                if id == 0 || (id as usize) > MAX_IMG_SLOTS {
                    return ERR_INVAL;
                }
                let Some(slot) = g.images[(id - 1) as usize].as_ref() else {
                    return ERR_INVAL;
                };
                if sx.checked_add(sw).map_or(true, |e| e > slot.w as u32)
                    || sy.checked_add(sh).map_or(true, |e| e > slot.h as u32)
                {
                    return ERR_INVAL;
                }
            }
            _ => return ERR_INVAL,
        }
        off += n;
        count += 1;
    }

    let need_pages = (data.len() + FRAME_BYTES - 1) / FRAME_BYTES;
    let avail = crate::frame::total_frames().saturating_sub(crate::frame::used_frames());
    if avail < need_pages + RESERVE_FRAMES {
        return ERR_NOMEM;
    }
    let mut new_pages = [0u64; MAX_STREAM_FRAMES];
    for p in 0..need_pages {
        let Some(pa) = crate::frame::alloc() else {
            free_stream_pages(&mut new_pages, p);
            return ERR_NOMEM;
        };
        new_pages[p] = pa as u64;
        let off_s = p * FRAME_BYTES;
        let take = (data.len() - off_s).min(FRAME_BYTES);
        // SAFETY: `pa` is a newly allocated 4 KiB frame.
        let dst = unsafe { core::slice::from_raw_parts_mut(crate::mem::virt_of(pa as u64) as *mut u8, FRAME_BYTES) };
        dst[..take].copy_from_slice(&data[off_s..off_s + take]);
    }

    free_stream_pages(&mut g.stream_pages, g.stream_n_pages);
    g.stream_pages = new_pages;
    g.stream_len = data.len();
    g.stream_n_pages = need_pages;
    g.active = true;
    ERR_OK
}
