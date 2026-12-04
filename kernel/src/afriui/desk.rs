//! The AfriSovera desktop in the Sovereign UI (docs/design/afriui.md, 10 Nov 2026).
//!
//! Both kernels build this file: the PC through pc/canvas.rs, the phone (since 11 Nov, step P2 of
//! afriui-phone-plan.md) through afriui/arm_canvas.rs, which draws straight into ramfb. The 8 Nov
//! desktop (kernel/src/desk.rs) is gone. Behaviour (input ring, windows, focus, `desk` commands,
//! the apps' data) is the 8 Nov desktop's; the look is new: the Spine down the left edge (monument button, app tiles with
//! beads, status and clock), cut corners instead of round ones, each app's woven cloth as its
//! focus mark, the Circle launcher, and the mud-cloth wallpaper.
//!
//! Input never draws inside an interrupt: mouse and keyboard handlers `post` small events to
//! a lock-free ring, and `idle()` (called by the shell before it sleeps on `wfi`) drains the
//! ring, hit-tests, updates the state and redraws in mainline context. Every action is also a
//! shell command (`desk ...`), so the same code is driven by a mouse, a touch, a keyboard or a
//! test script on either kernel.

use crate::framebuffer as fb;
use core::sync::atomic::{AtomicBool, AtomicI32, AtomicU32, AtomicUsize, Ordering};

#[path = "lang.rs"]
mod lang; // the desk's words by id, in each language (LANGUAGES_PLAN.md; afriui.md section 27)
#[path = "locale.rs"]
mod locale; // numbers, plural forms and the clock per language, from Unicode CLDR (LANGUAGES_PLAN.md stage 5)
#[path = "paint.rs"]
mod paint; // the theme and every drawing function (afriui.md section 14)
#[path = "cell_abi.rs"]
pub mod cell_abi; // the cell window ABI, one copy for nia.rs and the desk (afriui.md section 25)
#[cfg(target_arch = "x86_64")]
#[path = "cell_gfx.rs"]
pub mod cell_gfx; // AFR-0001 7.10 PC-only display-list and strip image store (Wave 16B G0)
#[path = "png_enc.rs"]
pub mod png_enc; // W17-D pure Rust lossless PNG + DEFLATE encoder (PC & ARM)

// ---------------------------------------------------------------------------------------
// Damage (afriui.md section 15): a change repaints only what it touches.
// ---------------------------------------------------------------------------------------
/// A box on the desktop: (x, y, w, h).
type Rect = (i32, i32, i32, i32);
const NDMG: usize = 8;
/// The damaged boxes waiting for the next frame, and how many. Mainline only.
static mut DMG: [Rect; NDMG] = [(0, 0, 0, 0); NDMG];
static mut NDMG_USED: usize = 0;
/// Something changed that no box describes: the next frame is whole.
static FULL: AtomicBool = AtomicBool::new(true);

fn grow(r: Rect, by: i32) -> Rect {
    (r.0 - by, r.1 - by, r.2 + 2 * by, r.3 + 2 * by)
}

fn union(a: Rect, b: Rect) -> Rect {
    let (x0, y0) = (a.0.min(b.0), a.1.min(b.1));
    let (x1, y1) = ((a.0 + a.2).max(b.0 + b.2), (a.1 + a.3).max(b.1 + b.3));
    (x0, y0, x1 - x0, y1 - y0)
}

/// Mark a box for the next frame (clipped to the screen); a ninth folds all into one box.
fn damage(r: Rect) {
    let (x0, y0) = (r.0.max(0), r.1.max(0));
    let (x1, y1) = ((r.0 + r.2).min(W()), (r.1 + r.3).min(H()));
    if x1 <= x0 || y1 <= y0 {
        return;
    }
    let mut r = (x0, y0, x1 - x0, y1 - y0);
    // SAFETY: mainline only.
    unsafe {
        let d = &mut *core::ptr::addr_of_mut!(DMG);
        // a box that overlaps (or nearly touches) one already marked joins it: one redraw of the
        // windows there instead of two
        let mut k = 0;
        while k < NDMG_USED {
            let b = d[k];
            let near = grow(b, 8);
            if r.0 < near.0 + near.2 && near.0 < r.0 + r.2 && r.1 < near.1 + near.3 && near.1 < r.1 + r.3 {
                r = union(r, b);
                NDMG_USED -= 1;
                d[k] = d[NDMG_USED];
                k = 0; // the bigger box may now meet another
                continue;
            }
            k += 1;
        }
        if NDMG_USED == NDMG {
            let mut all = r;
            for b in d.iter() {
                all = union(all, *b);
            }
            d[0] = all;
            NDMG_USED = 1;
        } else {
            d[NDMG_USED] = r;
            NDMG_USED += 1;
        }
    }
}

/// A window's box with its relief shadow (what drawing it can touch).
fn win_box(a: usize) -> Rect {
    let (x, y, w, h) = win_rect(a);
    if paint::look::soft() && !st().touch {
        // the soft shadow reaches 11 pixels out and 4 down (afriui.md section 30); `damage` clips to the screen
        paint::look::shadow_box(x, y, w, h)
    } else {
        (x, y, w + 4, h + 4)
    }
}

#[derive(Clone, Copy, PartialEq)]
struct CloudSnap {
    open: bool,
    enabled: bool,
    ai_worker: bool,
    peers: u8,
    paired_peers: u8,
    gen: u64,
    host_active: bool,
    wall_active: bool,
    link_active: bool,
    setup_open: bool,
    setup_state: u8,
    sync_active: bool,
    ai_worker_active: bool,
    ai_jobs: u32,
}

/// What the desktop shows, as far as the frame is concerned (compared before and after a
/// batch of input, to find the boxes that changed).
#[derive(Clone, Copy, PartialEq)]
struct Snap {
    wins: [(bool, Rect); NWIN],
    z: [usize; NWIN],
    nz: usize,
    launcher: bool,
    sel: usize,
    notes: bool,
    unread: usize,
    nnotes: usize,
    toast: Option<Rect>,
    hover: Option<usize>,
    lang: (bool, usize, usize, bool),
    files_sel: Option<usize>,
    touch: bool,
    wall: bool,
    clock24: bool,
    size: (i32, i32),
    ghost: Option<Rect>,
    wifi: (u64, bool, bool, bool),
    adviser: (bool, u8, u8, u16),
    cloud: CloudSnap,
    health: (u8, bool, u8),
    cloud_ui: (u8, Option<u8>, bool, bool),
    look: (u8, bool),
    ui_scale: (u8, u8),
    rec: bool,
    kazi: (bool, u8, u16),
    #[cfg(target_arch = "x86_64")]
    files_gen: (bool, u16),
    picha: (bool, u16, u8, u8, u16, u16),
    studio: (bool, u8, bool, bool, u16),
    afrifind: bool,
}

fn snap() -> Snap {
    let s = st();
    let mut wins = [(false, (0, 0, 0, 0)); NWIN];
    for (a, w) in wins.iter_mut().enumerate() {
        *w = (s.wins[a].open && !s.wins[a].min, win_box(a));
    }
    Snap {
        wins,
        z: s.z,
        nz: s.nz,
        launcher: s.launcher,
        sel: s.sel,
        notes: s.notes_open,
        unread: s.unread,
        nnotes: s.nnotes,
        toast: paint::toast_place(), // set, not yet timed out: its expiry must damage it
        hover: s.hover_close,
        lang: (s.lang_list, s.lang_sel, s.lang_top, s.lang_hover),
        files_sel: s.files_sel,
        touch: s.touch,
        wall: s.wallpaper,
        clock24: s.clock24,
        size: (W(), H()),
        ghost: ghost(),
        wifi: (s.wifi_gen, wifi_present(), wifi_ready(), running_app_name().is_some()),
        adviser: (s.adviser_open, s.adviser_btn, s.adviser_shown_ram, s.adviser_shown_ms),
        cloud: CloudSnap {
            open: s.cloud_open,
            enabled: s.cloud_enabled,
            ai_worker: s.cloud_ai_worker,
            peers: s.cloud_peers,
            paired_peers: cloud_paired_peers(),
            gen: s.cloud_gen,
            host_active: cloud_host_active(),
            wall_active: cloud_wall_active(),
            link_active: cloud_link_active(),
            setup_open: s.cloud_setup_open,
            setup_state: s.cloud_setup_state,
            sync_active: cloud_sync_active(),
            ai_worker_active: cloud_ai_worker_active(),
            ai_jobs: cloud_ai_jobs(),
        },
        health: if !paint::one()
            && ((s.wins[App::Settings as usize].open && !s.wins[App::Settings as usize].min)
                || (s.wins[App::About as usize].open && !s.wins[App::About as usize].min))
        {
            scheduler_health()
        } else {
            (0, false, 0)
        },
        cloud_ui: (s.cloud_tab, s.cloud_notice.map(|m| m as u8), cloud_spot_active(), cloud_vpn_active()),
        look: (paint::look::corners() as u8, paint::look::glass_switch()),
        ui_scale: screen_scale_info(),
        rec: recording(),
        kazi: (s.kazi_open, s.kazi_filter, s.kazi_gen),
        #[cfg(target_arch = "x86_64")]
        files_gen: (
            FILES_SEARCH_ACTIVE.load(Ordering::Relaxed),
            FILES_SEARCH_GEN.load(Ordering::Relaxed),
        ),
        picha: picha_snap(),
        studio: studio_snap(),
        afrifind: afrifind_locked(),
    }
}

/// The boxes that changed between two snapshots; false when the change has no box (redraw all).
fn diff(a: &Snap, b: &Snap) -> bool {
    if a.touch != b.touch || a.wall != b.wall || a.size != b.size || a.lang != b.lang || a.look != b.look || a.ui_scale != b.ui_scale {
        return false;
    }
    let spine = dock_box();
    let top = |s: &Snap| if s.nz == 0 { None } else { Some(s.z[s.nz - 1]) };
    let zpos = |s: &Snap, w: usize| s.z[..s.nz].iter().position(|&v| v == w);
    for w in 0..NWIN {
        let (va, ra) = a.wins[w];
        let (vb, rb) = b.wins[w];
        let moved = (va, ra) != (vb, rb);
        let restacked = zpos(a, w) != zpos(b, w);
        let focus = (top(a) == Some(w)) != (top(b) == Some(w));
        if moved || restacked || focus {
            if va {
                damage(ra);
            }
            if vb {
                damage(rb);
            }
            damage(spine); // its beads
        }
    }
    if a.launcher != b.launcher || (b.launcher && a.sel != b.sel) {
        damage(paint::panel_box(launcher_box()));
        damage(grow(circle_info_box(), 4));
        damage(spine);
    }
    if a.notes != b.notes || a.unread != b.unread || a.nnotes != b.nnotes {
        if a.notes || b.notes {
            damage(paint::panel_box(notes_box()));
        }
        damage(spine); // the bell
    }
    if a.toast != b.toast {
        for t in [a.toast, b.toast].into_iter().flatten() {
            damage(t);
        }
    }
    if a.hover != b.hover {
        for w in [a.hover, b.hover].into_iter().flatten() {
            damage(grow(title_buttons(w).0, 1));
        }
    }
    if a.files_sel != b.files_sel && b.wins[App::Files as usize].0 {
        damage(b.wins[App::Files as usize].1);
    }
    #[cfg(target_arch = "x86_64")]
    if a.files_gen != b.files_gen && b.wins[App::Files as usize].0 {
        damage(b.wins[App::Files as usize].1);
    }
    if (a.wifi != b.wifi || a.cloud != b.cloud || a.cloud_ui != b.cloud_ui) && b.wins[App::Settings as usize].0 {
        damage(b.wins[App::Settings as usize].1);
    }
    if a.clock24 != b.clock24 {
        damage(spine);
    }
    if a.ghost != b.ghost {
        // the resize or snap outline (section 33): its old and new place
        for g in [a.ghost, b.ghost].into_iter().flatten() {
            damage(grow(g, 2));
        }
    }
    if a.adviser != b.adviser {
        damage(paint::panel_box(adviser_rect_geom()));
    }
    if a.health != b.health {
        if b.wins[App::Settings as usize].0 {
            damage(b.wins[App::Settings as usize].1);
        }
        if b.wins[App::About as usize].0 {
            damage(b.wins[App::About as usize].1);
        }
    }
    if a.rec != b.rec {
        damage(spine);
    }
    if a.kazi != b.kazi {
        damage(paint::panel_box(kazi_box()));
    }
    if a.picha != b.picha {
        damage(paint::panel_box(picha_box()));
    }
    if a.studio != b.studio {
        damage(paint::panel_box(studio_box()));
        if a.studio.0 != b.studio.0 {
            damage(dock_box());
        }
    }
    if a.afrifind != b.afrifind {
        damage(paint::panel_box(paint::afrifind_lock_box()));
    }
    true
}

/// The network state the desktop last showed (settle redraws its places when it changes).
static mut LAST_NET: Option<(bool, [u8; 4], bool, bool)> = None;

fn rect_touches(a: Rect, b: Rect) -> bool {
    a.0 < b.0 + b.2 && b.0 < a.0 + a.2 && a.1 < b.1 + b.3 && b.1 < a.1 + a.3
}

fn rect_within(r: Rect, o: Rect) -> bool {
    r.0 >= o.0 && r.1 >= o.1 && r.0 + r.2 <= o.0 + o.2 && r.1 + r.3 <= o.1 + o.3
}

fn clamp_screen(r: Rect) -> Rect {
    let (x0, y0) = (r.0.max(0), r.1.max(0));
    let (x1, y1) = ((r.0 + r.2).min(W()), (r.1 + r.3).min(H()));
    (x0, y0, (x1 - x0).max(0), (y1 - y0).max(0))
}

fn expand_for_glass_boxes(boxes: &mut [Rect; NDMG], n: &mut usize) {
    if !paint::look::glass() || *n == 0 {
        return;
    }
    let s = st();
    let circle_pan = s.launcher.then(|| paint::panel_box(launcher_box()));
    let info_op = paint::info_opaque();
    let mut panels: [Option<Rect>; 7] = [None; 7];
    let mut np = 0usize;
    if s.notes_open {
        panels[np] = Some(paint::panel_box(notes_box()));
        np += 1;
    }
    if let Some(tb) = paint::toast_place() {
        panels[np] = Some(tb);
        np += 1;
    }
    if let Some(ab) = adviser_box() {
        panels[np] = Some(ab);
        np += 1;
    }
    if s.kazi_open {
        panels[np] = Some(paint::panel_box(kazi_box()));
        np += 1;
    }
    if picha_snap().0 {
        panels[np] = Some(paint::panel_box(picha_box()));
        np += 1;
    }
    if studio_snap().0 {
        panels[np] = Some(paint::panel_box(studio_box()));
        np += 1;
    }
    if afrifind_locked() {
        panels[np] = Some(paint::panel_box(paint::afrifind_lock_box()));
        np += 1;
    }

    // Loop expansion + re-coalesce until convergence so merged boxes never partially clip a glass panel.
    for _pass in 0..16 {
        let mut changed = false;
        for b in boxes[..*n].iter_mut() {
            if let Some(cp) = circle_pan {
                if !rect_within(*b, info_op) && rect_touches(*b, cp) && !rect_within(clamp_screen(cp), *b) {
                    *b = clamp_screen(union(*b, cp));
                    changed = true;
                }
            }
            for p in panels[..np].iter().flatten() {
                if rect_touches(*b, *p) && !rect_within(clamp_screen(*p), *b) {
                    *b = clamp_screen(union(*b, *p));
                    changed = true;
                }
            }
        }

        // Re-coalesce expanded damage boxes so overlapping glass surfaces draw and blur once.
        let mut k = 0usize;
        while k < *n {
            let mut merged = false;
            let mut j = k + 1;
            while j < *n {
                let near = grow(boxes[j], 8);
                if rect_touches(boxes[k], near) {
                    boxes[k] = union(boxes[k], boxes[j]);
                    *n -= 1;
                    boxes[j] = boxes[*n];
                    merged = true;
                    changed = true;
                } else {
                    j += 1;
                }
            }
            if !merged {
                k += 1;
            }
        }
        if !changed {
            break;
        }
    }
}

/// Draw what is waiting: the whole desktop, or only the damaged boxes.
fn frame(want: bool) {
    let set = App::Settings as usize;
    if st().lang_list && !(st().wins[set].open && !st().wins[set].min) {
        lang_list_close();
        FULL.store(true, Ordering::Relaxed);
    }
    // SAFETY: mainline only.
    let mut n = unsafe { core::mem::replace(&mut *core::ptr::addr_of_mut!(NDMG_USED), 0) };
    // SAFETY: mainline only.
    unsafe { FRAME_ROWS = 0 };
    let (us, whole) = if FULL.swap(false, Ordering::Relaxed) || (want && n == 0) {
        paint::draw();
        // SAFETY: as above.
        (unsafe { FRAME_ROWS = H().max(0) as u64; paint::DRAW_US.0 }, true)
    } else if n > 0 {
        // SAFETY: mainline only; a copy, so the static is not borrowed while paint runs.
        let mut boxes: [Rect; NDMG] = unsafe { DMG };
        expand_for_glass_boxes(&mut boxes, &mut n);
        paint::draw_damage(&boxes[..n]);
        // SAFETY: as above.
        (unsafe { FRAME_ROWS = boxes[..n].iter().map(|b| b.3.max(0) as u64).sum(); paint::PART_US.0 }, false)
    } else {
        return;
    };
    let s_cur = st();
    if !s_cur.touch && s_cur.px >= 0 && s_cur.py >= 0 {
        update_cursor_kind(s_cur.px, s_cur.py);
    }
    let us32 = us.min(u32::MAX as u64) as u32;
    LAST_FRAME_US.store(us32, Ordering::Relaxed);
    if whole {
        if ADVISER_ARMED.load(Ordering::Relaxed) && us32 > 16_000 {
            SLOW_FRAME_STREAK.fetch_add(1, Ordering::Relaxed);
        } else {
            SLOW_FRAME_STREAK.store(0, Ordering::Relaxed);
        }
    }
}

/// The rows the last frame redrew: the sum of its damage boxes' heights, or the whole height for a full frame,
/// 0 when nothing was drawn (the `desk cell` verbs report it; the same on both kernels).
static mut FRAME_ROWS: u64 = 0;

/// `desk verify`: hash every row as the partial frames left it, redraw everything, count the
/// rows that differ (0 = the damage boxes missed nothing).
static mut ROWS: [u64; crate::canvas::MAX_H] = [0; crate::canvas::MAX_H];
static mut ROWS_NOW: [u64; crate::canvas::MAX_H] = [0; crate::canvas::MAX_H];
fn row_hashes(out: &mut [u64]) {
    let (cw, ch) = (crate::canvas::width(), crate::canvas::height());
    let px = crate::canvas::pixels();
    if !crate::canvas::ready() {
        return;
    }
    for (y, h) in out.iter_mut().enumerate().take(ch) {
        let mut v: u64 = 0xcbf2_9ce4_8422_2325;
        for x in 0..cw {
            // SAFETY: inside the canvas.
            v = (v ^ unsafe { *px.add(y * cw + x) } as u64).wrapping_mul(0x100_0000_01b3);
        }
        *h = v;
    }
}

/// The desktop's size in logical pixels: the PC canvas (kernel/src/pc/canvas.rs) over the desk's scale (afriui.md
/// sections 13 and 29), read at every use so `screen ui` re-lays the desktop out. Every layout number, hit test and
/// damage box in this file is in these logical pixels at every scale; only paint.rs's primitives meet physical ones.
#[allow(non_snake_case)]
fn W() -> i32 {
    crate::canvas::logical_w() as i32
}
#[allow(non_snake_case)]
fn H() -> i32 {
    crate::canvas::logical_h() as i32
}

// ---------------------------------------------------------------------------------------
// Palette: Earth and Night (afriui.md section 4). Every colour on screen comes from
// this table.
// ---------------------------------------------------------------------------------------

// ---------------------------------------------------------------------------------------
// Layout (section 6): derived from W/H and the Spine, never a literal screen size.
// ---------------------------------------------------------------------------------------
const SPINE_P: i32 = 44; // pointer Spine: 40 px of night + a 4 px woven edge
const SPINE_T: i32 = 56; // touch Spine: room for 44 px tiles
const WEAVE: i32 = 4; // the woven edge
const TOP: i32 = 0; // no top bar: windows keep the whole height
const TITLE_P: i32 = 26; // pointer lintel: a 6 px cloth + 20 px for the title (review S1)
const TITLE_T: i32 = 34; // touch lintel
const TILE_P: i32 = 32; // pointer Spine tile
const TILE_T: i32 = 44; // touch Spine tile (44 px minimum touch target)
const CUT: i32 = 8; // a window's cut corners (top left, bottom right)

#[derive(Clone, Copy, PartialEq, Eq)]
enum App {
    Files = 0,
    Terminal = 1,
    Settings = 2,
    About = 3,
    Cell = 4, // an app's cell window (afriui.md section 24): no Spine or Circle tile yet
}
/// Window state (`wins`, `z`, `HOME`) has a place for every kind; the Spine, the Circle, the keyboard walk and
/// Super+1..4 show only the first NTILES (the architect's split, 13 Nov).
const NWIN: usize = 5;
const NTILES: usize = 4;
/// The narrowest logical width the desk lays out (the architect, 22 Nov): a phone held upright, 360 px; landscape and
/// the pointer profile keep 640. The PC's canvas holds the same number (canvas::MIN_PORTRAIT_W).
pub(super) const MIN_LOGICAL_W: i32 = 360;
#[cfg(target_arch = "x86_64")]
const _: () = assert!(MIN_LOGICAL_W as usize == crate::canvas::MIN_PORTRAIT_W);
/// Narrower than this, the lying bar stacks network and power in one column by the bell, and its app tiles give way
/// from the right (the Circle holds every app). 482 = the four tiles (to 286) + 6 + the wide right group (190).
const BAR_WIDE: i32 = 482;
/// The trial strip above the lying bar when the phrase does not fit beside the bell (the designer: 24 px, a touch
/// target at the screen's foot with room round the 8 px cap).
pub(super) const TRIAL_STRIP_H: i32 = 24;
/// The gap between the trial mark's phrase on the lying bar and the network glyph: the bar's own gap between tiles
/// (the desk designer, 22 Nov).
pub(super) const TRIAL_GLYPH_GAP: i32 = 10;

/// Bundled apps with a Circle tile after the system apps (afriui.md section 32): (the bundled name, the tile's label,
/// the line the shell takes). Compiled in; nothing on disk adds a tile. The line is this constant, never built from a
/// file name or a title (the architect, 14 Nov). A label is the app's own name, the same in every language.
const CIRCLE_APPS: [(&str, &[u8], &str); 3] = [
    ("andika.wasm", b"Andika", "nia andika.wasm"),
    ("hati.wasm", b"Hati", "nia hati.wasm"),
    ("hesabu.wasm", b"Hesabu", "nia hesabu.wasm"),
];
/// Open with (OPEN_WITH_PLAN.md section 5; the architect's verdict, 22 Nov): a file's ending and the bundled app that
/// opens it. Compiled in; nothing on disk adds a row. Files' Open and the per-file grant read this one table, and an
/// ending is matched byte for byte (".MD" is not ".md"). Nothing opens with a guess.
pub const OPEN_WITH: [(&[u8], &str); 3] = [(b".md", "hati.wasm"), (b".csv", "hesabu.wasm"), (b".txt", "andika.wasm")];
/// Sidecars: `<name><suffix>` belongs to `<name>` (Hesabu's formats). Not listed in Files while `<name>` is there,
/// never opened, deleted with `<name>`; once `<name>` is gone it shows dimmed as "left over", so it can be deleted.
/// An app that adds a sidecar adds its suffix here, nowhere else.
pub const SIDECARS: [&[u8]; 1] = [b".fmt"];
/// The file Files' Open chose for the app it starts (OPEN_WITH_PLAN.md section 2): the name's bytes, their length and
/// the CIRCLE_APPS index + 1 (0: none). Set only by Files' Open, with the tile's line; dropped with that line
/// (`launch_drop`) and by a tile's start; taken once when an app starts (`open_take`). Never on disk.
static mut OPEN_REC: ([u8; 24], usize, usize) = ([0; 24], 0, 0);

/// The name Files opened `app` with, taken (cleared) so it can never reach a later run: its length, the name in
/// `out`; 0 when `app` was started without one (a tile, the shell). Any start clears the record. Mainline only.
pub fn open_take(app: &str, out: &mut [u8; 24]) -> usize {
    // SAFETY: mainline only (Files' Open, a tile, an app's start).
    let r = unsafe { &mut *core::ptr::addr_of_mut!(OPEN_REC) };
    let n = if r.2 > 0 && CIRCLE_APPS[r.2 - 1].0 == app {
        out[..r.1].copy_from_slice(&r.0[..r.1]);
        r.1
    } else {
        0
    };
    *r = ([0; 24], 0, 0);
    n
}

fn open_clear() {
    // SAFETY: mainline only.
    unsafe { *core::ptr::addr_of_mut!(OPEN_REC) = ([0; 24], 0, 0) };
}
/// The line a tile or Files asked for: 0 none, 1..=CIRCLE_APPS.len() for CIRCLE_APPS,
/// DIRA_LAUNCH for Browser (Dira), WASM_LAUNCH for a bundled `.wasm` launched from Files.
static LAUNCH: AtomicUsize = AtomicUsize::new(0);
const DIRA_LAUNCH: usize = 0x1000;
const DIRA_LIVE_LAUNCH: usize = 0x1001;
const WASM_LAUNCH: usize = 0x2000;
/// Command line `"nia <name>"` for `WASM_LAUNCH` (mainline only, same as `OPEN_REC`).
static mut WASM_CMD: ([u8; 32], usize) = ([0; 32], 0);

/// The shell's prompt takes a tile's line (shell.rs `prompt_getc`).
pub fn launch_take() -> Option<&'static str> {
    match LAUNCH.swap(0, Ordering::Relaxed) {
        0 => None,
        DIRA_LAUNCH => Some("dira file home.html"),
        DIRA_LIVE_LAUNCH => Some("dira file home.html"),
        200 => Some("africloud status"),
        201 => Some("afrisync status"),
        202 => Some("dira http://127.0.0.1/webmail"),
        203 => Some("afriai status"),
        204 => Some("afrimail status"),
        WASM_LAUNCH => {
            // SAFETY: mainline only; written before `WASM_LAUNCH` is stored.
            let (buf, len) = unsafe { &*core::ptr::addr_of!(WASM_CMD) };
            core::str::from_utf8(&buf[..(*len).min(buf.len())]).ok()
        }
        k if k <= CIRCLE_APPS.len() => Some(CIRCLE_APPS[k - 1].2),
        _ => None,
    }
}

/// Start Dira (the browser) from the Circle's Browser button.
fn launch_dira() {
    st().launcher = false;
    if circle_busy() {
        notify_msg(lang::Msg::CircleBusy);
        crate::kprintln!("[desk] circle: dira not started, the shell is busy");
        return;
    }
    open_clear();
    LAUNCH.store(DIRA_LAUNCH, Ordering::Relaxed);
    crate::kprintln!("[desk] circle: start dira");
}

/// Auto-open live DuckDuckGo Lite in Dira after Wi-Fi acquires an IP lease.
#[cfg(target_arch = "x86_64")]
fn launch_dira_live() {
    if cell_owned() || circle_busy() {
        return;
    }
    st().launcher = false;
    open_clear();
    LAUNCH.store(DIRA_LIVE_LAUNCH, Ordering::Relaxed);
    crate::kprintln!("[desk] wifi: launch dira live");
}

/// A key came first: the tile's line is dropped.
pub fn launch_drop() {
    LAUNCH.store(0, Ordering::Relaxed);
    open_clear(); // the file goes with the line
}

/// The Circle's tiles: the system apps, then the bundled apps of CIRCLE_APPS that passed the boot check.
fn ntile() -> usize {
    NTILES + CIRCLE_APPS.iter().filter(|a| crate::nia::bundled_ok(a.0)).count()
}

/// Tile i (NTILES or more) as an index into CIRCLE_APPS.
fn circle_app(i: usize) -> Option<usize> {
    (0..CIRCLE_APPS.len()).filter(|&k| crate::nia::bundled_ok(CIRCLE_APPS[k].0)).nth(i.checked_sub(NTILES)?)
}

/// An app tile cannot start now: the shell is running something (a command, the pager, an app).
fn circle_busy() -> bool {
    !crate::shell::at_prompt() || crate::nia::app_running()
}
static WAS_BUSY: AtomicBool = AtomicBool::new(false);

/// A tile's id as `desk circle` and the walk print it.
fn tile_id(i: usize) -> &'static str {
    match circle_app(i) {
        Some(k) => CIRCLE_APPS[k].0,
        None => APPS[i].id(),
    }
}

/// An app tile clicked (or Enter on the walk): the shell's prompt takes its line, or a toast says why not.
fn circle_start(k: usize) {
    st().launcher = false;
    if circle_busy() {
        notify_msg(lang::Msg::CircleBusy);
        crate::kprintln!("[desk] circle: {} not started, the shell is busy", CIRCLE_APPS[k].0);
        return;
    }
    open_clear(); // a tile starts its app with no file
    LAUNCH.store(k + 1, Ordering::Relaxed);
    crate::kprintln!("[desk] circle: start {}", CIRCLE_APPS[k].0);
}

/// A tile clicked or chosen: a system app opens, an app tile starts.
fn circle_pick(i: usize) {
    match circle_app(i) {
        Some(k) => circle_start(k),
        None => {
            st().launcher = false;
            let was = st().wins[i].open;
            open(i);
            log(if was { b"focus " } else { b"open " }, i);
        }
    }
}
const APPS: [App; NWIN] = [App::Files, App::Terminal, App::Settings, App::About, App::Cell];

impl App {
    /// The window's name as a person reads it, in the desk's language.
    fn name(self) -> &'static [u8] {
        lang::t([lang::Msg::AppFiles, lang::Msg::AppTerminal, lang::Msg::AppSettings, lang::Msg::AppAbout, lang::Msg::AppCell][self as usize])
    }
    fn id(self) -> &'static str {
        ["files", "terminal", "settings", "about", "cell"][self as usize]
    }
    fn from(s: &str) -> Option<App> {
        APPS.iter().copied().find(|a| a.id() == s || (s.len() >= 3 && a.id().starts_with(s)))
    }
}

/// A window. x, y, w, h are its normal place and size (the rest rectangle); a maximised or snapped window keeps them
/// and stores only its state, so its place is worked out from the free space at every layout and a change of
/// resolution, scale or Spine keeps it filling the space (afriui.md section 33, the architect's point 1).
#[derive(Clone, Copy)]
struct Win {
    open: bool,
    min: bool,
    x: i32,
    y: i32,
    w: i32,
    h: i32,
    fit: Fit,
}
const WIN0: Win = Win { open: false, min: false, x: 0, y: 0, w: 0, h: 0, fit: Fit::Normal };

/// How a window fills the screen (section 33).
#[derive(Clone, Copy, PartialEq)]
enum Fit {
    Normal,
    Max,
    Left,
    Right,
}

/// The smallest size the pointer may resize each app's window to (logical pixels; section 33, point 3). The cell
/// window's width also keeps its lintel's minimum (`cell_min_w`).
const MIN_SIZE: [(i32, i32); NWIN] = [(240, 150), (260, 140), (300, 220), (240, 180), (120, 80)];

/// Default pointer-profile windows (afriui.md section 14): each app's centre as an offset
/// from the middle of the free space right of the Spine, and its size: a cascade round the
/// middle at any screen size, every lintel on the screen.
const HOME: [(i32, i32, i32, i32); NWIN] = [(-150, -70, 372, 250), (40, 50, 410, 260), (-70, -30, 380, 300), (110, -20, 330, 300), (0, 0, 410, 360)];

/// Where app a's window opens: (x, y, w, h), clamped to the screen.
fn home(a: usize) -> (i32, i32, i32, i32) {
    let (dx, dy, w, h) = HOME[a];
    let sw = SPINE_P;
    let w = w.min(W() - sw - 8);
    let h = h.min(H() - TOP - 8);
    let (cx, cy) = (sw + (W() - sw) / 2, TOP + (H() - TOP) / 2);
    ((cx + dx - w / 2).clamp(sw + 4, W() - w), (cy + dy - h / 2).clamp(TOP, H() - h), w, h)
}

const NNOTE: usize = 16;
const NOTE_LEN: usize = 44;

pub(super) const WIFI_MAX: usize = 20;
#[cfg(target_arch = "x86_64")]
const _: () = assert!(WIFI_MAX == crate::wifinet::MAX_GUI_SSIDS);

pub(super) const PERF_PEAK: u8 = 0;
pub(super) const PERF_TOGETHER: u8 = 1;

struct State {
    shown: bool,
    touch: bool,
    wins: [Win; NWIN],
    z: [usize; NWIN], // stacking order of the open, not-minimised windows: z[0] bottom
    nz: usize,
    launcher: bool,
    notes_open: bool,
    /// The power panel (14 Nov, the owner could not shut down from the desk): 0 closed, 1 the menu, 2 "Shut down
    /// now?", 3 "Restart now?".
    power: u8,
    notes: [[u8; NOTE_LEN]; NNOTE],
    note_len: [usize; NNOTE],
    /// The catalogue id a notice came from (stage 6): drawn as t(id) at paint time, so it follows a language switch.
    /// None for text from outside the catalogue (`desk notify`, an app), which stays as posted.
    note_msg: [Option<lang::Msg>; NNOTE],
    nnotes: usize,
    unread: usize,
    toast_until: u64,
    drag: Option<(usize, i32, i32)>,
    drag_moved: bool,
    /// Where the press that started a drag was, and the window's normal place then (a drag of a maximised window
    /// restores it only once the pointer has moved 4 px; an edge snap keeps the place it was dragged from).
    press: (i32, i32),
    drag_from: (i32, i32),
    /// The last press on a title: the window, when (ms) and where. A second press within 400 ms and 4 px arms a
    /// double click (`dbl`), which maximises or restores on its release if the pointer did not drag.
    last_title: (usize, u64, i32, i32),
    dbl: bool,
    /// A pointer resize under way (section 33, point 4): the window, which edges (1 right, 2 bottom, 3 both), the
    /// press point, the size at the press, and the size the outline shows; applied on release.
    resize: Option<(usize, u8, i32, i32, i32, i32)>,
    resize_to: (i32, i32),
    /// The half an edge drag would snap to on release (shown as an outline while dragging).
    snap_hint: Fit,
    files_sel: Option<usize>,
    /// Files' status line: a catalogue id and the bytes its gap shows (a name, an ending, an app).
    files_note: Option<lang::Msg>,
    files_arg: [u8; 96],
    files_arg_n: usize,
    /// The file a first Delete asked about (its slot and its name): a second Delete on the same slot holding the same
    /// name deletes it; any other key or click forgets it.
    files_del: Option<(usize, [u8; 24], usize)>,
    /// The last press on a Files row: the slot and when (ms); a second within 400 ms opens it (pointer only).
    files_last: (usize, u64),
    wallpaper: bool,
    clock24: bool,
    hover_close: Option<usize>,
    lang_list: bool,  // the language list panel is open (Settings > Display > Language)
    lang_sel: usize,  // the row the keyboard outline is on (an index into lang::LANGS)
    lang_top: usize,  // the first row shown (the list scrolls past LANG_ROWS languages)
    lang_hover: bool, // the pointer is over the Language chip
    px: i32,
    py: i32,
    last_minute: u64,
    frames: u64,
    dock_clicks: u64,
    welcomed: bool,
    sel: usize, // the app chosen in the Circle by the keyboard walk
    motion: bool, // motion on (afriui.md section 7 and 17); Settings and `desk motion` switch it
    wifi_open: bool,
    wifi_show_pass: bool,
    wifi_ssids: [([u8; 32], usize, i16, bool, u8); WIFI_MAX],
    wifi_n: usize,
    wifi_page: usize,
    wifi_sel: Option<usize>,
    wifi_pass: [u8; 64],
    wifi_pass_n: usize,
    wifi_diag_edit: bool,
    wifi_diag_ip: [u8; 24],
    wifi_diag_ip_n: usize,
    wifi_msg: &'static str,
    wifi_gen: u64,
    perf_mode: u8,
    adviser_open: bool,
    adviser_suppressed: bool,
    adviser_parked: bool,
    adviser_btn: u8,
    settings_speed_sel: bool,
    adviser_sim_ram: u8,
    adviser_sim_ms: u16,
    adviser_ram_pct: u8,
    adviser_parked_apps: u8,
    adviser_shown_ram: u8,
    adviser_shown_ms: u16,
    adviser_slow_latched: bool,
    cloud_open: bool,
    cloud_enabled: bool,
    cloud_ai_worker: bool,
    cloud_peers: u8,
    cloud_gen: u64,
    cloud_setup_open: bool,
    cloud_setup_state: u8, // 0=idle, 1=preview, 2=applied, 3=rolled_back, 4=refused
    cloud_tab: u8, // 0=Overview, 1=Pair&Sync, 2=Web&Mail, 3=Net&AI
    cloud_notice: Option<lang::Msg>,
    kazi_open: bool,
    kazi_filter: u8, // 0=All, 1=Open, 2=Done
    kazi_gen: u16,
}

static mut S: State = State {
    shown: false,
    touch: cfg!(target_arch = "aarch64"),
    wins: [WIN0; NWIN],
    z: [0; NWIN],
    nz: 0,
    launcher: false,
    notes_open: false,
    power: 0,
    notes: [[0; NOTE_LEN]; NNOTE],
    note_len: [0; NNOTE],
    note_msg: [None; NNOTE],
    nnotes: 0,
    unread: 0,
    toast_until: 0,
    drag: None,
    drag_moved: false,
    press: (0, 0),
    drag_from: (0, 0),
    last_title: (usize::MAX, 0, 0, 0),
    dbl: false,
    resize: None,
    resize_to: (0, 0),
    snap_hint: Fit::Normal,
    files_sel: None,
    files_note: None,
    files_arg: [0; 96],
    files_arg_n: 0,
    files_del: None,
    files_last: (usize::MAX, 0),
    wallpaper: true,
    clock24: true,
    hover_close: None,
    lang_list: false,
    lang_sel: 0,
    lang_top: 0,
    lang_hover: false,
    px: 0,
    py: 0,
    last_minute: u64::MAX,
    frames: 0,
    dock_clicks: 0,
    welcomed: false,
    sel: 0,
    motion: true,
    wifi_open: false,
    wifi_show_pass: false,
    wifi_ssids: [([0; 32], 0, 0, false, 0); WIFI_MAX],
    wifi_n: 0,
    wifi_page: 0,
    wifi_sel: None,
    wifi_pass: [0; 64],
    wifi_pass_n: 0,
    wifi_diag_edit: false,
    wifi_diag_ip: [0; 24],
    wifi_diag_ip_n: 0,
    wifi_msg: "",
    wifi_gen: 0,
    perf_mode: PERF_PEAK,
    adviser_open: false,
    adviser_suppressed: false,
    adviser_parked: false,
    adviser_btn: 0,
    settings_speed_sel: false,
    adviser_sim_ram: 0,
    adviser_sim_ms: 0,
    adviser_ram_pct: 0,
    adviser_parked_apps: 0,
    adviser_shown_ram: 0,
    adviser_shown_ms: 0,
    adviser_slow_latched: false,
    cloud_open: false,
    cloud_enabled: false,
    cloud_ai_worker: false,
    cloud_peers: 0,
    cloud_gen: 0,
    cloud_setup_open: false,
    cloud_setup_state: 0,
    cloud_tab: 0,
    cloud_notice: None,
    kazi_open: false,
    kazi_filter: 0,
    kazi_gen: 0,
};

const MAX_TASKS: usize = 32;
const TASK_LEN: usize = 48;

#[derive(Clone, Copy)]
pub(super) struct TaskItem {
    pub done: bool,
    pub prio: bool,
    pub len: u8,
    pub text: [u8; TASK_LEN],
}

static mut KAZI_ITEMS: Option<alloc::vec::Vec<TaskItem>> = None;
static mut KAZI_LOADED: bool = false;

static LAST_FRAME_US: AtomicU32 = AtomicU32::new(0);
static SLOW_FRAME_STREAK: AtomicU32 = AtomicU32::new(0);
static ADVISER_ARMED: AtomicBool = AtomicBool::new(false);
static CELL_PARKED: AtomicBool = AtomicBool::new(false);

static WIFI_SCAN_REQ: AtomicBool = AtomicBool::new(false);
static WIFI_CONN_REQ: AtomicBool = AtomicBool::new(false);
static WIFI_SAVE_REQ: AtomicBool = AtomicBool::new(false);
static WIFI_DIAG_SEND_REQ: AtomicBool = AtomicBool::new(false);

#[cfg(target_arch = "x86_64")]
static mut RESIZE_ORIG: (i32, i32, i32, i32) = (0, 0, 0, 0);
#[cfg(target_arch = "x86_64")]
static mut CELL_GFX_PX: u32 = 0;
#[cfg(target_arch = "x86_64")]
static FILES_SORT_SIZE: AtomicBool = AtomicBool::new(false);
#[cfg(target_arch = "x86_64")]
static FILES_TOP: AtomicUsize = AtomicUsize::new(0);
#[cfg(target_arch = "x86_64")]
static mut KAZI_POS: Option<(i32, i32)> = None;
#[cfg(target_arch = "x86_64")]
static mut KAZI_DRAG: Option<(i32, i32)> = None;
#[cfg(target_arch = "x86_64")]
static mut STUDIO_POS: Option<(i32, i32)> = None;
#[cfg(target_arch = "x86_64")]
static mut STUDIO_DRAG: Option<(i32, i32)> = None;

fn touch_wifi(s: &mut State) {
    s.wifi_gen = s.wifi_gen.wrapping_add(1);
}

fn touch_cloud(s: &mut State) {
    s.cloud_gen = s.cloud_gen.wrapping_add(1);
}

fn touch_kazi(s: &mut State) {
    s.kazi_gen = s.kazi_gen.wrapping_add(1);
}

pub(super) fn recording() -> bool {
    #[cfg(target_arch = "x86_64")]
    {
        crate::afrirec::is_recording()
    }
    #[cfg(not(target_arch = "x86_64"))]
    {
        false
    }
}

pub(super) fn picha_snap() -> (bool, u16, u8, u8, u16, u16) {
    #[cfg(target_arch = "x86_64")]
    {
        crate::picha::ui_snap()
    }
    #[cfg(not(target_arch = "x86_64"))]
    {
        (false, 0, 0, 0, 0, 0)
    }
}

pub(super) fn studio_snap() -> (bool, u8, bool, bool, u16) {
    #[cfg(target_arch = "x86_64")]
    {
        crate::studio::snap()
    }
    #[cfg(not(target_arch = "x86_64"))]
    {
        (false, 0, false, false, 0)
    }
}

pub fn studio_cmd(rest: &str) {
    #[cfg(target_arch = "x86_64")]
    {
        let before = snap();
        let changed = crate::studio::cmd(rest);
        if changed && SHOWN.load(Ordering::Relaxed) {
            damage(paint::panel_box(studio_box()));
            if before.studio.0 != crate::studio::snap().0 {
                damage(dock_box());
            }
            DIRTY.store(true, Ordering::Relaxed);
            settle(before);
        }
    }
    #[cfg(not(target_arch = "x86_64"))]
    {
        let _ = rest;
        crate::kprintln!("[studio] AfriSovera Studio is available on the PC desktop");
    }
}

pub fn notify_rec_changed() {
    let before = snap();
    damage(dock_box());
    DIRTY.store(true, Ordering::Relaxed);
    if SHOWN.load(Ordering::Relaxed) {
        settle(before);
    }
}

pub fn notify_picha_changed() {
    let before = snap();
    damage(paint::panel_box(picha_box()));
    DIRTY.store(true, Ordering::Relaxed);
    if SHOWN.load(Ordering::Relaxed) {
        settle(before);
    }
}

pub fn notify_afrifind_changed() {
    let before = snap();
    damage(paint::panel_box(paint::afrifind_lock_box()));
    DIRTY.store(true, Ordering::Relaxed);
    if SHOWN.load(Ordering::Relaxed) {
        settle(before);
    }
}

pub(super) fn cloud_vpn_active() -> bool {
    #[cfg(target_arch = "x86_64")]
    {
        crate::afrivpn::is_up()
    }
    #[cfg(not(target_arch = "x86_64"))]
    {
        false
    }
}

pub(super) fn afrifind_locked() -> bool {
    #[cfg(target_arch = "x86_64")]
    {
        crate::afrifind::is_locked()
    }
    #[cfg(not(target_arch = "x86_64"))]
    {
        false
    }
}

pub(super) fn kazi_box() -> Rect {
    let sw = spine_w();
    let pw = (W() - sw - 20).clamp(240, 320);
    let ph = (H() - foot_h() - 32).clamp(200, 310);
    #[cfg(target_arch = "x86_64")]
    // SAFETY: mainline only.
    if let Some((kx, ky)) = unsafe { KAZI_POS } {
        let max_x = (W() - pw - 4).max(sw + 4);
        let max_y = (H() - foot_h() - ph - 4).max(TOP + 4);
        return (kx.clamp(sw + 4, max_x), ky.clamp(TOP + 4, max_y), pw, ph);
    }
    let pad = ((W() - sw - pw) / 2).clamp(6, 16);
    (sw + pad, 20, pw, ph)
}

pub(super) fn kazi_close_rect() -> Rect {
    let (x, y, w, _) = kazi_box();
    (x + w - 70, y + 7, 58, 16)
}

pub(super) fn kazi_filter_rects() -> [Rect; 3] {
    let (x, y, w, _) = kazi_box();
    let fw = (w - 28 - 8) / 3;
    [
        (x + 14, y + 28, fw, 16),
        (x + 14 + fw + 4, y + 28, fw, 16),
        (x + 14 + (fw + 4) * 2, y + 28, fw, 16),
    ]
}

pub(super) fn picha_box() -> Rect {
    let sw = spine_w();
    let avail = (W() - sw - 20).max(260);
    let pw = avail.min(440).max(avail.min(340));
    let ph = (H() - foot_h() - 32).clamp(220, 350);
    let pad = ((W() - sw - pw) / 2).clamp(6, 16);
    (sw + pad, 18, pw, ph)
}

pub(super) fn picha_close_rect() -> Rect {
    let (x, y, w, _) = picha_box();
    (x + w - 62, y + 8, 52, 16)
}

pub(super) fn picha_swatch_rects() -> [Rect; 8] {
    let (x, y, w, _) = picha_box();
    let start_x = x + 70;
    let avail = (w - 70 - 66).max(80);
    let step = (avail / 8).clamp(10, 18);
    let sw = (step - 3).max(7);
    let mut out = [(0, 0, 0, 0); 8];
    for i in 0..8 {
        out[i] = (start_x + i as i32 * step, y + 9, sw, 14);
    }
    out
}

pub(super) fn picha_tool_rects() -> [Rect; 6] {
    let (x, y, w, _) = picha_box();
    let gap = 4;
    let tw = ((w - 24 - gap * 5) / 6).max(32);
    let mut out = [(0, 0, 0, 0); 6];
    for i in 0..6 {
        out[i] = (x + 12 + i as i32 * (tw + gap), y + 29, tw, 16);
    }
    out
}

pub(super) fn picha_canvas_rect() -> Rect {
    let (x, y, w, h) = picha_box();
    (x + 12, y + 52, (w - 24).max(32), (h - 62).max(32))
}

pub(super) fn studio_box() -> Rect {
    let sw = spine_w();
    let pw = (W() - sw - 20).clamp(260, 540);
    let ph = (H() - foot_h() - 28).clamp(220, 340);
    #[cfg(target_arch = "x86_64")]
    // SAFETY: mainline only.
    if let Some((sx, sy)) = unsafe { STUDIO_POS } {
        let max_x = (W() - pw - 4).max(sw + 4);
        let max_y = (H() - foot_h() - ph - 4).max(TOP + 4);
        return (sx.clamp(sw + 4, max_x), sy.clamp(TOP + 4, max_y), pw, ph);
    }
    let pad = ((W() - sw - pw) / 2).clamp(6, 20);
    (sw + pad, 14, pw, ph)
}

pub(super) fn studio_close_rect() -> Rect {
    let (x, y, w, _) = studio_box();
    (x + w - 58, y + 6, 48, 16)
}

pub(super) fn studio_btn_rects() -> [Rect; 6] {
    let (x, y, w, _) = studio_box();
    let rx = x + 94;
    let rem = (w - 106).max(120);
    let bw = ((rem - 8) / 3).max(36);
    [
        (x + 12, y + 26, 22, 17),
        (x + 38, y + 26, 22, 17),
        (x + 64, y + 26, 22, 17),
        (rx, y + 26, bw, 17),
        (rx + bw + 4, y + 26, bw, 17),
        (rx + (bw + 4) * 2, y + 26, bw, 17),
    ]
}

pub(super) fn studio_editor_rect() -> Rect {
    let (x, y, w, h) = studio_box();
    let eh = ((h - 66) * 60 / 100).max(80);
    (x + 12, y + 48, (w - 24).max(60), eh)
}

pub(super) fn studio_output_rect() -> Rect {
    let (x, y, w, h) = studio_box();
    let (_, ey, _, eh) = studio_editor_rect();
    let oy = ey + eh + 18;
    (x + 12, oy, (w - 24).max(60), (y + h - 8 - oy).max(40))
}

fn notify_id_arg(m: lang::Msg, arg: &[u8]) {
    let mut buf = [0u8; NOTE_LEN];
    let mut n = 0usize;
    lang::fill_with(m, &[lang::Arg::S(arg)], &mut |chunk: &[u8]| {
        let take = chunk.len().min(NOTE_LEN - n);
        buf[n..n + take].copy_from_slice(&chunk[..take]);
        n += take;
    });
    notify_bytes(&buf[..n]);
}

pub(super) fn kazi_max_rows() -> usize {
    let (_, _, _, h) = kazi_box();
    let pad = if cfg!(target_arch = "x86_64") { 94 } else { 62 };
    ((h - pad) / 22).max(1) as usize
}

#[cfg(target_arch = "x86_64")]
pub(super) fn kazi_row_prio_rect(row: usize) -> Rect {
    let (x, y, w, _) = kazi_box();
    (x + w - 54, y + 54 + row as i32 * 22 + 2, 18, 15)
}

#[cfg(target_arch = "x86_64")]
pub(super) fn kazi_row_del_rect(row: usize) -> Rect {
    let (x, y, w, _) = kazi_box();
    (x + w - 32, y + 54 + row as i32 * 22 + 2, 18, 15)
}

pub(super) fn kazi_input_rect() -> Rect {
    let (x, y, w, h) = kazi_box();
    (x + 10, y + h - 30, (w - 122).max(40), 20)
}

#[cfg(target_arch = "x86_64")]
pub(super) fn kazi_prio_rect() -> Rect {
    let (x, y, w, h) = kazi_box();
    (x + w - 108, y + h - 30, 32, 20)
}

pub(super) fn kazi_add_rect() -> Rect {
    let (x, y, w, h) = kazi_box();
    (x + w - 72, y + h - 30, 62, 20)
}

pub(super) fn files_search_rect(a: usize) -> Rect {
    (10, files_foot_y(a) - 22, (files_split(a) - 20).max(60), 18)
}

pub(super) fn files_rows_bottom(a: usize) -> i32 {
    if cfg!(target_arch = "x86_64") {
        files_foot_y(a) - 24
    } else {
        files_foot_y(a)
    }
}

#[cfg(target_arch = "x86_64")]
pub(super) fn kazi_input_snap() -> (&'static [u8], bool, bool) {
    // SAFETY: mainline single-core UI access only.
    let (buf, len) = unsafe { &*core::ptr::addr_of!(KAZI_DRAFT) };
    (
        &buf[..(*len).min(TASK_LEN)],
        KAZI_TYPING.load(Ordering::Relaxed),
        KAZI_DRAFT_PRIO.load(Ordering::Relaxed),
    )
}

#[cfg(target_arch = "x86_64")]
pub(super) fn files_search_snap() -> (&'static [u8], bool) {
    // SAFETY: mainline single-core UI access only.
    let (buf, len) = unsafe { &*core::ptr::addr_of!(FILES_SEARCH) };
    (&buf[..(*len).min(24)], FILES_SEARCH_ACTIVE.load(Ordering::Relaxed))
}

fn kazi_add_text(s: &mut State, prio: bool, raw: &str) -> bool {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return false;
    }
    kazi_ensure_loaded();
    let b = trimmed.as_bytes();
    let mut n = b.len().min(TASK_LEN);
    while n > 0 && n < b.len() && (b[n] & 0xC0) == 0x80 {
        n -= 1;
    }
    let mut text = [0u8; TASK_LEN];
    text[..n].copy_from_slice(&b[..n]);
    // SAFETY: mainline single-core access only.
    let idx_opt = unsafe {
        let v = (*core::ptr::addr_of_mut!(KAZI_ITEMS)).get_or_insert_with(alloc::vec::Vec::new);
        if v.len() >= MAX_TASKS {
            None
        } else {
            v.push(TaskItem { done: false, prio, len: n as u8, text });
            Some(v.len())
        }
    };
    match idx_opt {
        Some(idx) => {
            kazi_save();
            touch_kazi(s);
            crate::kprintln!("[kazi] added #{} prio={}: {}", idx, prio, core::str::from_utf8(&text[..n]).unwrap_or("?"));
            true
        }
        None => {
            crate::kprintln!("[kazi] list full (max {})", MAX_TASKS);
            false
        }
    }
}

#[cfg(target_arch = "x86_64")]
fn kazi_visible_index(items: &[TaskItem], filter: u8, target_row: usize) -> Option<usize> {
    let mut seen = 0usize;
    for (idx, it) in items.iter().enumerate() {
        if !kazi_matches_filter(it, filter) {
            continue;
        }
        if seen == target_row {
            return Some(idx);
        }
        seen += 1;
    }
    None
}

#[cfg(target_arch = "x86_64")]
fn kazi_toggle_prio_visible_row(filter: u8, target_row: usize) -> bool {
    kazi_ensure_loaded();
    // SAFETY: mainline single-core access only.
    let toggled = unsafe {
        (*core::ptr::addr_of_mut!(KAZI_ITEMS)).as_mut().and_then(|items| {
            let idx = kazi_visible_index(items, filter, target_row)?;
            let it = &mut items[idx];
            it.prio = !it.prio;
            Some((idx + 1, it.prio))
        })
    };
    if let Some((num, prio)) = toggled {
        kazi_save();
        touch_kazi(st());
        crate::kprintln!("[kazi] prio #{}={}", num, prio);
        return true;
    }
    false
}

#[cfg(target_arch = "x86_64")]
fn kazi_rm_visible_row(filter: u8, target_row: usize) -> bool {
    kazi_ensure_loaded();
    // SAFETY: mainline single-core access only.
    let removed = unsafe {
        (*core::ptr::addr_of_mut!(KAZI_ITEMS)).as_mut().and_then(|items| {
            let idx = kazi_visible_index(items, filter, target_row)?;
            items.remove(idx);
            Some(idx + 1)
        })
    };
    if let Some(num) = removed {
        kazi_save();
        touch_kazi(st());
        crate::kprintln!("[kazi] removed #{}", num);
        return true;
    }
    false
}

#[cfg(target_arch = "x86_64")]
fn kazi_submit_draft(s: &mut State) {
    // SAFETY: mainline single-core UI access only.
    let (buf_copy, len) = unsafe {
        let d = &mut *core::ptr::addr_of_mut!(KAZI_DRAFT);
        let copy = d.0;
        let n = d.1.min(TASK_LEN);
        d.0 = [0; TASK_LEN];
        d.1 = 0;
        (copy, n)
    };
    let prio = KAZI_DRAFT_PRIO.swap(false, Ordering::Relaxed);
    if len > 0 {
        if let Ok(raw) = core::str::from_utf8(&buf_copy[..len]) {
            let _ = kazi_add_text(s, prio, raw);
        }
    }
    KAZI_TYPING.store(false, Ordering::Relaxed);
    touch_kazi(s);
}

fn kazi_ensure_loaded() {
    // SAFETY: mainline single-core access only.
    unsafe {
        if *core::ptr::addr_of!(KAZI_LOADED) {
            return;
        }
        *core::ptr::addr_of_mut!(KAZI_LOADED) = true;
        let mut items = alloc::vec::Vec::new();
        if let Some(raw) = crate::vfs::read_full("tasks.txt") {
            for line in raw.split(|&b| b == b'\n') {
                let line = line.strip_suffix(b"\r").unwrap_or(line);
                if line.len() < 4 || line[0] != b'[' || line[2] != b']' || line[3] != b' ' {
                    continue;
                }
                let (done, prio) = match line[1] {
                    b'x' => (true, false),
                    b'X' => (true, true),
                    b'!' => (false, true),
                    b' ' => (false, false),
                    _ => continue,
                };
                let body = &line[4..];
                let mut n = body.len().min(TASK_LEN);
                while n > 0 && n < body.len() && (body[n] & 0xC0) == 0x80 {
                    n -= 1;
                }
                if n == 0 {
                    continue;
                }
                let mut text = [0u8; TASK_LEN];
                text[..n].copy_from_slice(&body[..n]);
                if items.len() < MAX_TASKS {
                    items.push(TaskItem { done, prio, len: n as u8, text });
                }
            }
        }
        *core::ptr::addr_of_mut!(KAZI_ITEMS) = Some(items);
    }
}

fn kazi_save() {
    // SAFETY: mainline single-core access only.
    let items = unsafe {
        match (*core::ptr::addr_of!(KAZI_ITEMS)).as_ref() {
            Some(v) => v,
            None => return,
        }
    };
    if items.is_empty() {
        let _ = crate::vfs::remove("tasks.txt");
    } else {
        let mut buf = alloc::vec::Vec::with_capacity(items.len() * (TASK_LEN + 6));
        for it in items {
            let tag = match (it.done, it.prio) {
                (true, true) => b"[X] ",
                (true, false) => b"[x] ",
                (false, true) => b"[!] ",
                (false, false) => b"[ ] ",
            };
            if buf.len() + 4 + it.len as usize + 1 > crate::vfs::MAX_BIG_FILE_BYTES {
                break;
            }
            buf.extend_from_slice(tag);
            buf.extend_from_slice(&it.text[..it.len as usize]);
            buf.push(b'\n');
        }
        let _ = crate::vfs::write_full("tasks.txt", &buf);
    }
    if crate::virtio::blk_present() {
        let _ = crate::vfs::sync_to_disk();
    }
}

/// Purge all Kazi tasks in RAM and on VFS disk (called by AfriFind remote wipe).
#[cfg(feature = "pc")]
pub(crate) fn wipe_kazi() {
    // SAFETY: mainline UI/shell context only.
    unsafe {
        if let Some(ref mut items) = *core::ptr::addr_of_mut!(KAZI_ITEMS) {
            for it in items.iter_mut() {
                crate::drbg::wipe(&mut it.text);
                it.len = 0;
            }
            items.clear();
        }
        *core::ptr::addr_of_mut!(KAZI_ITEMS) = None;
        *core::ptr::addr_of_mut!(KAZI_LOADED) = false;
    }
    let _ = crate::vfs::remove("tasks.txt");
    damage(win_box(App::Settings as usize));
}

fn kazi_matches_filter(item: &TaskItem, filter: u8) -> bool {
    match filter {
        1 => !item.done,
        2 => item.done,
        _ => true,
    }
}

pub(super) fn kazi_for_each_visible(filter: u8, max_rows: usize, f: &mut dyn FnMut(usize, bool, bool, &[u8])) {
    kazi_ensure_loaded();
    // SAFETY: mainline single-core access only.
    unsafe {
        if let Some(items) = (*core::ptr::addr_of!(KAZI_ITEMS)).as_ref() {
            let mut row = 0usize;
            for it in items.iter() {
                if !kazi_matches_filter(it, filter) {
                    continue;
                }
                if row >= max_rows {
                    break;
                }
                f(row, it.done, it.prio, &it.text[..it.len as usize]);
                row += 1;
            }
        }
    }
}

fn kazi_toggle_visible_row(filter: u8, target_row: usize) -> bool {
    kazi_ensure_loaded();
    // SAFETY: mainline single-core access only.
    let changed = unsafe {
        if let Some(items) = (*core::ptr::addr_of_mut!(KAZI_ITEMS)).as_mut() {
            let mut row = 0usize;
            let mut hit = false;
            for it in items.iter_mut() {
                if !kazi_matches_filter(it, filter) {
                    continue;
                }
                if row == target_row {
                    it.done = !it.done;
                    hit = true;
                    break;
                }
                row += 1;
            }
            hit
        } else {
            false
        }
    };
    if changed {
        kazi_save();
        touch_kazi(st());
    }
    changed
}

pub fn tasks_cmd(rest: &str) {
    kazi_ensure_loaded();
    let trimmed = rest.trim();
    let (sub, arg_rest) = trimmed.split_once(' ').unwrap_or((trimmed, ""));
    let arg_rest = arg_rest.trim();
    let before = snap();
    let s = st();
    match sub {
        "" | "status" => {
            // SAFETY: mainline single-core access only.
            unsafe {
                let items = (*core::ptr::addr_of!(KAZI_ITEMS)).as_deref().unwrap_or(&[]);
                let done = items.iter().filter(|i| i.done).count();
                let open = items.len().saturating_sub(done);
                let fstr = ["all", "open", "done"][(s.kazi_filter as usize).min(2)];
                crate::kprintln!("[kazi] status: total={} open={} done={} filter={} open_ui={}", items.len(), open, done, fstr, s.kazi_open);
                for (idx, it) in items.iter().enumerate() {
                    let mark = match (it.done, it.prio) {
                        (true, true) => "X",
                        (true, false) => "x",
                        (false, true) => "!",
                        (false, false) => " ",
                    };
                    let txt = core::str::from_utf8(&it.text[..it.len as usize]).unwrap_or("?");
                    crate::kprintln!("[kazi] #{} [{}] {}", idx + 1, mark, txt);
                }
            }
            return;
        }
        "open" => {
            s.kazi_open = true;
            touch_kazi(s);
            crate::kprintln!("[kazi] open");
        }
        "close" => {
            s.kazi_open = false;
            #[cfg(target_arch = "x86_64")]
            KAZI_TYPING.store(false, Ordering::Relaxed);
            touch_kazi(s);
            crate::kprintln!("[kazi] closed");
        }
        "filter" => {
            s.kazi_filter = match arg_rest {
                "open" => 1,
                "done" => 2,
                _ => 0,
            };
            touch_kazi(s);
            crate::kprintln!("[kazi] filter={}", ["all", "open", "done"][s.kazi_filter as usize]);
        }
        "add" => {
            if arg_rest.is_empty() {
                crate::kprintln!("usage: tasks add <[! ]text>");
                return;
            }
            let (prio, raw) = if let Some(r) = arg_rest.strip_prefix("! ") {
                (true, r.trim())
            } else if let Some(r) = arg_rest.strip_prefix('!') {
                (true, r.trim())
            } else {
                (false, arg_rest)
            };
            if raw.is_empty() {
                crate::kprintln!("usage: tasks add <[! ]text>");
                return;
            }
            if !kazi_add_text(s, prio, raw) {
                return;
            }
        }
        "toggle" => {
            let Ok(idx) = arg_rest.parse::<usize>() else {
                crate::kprintln!("usage: tasks toggle <1..N>");
                return;
            };
            // SAFETY: mainline single-core access only.
            let res = unsafe {
                (*core::ptr::addr_of_mut!(KAZI_ITEMS))
                    .as_mut()
                    .and_then(|v| idx.checked_sub(1).and_then(|i| v.get_mut(i)))
                    .map(|it| {
                        it.done = !it.done;
                        it.done
                    })
            };
            match res {
                Some(done) => {
                    kazi_save();
                    touch_kazi(s);
                    crate::kprintln!("[kazi] toggled #{} done={}", idx, done);
                }
                None => {
                    crate::kprintln!("[kazi] no task #{}", idx);
                    return;
                }
            }
        }
        "rm" => {
            let Ok(idx) = arg_rest.parse::<usize>() else {
                crate::kprintln!("usage: tasks rm <1..N>");
                return;
            };
            // SAFETY: mainline single-core access only.
            let removed = unsafe {
                (*core::ptr::addr_of_mut!(KAZI_ITEMS))
                    .as_mut()
                    .and_then(|v| idx.checked_sub(1).filter(|&i| i < v.len()).map(|i| v.remove(i)))
                    .is_some()
            };
            if removed {
                kazi_save();
                touch_kazi(s);
                crate::kprintln!("[kazi] removed #{}", idx);
            } else {
                crate::kprintln!("[kazi] no task #{}", idx);
                return;
            }
        }
        "clear" => {
            // SAFETY: mainline single-core access only.
            unsafe {
                if let Some(v) = (*core::ptr::addr_of_mut!(KAZI_ITEMS)).as_mut() {
                    v.clear();
                }
            }
            kazi_save();
            touch_kazi(s);
            crate::kprintln!("[kazi] cleared");
        }
        #[cfg(target_arch = "x86_64")]
        "probe" => {
            let mid = |r: Rect| (r.0 + r.2 / 2, r.1 + r.3 / 2);
            let rp = mid(kazi_row_prio_rect(0));
            let rd = mid(kazi_row_del_rect(0));
            let ip = mid(kazi_input_rect());
            let pp = mid(kazi_prio_rect());
            let ap = mid(kazi_add_rect());
            crate::kprintln!(
                "[kazi] probe row0_prio={},{} row0_del={},{} input={},{} prio={},{} add={},{}",
                rp.0, rp.1, rd.0, rd.1, ip.0, ip.1, pp.0, pp.1, ap.0, ap.1
            );
            return;
        }
        _ => {
            crate::kprintln!("usage: tasks [open|close|add <[! ]text>|toggle <n>|filter <all|open|done>|rm <n>|clear|status]");
            return;
        }
    }
    DIRTY.store(true, Ordering::Relaxed);
    if SHOWN.load(Ordering::Relaxed) {
        settle(before);
    }
}

pub fn shot_cmd(rest: &str) {
    if !crate::canvas::ready() {
        crate::kprintln!("[shot] canvas not ready (open the desktop first)");
        if SHOWN.load(Ordering::Relaxed) {
            let before = snap();
            notify_msg(lang::Msg::ShotNone);
            settle(before);
        }
        return;
    }
    let mut it = rest.split_whitespace();
    let mut win_only = false;
    let mut out_name = "shot.png";
    if let Some(first) = it.next() {
        if first == "win" {
            win_only = true;
            if let Some(n) = it.next() {
                out_name = n;
            }
        } else if first == "full" {
            if let Some(n) = it.next() {
                out_name = n;
            }
        } else {
            out_name = first;
        }
    }

    let cw = crate::canvas::width();
    let ch = crate::canvas::height();
    let q = crate::canvas::q().max(4);
    let (mut x0, mut y0, mut rw, mut rh) = (0usize, 0usize, cw, ch);
    if win_only {
        if let Some(a) = focused() {
            let r = win_rect(a);
            let px0 = ((r.0.max(0) as usize) * q + 3) / 4;
            let py0 = ((r.1.max(0) as usize) * q + 3) / 4;
            let prw = (((r.2.max(1) as usize) * q) + 3) / 4;
            let prh = (((r.3.max(1) as usize) * q) + 3) / 4;
            x0 = px0.min(cw.saturating_sub(1));
            y0 = py0.min(ch.saturating_sub(1));
            rw = prw.min(cw.saturating_sub(x0)).max(1);
            rh = prh.min(ch.saturating_sub(y0)).max(1);
        }
    }

    let need = cw.saturating_mul(ch);
    let ptr = crate::canvas::pixels();
    if ptr.is_null() || need == 0 || need > crate::canvas::cap_pixels() {
        crate::kprintln!("[shot] canvas not ready (open the desktop first)");
        return;
    }
    // SAFETY: `canvas::ready()` and `need <= canvas::cap_pixels()` guarantee `ptr` covers `need` RGBX u32 pixels.
    let slice = unsafe { core::slice::from_raw_parts(ptr, need) };
    let Some((png, ow, oh)) = png_enc::encode_region_capped(slice, cw, x0, y0, rw, rh, crate::vfs::MAX_BIG_FILE_BYTES) else {
        crate::kprintln!("[shot] failed to fit PNG within {} bytes", crate::vfs::MAX_BIG_FILE_BYTES);
        return;
    };
    if !crate::vfs::write_full(out_name, &png) {
        crate::kprintln!("[shot] failed to save '{}'", out_name);
        return;
    }
    let before = snap();
    notify_id_arg(lang::Msg::ShotSaved, out_name.as_bytes());
    crate::kprintln!("[shot] saved {} ({}x{}, {} bytes)", out_name, ow, oh, png.len());
    if SHOWN.load(Ordering::Relaxed) {
        settle(before);
    }
}

pub(super) fn cloud_setup_summary() -> &'static str {
    #[cfg(target_arch = "x86_64")]
    {
        crate::afriadmin::ui_summary().unwrap_or("")
    }
    #[cfg(not(target_arch = "x86_64"))]
    {
        ""
    }
}

fn cloud_setup_open(s: &mut State) {
    s.cloud_open = true;
    s.cloud_setup_open = true;
    #[cfg(target_arch = "x86_64")]
    {
        match crate::afriadmin::ui_stage_preset() {
            Ok(()) => s.cloud_setup_state = 1,
            Err(_) => s.cloud_setup_state = 4,
        }
    }
    #[cfg(not(target_arch = "x86_64"))]
    {
        s.cloud_setup_state = 1;
    }
    touch_cloud(s);
}

fn cloud_setup_confirm(s: &mut State) {
    #[cfg(target_arch = "x86_64")]
    {
        if crate::afriadmin::ui_confirm().is_ok() {
            s.cloud_setup_state = 2;
        } else {
            s.cloud_setup_state = 4;
        }
    }
    #[cfg(not(target_arch = "x86_64"))]
    {
        s.cloud_setup_state = 4;
    }
    touch_cloud(s);
}

fn cloud_setup_rollback(s: &mut State) {
    #[cfg(target_arch = "x86_64")]
    {
        if crate::afriadmin::ui_rollback().is_ok() {
            s.cloud_setup_state = 3;
        } else {
            s.cloud_setup_state = 4;
        }
    }
    #[cfg(not(target_arch = "x86_64"))]
    {
        s.cloud_setup_state = 4;
    }
    touch_cloud(s);
}

pub(super) fn cloud_host_active() -> bool {
    #[cfg(target_arch = "x86_64")]
    {
        crate::proc::afrihost_active()
    }
    #[cfg(not(target_arch = "x86_64"))]
    {
        false
    }
}

pub(super) fn cloud_wall_active() -> bool {
    #[cfg(target_arch = "x86_64")]
    {
        crate::virtio::afriwall_enabled()
    }
    #[cfg(not(target_arch = "x86_64"))]
    {
        false
    }
}

pub(super) fn cloud_link_active() -> bool {
    #[cfg(target_arch = "x86_64")]
    {
        crate::virtio::afrilink_enabled()
    }
    #[cfg(not(target_arch = "x86_64"))]
    {
        false
    }
}

pub(super) fn cloud_sync_active() -> bool {
    #[cfg(target_arch = "x86_64")]
    {
        crate::proc::afrisync_active()
    }
    #[cfg(not(target_arch = "x86_64"))]
    {
        false
    }
}

pub(super) fn cloud_spot_active() -> bool {
    #[cfg(feature = "pc")]
    {
        crate::virtio::afrispot_enabled()
    }
    #[cfg(not(feature = "pc"))]
    {
        false
    }
}

pub(super) fn cloud_ai_worker_active() -> bool {
    #[cfg(target_arch = "x86_64")]
    {
        crate::proc::afriai_worker_active()
    }
    #[cfg(not(target_arch = "x86_64"))]
    {
        false
    }
}

pub(super) fn cloud_ai_jobs() -> u32 {
    #[cfg(target_arch = "x86_64")]
    {
        crate::proc::afriai_completed_jobs()
    }
    #[cfg(not(target_arch = "x86_64"))]
    {
        0
    }
}

pub(super) fn cloud_paired_peers() -> u8 {
    #[cfg(target_arch = "x86_64")]
    {
        crate::vfs::africloud_peer_count().min(255) as u8
    }
    #[cfg(not(target_arch = "x86_64"))]
    {
        0
    }
}

#[cfg(feature = "pc")]
pub(super) fn screen_set_ui(arg: &str) -> bool {
    crate::screen::set_ui(arg)
}

#[cfg(not(feature = "pc"))]
pub(super) fn screen_set_ui(_arg: &str) -> bool {
    false
}

#[cfg(feature = "pc")]
pub(super) fn screen_ui_choice() -> u8 {
    crate::screen::ui_choice()
}

#[cfg(not(feature = "pc"))]
pub(super) fn screen_ui_choice() -> u8 {
    1
}

#[cfg(feature = "pc")]
fn screen_scale_info() -> (u8, u8) {
    (crate::canvas::q() as u8, crate::canvas::scale() as u8)
}

#[cfg(not(feature = "pc"))]
fn screen_scale_info() -> (u8, u8) {
    (4, 1)
}

pub(super) fn scale_pill_rects(bw: i32) -> [Rect; 5] {
    let widths = [64, 24, 38, 34, 24];
    let gap = 3;
    let total: i32 = widths.iter().sum::<i32>() + gap * 4;
    let mut px = bw - 12 - total;
    let mut out = [(0, 0, 0, 0); 5];
    for (i, &pw) in widths.iter().enumerate() {
        out[i] = (px, 27, pw, 16);
        px += pw + gap;
    }
    out
}

pub(super) fn look_pill_rects(bw: i32) -> [Rect; 3] {
    let pw = 68;
    let gap = 4;
    let total = pw * 3 + gap * 2;
    let x0 = bw - 12 - total;
    [
        (x0, 99, pw, 16),
        (x0 + pw + gap, 99, pw, 16),
        (x0 + (pw + gap) * 2, 99, pw, 16),
    ]
}

fn log_look() {
    use paint::look::{self, Corners};
    let c = match look::corners() {
        Corners::Hard => "hard",
        Corners::Cut => "cut (smooth)",
        Corners::Round => "round",
    };
    crate::kprintln!(
        "[desk] look: corners {}, shadows {}, see-through {}, run cache {}",
        c,
        if look::soft() { "soft" } else { "hard" },
        if look::glass_switch() { "on" } else { "off" },
        if paint::RUN_ON.load(Ordering::Relaxed) { "on" } else { "off" }
    );
}

pub(super) fn settings_two_col(bw: i32) -> bool {
    !st().touch && bw >= 560
}

pub(super) fn settings_col_w(bw: i32) -> i32 {
    (bw - 42) / 2
}

/// Pill rectangles `[Auto, 1x, 1.25x, 1.5x, 2x]` stacked beneath the Scale label in 2-column Settings.
pub(super) fn scale_pill_rects_2col() -> [Rect; 5] {
    let widths = [64, 24, 38, 34, 24];
    let gap = 3;
    let mut px = 14;
    let mut out = [(0, 0, 0, 0); 5];
    for (i, &pw) in widths.iter().enumerate() {
        out[i] = (px, 41, pw, 16);
        px += pw + gap;
    }
    out
}

/// Pill rectangles `[Cut, Round, Glass]` stacked beneath the Look label in 2-column Settings.
pub(super) fn look_pill_rects_2col() -> [Rect; 3] {
    let pw = 68;
    let gap = 4;
    [
        (14, 137, pw, 16),
        (14 + pw + gap, 137, pw, 16),
        (14 + (pw + gap) * 2, 137, pw, 16),
    ]
}

/// Stacked Column-1 row offsets `[input, wallpaper, clock24, motion, language]` in 2-column Settings.
pub(super) fn settings_rows_2col() -> [i32; 5] {
    [85, 159, 178, 197, 62]
}

pub(super) fn cloud_trigger_rect(bw: i32, has_app: bool) -> Rect {
    if settings_two_col(bw) {
        let rx0 = 28 + settings_col_w(bw);
        return (rx0, 82, 92, 18);
    }
    let cx = if has_app { bw - 182 } else { bw - 106 };
    (cx, 212, 92, 18)
}

#[allow(dead_code)]
pub fn cloud_enabled() -> bool {
    st().cloud_enabled
}

#[allow(dead_code)]
pub fn cloud_ai_worker() -> bool {
    st().cloud_ai_worker
}

fn cloud_queue_launch(s: &mut State, code: usize) {
    if circle_busy() {
        s.cloud_notice = Some(lang::Msg::CloudBusy);
    } else {
        LAUNCH.store(code, Ordering::Relaxed);
        s.cloud_notice = Some(lang::Msg::CloudQueued);
    }
}

pub(super) fn cloud_tab_rects(bw: i32) -> [Rect; 4] {
    let total = (bw - 28).max(200);
    let gap = 4;
    let avail = total - gap * 3;
    let base = [98i32, 66, 54, 100];
    let sum: i32 = base.iter().sum();
    let mut px = 14;
    let mut out = [(0, 0, 0, 0); 4];
    for i in 0..4 {
        let w = (base[i] * avail / sum).max(32);
        let tw = if i == 3 { 14 + total - px } else { w };
        out[i] = (px, 32, tw.max(32), 18);
        px += tw + gap;
    }
    out
}

fn cloud_sync_peers(s: &mut State) {
    let persisted = cloud_paired_peers();
    s.cloud_peers = if persisted > 0 {
        persisted
    } else if s.cloud_enabled && (crate::virtio::net_present() || cloud_host_active()) {
        1
    } else {
        0
    };
}

pub(super) fn wifi_ready() -> bool {
    #[cfg(target_arch = "x86_64")]
    {
        crate::wifinet::radio_ready()
    }
    #[cfg(not(target_arch = "x86_64"))]
    {
        false
    }
}

pub(super) fn wifi_present() -> bool {
    #[cfg(target_arch = "x86_64")]
    {
        crate::wifinet::radio_ready() || crate::iwm::present()
    }
    #[cfg(not(target_arch = "x86_64"))]
    {
        false
    }
}

pub(super) fn wifi_last_step() -> &'static str {
    #[cfg(target_arch = "x86_64")]
    {
        crate::iwm::last_step()
    }
    #[cfg(not(target_arch = "x86_64"))]
    {
        ""
    }
}

pub(super) fn wifi_rows_for(bh: i32) -> usize {
    ((bh - 150) / 22).clamp(5, WIFI_MAX as i32) as usize
}

pub(super) fn wifi_uk_kb() -> bool {
    #[cfg(target_arch = "x86_64")]
    {
        crate::ps2::uk_layout()
    }
    #[cfg(not(target_arch = "x86_64"))]
    {
        false
    }
}

fn wifi_wipe() {
    let s = st();
    #[cfg(target_arch = "x86_64")]
    crate::wlan::crypto::wipe(&mut s.wifi_pass);
    #[cfg(not(target_arch = "x86_64"))]
    s.wifi_pass.fill(0);
    s.wifi_pass_n = 0;
}

fn wifi_refresh() {
    let s = st();
    #[cfg(target_arch = "x86_64")]
    {
        s.wifi_n = crate::wifinet::gui_ssids(&mut s.wifi_ssids);
        let (_, _, _, sh) = win_rect(App::Settings as usize);
        let rows = wifi_rows_for(sh - title_h() - 2);
        if s.wifi_n == 0 || s.wifi_page * rows >= s.wifi_n {
            s.wifi_page = 0;
        }
    }
    #[cfg(not(target_arch = "x86_64"))]
    {
        s.wifi_n = 0;
        s.wifi_page = 0;
    }
}

pub(super) fn wifi_is_saved(idx: usize) -> bool {
    let s = st();
    #[cfg(target_arch = "x86_64")]
    {
        if idx < s.wifi_n {
            let slen = s.wifi_ssids[idx].1.min(32);
            return crate::wifinet::has_saved(&s.wifi_ssids[idx].0[..slen]);
        }
        false
    }
    #[cfg(not(target_arch = "x86_64"))]
    {
        let _ = (s, idx);
        false
    }
}

fn wifi_forget_selected() -> bool {
    let s = st();
    #[cfg(target_arch = "x86_64")]
    {
        if let Some(idx) = s.wifi_sel.filter(|&i| i < s.wifi_n) {
            let slen = s.wifi_ssids[idx].1.min(32);
            return crate::wifinet::forget_saved(&s.wifi_ssids[idx].0[..slen]);
        }
        false
    }
    #[cfg(not(target_arch = "x86_64"))]
    {
        let _ = s;
        false
    }
}

static WIFI_TYPING: AtomicBool = AtomicBool::new(false);
#[cfg(target_arch = "x86_64")]
static STUDIO_TYPING: AtomicBool = AtomicBool::new(false);
#[cfg(target_arch = "x86_64")]
static KAZI_TYPING: AtomicBool = AtomicBool::new(false);
#[cfg(target_arch = "x86_64")]
static KAZI_DRAFT_PRIO: AtomicBool = AtomicBool::new(false);
#[cfg(target_arch = "x86_64")]
static mut KAZI_DRAFT: ([u8; TASK_LEN], usize) = ([0; TASK_LEN], 0);
#[cfg(target_arch = "x86_64")]
static FILES_SEARCH_ACTIVE: AtomicBool = AtomicBool::new(false);
#[cfg(target_arch = "x86_64")]
static FILES_SEARCH_GEN: core::sync::atomic::AtomicU16 = core::sync::atomic::AtomicU16::new(0);
#[cfg(target_arch = "x86_64")]
static mut FILES_SEARCH: ([u8; 24], usize) = ([0; 24], 0);
static TERM_FOCUSED: AtomicBool = AtomicBool::new(false);
static TERM_OPEN: AtomicBool = AtomicBool::new(false);
static CELL_FOCUSED: AtomicBool = AtomicBool::new(false);
#[cfg(target_arch = "x86_64")]
static LAST_WIFI_POLL: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(0);
#[cfg(target_arch = "x86_64")]
static LAST_WIFI_SCAN_POLL: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(0);

fn wifi_typing() -> bool {
    let s = st();
    s.shown && !s.launcher && s.wifi_open && (s.wifi_sel.is_some() || s.wifi_diag_edit) && focused() == Some(App::Settings as usize)
}

/// True while Settings -> Wi-Fi has a selected network and owns keyboard typing for the passphrase.
pub fn wifi_typing_active() -> bool {
    SHOWN.load(Ordering::Relaxed) && WIFI_TYPING.load(Ordering::Relaxed)
}

fn studio_typing() -> bool {
    #[cfg(target_arch = "x86_64")]
    {
        let s = st();
        s.shown && !s.launcher && crate::studio::typing_active()
    }
    #[cfg(not(target_arch = "x86_64"))]
    {
        false
    }
}

/// True while AfriSovera Studio code pane holds interactive editing focus.
pub fn studio_typing_active() -> bool {
    #[cfg(target_arch = "x86_64")]
    {
        SHOWN.load(Ordering::Relaxed) && STUDIO_TYPING.load(Ordering::Relaxed)
    }
    #[cfg(not(target_arch = "x86_64"))]
    {
        false
    }
}

fn kazi_typing() -> bool {
    #[cfg(target_arch = "x86_64")]
    {
        let s = st();
        s.shown && !s.launcher && s.kazi_open && KAZI_TYPING.load(Ordering::Relaxed)
    }
    #[cfg(not(target_arch = "x86_64"))]
    {
        false
    }
}

fn files_search_typing() -> bool {
    #[cfg(target_arch = "x86_64")]
    {
        files_focus() && FILES_SEARCH_ACTIVE.load(Ordering::Relaxed)
    }
    #[cfg(not(target_arch = "x86_64"))]
    {
        false
    }
}

#[cfg(target_arch = "x86_64")]
static mut HID_CH_Q: [u8; 64] = [0; 64];
#[cfg(target_arch = "x86_64")]
static HID_CH_HEAD: AtomicUsize = AtomicUsize::new(0);
#[cfg(target_arch = "x86_64")]
static HID_CH_TAIL: AtomicUsize = AtomicUsize::new(0);

#[cfg(target_arch = "x86_64")]
pub fn w18d_typing_active() -> bool {
    SHOWN.load(Ordering::Relaxed) && (KAZI_TYPING.load(Ordering::Relaxed) || FILES_SEARCH_ACTIVE.load(Ordering::Relaxed))
}

#[cfg(not(target_arch = "x86_64"))]
pub fn w18d_typing_active() -> bool {
    false
}

/// Consume a PS/2 or USB HID byte when Kazi inline input or Files live search holds focus.
#[cfg(target_arch = "x86_64")]
pub fn push_hid_byte(c: u8) -> bool {
    if !w18d_typing_active() {
        return false;
    }
    let tail = HID_CH_TAIL.load(Ordering::Relaxed);
    let next = (tail + 1) & 63;
    if next != HID_CH_HEAD.load(Ordering::Acquire) {
        // SAFETY: SPSC HID ring; written in PS/2/USB poll, drained in desk::idle.
        unsafe { (*core::ptr::addr_of_mut!(HID_CH_Q))[tail] = c };
        HID_CH_TAIL.store(next, Ordering::Release);
    }
    true
}

#[cfg(target_arch = "x86_64")]
fn pop_hid_byte() -> Option<u8> {
    let head = HID_CH_HEAD.load(Ordering::Relaxed);
    if head == HID_CH_TAIL.load(Ordering::Acquire) {
        return None;
    }
    // SAFETY: SPSC HID ring.
    let c = unsafe { (*core::ptr::addr_of!(HID_CH_Q))[head] };
    HID_CH_HEAD.store((head + 1) & 63, Ordering::Release);
    Some(c)
}

#[cfg(target_arch = "x86_64")]
fn push_edit_line_byte(buf: &mut [u8], len: &mut usize, cap: usize, c: u8) -> bool {
    match c {
        0x08 | 0x7F => {
            if *len > 0 {
                *len -= 1;
                buf[*len] = 0;
                return true;
            }
            false
        }
        0x20..=0x7E => {
            let max_n = cap.min(buf.len());
            if *len < max_n {
                buf[*len] = c;
                *len += 1;
                return true;
            }
            false
        }
        _ => false,
    }
}

#[cfg(target_arch = "x86_64")]
fn bytes_contains_ci(hay: &[u8], needle: &[u8]) -> bool {
    needle.is_empty()
        || (hay.len() >= needle.len()
            && hay
                .windows(needle.len())
                .any(|w| w.iter().zip(needle).all(|(&a, &b)| a.to_ascii_lowercase() == b.to_ascii_lowercase())))
}

/// Whether the background shell prompt should accept typed keys right now.
/// In console mode (`!shown()`) or under a serial test rig (`uart::present()`), yes (unless typing a Wi-Fi passphrase);
/// on a real laptop desktop (`shown() && !uart::present()`), allow Terminal whenever it is focused or open without
/// an active Cell window holding focus.
pub fn shell_takes_keys() -> bool {
    if !SHOWN.load(Ordering::Relaxed) {
        return true;
    }
    if WIFI_TYPING.load(Ordering::Relaxed) || studio_typing_active() {
        return false;
    }
    #[cfg(target_arch = "x86_64")]
    if !crate::uart::present() {
        return !WALK.load(Ordering::Relaxed)
            && !FILES_FOCUS.load(Ordering::Relaxed)
            && (TERM_FOCUSED.load(Ordering::Relaxed)
                || (TERM_OPEN.load(Ordering::Relaxed) && !(cell_owned() && CELL_FOCUSED.load(Ordering::Relaxed))));
    }
    true
}

/// SAFETY: the desktop state is touched only in mainline context (shell commands and
/// `idle`); interrupt handlers reach it only through the atomic event ring below.
fn st() -> &'static mut State {
    unsafe { &mut *core::ptr::addr_of_mut!(S) }
}

// ---------------------------------------------------------------------------------------
// Motion (afriui.md sections 7 and 17): a window unfolds from its lintel, the Circle grows.
// At most 3 frames, 2 ticks (20 ms) apart, driven by time from `idle()` (mainline); a late
// frame is skipped, never queued. The model is final at once (hit-testing, `desk list`);
// only paint reads the step, to clip a window's rows or size the Circle.
// ---------------------------------------------------------------------------------------
#[derive(Clone, Copy, PartialEq, Eq)]
enum Motion {
    Unfold(usize),
    Grow,
}

/// What a motion did: its kind, the tick each frame was drawn at (0: skipped), and whether a
/// command, a close or a new motion finished it early. For `desk motion`.
#[derive(Clone, Copy)]
struct MotionLog {
    what: Motion,
    ticks: [u64; 3],
    early: bool,
}

/// The running motion: what, the tick it started, the frame now shown (1 or 2; frame 3 is the
/// window or Circle as it is, so the motion ends there). Mainline only.
static mut ANIM: Option<(Motion, u64, u8)> = None;
/// `desk motion hold`: the frame clock stops at this step until any next desk command, any
/// input event or `desk motion off` (0: no hold). Test only.
static mut HOLD: u8 = 0;
/// The last two motions (index 0 the newest) and how many have run since boot.
static mut MLOG: [Option<MotionLog>; 2] = [None, None];
static mut MOTIONS: u64 = 0;
/// The slowest frame the motion clock drew, in microseconds, and how many it drew (`desk perf`).
static mut MOTION_US: (u64, u64) = (0, 0);

fn anim() -> Option<(Motion, u64, u8)> {
    // SAFETY: mainline only.
    unsafe { ANIM }
}

/// The boxes a motion's frames touch (slice 3's damage: everything under them is repainted).
fn motion_damage(m: Motion) {
    match m {
        Motion::Unfold(a) => damage(win_box(a)),
        Motion::Grow => {
            damage(paint::panel_box(launcher_box()));
            damage(grow(circle_info_box(), 4));
        }
    }
}

/// Start a motion (motion on): the one running finishes first (one at a time).
fn start_motion(m: Motion) {
    finish_motion();
    if !st().motion {
        return;
    }
    let t = crate::sched::ticks();
    // SAFETY: mainline only.
    unsafe {
        ANIM = Some((m, t, 1));
        MLOG[1] = MLOG[0];
        MLOG[0] = Some(MotionLog { what: m, ticks: [t, 0, 0], early: false });
        MOTIONS += 1;
    }
    motion_damage(m);
    DIRTY.store(true, Ordering::Relaxed);
}

/// Show the final frame now: a new motion, a close, a minimise, a mode switch or a shell
/// command comes first.
fn finish_motion() {
    // SAFETY: mainline only.
    unsafe {
        HOLD = 0;
        if let Some((m, _, _)) = ANIM.take() {
            if let Some(l) = MLOG[0].as_mut() {
                l.early = true;
            }
            motion_damage(m);
            DIRTY.store(true, Ordering::Relaxed);
        }
    }
}

/// The frame clock, from `settle`: the step time says, the last one ends the motion. True
/// when a frame is due.
fn motion_tick() -> bool {
    let Some((m, t0, step)) = anim() else { return false };
    let s = st();
    let gone = match m {
        Motion::Unfold(a) => !s.wins[a].open || s.wins[a].min,
        Motion::Grow => !s.launcher,
    };
    if gone {
        // SAFETY: mainline only.
        unsafe { ANIM = None };
        return false;
    }
    // SAFETY: mainline only.
    let hold = unsafe { HOLD };
    let t = crate::sched::ticks();
    let mut due = (1 + t.saturating_sub(t0) / 2).min(3) as u8; // frame k is due 2(k-1) ticks in
    if hold != 0 {
        due = due.min(hold);
    }
    if due <= step {
        return false;
    }
    // SAFETY: mainline only.
    unsafe {
        if let Some(l) = MLOG[0].as_mut() {
            l.ticks[due as usize - 1] = t;
        }
        ANIM = if due == 3 { None } else { Some((m, t0, due)) };
    }
    motion_damage(m);
    true
}

/// For paint: the rows of window a shown now (its lintel and a third of its body per frame),
/// or None when it is not moving.
pub(super) fn unfold_rows(a: usize) -> Option<i32> {
    match anim() {
        Some((Motion::Unfold(w), _, step)) if w == a => {
            let (_, _, _, h) = win_rect(a);
            let th = title_h();
            if paint::one() {
                Some(th + (h - th) * step as i32 / 3)
            } else {
                const EASE: [i32; 4] = [0, 52, 85, 100];
                let pct = EASE[(step as usize).min(3)];
                Some(th + (h - th) * pct / 100)
            }
        }
        _ => None,
    }
}

/// For paint: the Circle's frame (1 or 2 of 3) while it grows.
pub(super) fn grow_step() -> Option<i32> {
    match anim() {
        Some((Motion::Grow, _, step)) => Some(step as i32),
        _ => None,
    }
}

/// `desk motion` reports whole motions: a running one (not held) first runs to its end by its
/// own clock, as `idle()` would draw it (at most 4 ticks, waited for up to 10). The shell does
/// not call `idle()` while it reads a typed command, so without this a report could come
/// between two frames.
fn run_out_motion() {
    let Some((_, t0, _)) = anim() else { return };
    // bounded by the cycle counter too (0.2 s), in case the timer tick does not advance here
    let (c0, hz) = (crate::timer::cycles(), crate::timer::hz().max(1));
    while anim().is_some() && crate::sched::ticks() < t0 + 10 && crate::timer::cycles().wrapping_sub(c0) < hz / 5 {
        settle(snap());
        crate::canvas::flush();
        core::hint::spin_loop();
    }
}

/// Open the Circle (a Spine tap, Super, `desk launcher`): it grows from its button.
fn open_circle() {
    st().launcher = true;
    start_motion(Motion::Grow);
}

static SHOWN: AtomicBool = AtomicBool::new(false);
static DIRTY: AtomicBool = AtomicBool::new(false);
static TERM_DIRTY: AtomicBool = AtomicBool::new(false);
/// While set, console text is not teed to the Terminal: the desktop's own log lines from
/// pointer and keyboard events would otherwise land in the middle of the shell's prompt line.
static TERM_MUTE: AtomicBool = AtomicBool::new(false);
static LAST_CHECK: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(0);

// ---------------------------------------------------------------------------------------
// The event ring: interrupt handlers post, `idle` drains. Single producer at a time (the
// timer interrupt, which never re-enters itself), single consumer (the mainline).
// Encoding: kind << 28 | x << 14 | y  (x, y < 16384).
// ---------------------------------------------------------------------------------------
const EV_DOWN: u32 = 1;
const EV_UP: u32 = 2;
const EV_MOVE: u32 = 3;
const EV_KEY: u32 = 4;

pub const KEY_SUPER: u32 = 1;
pub const KEY_ALT_TAB: u32 = 2;
pub const KEY_ALT_F4: u32 = 3;
pub const KEY_ESC: u32 = 4;
pub const KEY_SUPER_LEFT: u32 = 5;
pub const KEY_SUPER_RIGHT: u32 = 6;
pub const KEY_SUPER_UP: u32 = 7;
pub const KEY_SUPER_DOWN: u32 = 8;
/// The keyboard walk (afriui.md section 14): arrows and Enter while the Circle is open,
/// Super+1..4 for the Spine's apps (KEY_SUPER_1 + n).
pub const KEY_UP: u32 = 9;
pub const KEY_DOWN: u32 = 10;
pub const KEY_LEFT: u32 = 11;
pub const KEY_RIGHT: u32 = 12;
pub const KEY_ENTER: u32 = 13;
/// Delete: Files deletes the selected file (a second press confirms).
pub const KEY_DELETE: u32 = 14;
pub const KEY_SUPER_1: u32 = 16;

/// The Circle is open, so the keyboard drivers send arrows and Enter here, not to the shell.
static WALK: AtomicBool = AtomicBool::new(false);
/// True while arrows and Enter belong to the desktop (read by the keyboard interrupt handlers).
pub fn walking() -> bool {
    SHOWN.load(Ordering::Relaxed) && (WALK.load(Ordering::Relaxed) || FILES_FOCUS.load(Ordering::Relaxed) && shell_idle())
}
/// Files has the focus with the Circle, the language list and the power panel closed (set each desk pass).
static FILES_FOCUS: AtomicBool = AtomicBool::new(false);

/// The shell waits at its prompt with nothing typed and nothing queued: only then do Enter, the arrows and Delete go to
/// Files. A person typing a command keeps them, whichever window has the focus (read live, from the keyboard's
/// interrupt too, so a key typed right after a letter still goes to the shell).
fn shell_idle() -> bool {
    #[cfg(target_arch = "x86_64")]
    let queued = !crate::uart::rx_empty();
    #[cfg(not(target_arch = "x86_64"))]
    let queued = false;
    crate::shell::at_prompt() && !crate::shell::has_partial_line() && !queued
}

const RING: usize = 128;
static EVQ: [AtomicU32; RING] = [const { AtomicU32::new(0) }; RING];
static EV_HEAD: AtomicUsize = AtomicUsize::new(0);
static EV_TAIL: AtomicUsize = AtomicUsize::new(0);
static EV_DROPS: AtomicU32 = AtomicU32::new(0);

fn post(kind: u32, x: i32, y: i32) {
    if !SHOWN.load(Ordering::Relaxed) {
        return;
    }
    let t = EV_TAIL.load(Ordering::Relaxed);
    let next = (t + 1) % RING;
    if next == EV_HEAD.load(Ordering::Acquire) {
        EV_DROPS.fetch_add(1, Ordering::Relaxed);
        return;
    }
    let v = kind << 28 | (x.clamp(0, 16383) as u32) << 14 | y.clamp(0, 16383) as u32;
    EVQ[t].store(v, Ordering::Relaxed);
    EV_TAIL.store(next, Ordering::Release);
}

/// The desktop is on screen (it takes pointer and shortcut events).
pub fn shown() -> bool {
    SHOWN.load(Ordering::Relaxed)
}
#[allow(dead_code)] // the ARM kernel has no pointer driver yet; `desk tap` drives it there
/// A pointer button went down at (x, y) of the framebuffer (a click or a tap).
pub fn post_down(x: i32, y: i32) {
    post(EV_DOWN, x, y);
}
#[allow(dead_code)]
/// The pointer button went up.
pub fn post_up(x: i32, y: i32) {
    post(EV_UP, x, y);
}
#[allow(dead_code)]
/// The pointer moved to (x, y).
pub fn post_move(x: i32, y: i32) {
    post(EV_MOVE, x, y);
}
#[allow(dead_code)]
/// A desktop shortcut (`KEY_*`).
pub fn post_key(k: u32) {
    post(EV_KEY, k as i32, 0);
}

#[allow(dead_code)]
/// Clicks on dock tiles since boot (`lsusb` reports them on the PC).
pub fn dock_clicks() -> u64 {
    st().dock_clicks
}

// ---------------------------------------------------------------------------------------
// The Terminal's text: every console write is teed here (framebuffer::console_write).
// ---------------------------------------------------------------------------------------
/// Lines kept (afriui.md section 28: the owner's `hwscan` on the HP ran 72 devices past a 48-line Terminal).
const TL: usize = 2048;
const TC: usize = 96;
/// How many lines up from the bottom the Terminal shows (0: the live bottom). Raised by `term_feed` while scrolled
/// back so new output does not move the view; set in mainline from the counts below.
static TVIEW: AtomicUsize = AtomicUsize::new(0);
/// Asked for by the keyboard and mouse paths (interrupts), applied in mainline by `term_apply`: half pages
/// (Shift+PgUp +1, Shift+PgDn -1), wheel lines (positive: back), and "back to the bottom" (any typed key).
static TPAGES: AtomicI32 = AtomicI32::new(0);
static TWHEEL: AtomicI32 = AtomicI32::new(0);
static TBOTTOM: AtomicBool = AtomicBool::new(false);
static mut TERM: [[u8; TC]; TL] = [[0; TC]; TL];
static mut TLEN: [u8; TL] = [0; TL];
static mut TROW: usize = 0; // index of the line being written (ring)
static mut TLINES: usize = 1; // lines written so far (capped at TL)

/// Tee of the kernel console. Called with interrupts masked (uart print), so it never
/// interleaves with itself; it only appends bytes and raises a flag.
pub fn term_feed(s: &str) {
    if TERM_MUTE.load(Ordering::Relaxed) {
        return;
    }
    // SAFETY: callers hold interrupts masked; single writer.
    unsafe {
        let term = &mut *core::ptr::addr_of_mut!(TERM);
        let tlen = &mut *core::ptr::addr_of_mut!(TLEN);
        for &c in s.as_bytes() {
            match c {
                b'\n' => {
                    TROW = (TROW + 1) % TL;
                    tlen[TROW] = 0;
                    if TLINES < TL {
                        TLINES += 1;
                    }
                    // scrolled back: the view stays on the same text as the new line pushes it up
                    let v = TVIEW.load(Ordering::Relaxed);
                    if v > 0 {
                        TVIEW.store((v + 1).min(TLINES.saturating_sub(1)), Ordering::Relaxed);
                    }
                }
                0x08 => {
                    if tlen[TROW] > 0 {
                        tlen[TROW] -= 1;
                    }
                }
                0x1B | 0x20..=0x7E => {
                    let n = tlen[TROW] as usize;
                    if n < TC {
                        term[TROW][n] = c;
                        tlen[TROW] += 1;
                    }
                }
                _ => {}
            }
        }
    }
    if SHOWN.load(Ordering::Relaxed) {
        TERM_DIRTY.store(true, Ordering::Relaxed);
    }
}

/// Shift+PgUp (`up`) or Shift+PgDn with the desk showing: half the Terminal's rows. Safe from an interrupt.
pub fn term_page(up: bool) {
    TPAGES.fetch_add(if up { 1 } else { -1 }, Ordering::Relaxed);
    TERM_DIRTY.store(true, Ordering::Relaxed);
}

/// Wheel or touchpad notches with the desk showing (negative: rolled away, back through the text), three lines a
/// notch, for the Terminal when the pointer is over it. Safe from an interrupt.
pub fn term_wheel(notches: i32) {
    #[cfg(target_arch = "x86_64")]
    if cell_gfx::active() && cell_live() {
        let s = st();
        let over = (0..s.nz).rev().map(|k| s.z[k]).find(|&a| inside(s.px, s.py, win_rect(a)));
        if over == Some(App::Cell as usize) || (over.is_none() && focused() == Some(App::Cell as usize)) {
            cq_post(abi::EV_SCROLL, abi::scroll_payload(notches.clamp(-64, 64) as i16));
            return;
        }
    }
    TWHEEL.fetch_add(-notches.clamp(-64, 64) * 3, Ordering::Relaxed);
    TERM_DIRTY.store(true, Ordering::Relaxed);
}

/// A key was typed: the Terminal goes back to its live bottom. Safe from an interrupt.
pub fn term_bottom() {
    if TVIEW.load(Ordering::Relaxed) != 0 || TPAGES.load(Ordering::Relaxed) != 0 || TWHEEL.load(Ordering::Relaxed) != 0 {
        TBOTTOM.store(true, Ordering::Relaxed);
        TERM_DIRTY.store(true, Ordering::Relaxed);
    }
}

/// The Terminal window's text rows (the pager's screenful when the desk shows).
pub fn term_rows() -> usize {
    let (_, _, _, h) = win_rect(App::Terminal as usize);
    (((h - title_h() - 2) - 12) / 13).max(1) as usize
}

/// The view offset now (0: the bottom).
pub(super) fn term_view() -> usize {
    TVIEW.load(Ordering::Relaxed)
}

/// Apply what the keyboard and mouse asked for (mainline). True if the view moved.
fn term_apply() -> bool {
    let s = st();
    let t = App::Terminal as usize;
    let before = TVIEW.load(Ordering::Relaxed);
    // SAFETY: a scalar read in mainline.
    let kept = unsafe { TLINES };
    let mut v = before as i64;
    if TBOTTOM.swap(false, Ordering::Relaxed) {
        v = 0;
        TPAGES.store(0, Ordering::Relaxed);
        TWHEEL.store(0, Ordering::Relaxed);
    }
    let pages = TPAGES.swap(0, Ordering::Relaxed);
    v += pages as i64 * (term_rows() / 2).max(1) as i64;
    let wheel = TWHEEL.swap(0, Ordering::Relaxed);
    if wheel != 0 && s.lang_list {
        lang_list_wheel(wheel);
        return false;
    }
    #[cfg(target_arch = "x86_64")]
    if wheel != 0 && !s.notes_open && !s.launcher {
        let f = App::Files as usize;
        if s.wins[f].open && !s.wins[f].min && (inside(s.px, s.py, win_rect(f)) || (focused() == Some(f) && !s.wins[t].open)) {
            files_wheel(wheel);
            return false;
        }
    }
    // the wheel scrolls the Terminal under the pointer, or the focused Terminal
    if wheel != 0 && s.wins[t].open && !s.wins[t].min && (inside(s.px, s.py, win_rect(t)) || focused() == Some(t)) {
        v += wheel as i64;
    }
    let v = v.clamp(0, kept.saturating_sub(1) as i64) as usize;
    TVIEW.store(v, Ordering::Relaxed);
    v != before
}

pub(super) fn term_non_desk_count() -> usize {
    // SAFETY: read in mainline.
    let kept = unsafe { TLINES }.min(TL);
    let mut n = 0usize;
    for k in 0..kept {
        if !term_line(k).starts_with(b"[desk]") {
            n += 1;
        }
    }
    n
}

/// The k-th most recent terminal line (0 = the line being typed).
fn term_line(k: usize) -> &'static [u8] {
    // SAFETY: read in mainline; a concurrent append can only lengthen the current line.
    unsafe {
        if k >= TLINES {
            return &[];
        }
        let i = (TROW + TL - k) % TL;
        let term = &*core::ptr::addr_of!(TERM);
        &term[i][..(TLEN[i] as usize).min(TC)]
    }
}

// ---------------------------------------------------------------------------------------
// Drawing primitives (clipped; signed coordinates so windows can be partly off screen).
// ---------------------------------------------------------------------------------------

/// Small decimal formatter into a caller's buffer.
fn num(mut v: u64, buf: &mut [u8; 20]) -> &[u8] {
    let mut i = buf.len();
    if v == 0 {
        i -= 1;
        buf[i] = b'0';
    }
    while v > 0 {
        i -= 1;
        buf[i] = b'0' + (v % 10) as u8;
        v /= 10;
    }
    &buf[i..]
}

/// A tiny line builder for labels ("12 KiB", "10.0.2.15").
struct Line {
    b: [u8; LINE_MAX],
    n: usize,
}
/// A line of desk text in bytes: room for a sentence in a language longer than English, in UTF-8.
const LINE_MAX: usize = 128;
impl Line {
    fn new() -> Line {
        Line { b: [0; LINE_MAX], n: 0 }
    }
    /// The sentence `m` in the desk's language, its gaps filled with `args` (lang.rs).
    fn f(&mut self, m: lang::Msg, args: &[lang::Arg]) -> &mut Line {
        lang::fill_with(m, args, &mut |b: &[u8]| {
            self.s(b);
        });
        self
    }
    fn s(&mut self, s: &[u8]) -> &mut Line {
        for &c in s {
            if self.n < LINE_MAX {
                self.b[self.n] = c;
                self.n += 1;
            }
        }
        self
    }
    fn u(&mut self, v: u64) -> &mut Line {
        let mut t = [0u8; 20];
        let d = num(v, &mut t);
        self.s(d)
    }
    fn two(&mut self, v: u64) -> &mut Line {
        if v < 10 {
            self.s(b"0");
        }
        self.u(v)
    }
    fn get(&self) -> &[u8] {
        &self.b[..self.n]
    }
}

// ---------------------------------------------------------------------------------------
// The brand monument (the splash's twin gold sails and needle), at any height.
// ---------------------------------------------------------------------------------------

// ---------------------------------------------------------------------------------------
// Icons (section 5), drawn at any size s >= 12.
// ---------------------------------------------------------------------------------------

// ---------------------------------------------------------------------------------------
// Geometry shared by drawing and hit-testing.
// ---------------------------------------------------------------------------------------
fn title_h() -> i32 {
    if st().touch {
        TITLE_T
    } else {
        TITLE_P
    }
}
fn tile() -> i32 {
    if st().touch {
        TILE_T
    } else {
        TILE_P
    }
}
/// A phone held upright (touch profile, taller than wide): the Spine lies down as a bar along
/// the bottom (afriui-phone-plan.md step P1).
fn lying() -> bool {
    st().touch && H() > W()
}

/// The Spine's width (its woven edge included): windows live right of it. 0 when it lies down.
fn spine_w() -> i32 {
    if lying() {
        0
    } else if st().touch {
        SPINE_T
    } else {
        SPINE_P
    }
}

/// The bar's height when the Spine lies down along the bottom, else 0.
fn bar_h() -> i32 {
    if lying() {
        SPINE_T
    } else {
        0
    }
}

/// What the screen's foot takes from the free space: the lying bar, and the trial strip above it while one shows.
/// Every place that stops above the bar (windows, snapping, the Circle, the notification list, the power panel, a
/// toast) reads this, so nothing is drawn under the strip or opened behind it.
fn foot_h() -> i32 {
    bar_h() + paint::trial_strip_h()
}

/// Tile i's x on the lying bar: in a row, a gap after the Circle button (the bar is touch only, so its tiles are
/// TILE_T).
fn lying_tile_x(i: usize) -> i32 {
    8 + i as i32 * (TILE_T + 10) + if i > 0 { 12 } else { 0 }
}

/// Where the lying bar's right group starts on a screen w wide (`bar_right_x` for the screen as it is). Shared with
/// the trial mark's fit check, which measures the bar at widths other than the screen's.
pub(super) fn bar_right_at(w: i32) -> i32 {
    if w < BAR_WIDE {
        w - 138
    } else {
        w - 190
    }
}

/// How many app tiles the lying bar shows on a screen w wide: the row stops 6 px before the right group.
pub(super) fn dock_shown_at(w: i32) -> usize {
    (1..=NTILES).take_while(|&i| lying_tile_x(i) + TILE_T <= bar_right_at(w) - 6).count()
}

/// The x where the lying bar's free run starts on a screen w wide, 6 px right of its last shown app tile (the trial
/// mark's phrase starts after it).
pub(super) fn lying_tiles_end_at(w: i32) -> i32 {
    lying_tile_x(dock_shown_at(w)) + TILE_T + 6
}

/// The Spine (x, y, w, h): the whole left edge, or the bottom bar when it lies down.
fn dock_box() -> (i32, i32, i32, i32) {
    if lying() {
        return (0, H() - bar_h(), W(), bar_h());
    }
    (0, 0, spine_w(), H())
}

/// The lying bar is narrow: network and power share one column by the bell.
pub(super) fn bar_narrow() -> bool {
    lying() && W() < BAR_WIDE
}

/// Where the lying bar's right group starts: network, power, the bell and the clock.
pub(super) fn bar_right_x() -> i32 {
    if lying() {
        bar_right_at(W())
    } else {
        W() - 190
    }
}

/// How many app tiles the Spine shows: all, except on a narrow lying bar, where the row stops 6 px before the right
/// group (the Circle button always shows, and the Circle holds every app).
pub(super) fn dock_shown() -> usize {
    if !lying() {
        return NTILES;
    }
    dock_shown_at(W())
}

/// Tile i of the Spine (0 = the Circle button, 1.. = the apps): (x, y, size).
fn dock_tile(i: usize) -> (i32, i32, i32) {
    let s = tile();
    if lying() {
        // in a row along the bar, a gap after the Circle button
        let y = H() - bar_h() + WEAVE + (bar_h() - WEAVE - s) / 2;
        return (lying_tile_x(i), y, s);
    }
    let body = spine_w() - WEAVE;
    let x = (body - s) / 2;
    if i == 0 {
        return (x, 6, s);
    }
    // a gap and a separator line under the Circle button, then the apps
    (x, 6 + s + 14 + (i as i32 - 1) * (s + 8), s)
}

/// The free space: right of the Spine (or above the lying bar), the whole height (section 33).
fn free_space() -> Rect {
    let sw = spine_w();
    (sw, TOP, W() - sw, H() - TOP - foot_h())
}

/// The rectangle a fit fills, from the free space as it is now.
fn fit_rect(f: Fit) -> Rect {
    let (fx, fy, fw, fh) = free_space();
    match f {
        Fit::Left => (fx, fy, fw / 2, fh),
        Fit::Right => (fx + fw / 2, fy, fw - fw / 2, fh),
        _ => (fx, fy, fw, fh),
    }
}

/// The window rectangle for an app: touch mode and a maximised window fill the free space, a snapped one its half,
/// a normal one its own place (section 33).
fn win_rect(a: usize) -> (i32, i32, i32, i32) {
    let s = st();
    let w = s.wins[a];
    if s.touch {
        return fit_rect(Fit::Max);
    }
    match w.fit {
        Fit::Normal => (w.x, w.y, w.w, w.h),
        f => fit_rect(f),
    }
}

/// Window a's cut corners (top left, bottom right): none when it fills the free space or a half of it.
fn win_cut(a: usize) -> i32 {
    if st().touch || st().wins[a].fit != Fit::Normal {
        0
    } else {
        CUT
    }
}

/// The title-bar buttons of window a: (close box, minimise box) as (x, y, w, h). In pointer mode the maximise
/// button sits between them (`max_button`); in touch mode, where every window fills the space, there is none.
fn title_buttons(a: usize) -> ((i32, i32, i32, i32), (i32, i32, i32, i32)) {
    let (x, y, w, _) = win_rect(a);
    let th = title_h();
    let touch = st().touch;
    let bw = if touch { 44 } else { 22 }; // touch: a 44 px wide target
    let n = if touch { 2 } else { 3 }; // the minimise button is the leftmost
    ((x + w - bw - 4, y + 5, bw, th - 7), (x + w - n * bw - 4 * n, y + 5, bw, th - 7))
}

/// The maximise (or restore) button of window a, between minimise and close; pointer mode only.
pub(super) fn max_button(a: usize) -> Option<Rect> {
    if st().touch {
        return None;
    }
    let (x, y, w, _) = win_rect(a);
    Some((x + w - 2 * 22 - 8, y + 5, 22, title_h() - 7))
}

/// Window a fills the space or a half of it.
pub(super) fn win_fit(a: usize) -> u8 {
    st().wins[a].fit as u8
}

/// The outline a resize or an edge snap shows while the pointer drags (section 33, point 4), if any.
pub(super) fn ghost() -> Option<Rect> {
    let s = st();
    #[cfg(not(target_arch = "x86_64"))]
    if let Some((a, _, _, _, _, _)) = s.resize {
        let (x, y, _, _) = win_rect(a);
        return Some((x, y, s.resize_to.0, s.resize_to.1));
    }
    match (s.drag, s.snap_hint) {
        (Some(_), f) if f != Fit::Normal => Some(fit_rect(f)),
        _ => None,
    }
}

/// Window a's normal place, kept on the screen when it is used (the architect's point 1): at most the free space,
/// and at least 48 px of its lintel where the pointer can take it.
fn clamp_rest(a: usize) {
    let w = &mut st().wins[a];
    w.w = w.w.min(W() - SPINE_P - 8).max(MIN_SIZE[a].0.min(W() - SPINE_P - 8));
    w.h = w.h.min(H() - TOP - 8).max(MIN_SIZE[a].1.min(H() - TOP - 8));
    w.x = w.x.clamp(SPINE_P - (w.w - 48), W() - 48);
    w.y = w.y.clamp(TOP, H() - TITLE_P);
}

/// Fill the space, a half, or go back to the normal place (section 33). Logged as the suite reads it.
fn set_fit(a: usize, f: Fit) {
    let s = st();
    if s.touch || !s.wins[a].open {
        return;
    }
    finish_motion();
    if s.wins[a].min {
        open(a);
    }
    s.wins[a].fit = f;
    if f == Fit::Normal {
        clamp_rest(a);
    }
    raise(a);
    DIRTY.store(true, Ordering::Relaxed);
    let what: &[u8] = match f {
        Fit::Normal => b"restore ",
        Fit::Max => b"maximise ",
        Fit::Left => b"snap left ",
        Fit::Right => b"snap right ",
    };
    log(what, a);
}

/// The maximise button, a double-click on the title, Super+Up: maximise, or restore a filled window.
fn toggle_max(a: usize) {
    let f = if st().wins[a].fit == Fit::Normal { Fit::Max } else { Fit::Normal };
    set_fit(a, f);
}

fn inside(px: i32, py: i32, r: (i32, i32, i32, i32)) -> bool {
    px >= r.0 && px < r.0 + r.2 && py >= r.1 && py < r.1 + r.3
}

/// The Circle: an octagon (x, y, size, size) centred in the space right of the Spine.
fn launcher_box() -> (i32, i32, i32, i32) {
    let (sw, fh) = (spine_w(), H() - foot_h()); // the free space right of the Spine or above the bar
    let size = if st().touch { 340 } else { 300 }.min(fh - 90).min(W() - sw - 16);
    (sw + (W() - sw - size) / 2, (fh - size - 56) / 2, size, size)
}

/// The strip under the Circle: this device, and how to close.
/// The Circle's "Up N s" line, damaged once a second while the Circle is open.
fn uptime_row() -> Rect {
    let (ix, iy, iw, _) = circle_info_box();
    (ix, iy + 26, iw, 9)
}

pub(super) fn circle_info_box() -> (i32, i32, i32, i32) {
    let (lx, ly, lw, lh) = launcher_box();
    (lx, ly + lh + 8, lw, 68)
}

pub(super) fn circle_dira_box() -> (i32, i32, i32, i32) {
    let (ix, iy, iw, _) = circle_info_box();
    (ix + 14, iy + 42, iw - 28, 20)
}

/// cos and sin of 16 directions round the circle, starting at the top, clockwise, x1000.
const DIRS: [(i32, i32); 16] = [
    (0, -1000), (383, -924), (707, -707), (924, -383), (1000, 0), (924, 383), (707, 707), (383, 924),
    (0, 1000), (-383, 924), (-707, 707), (-924, 383), (-1000, 0), (-924, -383), (-707, -707), (-383, -924),
];

/// cos and sin of five directions 72 degrees apart, from the top, clockwise, x1000.
const FIVE: [(i32, i32); 5] = [(0, -1000), (951, -309), (588, 809), (-588, 809), (-951, -309)];
/// cos and sin of seven directions 360/7 degrees apart, from the top, clockwise, x1000 (Andika, Hati and Hesabu).
const SEVEN: [(i32, i32); 7] =
    [(0, -1000), (782, -623), (975, 223), (434, 901), (-434, 901), (-975, 223), (-782, -623)];

/// App i's tile in the Circle: standing in a ring round the monument (x, y, size).
fn launcher_tile(i: usize) -> (i32, i32, i32) {
    let (lx, ly, lw, lh) = launcher_box();
    let s = if st().touch { 52 } else { 44 };
    let (cx, cy) = (lx + lw / 2, ly + lh / 2 - 6);
    let r = lw * 33 / 100;
    let n = ntile();
    // evenly round the ring from the top: the compass points for four, a pentagon for five, a heptagon for seven
    let (c, si) = match n {
        5 => FIVE[i % 5],
        7 => SEVEN[i % 7],
        _ => DIRS[(i * 16 / n) % 16],
    };
    (cx + r * c / 1000 - s / 2, cy + r * si / 1000 - s / 2, s)
}

/// The notification list opens beside the Spine, at its foot (by the bell).
fn notes_box() -> (i32, i32, i32, i32) {
    let w = 320.min(W() - spine_w() - 12);
    let h = (34 + 24 * NNOTE as i32).min(H() - foot_h() - 16);
    (spine_w() + 6, H() - foot_h() - h - 8, w, h)
}

/// Split UTF-8 notice bytes onto 1 (20 px) or 2 (32 px) lines inside `max_w` without horizontal bleed.
pub(super) fn notes_row_lines(msg: &[u8], max_w: i32) -> (&[u8], &[u8], i32) {
    let max_w = max_w.max(40);
    if paint::prose(|| paint::text_w(msg, 1)) <= max_w {
        return (msg, &[], 20);
    }
    let (l1, _) = paint::prose(|| paint::fit(msg, max_w, 1));
    let mut split = l1.len().max(1).min(msg.len());
    if split < msg.len() {
        if let Some(sp) = l1.iter().rposition(|&b| b == b' ') {
            if sp >= l1.len() / 3 {
                split = sp;
            }
        }
    }
    while split > 1 && split < msg.len() && core::str::from_utf8(&msg[..split]).is_err() {
        split -= 1;
    }
    let first = &msg[..split];
    let mut rem = &msg[split..];
    while rem.first() == Some(&b' ') {
        rem = &rem[1..];
    }
    let (l2, _) = paint::prose(|| paint::fit(rem, max_w, 1));
    (first, l2, 32)
}

fn contains_ascii_ci(hay: &[u8], needle: &[u8]) -> bool {
    !needle.is_empty()
        && hay.windows(needle.len()).any(|w| w.iter().zip(needle).all(|(&a, &b)| a.to_ascii_lowercase() == b))
}

fn notes_app_for(msg: &[u8]) -> App {
    if contains_ascii_ci(msg, b"file") || contains_ascii_ci(msg, b"picha") || contains_ascii_ci(msg, b"saved") {
        App::Files
    } else if contains_ascii_ci(msg, b"wifi")
        || contains_ascii_ci(msg, b"net")
        || contains_ascii_ci(msg, b"scale")
        || contains_ascii_ci(msg, b"cloud")
        || contains_ascii_ci(msg, b"vpn")
        || contains_ascii_ci(msg, b"setting")
    {
        App::Settings
    } else if contains_ascii_ci(msg, b"dira")
        || contains_ascii_ci(msg, b"cell")
        || contains_ascii_ci(msg, b"watchdog")
        || contains_ascii_ci(msg, b"browser")
    {
        App::Cell
    } else if contains_ascii_ci(msg, b"term") || contains_ascii_ci(msg, b"shell") {
        App::Terminal
    } else {
        App::About
    }
}

fn notes_dismiss_visual(s: &mut State, vis_k: usize) -> bool {
    let kept = s.nnotes.min(NNOTE);
    if vis_k >= kept {
        return false;
    }
    let mut tmp_b = [[0u8; NOTE_LEN]; NNOTE];
    let mut tmp_l = [0usize; NNOTE];
    let mut tmp_m = [None; NNOTE];
    let mut dst = 0usize;
    for step in 0..kept {
        let old_vis = kept - 1 - step;
        if old_vis == vis_k {
            continue;
        }
        let old_idx = (s.nnotes - 1 - old_vis) % NNOTE;
        tmp_b[dst] = s.notes[old_idx];
        tmp_l[dst] = s.note_len[old_idx];
        tmp_m[dst] = s.note_msg[old_idx];
        dst += 1;
    }
    s.notes = tmp_b;
    s.note_len = tmp_l;
    s.note_msg = tmp_m;
    s.nnotes = dst;
    s.unread = s.unread.min(dst);
    if vis_k == 0 {
        s.toast_until = 0;
    }
    true
}

/// Clear button hit box at top-right of the Notification Center panel.
pub(super) fn notes_clear_rect() -> Rect {
    let (nx, ny, nw, _) = notes_box();
    (nx + nw - 26, ny + 6, 16, 16)
}

fn clear_notes(s: &mut State) {
    s.notes = [[0; NOTE_LEN]; NNOTE];
    s.note_len = [0; NNOTE];
    s.note_msg = [None; NNOTE];
    s.nnotes = 0;
    s.unread = 0;
    s.toast_until = 0;
}

/// The version on trial (safe updates U4), or 0: while it is not 0 the Spine shows the trial mark (paint.rs
/// `trial_mark`), so nobody believes their work is being saved. pc/trial.rs sets it at a trial's boot and clears it at
/// the keep; ARM never calls it.
static TRIAL: AtomicU32 = AtomicU32::new(0);

fn trial_version() -> u32 {
    TRIAL.load(Ordering::Relaxed)
}

/// The test rig's `desk trialmark strip`: the strip above the lying bar even where the phrase fits beside the bell.
/// The PC desk is never narrower than 640 logical px today (canvas.rs), where it always fits, so the strip is proved
/// this way until the desk designer's narrow desk lands. Never set on a real PC.
static TRIAL_STRIP_TEST: AtomicBool = AtomicBool::new(false);

fn trial_strip_forced() -> bool {
    TRIAL_STRIP_TEST.load(Ordering::Relaxed)
}

/// Show (version) or clear (0) the trial mark. Its box is damaged on both changes (the architect's point 3).
#[allow(dead_code)] // called by pc/trial.rs; never on ARM
pub fn set_trial(v: u32) {
    let before = paint::trial_box();
    let strip = paint::trial_strip_h();
    TRIAL.store(v, Ordering::Relaxed);
    let after = paint::trial_box();
    if paint::trial_strip_h() != strip {
        // the free space itself changed (the strip above the lying bar): every window and panel lays out again, and
        // a maximised window's contents move with no box of their own, so the next frame is whole (DIRTY alone
        // drew only the mark's old box: desk verify found 47 rows stale, 22 Nov)
        FULL.store(true, Ordering::Relaxed);
        DIRTY.store(true, Ordering::Relaxed);
    }
    if let Some(b) = before {
        damage(b);
    }
    if let Some(b) = after {
        damage(b);
    }
}

/// The power button on the upright Spine, above network and power state.
fn power_btn_box() -> (i32, i32, i32, i32) {
    (0, H() - 134, spine_w() - WEAVE, 26)
}

/// The power panel beside the Spine's foot: the menu, or its confirm.
pub(super) fn power_box() -> (i32, i32, i32, i32) {
    let w = 240.min(W() - spine_w() - 12);
    let h = 96;
    (spine_w() + 6, (H() - foot_h() - h - 8).min(H() - 134 - 10), w, h)
}

/// The panel's two buttons: (first, second). The menu: Shut down above Restart. A confirm: the action left,
/// Cancel right.
pub(super) fn power_buttons() -> ((i32, i32, i32, i32), (i32, i32, i32, i32)) {
    let (x, y, w, _) = power_box();
    if st().power == 1 {
        ((x + 14, y + 32, w - 28, 24), (x + 14, y + 62, w - 28, 24))
    } else {
        let bw = (w - 28 - 10) / 2;
        ((x + 14, y + 58, bw, 26), (x + 14 + bw + 10, y + 58, bw, 26))
    }
}

/// Shut down or restart (the panel's confirm, or `desk power yes`): the shell's own `poweroff` and `reboot`, so the
/// same kernel paths as typing them (ACPI and UEFI on the PC, PSCI on the phone).
fn power_go(restart: bool) -> ! {
    crate::kprintln!("[desk] power: {}", if restart { "restarting" } else { "shutting down" });
    crate::shell::exec(if restart { "reboot" } else { "poweroff" });
    // neither returns; if one ever does, stop here rather than carry on half shut down
    loop {
        crate::cpu::wfi();
    }
}

/// The bell at the Spine's foot, above the clock.
fn bell_box() -> (i32, i32, i32, i32) {
    if lying() {
        return (W() - 104, H() - bar_h() + WEAVE, 40, bar_h() - WEAVE); // left of the clock
    }
    (0, H() - 52, spine_w() - WEAVE, 22)
}

/// The clock's place: the Spine's foot, or the bar's right end when it lies down.
fn clock_box() -> (i32, i32, i32, i32) {
    if lying() {
        return (W() - 60, H() - bar_h(), 60, bar_h());
    }
    (0, H() - 34, spine_w(), 34)
}
/// The Circle button at the top of the Spine.
fn brand_box() -> (i32, i32, i32, i32) {
    let (x, y, s) = dock_tile(0);
    (x - 2, y - 2, s + 4, s + 4)
}

// ---------------------------------------------------------------------------------------
// Window state.
// ---------------------------------------------------------------------------------------
fn focused() -> Option<usize> {
    let s = st();
    if s.nz == 0 {
        None
    } else {
        Some(s.z[s.nz - 1])
    }
}

fn z_remove(a: usize) {
    let s = st();
    if let Some(k) = s.z[..s.nz].iter().position(|&v| v == a) {
        for j in k..s.nz - 1 {
            s.z[j] = s.z[j + 1];
        }
        s.nz -= 1;
    }
}

fn raise(a: usize) {
    z_remove(a);
    let s = st();
    s.z[s.nz] = a;
    s.nz += 1;
    if a == App::Cell as usize && CELL_PARKED.swap(false, Ordering::Relaxed) {
        s.adviser_parked = false;
        s.adviser_parked_apps = 0;
        adv_msg("resumed cell (state kept)");
    }
}

fn open(a: usize) {
    let s = st();
    let appears = !s.wins[a].open || s.wins[a].min; // opened or restored: it unfolds
    if !s.wins[a].open {
        let (x, y, w, h) = home(a);
        s.wins[a] = Win { open: true, min: false, x, y, w, h, fit: Fit::Normal };
        if a == App::Files as usize {
            s.files_sel = None;
        }
        if a == App::Cell as usize {
            cell_clear();
            #[cfg(target_arch = "x86_64")]
            {
                cell_gfx::clear();
                // SAFETY: mainline only.
                unsafe { CELL_PTR_DOWN = None };
            }
        }
    }
    s.wins[a].min = false;
    raise(a);
    if appears {
        start_motion(Motion::Unfold(a));
    }
}

fn close(a: usize) {
    finish_motion();
    st().wins[a].open = false;
    st().wins[a].min = false;
    z_remove(a);
    #[cfg(target_arch = "x86_64")]
    if a == App::Files as usize {
        crate::picha::preview_clear();
    }
    if a == App::Cell as usize {
        CELL_PARKED.store(false, Ordering::Relaxed);
        #[cfg(target_arch = "x86_64")]
        {
            cell_gfx::clear();
            // SAFETY: mainline only.
            unsafe {
                CELL_PTR_DOWN = None;
                CELL_GFX_PX = 0;
            }
        }
    }
}

fn minimise(a: usize) {
    finish_motion();
    if st().wins[a].open {
        st().wins[a].min = true;
        z_remove(a);
    }
}

/// A dock tile or launcher tile: open it, focus it, restore it; a focused one minimises.
fn activate(a: usize) {
    let s = st();
    if s.wins[a].open && !s.wins[a].min && focused() == Some(a) && !s.touch {
        minimise(a);
        log(b"minimise ", a);
    } else {
        let was = s.wins[a].open;
        open(a);
        log(if was { b"focus " } else { b"open " }, a);
    }
}

fn move_by(a: usize, dx: i32, dy: i32) {
    let s = st();
    if s.touch {
        return;
    }
    let w = &mut s.wins[a];
    w.x = (w.x + dx).clamp(SPINE_P - (w.w - 48), W() - 48); // a grip of the lintel stays clear of the Spine
    w.y = (w.y + dy).clamp(TOP, H() - TITLE_P);
}

fn log(what: &[u8], a: usize) {
    let mut l = Line::new();
    l.s(what).s(APPS[a].id().as_bytes());
    crate::kprintln!("[desk] {}", core::str::from_utf8(l.get()).unwrap_or("?"));
}

// ---------------------------------------------------------------------------------------
// The cell window (afriui.md section 24, stage 1): a grid of 2-byte cells (a character, then an
// attribute: foreground role in the low 4 bits, background role in the high 4), drawn by paint.rs
// in 6 x 13 cells. The grid keeps a fixed stride of CELL_COLS, so a resize keeps every cell's place
// from the top left. Mainline only, as the rest of the desk state.
// ---------------------------------------------------------------------------------------
pub(super) const CELL_COLS: usize = 120;
pub(super) const CELL_ROWS: usize = 50;
pub(super) const CELL_W: i32 = 6;
pub(super) const CELL_H: i32 = 13;
static mut CELLS: [u8; CELL_COLS * CELL_ROWS * 2] = [0; CELL_COLS * CELL_ROWS * 2];
/// The cursor: column, row, shape (0 hidden, 1 bar, 2 block, 3 underline).
static mut CELL_CUR: (usize, usize, u8) = (0, 0, 0);

pub(super) fn cell_cells() -> &'static [u8; CELL_COLS * CELL_ROWS * 2] {
    // SAFETY: mainline only; read while drawing, written only by the cell calls below.
    unsafe { &*core::ptr::addr_of!(CELLS) }
}

fn cell_cells_mut() -> &'static mut [u8; CELL_COLS * CELL_ROWS * 2] {
    // SAFETY: mainline only.
    unsafe { &mut *core::ptr::addr_of_mut!(CELLS) }
}

// ---- Text cells (call 69 cell_put_text, AFR-0001 7.6; DIRA_CELLTEXT_PLAN.md). A cell may hold a grapheme cluster
// instead of one byte: CELLS keeps the role byte and 0 as the character, and CELL_SIDE says where the cluster's UTF-8
// is in its row's pool. CELLS itself is unchanged for call 65 (the desk designer's choice: the grid hash and the
// 65-only apps pay nothing). Per-row pools of 1 KiB (the architect's size; a Hindi row is about 1 KiB): a row
// rewritten by 65 or 69 repacks only itself. A cluster over 32 bytes, or one a full row has no room for, is the box,
// counted, with one line per window.
pub(super) const CELL_POOL: usize = 1024;
pub(super) const CLUSTER_MAX: usize = 32;
/// A side-table length meaning "the second cell of a wide cluster" (the first cell draws both).
pub(super) const CELL_CONT: u8 = 0xFF;
#[repr(C, align(4096))]
struct CellPools([[u8; CELL_POOL]; CELL_ROWS]);
#[repr(C, align(4096))]
struct CellSide([(u16, u8); CELL_COLS * CELL_ROWS]);
static mut CELL_POOLS: CellPools = CellPools([[0; CELL_POOL]; CELL_ROWS]);
static mut CELL_SIDE: CellSide = CellSide([(0, 0); CELL_COLS * CELL_ROWS]);
static mut CELL_POOL_USED: [u16; CELL_ROWS] = [0; CELL_ROWS];
static mut PT_CPS: [u32; 1024] = [0; 1024];
static mut PT_AT: [u16; 1024] = [0; 1024];
/// Clusters drawn as the box since the window opened (too long, or a full row), and whether its line was said.
static mut CELL_BOXED: u32 = 0;
static mut CELL_BOX_SAID: bool = false;

/// The side entry of (col, row): (offset in the row's pool, length); length 0 is the 2-byte cell.
pub(super) fn cell_side(col: usize, row: usize) -> (u16, u8) {
    // SAFETY: mainline only.
    unsafe { (*core::ptr::addr_of!(CELL_SIDE)).0[row * CELL_COLS + col] }
}

/// Row `row`'s pool of cluster bytes.
pub(super) fn cell_pool(row: usize) -> &'static [u8; CELL_POOL] {
    // SAFETY: mainline only; read while drawing, written only by the cell calls.
    unsafe { &(*core::ptr::addr_of!(CELL_POOLS)).0[row] }
}

fn side_mut() -> &'static mut [(u16, u8); CELL_COLS * CELL_ROWS] {
    // SAFETY: mainline only.
    unsafe { &mut (*core::ptr::addr_of_mut!(CELL_SIDE)).0 }
}

fn pools_mut() -> &'static mut [[u8; CELL_POOL]; CELL_ROWS] {
    // SAFETY: mainline only.
    unsafe { &mut (*core::ptr::addr_of_mut!(CELL_POOLS)).0 }
}

/// Before cells [c0, c1) of `row` are written: a wide cluster cut in half on either edge becomes a space, the side
/// entries in the range are cleared, and the row's pool is repacked from the clusters that stay.
fn cell_row_release(row: usize, c0: usize, c1: usize) {
    if c0 >= c1 {
        return;
    }
    let side = side_mut();
    let g = cell_cells_mut();
    let base = row * CELL_COLS;
    if c0 > 0 && c0 < CELL_COLS && side[base + c0].1 == CELL_CONT {
        side[base + c0 - 1] = (0, 0); // its head, now without its second half
        g[(base + c0 - 1) * 2] = b' ';
    }
    if c1 < CELL_COLS && c1 > 0 && side[base + c1].1 == CELL_CONT {
        side[base + c1] = (0, 0); // a continuation whose head is being overwritten
        g[(base + c1) * 2] = b' ';
    }
    for c in c0..c1.min(CELL_COLS) {
        side[base + c] = (0, 0);
    }
    let mut tmp = [0u8; CELL_POOL];
    let mut used = 0usize;
    let pool = &mut pools_mut()[row];
    for c in 0..CELL_COLS {
        let (off, len) = side[base + c];
        if len == 0 || len == CELL_CONT {
            continue;
        }
        let (o, l) = (off as usize, len as usize);
        tmp[used..used + l].copy_from_slice(&pool[o..o + l]);
        side[base + c].0 = used as u16;
        used += l;
    }
    pool[..used].copy_from_slice(&tmp[..used]);
    // SAFETY: mainline only.
    unsafe { CELL_POOL_USED[row] = used as u16 };
}

pub(super) fn cell_cursor_at() -> (usize, usize, u8) {
    // SAFETY: mainline only.
    unsafe { CELL_CUR }
}

/// The cell window's body (x, y, w, h), as window_whole draws it.
pub(super) fn cell_body() -> Rect {
    let (x, y, w, h) = win_rect(App::Cell as usize);
    let th = title_h();
    (x + 1, y + th + 1, w - 2, h - th - 2)
}

/// The grid that fits the body: (columns, rows), 0 for a body too small for one cell (the subtractions
/// saturate at 0, the architect's condition), at most CELL_COLS x CELL_ROWS.
pub(super) fn cell_grid() -> (usize, usize) {
    let (_, _, bw, bh) = cell_body();
    let cols = (bw.max(0).saturating_sub(16) / CELL_W) as usize;
    let rows = (bh.max(0).saturating_sub(12) / CELL_H) as usize;
    (cols.min(CELL_COLS), rows.min(CELL_ROWS))
}

/// The box of cell (col, row) on the desktop: 8 px in from the body's left, bands of 13 rows from 5 px down.
pub(super) fn cell_box(col: usize, row: usize) -> Rect {
    let (bx, by, _, _) = cell_body();
    (bx + 8 + col as i32 * CELL_W, by + 5 + row as i32 * CELL_H, CELL_W, CELL_H)
}

fn cell_shown() -> bool {
    let w = st().wins[App::Cell as usize];
    st().shown && w.open && !w.min
}

/// Damage one row's band across the body (a put).
fn cell_damage_row(row: usize) {
    if cell_shown() {
        let (bx, _, bw, _) = cell_body();
        let (_, y, _, h) = cell_box(0, row);
        damage((bx, y, bw, h));
    }
}

/// Damage one cell (the cursor).
fn cell_damage_cell(col: usize, row: usize) {
    if cell_shown() {
        damage(cell_box(col, row));
    }
}

/// Every cell a space in role 0 on role 0, the cursor hidden at 0,0.
fn cell_clear() {
    let g = cell_cells_mut();
    for k in 0..CELL_COLS * CELL_ROWS {
        g[2 * k] = b' ';
        g[2 * k + 1] = 0;
    }
    side_mut().fill((0, 0));
    // SAFETY: mainline only.
    unsafe {
        CELL_POOL_USED = [0; CELL_ROWS];
        CELL_BOXED = 0;
        CELL_BOX_SAID = false;
    }
    // SAFETY: mainline only.
    unsafe { CELL_CUR = (0, 0, 0) };
}

/// Write a run of cells (2 bytes each) along one row from (col, row); it does not wrap. Returns the cells
/// written, 0 when (col, row) is outside the grid. `cols - col` bounds the run, so a huge col or length
/// cannot overflow (the architect's condition).
pub fn cell_put(col: usize, row: usize, run: &[u8]) -> usize {
    let (cols, rows) = cell_grid();
    if row >= rows || col >= cols {
        return 0;
    }
    let n = (run.len() / 2).min(cols - col);
    cell_row_release(row, col, col + n);
    let at = (row * CELL_COLS + col) * 2;
    cell_cells_mut()[at..at + 2 * n].copy_from_slice(&run[..2 * n]);
    if n > 0 {
        cell_damage_row(row);
    }
    n
}

/// Move the cursor (outside the grid it is not drawn); damages the old cell and the new one.
pub fn cell_cursor(col: usize, row: usize, shape: u8) {
    let (oc, or, os) = cell_cursor_at();
    if os != 0 && oc < CELL_COLS && or < CELL_ROWS {
        cell_damage_cell(oc, or);
    }
    // SAFETY: mainline only.
    unsafe { CELL_CUR = (col, row, shape.min(3)) };
    if shape != 0 && col < CELL_COLS && row < CELL_ROWS {
        cell_damage_cell(col, row);
    }
}

/// A hash of the cells inside the grid (FNV-1a over the bytes, row by row).
fn cell_hash() -> u64 {
    let (cols, rows) = cell_grid();
    let g = cell_cells();
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for r in 0..rows {
        for &b in &g[r * CELL_COLS * 2..(r * CELL_COLS + cols) * 2] {
            h = (h ^ b as u64).wrapping_mul(0x100_0000_01b3);
        }
    }
    h
}

/// Draw what the cell calls damaged, as `idle()` would, and say how many rows the frame redrew.
fn cell_settle() -> u64 {
    // SAFETY: mainline only.
    unsafe { FRAME_ROWS = 0 };
    settle(snap());
    crate::canvas::flush();
    // SAFETY: as above.
    unsafe { FRAME_ROWS }
}

/// Whether two cells drew the same pixels (the box check of the `desk-cell` suite).
fn cell_same(a: (usize, usize), b: (usize, usize)) -> bool {
    let cw = crate::canvas::width();
    let px = crate::canvas::pixels();
    if !crate::canvas::ready() {
        return false;
    }
    let ((ax, ay, w, h), (bx, by, _, _)) = (cell_box(a.0, a.1), cell_box(b.0, b.1));
    for j in 0..h {
        for i in 0..w {
            let p = (ay + j) as usize * cw + (ax + i) as usize;
            let q = (by + j) as usize * cw + (bx + i) as usize;
            // SAFETY: both cells are inside the grid, so inside the window and the canvas (the caller checks).
            if unsafe { *px.add(p) != *px.add(q) } {
                return false;
            }
        }
    }
    true
}

fn hex1(c: u8) -> u8 {
    match c {
        b'0'..=b'9' => c - b'0',
        b'a'..=b'f' => c - b'a' + 10,
        b'A'..=b'F' => c - b'A' + 10,
        _ => 0,
    }
}

fn hex2(s: &[u8]) -> Option<u8> {
    if s.len() != 2 || !s.iter().all(|c| c.is_ascii_hexdigit()) {
        return None;
    }
    Some(hex1(s[0]) << 4 | hex1(s[1]))
}

/// Text to cells in one attribute; `\xNN` is one byte (so a test can send the bytes the font lacks).
fn cell_run(t: &[u8], attr: u8, run: &mut [u8; 2 * CELL_COLS]) -> usize {
    let (mut n, mut k) = (0, 0);
    while k < t.len() && n < CELL_COLS {
        let (b, step) = match (t[k], t.get(k + 1)) {
            (b'\\', Some(&b'x')) if k + 4 <= t.len() && hex2(&t[k + 2..k + 4]).is_some() => (hex2(&t[k + 2..k + 4]).unwrap_or(0), 4),
            (b, _) => (b, 1),
        };
        run[2 * n] = b;
        run[2 * n + 1] = attr;
        n += 1;
        k += step;
    }
    n
}

/// The `desk cell demo` page: an editor-like view using all 16 roles, the box and a block cursor.
fn cell_demo() {
    cell_clear();
    // (text, foreground role of each cell as a hex digit; past the digits, role 0)
    let lines: [(&[u8], &[u8]); 9] = [
        (b" 1 fn main() {", b"77022000006606"),
        (b" 2     let name = \"Andika\";", b"770000022200000060333333336"),
        (b" 3     // a comment", b"7700000444444444444"),
        (b" 4     let n = 42 + 7;", b"8800000222000605506056"),
        (b" 5     print(name, n);", b"7700000000006000060066"),
        (b" 6 }", b"7706"),
        (b" 7 boxes: \x80 \x01 \xC3 end", b"7701111110f0f0f0111"),
        (b" 8 error ok accent dim", b"770ddddd0ee0ffffff0111"),
        (b" 9 status-dim", b"770bbbbbbbbbb"),
    ];
    let mut run = [0u8; 2 * CELL_COLS];
    for (r, (text, roles)) in lines.iter().enumerate() {
        let n = text.len().min(CELL_COLS);
        for (k, &b) in text.iter().take(n).enumerate() {
            run[2 * k] = b;
            run[2 * k + 1] = roles.get(k).map(|&c| hex1(c)).unwrap_or(0);
        }
        cell_put(0, r, &run[..2 * n]);
    }
    // row 3 on the cursor-line role (12), the selection role (9) under "name" on row 1
    let g = cell_cells_mut();
    for c in 0..CELL_COLS {
        let at = (3 * CELL_COLS + c) * 2 + 1;
        g[at] = (g[at] & 0x0f) | 0xc0;
    }
    for c in 10..14 {
        let at = (CELL_COLS + c) * 2 + 1;
        g[at] = (g[at] & 0x0f) | 0x90;
    }
    // a status line at the foot: role 10 on role 9
    let (_, rows) = cell_grid();
    if rows > lines.len() + 1 {
        let n = cell_run(b" Andika  demo.nia  UTF-8  Ln 4, Col 9 ", 0x9a, &mut run);
        cell_put(0, rows - 1, &run[..n * 2]);
    }
    cell_cursor(9, 3, 2);
}

/// `desk cell ...` (afriui.md section 24): the same calls an app will make, from the shell. Returns true when
/// the verb wants the usual full redraw; the verbs that only change cells draw their own partial frame.
fn cell_command(sub: &str, rest: &str) -> bool {
    let mut it = rest.split_whitespace();
    let mut num = || it.next().and_then(|v| v.parse::<usize>().ok());
    let c = App::Cell as usize;
    match sub {
        "open" => {
            let was = st().wins[c].open;
            open(c);
            log(if was { b"focus " } else { b"open " }, c);
            let (cols, rows) = cell_grid();
            crate::kprintln!("[desk] cell: {}x{} grid", cols, rows);
            true
        }
        "demo" => {
            if !st().wins[c].open {
                open(c);
            }
            cell_demo();
            let (cols, rows) = cell_grid();
            crate::kprintln!("[desk] cell demo: {}x{} grid, hash {:016x}", cols, rows, cell_hash());
            true
        }
        "size" => {
            let (cols, rows) = cell_grid();
            let (cc, cr, cs) = cell_cursor_at();
            crate::kprintln!("[desk] cell: {}x{} grid, cursor {},{} shape {}, hash {:016x}", cols, rows, cc, cr, cs, cell_hash());
            false
        }
        "titletest" => {
            // test only: an unsigned app's title with Close anyway offered, and no app (see TITLE_TEST)
            let name = it.next().unwrap_or("off");
            if name == "off" {
                TITLE_TEST.store(false, Ordering::Relaxed);
                crate::kprintln!("[desk] cell titletest off");
            } else if CELL_OWNED.load(Ordering::Relaxed) {
                // never dress a real app's window: its title shows its own name and mark (the architect, 13 Nov)
                crate::kprintln!("[desk] cell titletest: refused, an app owns the window");
            } else {
                let n = name.len().min(24);
                // SAFETY: mainline only.
                unsafe {
                    (&mut *core::ptr::addr_of_mut!(TEST_NAME))[..n].copy_from_slice(&name.as_bytes()[..n]);
                    TEST_LEN = n;
                }
                TITLE_TEST.store(true, Ordering::Relaxed);
                let win = &mut st().wins[c];
                win.w = win.w.max(cell_min_w());
                crate::kprintln!("[desk] cell titletest: {} (unsigned, Close anyway offered)", &name[..n]);
            }
            true
        }
        "titlehex" => {
            // test only (SHAPING_PLAN C1, the architect's title case): titletest with a name given as UTF-8 in hex,
            // so the suite can give the title Arabic letters the shell's line editor cannot type
            let mut b = [0u8; 24];
            let n = unhex(it.next().unwrap_or(""), &mut b);
            // SAFETY: mainline only.
            unsafe {
                (&mut *core::ptr::addr_of_mut!(TEST_NAME))[..n].copy_from_slice(&b[..n]);
                TEST_LEN = n;
            }
            TITLE_TEST.store(n > 0, Ordering::Relaxed);
            let win = &mut st().wins[c];
            win.w = win.w.max(cell_min_w());
            crate::kprintln!("[desk] cell titlehex: {} bytes (unsigned, Close anyway offered)", n);
            true
        }
        "titlecheck" => {
            // where the last drawn cell title put its parts (paint records them), and whether any overlap
            let (wx, ww, mx, mw, ax, aw, bx, cut) = paint::lintel_parts();
            let whole = mw > 0 && mx >= wx && mx + mw <= ax - 2;
            let clear = ax + aw <= bx && ax >= mx + mw;
            crate::kprintln!(
                "[desk] cell title: window {} wide (at least {}), mark {}..{} {}, Close anyway {}..{}, buttons from {}; {}; name {}",
                ww, cell_min_w(), mx - wx, mx + mw - wx, if whole { "whole" } else { "NOT WHOLE" }, ax - wx, ax + aw - wx, bx - wx,
                if clear { "nothing over Close anyway" } else { "OVERLAP" }, if cut { "cut" } else { "whole" }
            );
            false
        }
        "resize" => {
            // the window's own size (pointer mode); the body and the grid follow, the cells keep their place
            if let (Some(w), Some(h)) = (num(), num()) {
                let win = &mut st().wins[c];
                win.w = (w.min(4000) as i32).clamp(40, (W() - SPINE_P - 8).max(40)).max(cell_min_w());
                win.h = (h.min(4000) as i32).clamp(30, (H() - TOP - 8).max(30));
            }
            let (cols, rows) = cell_grid();
            crate::kprintln!("[desk] cell: {}x{} grid after resize", cols, rows);
            true
        }
        "put" => {
            // put <col> <row> <attr hex> <text>: the text is the rest of the line, spaces kept
            let (col, row) = (num(), num());
            let attr = it.next().and_then(|a| match a.len() {
                1 => a.as_bytes()[0].is_ascii_hexdigit().then(|| hex1(a.as_bytes()[0])),
                _ => hex2(a.as_bytes()),
            });
            let (Some(col), Some(row), Some(attr)) = (col, row, attr) else {
                crate::kprintln!("desk cell put <col> <row> <attr hex> <text>");
                return false;
            };
            let mut r = rest.trim_start();
            for _ in 0..3 {
                r = r.find(' ').map(|i| r[i..].trim_start()).unwrap_or("");
            }
            let mut run = [0u8; 2 * CELL_COLS];
            let n = cell_run(r.as_bytes(), attr, &mut run);
            let wrote = cell_put(col, row, &run[..2 * n]);
            let copied = cell_settle();
            crate::kprintln!("[desk] cell put: {} cell(s) at {},{}; {} row(s) redrawn", wrote, col, row, copied);
            false
        }
        "cursor" => {
            let (Some(col), Some(row), Some(shape)) = (num(), num(), num()) else {
                crate::kprintln!("desk cell cursor <col> <row> <shape 0-3>");
                return false;
            };
            cell_cursor(col, row, shape.min(3) as u8);
            let copied = cell_settle();
            crate::kprintln!("[desk] cell cursor: {},{} shape {}; {} row(s) redrawn", col, row, shape.min(3), copied);
            false
        }
        "roles" => {
            // the 16 colours and the title marks' grounds, for the contrast grade (section 32)
            paint::cell_roles_report();
            false
        }
        "plan" => {
            // plan <step>;<step>...: applied one per desk pass while an app owns the window (section 25)
            plan_set(rest.trim());
            false
        }
        "same" => {
            let v = [num(), num(), num(), num()];
            let (cols, rows) = cell_grid();
            match v {
                [Some(a), Some(b), Some(x), Some(y)] if a < cols && b < rows && x < cols && y < rows && cell_shown() => {
                    let same = cell_same((a, b), (x, y));
                    crate::kprintln!("[desk] cell same: {},{} and {},{} {}", a, b, x, y, if same { "draw the same" } else { "differ" });
                }
                _ => crate::kprintln!("desk cell same <col> <row> <col> <row> (both in the grid, the window shown)"),
            }
            false
        }
        _ => {
            crate::kprintln!("desk cell open|demo|size|resize <w> <h>|put <col> <row> <attr hex> <text>|cursor <col> <row> <shape>|same <c> <r> <c> <r>|plan <step>;...");
            false
        }
    }
}

// ---------------------------------------------------------------------------------------
// Cell windows for apps (afriui.md section 25, stage 2): the running Nia app owns the cell window. nia.rs calls
// the `app_*` functions and `cell_*` hooks below; they touch only desk state, never the interpreter's (the
// architect's condition): anything the app must hear goes through the cell queue.
// ---------------------------------------------------------------------------------------
use cell_abi as abi;

/// The running app owns the cell window (from `app_cell_open` until `cell_app_ended`).
static CELL_OWNED: AtomicBool = AtomicBool::new(false);
/// "Close anyway" was chosen: the interpreter traps at its next backward branch or wait.
static CELL_FORCED: AtomicBool = AtomicBool::new(false);
/// The app's events: head and tail count up for ever (QUEUE is a power of two); full at QUEUE apart.
static CQ: [AtomicU32; abi::QUEUE] = [const { AtomicU32::new(0) }; abi::QUEUE];
static CQ_HEAD: AtomicUsize = AtomicUsize::new(0);
static CQ_TAIL: AtomicUsize = AtomicUsize::new(0);
static CQ_DROPS: AtomicU32 = AtomicU32::new(0);
/// The owner's file name and whether it is a bundled or verified app: the title bar shows both, and the app
/// cannot set or cover them (security-model.md section 4).
static mut CELL_NAME: [u8; 24] = [0; 24];
static mut CELL_NAME_LEN: usize = 0;
static mut CELL_SIGNED: bool = false;
/// The first unanswered close request (ms on the always-running counter; 0 none). Only the end of the app's run
/// answers it: taking it from the queue does not, so an app that ignores requests still gets "Close anyway" 3 s
/// after the first one (section 25: a way out the app cannot block).
static mut CELL_REQ_AT: u64 = 0;
/// The grid size last told to the app, and whether "Close anyway" was last drawn.
static mut CELL_GRID: u32 = 0;
static mut CELL_OFFERED: bool = false;
/// When `app_tick` last ran the desk (counter cycles).
static mut CELL_TICK_AT: u64 = 0;
/// When "Close anyway" was chosen (ms), for the line that says how soon the app stopped.
static mut CELL_FORCED_AT: u64 = 0;

#[cfg(target_arch = "x86_64")]
static mut CELL_PTR_DOWN: Option<(u16, u16)> = None;

#[cfg(target_arch = "x86_64")]
static WATCHDOG_HUNG: AtomicBool = AtomicBool::new(false);

#[cfg(target_arch = "x86_64")]
pub fn set_watchdog_hung(v: bool) {
    if WATCHDOG_HUNG.swap(v, Ordering::AcqRel) != v {
        damage(win_box(App::Cell as usize));
        DIRTY.store(true, Ordering::Relaxed);
    }
}

#[inline]
pub fn watchdog_hung() -> bool {
    #[cfg(target_arch = "x86_64")]
    {
        WATCHDOG_HUNG.load(Ordering::Acquire)
    }
    #[cfg(not(target_arch = "x86_64"))]
    {
        false
    }
}

fn ms_now() -> u64 {
    (crate::timer::cycles() as u128 * 1000 / crate::timer::hz().max(1) as u128) as u64
}

fn cq_post(kind: u32, payload: u32) {
    let h = CQ_HEAD.load(Ordering::Acquire);
    let t = CQ_TAIL.load(Ordering::Relaxed);
    if kind == abi::EV_POINTER && ((payload >> 24) & 7) == 0 && t != h {
        let prev = t.wrapping_sub(1);
        let pv = CQ[prev % abi::QUEUE].load(Ordering::Relaxed);
        if (pv >> 28) == abi::EV_POINTER && ((pv >> 24) & 7) == 0 {
            CQ[prev % abi::QUEUE].store(abi::event(kind, payload) as u32, Ordering::Release);
            return;
        }
    }
    if t.wrapping_sub(h) >= abi::QUEUE {
        CQ_DROPS.fetch_add(1, Ordering::Relaxed); // the newest is dropped, never the oldest overwritten
        return;
    }
    CQ[t % abi::QUEUE].store(abi::event(kind, payload) as u32, Ordering::Relaxed);
    CQ_TAIL.store(t.wrapping_add(1), Ordering::Release);
}

fn cq_pop() -> Option<i32> {
    let h = CQ_HEAD.load(Ordering::Relaxed);
    if h == CQ_TAIL.load(Ordering::Acquire) {
        return None;
    }
    let v = CQ[h % abi::QUEUE].load(Ordering::Relaxed);
    CQ_HEAD.store(h.wrapping_add(1), Ordering::Release);
    Some(v as i32)
}

fn cq_clear() {
    CQ_HEAD.store(CQ_TAIL.load(Ordering::Acquire), Ordering::Release);
}

fn cq_take_close() -> Option<i32> {
    let h = CQ_HEAD.load(Ordering::Relaxed);
    let t = CQ_TAIL.load(Ordering::Acquire);
    let mut i = h;
    while i != t {
        let v = CQ[i % abi::QUEUE].load(Ordering::Relaxed);
        if (v >> 28) == abi::EV_CLOSE_REQUEST {
            let mut j = i;
            while j != h {
                let prev = j.wrapping_sub(1);
                let pv = CQ[prev % abi::QUEUE].load(Ordering::Relaxed);
                CQ[j % abi::QUEUE].store(pv, Ordering::Relaxed);
                j = prev;
            }
            CQ_HEAD.store(h.wrapping_add(1), Ordering::Release);
            return Some(v as i32);
        }
        i = i.wrapping_add(1);
    }
    None
}

/// The app owns the window, it is open and it was not closed anyway.
fn cell_live() -> bool {
    CELL_OWNED.load(Ordering::Relaxed) && !CELL_FORCED.load(Ordering::Relaxed) && st().wins[App::Cell as usize].open
}

/// The running app owns a cell window (nia.rs: serial bytes go to `cell_serial_byte`, `getkey` returns -2).
#[allow(dead_code)] // called by nia.rs (section 25)
pub fn cell_owned() -> bool {
    CELL_OWNED.load(Ordering::Relaxed)
}

/// "Close anyway" was chosen (nia.rs reads it on every backward branch and in its waits, and traps).
#[allow(dead_code)] // called by nia.rs (section 25)
pub fn cell_forced() -> bool {
    CELL_FORCED.load(Ordering::Relaxed)
}

/// The owner's window has a close request waiting, or is gone or closed anyway. It reads, never takes: the request
/// stays queued for `app_cell_event` (AFR-0001 7.6, the stop rule; pc/proc.rs's network waits, Dira M3 S3).
/// CELL_REQ_AT is cleared only by the end of the app's run or a new open, so this stays true until the app ends.
/// `!cell_live()` already covers Close anyway (CELL_FORCED) and a window closed under the app: no separate check.
#[allow(dead_code)] // called by pc/proc.rs
pub fn cell_close_pending() -> bool {
    // SAFETY: mainline only; a scalar read (the desk's pass and the app's host calls run on the one core, never at
    // once).
    cell_owned() && (unsafe { CELL_REQ_AT } != 0 || !cell_live())
}

/// The title the desk draws for the cell window: the owner's file name and whether it is signed.
pub(super) fn cell_owner() -> Option<(&'static [u8], bool)> {
    if TITLE_TEST.load(Ordering::Relaxed) {
        // SAFETY: mainline only; set by `desk cell titletest`.
        return unsafe { Some((&(&*core::ptr::addr_of!(TEST_NAME))[..TEST_LEN], false)) };
    }
    if !CELL_OWNED.load(Ordering::Relaxed) {
        return None;
    }
    // SAFETY: mainline only; set once by `app_cell_open`.
    unsafe { Some((&(&*core::ptr::addr_of!(CELL_NAME))[..CELL_NAME_LEN], CELL_SIGNED)) }
}

/// A close request has gone unanswered for FORCE_AFTER_MS: "Close anyway" is offered.
fn req_old() -> bool {
    // SAFETY: mainline only.
    let at = unsafe { CELL_REQ_AT };
    at != 0 && ms_now().saturating_sub(at) >= abi::FORCE_AFTER_MS
}

pub(super) fn cell_offer() -> bool {
    TITLE_TEST.load(Ordering::Relaxed) || (cell_live() && (req_old() || watchdog_hung()))
}

/// Test only (`desk cell titletest NAME|off`, the desk-font suite): the cell window's title shows NAME as an unsigned
/// app's with Close anyway offered, with no app running, so the narrowest title can be checked (afriui.md section 26,
/// the architect's follow-up 1). Clicking its Close anyway is refused as with no app.
static TITLE_TEST: AtomicBool = AtomicBool::new(false);
static mut TEST_NAME: [u8; 24] = [0; 24];
static mut TEST_LEN: usize = 0;

/// The narrowest a cell window may be while it wears an app's name: the lintel's icon, "..", the unsigned mark, Close
/// anyway and the buttons all fit whole. 40 for the test window with no app.
fn cell_min_w() -> i32 {
    let w = if cell_owner().is_some() { paint::lintel_min_w() } else { 40 };
    w.min((W() - SPINE_P - 8).max(40))
}

/// The "Close anyway" button in the cell window's title bar, left of the minimise button.
pub(super) fn anyway_box(a: usize) -> Rect {
    let (cl, mn) = title_buttons(a);
    let ts = paint::title_ts(a);
    let w = paint::anyway_w(lang::current(), ts);
    let x = if st().touch { cl.0 } else { mn.0 };
    (x - 8 * ts - w, cl.1, w, cl.3)
}

/// Close a window, or for an app's cell window send the app a close request (it decides). True when closed.
fn close_or_ask(a: usize) -> bool {
    if a == App::Cell as usize && cell_live() {
        cell_close_request("the close box or Alt+F4");
        return false;
    }
    close(a);
    true
}

fn cell_close_request(from: &str) {
    // SAFETY: mainline only.
    unsafe {
        if CELL_REQ_AT == 0 {
            CELL_REQ_AT = ms_now().max(1);
        }
    }
    cq_post(abi::EV_CLOSE_REQUEST, 0);
    crate::kprintln!("[desk] cell: close request ({})", from);
}

static CELL_TERM_WARNED: AtomicBool = AtomicBool::new(false);

/// Force-close the running Cell app immediately without waiting for the 3 s Close anyway timer.
fn cell_force_now(from: &str) -> bool {
    if !cell_live() {
        crate::kprintln!("[desk] cell: close anyway refused: no app window");
        return false;
    }
    let c = App::Cell as usize;
    damage(win_box(c));
    close(c);
    #[cfg(target_arch = "x86_64")]
    cell_gfx::clear();
    // SAFETY: mainline only.
    unsafe { CELL_FORCED_AT = ms_now() };
    CELL_FORCED.store(true, Ordering::Relaxed);
    cq_clear();
    DIRTY.store(true, Ordering::Relaxed);
    crate::kprintln!("[desk] cell: closed anyway ({}); the app stops at its next loop step", from);
    true
}

/// Name of the currently running live Cell app for Task Manager / Settings / `ps`.
pub fn running_app_name() -> Option<&'static str> {
    if !cell_live() {
        return None;
    }
    cell_owner().and_then(|(b, _)| core::str::from_utf8(b).ok())
}

/// Immediately end the running foreground Cell app (from Settings End Task or `kill` in Terminal).
pub fn end_running_app() -> bool {
    cell_force_now("End Task")
}

/// "Close anyway": only with a request at least FORCE_AFTER_MS old. The window goes at once; the app is stopped
/// at its next backward branch or wait, and every cell call before that returns -2.
fn cell_force(from: &str) -> bool {
    if !cell_live() || !(req_old() || watchdog_hung()) {
        if cell_live() {
            crate::kprintln!("[desk] cell: close anyway refused: no close request 3 s old");
        } else {
            return cell_force_now(from);
        }
        return false;
    }
    cell_force_now(from)
}

/// A byte from the serial line while the app owns the window (nia.rs's console read, and `app_cell_event`'s
/// wait): Ctrl+\ is the close request, or "Close anyway" when a request is 3 s old; any other byte is a key,
/// Ctrl+C (3) included, while the window has the focus. Keys without the focus are dropped.
#[allow(dead_code)] // called by nia.rs (section 25)
pub fn cell_serial_byte(b: u8) {
    if !cell_live() {
        return;
    }
    if b == abi::SERIAL_CLOSE {
        if req_old() {
            cell_force("Ctrl+\\ again");
        } else {
            cell_close_request("Ctrl+\\");
        }
        return;
    }
    if focused() == Some(App::Cell as usize) {
        // A4: the bytes go through keyseq.rs, so an arrow is one key event (KEY_BASE + n), the same code the app's
        // getkey gets; Ctrl+C and every plain byte stay what they were.
        let now = ms_now();
        // SAFETY: mainline only.
        let seq = unsafe { &mut *core::ptr::addr_of_mut!(CELL_KEYS) };
        cell_key_out(seq.tick(now));
        cell_key_out(seq.feed(b, now));
    }
}

/// The cell window's key decoder (A4): one per desk, reset when an app opens the window.
static mut CELL_KEYS: crate::keyseq::Seq = crate::keyseq::Seq::new();

/// One decoder result as key events. Alt+F4 stays the desk's: it is the close request, never the app's key (the
/// architect's A4 condition; the PC keyboard's Alt+F4 never reaches here, the serial line's ESC [ 1 ; 3 S does).
fn cell_key_out(o: crate::keyseq::Out) {
    match o {
        crate::keyseq::Out::None => {}
        crate::keyseq::Out::Key(k) if k == (abi::KEY_BASE + crate::keyseq::F1 + 3) | abi::ALT => cell_close_request("Alt+F4"),
        crate::keyseq::Out::Key(k) => cq_post(abi::EV_KEY, k),
        crate::keyseq::Out::Bytes(b, n) => b[..n].iter().for_each(|&c| cq_post(abi::EV_KEY, c as u32)),
    }
}

/// An ESC that has waited ESC_MS alone is Esc: from the event wait and the desk tick.
fn cell_key_tick() {
    // SAFETY: mainline only.
    let seq = unsafe { &mut *core::ptr::addr_of_mut!(CELL_KEYS) };
    if seq.pending() {
        cell_key_out(seq.tick(ms_now()));
    }
}

/// The grid changed (a drag, a plan step): one resize event per desk pass; the "Close anyway" offer appeared.
fn cell_watch() {
    if !cell_live() {
        return;
    }
    let (cols, rows) = cell_grid();
    let g = abi::grid(cols, rows);
    #[cfg(target_arch = "x86_64")]
    let px_sz = if cell_gfx::active() {
        let (_, _, rw, rh) = win_rect(App::Cell as usize);
        let bw = (rw - 3).max(0) as u32;
        let bh = (rh - title_h() - 3).max(0) as u32;
        (bw << 16) | (bh & 0xFFFF)
    } else {
        0
    };
    // SAFETY: mainline only.
    unsafe {
        if g != CELL_GRID {
            CELL_GRID = g;
            #[cfg(target_arch = "x86_64")]
            {
                CELL_GFX_PX = px_sz;
            }
            cq_post(abi::EV_RESIZE, g);
            crate::kprintln!("[desk] cell: resize event {}x{}", cols, rows);
        } else {
            #[cfg(target_arch = "x86_64")]
            if cell_gfx::active() && px_sz != 0 && px_sz != CELL_GFX_PX {
                CELL_GFX_PX = px_sz;
                cq_post(abi::EV_RESIZE, g);
            }
        }
        let offer = req_old() || watchdog_hung();
        if offer != CELL_OFFERED {
            CELL_OFFERED = offer;
            damage(win_box(App::Cell as usize));
            DIRTY.store(true, Ordering::Relaxed);
            if offer {
                crate::kprintln!("[desk] cell: close anyway offered");
            }
        }
    }
}

fn nonneg(v: i32) -> Result<usize, i32> {
    if v < 0 {
        Err(abi::ERR_BAD_ARG)
    } else {
        Ok(v as usize)
    }
}

fn check_win(win: i32) -> Result<(), i32> {
    if !cell_live() {
        return Err(abi::ERR_NO_WINDOW);
    }
    if win != abi::WIN {
        return Err(abi::ERR_BAD_WINDOW);
    }
    Ok(())
}

/// `cell_open(min_cols, min_rows)`: the running app takes the cell window (a test window from `desk cell open`
/// is taken over and cleared), grown to fit the minimum where the screen allows, with the focus once.
#[allow(dead_code)] // called by nia.rs (section 25)
pub fn app_cell_open(name: &[u8], signed: bool, min_cols: i32, min_rows: i32) -> i32 {
    let (Ok(mc), Ok(mr)) = (nonneg(min_cols), nonneg(min_rows)) else {
        return abi::ERR_BAD_ARG;
    };
    if CELL_FORCED.load(Ordering::Relaxed) {
        return abi::ERR_NO_WINDOW;
    }
    if CELL_OWNED.load(Ordering::Relaxed) {
        return abi::ERR_ALREADY_OPEN;
    }
    // a test label (`desk cell titletest`) never stays on a real app's window
    TITLE_TEST.store(false, Ordering::Relaxed);
    if !SHOWN.load(Ordering::Relaxed) {
        return abi::ERR_NO_DESK;
    }
    finish_motion();
    let c = App::Cell as usize;
    // SAFETY: mainline only.
    unsafe {
        let n = name.len().min(24);
        (&mut *core::ptr::addr_of_mut!(CELL_NAME))[..n].copy_from_slice(&name[..n]);
        CELL_NAME_LEN = n;
        CELL_SIGNED = signed;
        CELL_REQ_AT = 0;
        CELL_OFFERED = false;
    }
    #[cfg(target_arch = "x86_64")]
    set_watchdog_hung(false);
    cq_clear();
    CQ_DROPS.store(0, Ordering::Relaxed);
    if st().wins[c].open {
        damage(win_box(c));
    }
    open(c);
    cell_clear();
    #[cfg(target_arch = "x86_64")]
    cell_gfx::clear();
    let th = title_h();
    let w = &mut st().wins[c];
    w.w = w.w.max(mc.min(CELL_COLS) as i32 * CELL_W + 18).min((W() - SPINE_P - 8).max(40));
    w.w = w.w.max(paint::lintel_min_w().min((W() - SPINE_P - 8).max(40)));
    w.h = w.h.max(mr.min(CELL_ROWS) as i32 * CELL_H + 14 + th).min((H() - TOP - 8).max(30));
    w.x = w.x.min(W() - 8 - w.w).max(SPINE_P);
    w.y = w.y.min(H() - 8 - w.h).max(TOP);
    damage(win_box(c));
    DIRTY.store(true, Ordering::Relaxed);
    CELL_OWNED.store(true, Ordering::Relaxed);
    // SAFETY: mainline only.
    unsafe { (*core::ptr::addr_of_mut!(CELL_KEYS)).reset() }; // A4: no half sequence from an earlier app
    let (cols, rows) = cell_grid();
    // SAFETY: mainline only.
    unsafe { CELL_GRID = abi::grid(cols, rows) };
    crate::kprintln!(
        "[desk] cell: opened by {} ({}), {}x{} grid",
        core::str::from_utf8(&name[..name.len().min(24)]).unwrap_or("?"),
        if signed { "signed" } else { "unsigned" },
        cols,
        rows
    );
    abi::WIN
}

/// `cell_put(win, col, row, cells)`: nia.rs has capped the length and checked the memory; the clip is stage 1's.
#[allow(dead_code)] // called by nia.rs (section 25)
pub fn app_cell_put(win: i32, col: i32, row: i32, cells: &[u8]) -> i32 {
    if let Err(e) = check_win(win) {
        return e;
    }
    let (Ok(c), Ok(r)) = (nonneg(col), nonneg(row)) else {
        return abi::ERR_BAD_ARG;
    };
    cell_put(c, r, cells) as i32
}

/// `cell_put_text(win, col, row, buf)` (AFR-0001 7.6 call 69): `buf` is nruns (u16), nruns runs of (len u16, role
/// u16) and the UTF-8 text the runs cover exactly. Returns the cells used along the row from (col, row), or
/// ERR_BAD_ARG for a malformed buffer: nruns outside 1 to 64, runs that do not cover the text exactly, or a run
/// boundary inside a code point's bytes. Ill-formed UTF-8 is U+FFFD; a boundary inside a grapheme cluster gives the
/// cluster its first code point's role; a cluster is one cell, two when wide; the row's end stops it.
#[allow(dead_code)] // called by the kernels' cell_call (pc/proc.rs; process.rs after S5c)
pub fn app_cell_put_text(win: i32, col: i32, row: i32, buf: &[u8]) -> i32 {
    use paint::cluster;
    if let Err(e) = check_win(win) {
        return e;
    }
    let (Ok(col), Ok(row)) = (nonneg(col), nonneg(row)) else {
        return abi::ERR_BAD_ARG;
    };
    // the decoded text in statics, not on the syscall's kernel stack (mainline only)
    // SAFETY: mainline only; nothing else uses these.
    let (cps, at) = unsafe { (&mut *core::ptr::addr_of_mut!(PT_CPS), &mut *core::ptr::addr_of_mut!(PT_AT)) };
    let Ok((parsed, text)) = cluster::parse_text_runs(buf, cps, at) else {
        return abi::ERR_BAD_ARG;
    };
    let n = parsed.n;
    let runs = &parsed.runs[..parsed.nruns];
    let (cols, rows) = cell_grid();
    if row >= rows || col >= cols {
        return 0;
    }
    // first the cells the clusters take, then the row is released for exactly those, then they are stored
    let mut used = 0usize;
    let mut i = 0usize;
    while i < n {
        let k = cluster::cluster_len(&cps[i..n]);
        let w = if cluster::wide(cps[i]) { 2 } else { 1 };
        if col + used + w > cols {
            break;
        }
        used += w;
        i += k;
    }
    cell_row_release(row, col, col + used);
    let g = cell_cells_mut();
    let side = side_mut();
    let pool = &mut pools_mut()[row];
    // SAFETY: mainline only.
    let mut pused = unsafe { CELL_POOL_USED[row] } as usize;
    let mut boxed = 0u32;
    let mut cbuf = [0u8; CLUSTER_MAX];
    let (mut c, mut i) = (col, 0usize);
    while i < n && c < col + used {
        let k = cluster::cluster_len(&cps[i..n]);
        let w = if cluster::wide(cps[i]) { 2 } else { 1 };
        let b0 = at[i] as usize;
        let b1 = if i + k < n { at[i + k] as usize } else { text.len() };
        let bytes = &text[b0..b1];
        let role = cluster::role_at(runs, b0);
        let idx = row * CELL_COLS + c;
        if k == 1 && bytes.len() == 1 && bytes[0] < 0x80 {
            g[idx * 2] = bytes[0]; // plain ASCII stays a 2-byte cell
            side[idx] = (0, 0);
        } else {
            let clen = cluster::cluster_utf8(bytes, &cps[i..i + k], &mut cbuf);
            match clen {
                Some(len) if pused + len <= CELL_POOL => {
                    pool[pused..pused + len].copy_from_slice(&cbuf[..len]);
                    side[idx] = (pused as u16, len as u8);
                    g[idx * 2] = 0;
                    pused += len;
                }
                _ => {
                    g[idx * 2] = 0x80; // the box
                    side[idx] = (0, 0);
                    boxed += 1;
                }
            }
        }
        g[idx * 2 + 1] = role;
        if w == 2 {
            g[(idx + 1) * 2] = b' ';
            g[(idx + 1) * 2 + 1] = role;
            side[idx + 1] = (0, CELL_CONT);
        }
        c += w;
        i += k;
    }
    // SAFETY: mainline only.
    unsafe {
        CELL_POOL_USED[row] = pused as u16;
        if boxed > 0 {
            CELL_BOXED += boxed;
            if !CELL_BOX_SAID {
                CELL_BOX_SAID = true;
                let total_boxed = CELL_BOXED;
                crate::kprintln!(
                    "[desk] cell: {} cluster(s) shown as the box (longer than {} bytes, or the row's {} bytes full)",
                    total_boxed, CLUSTER_MAX, CELL_POOL
                );
            }
        }
    }
    if used > 0 {
        cell_damage_row(row);
    }
    used as i32
}

/// Clusters shown as the box since the cell window opened (`texttest3` prints it for pc-text3).
#[allow(dead_code)] // called from PC proc::text_test; shared desktop module
pub fn cell_boxed() -> u32 {
    // SAFETY: mainline only.
    unsafe { CELL_BOXED }
}

/// `cell_cursor(win, col, row, shape)`: shapes 0 to 3.
#[allow(dead_code)] // called by nia.rs (section 25)
pub fn app_cell_cursor(win: i32, col: i32, row: i32, shape: i32) -> i32 {
    if let Err(e) = check_win(win) {
        return e;
    }
    let (Ok(c), Ok(r), Ok(sh)) = (nonneg(col), nonneg(row), nonneg(shape)) else {
        return abi::ERR_BAD_ARG;
    };
    if sh > 3 {
        return abi::ERR_BAD_ARG;
    }
    cell_cursor(c, r, sh as u8);
    0
}

/// `cell_size(win)`: cols << 14 | rows.
#[allow(dead_code)] // called by nia.rs (section 25)
pub fn app_cell_size(win: i32) -> i32 {
    if let Err(e) = check_win(win) {
        return e;
    }
    let (cols, rows) = cell_grid();
    abi::grid(cols, rows) as i32
}

/// Clear all PC graphical cell buffers (display list + uploaded images) on close or exit.
#[cfg(target_arch = "x86_64")]
pub fn app_cell_gfx_clear() {
    cell_gfx::clear();
}

/// AFR-0001 7.10 `SYS_CELL_DRAW` (98): empty `data` queries logical content `(w | h << 16)`;
/// non-empty validates and swaps the active display list and marks window damage.
#[cfg(target_arch = "x86_64")]
pub fn app_cell_draw(win: i32, data: &[u8]) -> i64 {
    if let Err(e) = check_win(win) {
        return e as i64;
    }
    let a = App::Cell as usize;
    if data.is_empty() {
        let (_, _, w, h) = win_rect(a);
        let bw = (w - 2).max(0).min(2047) as u64;
        let bh = (h - title_h() - 2).max(0).min(2047) as u64;
        return (bw | (bh << 16)) as i64;
    }
    let r = cell_gfx::submit_stream(data);
    if r == 0 {
        damage(win_box(a));
        DIRTY.store(true, Ordering::Relaxed);
    }
    r as i64
}

/// AFR-0001 7.10 `SYS_CELL_IMAGE` (99): strip upload (<= 64 KiB) or free (`data.is_empty()`).
#[cfg(target_arch = "x86_64")]
pub fn app_cell_image(win: i32, id: u16, row_start: u16, w: u16, h: u16, data: &[u8]) -> i32 {
    if let Err(e) = check_win(win) {
        return e;
    }
    let r = cell_gfx::upload_strip(id, row_start, w, h, data);
    if r == 0 {
        damage(win_box(App::Cell as usize));
        DIRTY.store(true, Ordering::Relaxed);
    }
    r
}

#[inline(never)]
fn cell_drain_serial() {
    if !wifi_typing() {
        while let Some(b) = crate::uart::getc() {
            if b == 0x03 && focused() == Some(App::Terminal as usize) {
                let _ = cell_force_now("Ctrl+C in Terminal");
                break;
            } else if focused() == Some(App::Terminal as usize) && b != abi::SERIAL_CLOSE {
                if !CELL_TERM_WARNED.swap(true, Ordering::Relaxed) {
                    crate::kprintln!(
                        "[desk] foreground app is running; press Ctrl+C here or click [X] twice to close it"
                    );
                }
            } else {
                cell_serial_byte(b);
            }
        }
    }
}

/// `cell_event(timeout_ms)`: 0 returns after one desk pass, any negative value waits with no limit (never cast to
/// a long u64), a positive one up to that many ms; 0 means no event in time. While it waits the desk runs (input,
/// redraws, plan steps) and serial bytes become keys. After "Close anyway" it returns kind 4 at once.
#[allow(dead_code)] // called by nia.rs (section 25)
pub fn app_cell_event(timeout_ms: i32) -> i32 {
    let closed = abi::event(abi::EV_CLOSED, 0);
    if CELL_FORCED.load(Ordering::Relaxed) || (cell_owned() && !cell_live()) {
        return closed;
    }
    if !cell_owned() {
        return abi::ERR_NO_WINDOW;
    }
    let limit = if timeout_ms < 0 { None } else { Some(timeout_ms as u64) };
    let mut t0 = ms_now();
    loop {
        idle();
        if CELL_FORCED.load(Ordering::Relaxed) || !cell_live() {
            return closed;
        }
        cell_drain_serial();
        cell_key_tick();
        if CELL_FORCED.load(Ordering::Relaxed) || !cell_live() {
            return closed;
        }
        if cell_is_parked() {
            if let Some(ev) = cq_take_close() {
                return ev;
            }
            if !cell_close_pending() {
                t0 = ms_now();
                crate::cpu::wfi();
                continue;
            }
            if let Some(l) = limit {
                if ms_now().saturating_sub(t0) >= l {
                    return 0;
                }
            }
            crate::cpu::wfi();
            continue;
        }
        if let Some(v) = cq_pop() {
            return v;
        }
        if let Some(l) = limit {
            if ms_now().saturating_sub(t0) >= l {
                return 0;
            }
        }
        crate::cpu::wfi(); // the 100 Hz timer or a received byte wakes it
    }
}

/// From the interpreter's loop poll (once per 4096 backward branches): while the app owns a cell window, run the
/// desk at most every TICK_MS, so a stuck app cannot stop the "Close anyway" click from being seen.
#[allow(dead_code)] // called by nia.rs (section 25)
pub fn app_tick() {
    if !cell_owned() {
        return;
    }
    let now = crate::timer::cycles();
    let step = crate::timer::hz().max(1) * abi::TICK_MS / 1000;
    // SAFETY: mainline only.
    unsafe {
        if now.wrapping_sub(CELL_TICK_AT) < step {
            return;
        }
        CELL_TICK_AT = now;
    }
    cell_key_tick();
    idle();
}

/// Park an unfocused Nia Cell app cleanly on mainline (`loop_poll` / `host_sleep_ms`), keeping the desktop
/// responsive via `idle()` and sleeping on `wfi()` until unparked, forced, closed, or close-pending.
#[inline(never)]
#[allow(dead_code)] // called by nia.rs
pub fn app_park_wait() {
    while cell_owned()
        && cell_is_parked()
        && !CELL_FORCED.load(Ordering::Relaxed)
        && cell_live()
        && !cell_close_pending()
    {
        cell_drain_serial();
        cell_key_tick();
        idle();
        if !cell_is_parked()
            || CELL_FORCED.load(Ordering::Relaxed)
            || !cell_live()
            || cell_close_pending()
        {
            break;
        }
        crate::cpu::wfi();
    }
}

/// Zero-freeze UI maintenance tick invoked from Ring-3 preempt when background workers compute without a Cell window.
#[cfg(target_arch = "x86_64")]
pub fn background_idle_tick() {
    if !SHOWN.load(Ordering::Relaxed) {
        return;
    }
    static BG_TICK_AT: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(0);
    let now = crate::timer::cycles();
    let step = crate::timer::hz().max(1) * abi::TICK_MS / 1000;
    let prev = BG_TICK_AT.load(Ordering::Relaxed);
    if now.wrapping_sub(prev) < step {
        return;
    }
    BG_TICK_AT.store(now, Ordering::Relaxed);
    cell_key_tick();
    idle();
}

/// The app's run returned or trapped: its cell window closes and everything it left is cleared.
#[allow(dead_code)] // called by nia.rs (section 25)
pub fn cell_app_ended() {
    #[cfg(target_arch = "x86_64")]
    set_watchdog_hung(false);
    if !cell_owned() {
        return;
    }
    let c = App::Cell as usize;
    let hash = cell_hash();
    let forced = CELL_FORCED.load(Ordering::Relaxed);
    if st().wins[c].open {
        damage(win_box(c));
        close(c);
    }
    if forced {
        // SAFETY: mainline only.
        let ms = ms_now().saturating_sub(unsafe { CELL_FORCED_AT });
        crate::kprintln!("[desk] cell: the app stopped {} ms after Close anyway", ms);
    }
    CELL_OWNED.store(false, Ordering::Relaxed);
    CELL_FORCED.store(false, Ordering::Relaxed);
    CELL_PARKED.store(false, Ordering::Relaxed);
    CELL_TERM_WARNED.store(false, Ordering::Relaxed);
    cq_clear();
    // SAFETY: mainline only.
    unsafe {
        CELL_REQ_AT = 0;
        PLAN_N = 0;
        PLAN_I = 0;
    }
    DIRTY.store(true, Ordering::Relaxed);
    crate::kprintln!(
        "[desk] cell window closed: the app ended ({} event(s) dropped, grid hash {:016x})",
        CQ_DROPS.swap(0, Ordering::Relaxed),
        hash
    );
}

// The test plan (`desk cell plan`): steps a suite cannot type while the shell waits for the app.
const PLAN_MAX: usize = 8;
static mut PLAN: [[u8; 32]; PLAN_MAX] = [[0; 32]; PLAN_MAX];
static mut PLAN_LEN: [usize; PLAN_MAX] = [0; PLAN_MAX];
static mut PLAN_N: usize = 0;
static mut PLAN_I: usize = 0;
static mut PLAN_UNTIL: u64 = 0;

fn plan_set(steps: &str) {
    // SAFETY: mainline only.
    unsafe {
        PLAN_N = 0;
        PLAN_I = 0;
        PLAN_UNTIL = 0;
        for one in steps.split(';').map(str::trim).filter(|s| !s.is_empty()) {
            if PLAN_N == PLAN_MAX {
                break;
            }
            let n = one.len().min(32);
            (&mut *core::ptr::addr_of_mut!(PLAN))[PLAN_N][..n].copy_from_slice(&one.as_bytes()[..n]);
            PLAN_LEN[PLAN_N] = n;
            PLAN_N += 1;
        }
        crate::kprintln!("[desk] cell plan: {} step(s)", PLAN_N);
    }
}

/// `desk later`: (when, tile + 1, or LATER_KEY + a key code), run by the desk's pass once the shell waits again.
static mut LATER: (u64, usize) = (0, 0);
const LATER_KEY: usize = 1000;

fn later_step() {
    // SAFETY: mainline only.
    let (when, t) = unsafe { LATER };
    if t == 0 || ms_now() < when {
        return;
    }
    // SAFETY: as above.
    unsafe { LATER = (0, 0) };
    if t >= LATER_KEY {
        crate::kprintln!("[desk] later: key {}", t - LATER_KEY);
        key((t - LATER_KEY) as u32);
        return;
    }
    crate::kprintln!("[desk] later: tap {}", tile_id(t - 1));
    tap_tile(t - 1);
}

/// A tap on the Circle's tile i, as a person's click (the Circle opened first if it is closed).
fn tap_tile(i: usize) {
    if !st().launcher {
        open_circle();
    }
    let (tx, ty, ts) = launcher_tile(i);
    down(tx + ts / 2, ty + ts / 2);
    up();
}

/// One plan step per desk pass while an app owns the window.
fn plan_step() {
    if !cell_owned() {
        return;
    }
    // SAFETY: mainline only.
    let (i, n, until) = unsafe { (PLAN_I, PLAN_N, PLAN_UNTIL) };
    if i >= n || ms_now() < until {
        return;
    }
    // SAFETY: mainline only; the step is copied out before it runs.
    let mut buf = [0u8; 32];
    let len = unsafe {
        buf = (*core::ptr::addr_of!(PLAN))[i];
        PLAN_I = i + 1;
        PLAN_LEN[i]
    };
    let step = core::str::from_utf8(&buf[..len]).unwrap_or("");
    crate::kprintln!("[desk] plan: {}", step);
    let mut it = step.split_whitespace();
    let verb = it.next().unwrap_or("");
    let mut num = || it.next().and_then(|v| v.parse::<i32>().ok());
    let c = App::Cell as usize;
    match verb {
        "resize" => {
            if let (Some(w), Some(h)) = (num(), num()) {
                damage(win_box(c));
                let win = &mut st().wins[c];
                win.w = w.clamp(40, (W() - SPINE_P - 8).max(40)).max(cell_min_w());
                win.h = h.clamp(30, (H() - TOP - 8).max(30));
                damage(win_box(c));
                DIRTY.store(true, Ordering::Relaxed);
            }
        }
        "close" => {
            close_or_ask(c);
        }
        "tile" => {
            // a Circle tile tapped while the app runs (section 32's suite): refused with the toast
            if let Some(i) = step.split_whitespace().nth(1).and_then(|id| (0..ntile()).position(|i| tile_id(i) == id)) {
                tap_tile(i);
            }
        }
        "wait" => {
            let ms = num().unwrap_or(0).max(0) as u64;
            // SAFETY: mainline only.
            unsafe { PLAN_UNTIL = ms_now() + ms };
        }
        "force" => {
            cell_force("the plan");
        }
        "run" => {
            // the re-entry test: an app started from inside the desk while one runs must be refused
            let name = step.split_whitespace().nth(1).unwrap_or("");
            let before = cell_hash();
            crate::nia::run_file(name);
            crate::kprintln!("[desk] plan: grid hash {:016x} before the run, {:016x} after", before, cell_hash());
        }
        "verify" => command("verify"),
        _ => crate::kprintln!("[desk] plan: unknown step"),
    }
}

/// Hex digits to bytes, at most `out.len()`; stops at the first pair that is not hex. Returns how many.
fn unhex(h: &str, out: &mut [u8]) -> usize {
    let d = |c: u8| (c as char).to_digit(16).map(|v| v as u8);
    let mut n = 0;
    for p in h.as_bytes().chunks(2) {
        match (p.first().copied().and_then(d), p.get(1).copied().and_then(d)) {
            (Some(a), Some(b)) if n < out.len() => {
                out[n] = a << 4 | b;
                n += 1;
            }
            _ => break,
        }
    }
    n
}

/// Post a notification (shown as a toast, kept in the bell's list).
pub fn notify(msg: &str) {
    notify_bytes(msg.as_bytes());
}

/// Post one of the desk's own notices. It is drawn from its id, so it reads in whatever language the desk is in.
fn notify_msg(m: lang::Msg) {
    notify_bytes(lang::t(m));
    let s = st();
    s.note_msg[(s.nnotes - 1) % NNOTE] = Some(m);
}

/// The text of notice `i`: its catalogue id in the desk's language now, or the bytes it was posted with.
fn note_text(i: usize) -> &'static [u8] {
    let s = st();
    match s.note_msg[i] {
        Some(m) => lang::t(m),
        None => &s.notes[i][..s.note_len[i]],
    }
}

fn notify_bytes(b: &[u8]) {
    let shown = SHOWN.load(Ordering::Relaxed);
    let prev_toast = if shown { paint::toast_place() } else { None };
    let s = st();
    let i = s.nnotes % NNOTE;
    // cut at a character's start, never inside a UTF-8 sequence
    let mut n = b.len().min(NOTE_LEN);
    while n > 0 && n < b.len() && (b[n] & 0xC0) == 0x80 {
        n -= 1;
    }
    s.notes[i][..n].copy_from_slice(&b[..n]);
    s.note_len[i] = n;
    s.note_msg[i] = None;
    s.nnotes += 1;
    s.unread = (s.unread + 1).min(NNOTE);
    s.toast_until = crate::sched::ticks() + 400;
    if shown {
        if let Some(t) = prev_toast {
            damage(t);
        }
        if let Some(t) = paint::toast_place() {
            damage(t);
        }
        damage(dock_box());
        if s.notes_open {
            damage(paint::panel_box(notes_box()));
        }
    }
    DIRTY.store(true, Ordering::Relaxed);
}

// ---------------------------------------------------------------------------------------
// Input handling (mainline).
// ---------------------------------------------------------------------------------------
fn down(px: i32, py: i32) {
    if afrifind_locked() {
        return;
    }
    let s = st();
    s.px = px;
    s.py = py;
    s.drag = None;
    s.drag_moved = false;
    s.resize = None;
    s.snap_hint = Fit::Normal;
    s.press = (px, py);
    s.dbl = false;
    DIRTY.store(true, Ordering::Relaxed);

    // 0. the language list: a row picks, outside closes (the click goes no further)
    if s.lang_list {
        let (lx, ly, lw, lh) = lang_list_box();
        if inside(px, py, (lx, ly, lw, lh)) {
            let row = (py - ly - 8) / LANG_ROW;
            let i = s.lang_top + row.max(0) as usize;
            if py >= ly + 8 && row < LANG_ROWS as i32 && i < lang::LANGS.len() {
                lang_pick(i);
            }
        } else {
            lang_list_close();
        }
        return;
    }
    // 1. the Circle is modal-ish: a tile opens, outside closes it
    if s.launcher {
        if inside(px, py, launcher_box()) || inside(px, py, circle_info_box()) {
            if inside(px, py, circle_dira_box()) {
                launch_dira();
                return;
            }
            for i in 0..ntile() {
                let (tx, ty, ts) = launcher_tile(i);
                if inside(px, py, (tx, ty, ts, ts + 14)) {
                    circle_pick(i);
                    break;
                }
            }
            return;
        }
        s.launcher = false;
        let (tx, ty, ts) = dock_tile(0);
        if inside(px, py, (tx, ty, ts, ts)) || inside(px, py, brand_box()) {
            s.dock_clicks += inside(px, py, (tx, ty, ts, ts)) as u64;
            crate::kprintln!("[desk] launcher closed");
            return;
        }
    }
    // 1b. the power panel: its buttons, or a click elsewhere closes it
    if s.power > 0 {
        let (b1, b2) = power_buttons();
        if inside(px, py, power_box()) {
            match (s.power, inside(px, py, b1), inside(px, py, b2)) {
                (1, true, _) => s.power = 2,
                (1, _, true) => s.power = 3,
                (2, true, _) => power_go(false),
                (3, true, _) => power_go(true),
                (_, _, true) => s.power = 0, // Cancel
                _ => return,
            }
            crate::kprintln!("[desk] power: {}", ["closed", "menu", "shut down now?", "restart now?"][s.power as usize]);
            FULL.store(true, Ordering::Relaxed);
            return;
        }
        s.power = 0;
        FULL.store(true, Ordering::Relaxed);
        if !lying() && inside(px, py, power_btn_box()) {
            crate::kprintln!("[desk] power: closed");
            return;
        }
    }
    // 1c. AfriSovera Studio overlay (topmost): close, drag header, templates 1..3, Build, Run, Save, Editor click
    #[cfg(target_arch = "x86_64")]
    if studio_snap().0 {
        let box_r = studio_box();
        if inside(px, py, box_r) {
            if inside(px, py, studio_close_rect()) {
                crate::studio::close();
                return;
            }
            for (i, &br) in studio_btn_rects().iter().enumerate() {
                if inside(px, py, br) {
                    crate::studio::set_editing(false);
                    match i {
                        0..=2 => crate::studio::load_tpl((i + 1) as u8),
                        3 => {
                            let _ = crate::studio::build();
                        }
                        4 => {
                            let _ = crate::studio::run();
                        }
                        _ => {
                            if crate::studio::save(None) {
                                notify_id_arg(lang::Msg::PichaSaved, crate::studio::current_stem().as_bytes());
                            }
                        }
                    }
                    return;
                }
            }
            if py < box_r.1 + 24 {
                crate::studio::set_editing(false);
                // SAFETY: mainline only.
                unsafe { STUDIO_DRAG = Some((px - box_r.0, py - box_r.1)) };
                return;
            }
            crate::studio::set_editing(inside(px, py, studio_editor_rect()));
            return;
        }
        crate::studio::close();
    }
    // 1d. Picha overlay: swatches, tools, canvas click, or outside closes it
    #[cfg(target_arch = "x86_64")]
    if picha_snap().0 {
        let box_r = picha_box();
        if inside(px, py, box_r) {
            if inside(px, py, picha_close_rect()) {
                crate::picha::close();
                return;
            }
            for (i, &sr) in picha_swatch_rects().iter().enumerate() {
                if inside(px, py, sr) {
                    crate::picha::set_color(i as u8);
                    return;
                }
            }
            for (i, &tr) in picha_tool_rects().iter().enumerate() {
                if inside(px, py, tr) {
                    match i {
                        0..=2 => crate::picha::set_tool(i as u8),
                        3 => {
                            let _ = crate::picha::flip(true);
                        }
                        4 => {
                            let _ = crate::picha::invert();
                        }
                        _ => {
                            if crate::picha::save(None) {
                                notify_id_arg(lang::Msg::PichaSaved, crate::picha::current_name().as_bytes());
                            }
                        }
                    }
                    return;
                }
            }
            let (vx, vy, vw, vh) = picha_canvas_rect();
            if inside(px, py, (vx, vy, vw, vh)) {
                if let Some((_, _, _, _, iw, ih)) = Some(picha_snap()).filter(|v| v.4 > 0 && v.5 > 0) {
                    let zoom = crate::picha::zoom().max(1) as usize;
                    let sw = (iw as usize / zoom).max(1);
                    let sh = (ih as usize / zoom).max(1);
                    let sx0 = ((iw as usize).saturating_sub(sw)) / 2;
                    let sy0 = ((ih as usize).saturating_sub(sh)) / 2;
                    let ix = sx0 as i32 + ((px - vx).max(0) * sw as i32) / vw.max(1);
                    let iy = sy0 as i32 + ((py - vy).max(0) * sh as i32) / vh.max(1);
                    crate::picha::canvas_click(ix, iy);
                }
            }
            return;
        }
        crate::picha::close();
    }
    // 1e. Kazi Task Notes overlay: close, filters, inline add/prio/delete CRUD, draggable header; outside closes it
    if s.kazi_open {
        let box_r = kazi_box();
        if inside(px, py, box_r) {
            if inside(px, py, kazi_close_rect()) {
                s.kazi_open = false;
                #[cfg(target_arch = "x86_64")]
                KAZI_TYPING.store(false, Ordering::Relaxed);
                touch_kazi(s);
                return;
            }
            for (i, &fr) in kazi_filter_rects().iter().enumerate() {
                if inside(px, py, fr) {
                    s.kazi_filter = i as u8;
                    touch_kazi(s);
                    return;
                }
            }
            #[cfg(target_arch = "x86_64")]
            {
                if inside(px, py, kazi_input_rect()) {
                    KAZI_TYPING.store(true, Ordering::Relaxed);
                    touch_kazi(s);
                    return;
                }
                if inside(px, py, kazi_prio_rect()) {
                    let prev = KAZI_DRAFT_PRIO.load(Ordering::Relaxed);
                    KAZI_DRAFT_PRIO.store(!prev, Ordering::Relaxed);
                    KAZI_TYPING.store(true, Ordering::Relaxed);
                    touch_kazi(s);
                    return;
                }
                if inside(px, py, kazi_add_rect()) {
                    // SAFETY: mainline single-core UI access only.
                    let has_text = unsafe { (*core::ptr::addr_of!(KAZI_DRAFT)).1 > 0 };
                    if has_text {
                        kazi_submit_draft(s);
                    } else {
                        KAZI_TYPING.store(true, Ordering::Relaxed);
                        touch_kazi(s);
                    }
                    return;
                }
                if py < box_r.1 + 26 {
                    // SAFETY: mainline only.
                    unsafe { KAZI_DRAG = Some((px - box_r.0, py - box_r.1)) };
                    return;
                }
            }
            let max_rows = kazi_max_rows() as i32;
            if px >= box_r.0 + 10 && px < box_r.0 + box_r.2 - 10 && py >= box_r.1 + 52 {
                let row = (py - (box_r.1 + 52)) / 22;
                if row >= 0 && row < max_rows {
                    #[cfg(target_arch = "x86_64")]
                    {
                        if inside(px, py, kazi_row_prio_rect(row as usize)) {
                            let _ = kazi_toggle_prio_visible_row(s.kazi_filter, row as usize);
                            return;
                        }
                        if inside(px, py, kazi_row_del_rect(row as usize)) {
                            let _ = kazi_rm_visible_row(s.kazi_filter, row as usize);
                            return;
                        }
                    }
                    let _ = kazi_toggle_visible_row(s.kazi_filter, row as usize);
                }
            }
            return;
        }
        s.kazi_open = false;
        #[cfg(target_arch = "x86_64")]
        KAZI_TYPING.store(false, Ordering::Relaxed);
        touch_kazi(s);
    }
    // 2. the notification list (Clear all, per-row [x] dismiss, or row click-to-app)
    if s.notes_open {
        let nb = notes_box();
        if inside(px, py, nb) {
            if s.nnotes > 0 && inside(px, py, notes_clear_rect()) {
                clear_notes(s);
                damage(paint::panel_box(nb));
                crate::kprintln!("[desk] notes cleared");
                return;
            }
            let kept = s.nnotes.min(NNOTE);
            let mut yy = nb.1 + 28;
            for k in 0..kept {
                let i = (s.nnotes - 1 - k) % NNOTE;
                let msg = note_text(i);
                let (_, _, rh) = notes_row_lines(msg, nb.2 - 48);
                if yy + rh > nb.1 + nb.3 - 4 {
                    break;
                }
                if py >= yy - 2 && py < yy - 2 + rh {
                    if px >= nb.0 + nb.2 - 26 {
                        if notes_dismiss_visual(s, k) {
                            damage(paint::panel_box(nb));
                            damage(dock_box());
                            DIRTY.store(true, Ordering::Relaxed);
                            crate::kprintln!("[desk] note dismissed");
                        }
                    } else {
                        let app = notes_app_for(msg);
                        s.notes_open = false;
                        damage(paint::panel_box(nb));
                        damage(dock_box());
                        open(app as usize);
                        crate::kprintln!("[desk] note jump {}", app.id());
                    }
                    return;
                }
                yy += rh;
            }
            return;
        }
        s.notes_open = false;
        if inside(px, py, bell_box()) {
            return;
        }
    }
    // 3. the Spine: the trial mark, the bell, the Circle button, the app tiles
    if let Some(b) = paint::trial_box() {
        if inside(px, py, b) {
            // a sign, not a button: a tap only says in full what it means
            let mut l = Line::new();
            l.f(lang::Msg::TrialNotice, &[lang::Arg::N(trial_version() as u64)]);
            notify_bytes(l.get());
            crate::kprintln!("[desk] trial mark: the notice posted");
            return;
        }
    }
    if inside(px, py, dock_box()) {
        if !lying() && inside(px, py, power_btn_box()) {
            s.power = 1;
            s.notes_open = false;
            crate::kprintln!("[desk] power: menu");
            FULL.store(true, Ordering::Relaxed);
            return;
        }
        if inside(px, py, bell_box()) {
            s.notes_open = true;
            s.unread = 0;
            crate::kprintln!("[desk] notifications open");
            return;
        }
        for i in 0..=dock_shown() {
            let (_, ty, ts) = dock_tile(i);
            let (tx, _, _) = dock_tile(i);
            let hit = if lying() { (tx - 4, ty - 4, ts + 8, ts + 8) } else { (0, ty - 4, spine_w() - WEAVE, ts + 8) };
            if inside(px, py, hit) {
                s.dock_clicks += 1;
                if i == 0 {
                    open_circle();
                    crate::kprintln!("[desk] launcher open");
                } else {
                    activate(i - 1);
                }
                return;
            }
        }
        if !lying() {
            let (_, ty, ts) = dock_tile(NTILES + 1);
            if inside(px, py, (0, ty - 4, spine_w() - WEAVE, ts + 8)) {
                s.dock_clicks += 1;
                if s.wins[App::Cell as usize].open {
                    activate(App::Cell as usize);
                } else {
                    launch_dira();
                }
                return;
            }
            #[cfg(target_arch = "x86_64")]
            {
                let (_, sy, ss) = dock_tile(NTILES + 2);
                if sy + ss + 4 < H() - 190 && inside(px, py, (0, sy - 4, spine_w() - WEAVE, ss + 8)) {
                    s.dock_clicks += 1;
                    if crate::studio::is_open() {
                        crate::studio::close();
                    } else {
                        crate::studio::open();
                    }
                    return;
                }
            }
        }
        return;
    }
    // 4. non-modal Hardware Speed Adviser banner (never blocks outside clicks or steals focus)
    if let Some(banner) = adviser_rect() {
        if inside(px, py, banner) {
            if inside(px, py, adviser_btn(banner, 0)) {
                adviser_pick(PERF_PEAK, false);
            } else if inside(px, py, adviser_btn(banner, 1)) {
                adviser_pick(PERF_TOGETHER, false);
            }
            return;
        }
    }
    // 5. windows, front to back
    for k in (0..s.nz).rev() {
        let a = s.z[k];
        let r = win_rect(a);
        if !inside(px, py, r) {
            continue;
        }
        let was_focused = focused() == Some(a);
        raise(a);
        let (cl, mn) = title_buttons(a);
        if a == App::Cell as usize && cell_offer() && inside(px, py, anyway_box(a)) {
            cell_force("the click");
        } else if inside(px, py, cl) {
            if a == App::Cell as usize && cell_live() && (unsafe { CELL_REQ_AT != 0 } || watchdog_hung()) {
                let _ = cell_force_now("second close click");
            } else if close_or_ask(a) {
                log(b"close ", a);
            }
        } else if max_button(a).is_some_and(|b| inside(px, py, b)) {
            toggle_max(a);
        } else if inside(px, py, mn) {
            minimise(a);
            log(b"minimise ", a);
        } else if let Some(edges) = resize_edges(a, px, py) {
            // Live smooth 4-edge/corner resize on PC (or outline resize on phone)
            let w = s.wins[a];
            #[cfg(target_arch = "x86_64")]
            // SAFETY: mainline only.
            unsafe { RESIZE_ORIG = (w.x, w.y, w.w, w.h) };
            s.resize = Some((a, edges, px, py, w.w, w.h));
            s.resize_to = (w.w, w.h);
            if !was_focused {
                log(b"focus ", a);
            }
        } else if py < r.1 + title_h() {
            // a second press on the same title within 400 ms and 4 px maximises or restores (section 33)
            let now = ms_now();
            let (la, lt, lx, ly) = s.last_title;
            // the second press only arms it: the release maximises, and only if the pointer did not drag
            s.dbl = !s.touch && la == a && now.saturating_sub(lt) <= 400 && (px - lx).abs() <= 4 && (py - ly).abs() <= 4;
            s.last_title = if s.dbl { (usize::MAX, 0, 0, 0) } else { (a, now, px, py) };
            if !s.touch {
                s.drag = Some((a, px - r.0, py - r.1));
                s.drag_from = (s.wins[a].x, s.wins[a].y);
            }
            if !was_focused {
                log(b"focus ", a);
            }
        } else {
            if !was_focused {
                log(b"focus ", a);
            }
            body_click(a, px - r.0, py - r.1 - title_h());
        }
        return;
    }
}

fn pointer_move(px: i32, py: i32) {
    let s = st();
    s.px = px;
    s.py = py;
    if afrifind_locked() {
        return;
    }
    if let Some((a, ox, oy)) = s.drag {
        if s.wins[a].fit != Fit::Normal {
            // a filled window taken by its title: once the pointer has moved 4 px it goes back to its normal size
            // under the pointer, keeping the grab point in proportion (section 33)
            if (px - s.press.0).abs() < 4 && (py - s.press.1).abs() < 4 {
                return;
            }
            let (_, _, cw, _) = win_rect(a);
            let w = &mut s.wins[a];
            let ox2 = (ox as i64 * w.w as i64 / cw.max(1) as i64) as i32;
            w.fit = Fit::Normal;
            w.x = px - ox2;
            w.y = py - oy;
            clamp_rest(a);
            s.drag = Some((a, ox2, oy));
            s.drag_from = (s.wins[a].x, s.wins[a].y);
            log(b"restore ", a);
        }
        let (ox, oy) = (s.drag.map_or(ox, |d| d.1), s.drag.map_or(oy, |d| d.2));
        let (x, y, _, _) = win_rect(a);
        move_by(a, px - ox - x, py - oy - y);
        s.drag_moved = true;
        // an edge snap waits for the release; meanwhile its half shows as an outline
        let (fx, _, fw, _) = free_space();
        s.snap_hint = if px <= fx + 8 { Fit::Left } else if px >= fx + fw - 8 { Fit::Right } else { Fit::Normal };
        DIRTY.store(true, Ordering::Relaxed);
    }
    #[cfg(target_arch = "x86_64")]
    // SAFETY: mainline only.
    if let Some((ox, oy)) = unsafe { KAZI_DRAG } {
        let old = kazi_box();
        let sw = spine_w();
        let max_x = (W() - old.2 - 4).max(sw + 4);
        let max_y = (H() - foot_h() - old.3 - 4).max(TOP + 4);
        let nx = (px - ox).clamp(sw + 4, max_x);
        let ny = (py - oy).clamp(TOP + 4, max_y);
        if (nx, ny) != (old.0, old.1) {
            damage(paint::panel_box(old));
            // SAFETY: mainline only.
            unsafe { KAZI_POS = Some((nx, ny)) };
            damage(paint::panel_box(kazi_box()));
            touch_kazi(s);
            DIRTY.store(true, Ordering::Relaxed);
        }
        update_cursor_kind(px, py);
        return;
    }
    #[cfg(target_arch = "x86_64")]
    // SAFETY: mainline only.
    if let Some((ox, oy)) = unsafe { STUDIO_DRAG } {
        let old = studio_box();
        let sw = spine_w();
        let max_x = (W() - old.2 - 4).max(sw + 4);
        let max_y = (H() - foot_h() - old.3 - 4).max(TOP + 4);
        let nx = (px - ox).clamp(sw + 4, max_x);
        let ny = (py - oy).clamp(TOP + 4, max_y);
        if (nx, ny) != (old.0, old.1) {
            damage(paint::panel_box(old));
            // SAFETY: mainline only.
            unsafe { STUDIO_POS = Some((nx, ny)) };
            damage(paint::panel_box(studio_box()));
            DIRTY.store(true, Ordering::Relaxed);
        }
        update_cursor_kind(px, py);
        return;
    }
    if let Some((a, edges, sx, sy, w0, h0)) = s.resize {
        #[cfg(target_arch = "x86_64")]
        {
            // SAFETY: mainline only.
            let (ox, oy, ow, oh) = unsafe { RESIZE_ORIG };
            let (fx, fy, fw, fh) = free_space();
            let (minw, minh) = (MIN_SIZE[a].0.max(if a == App::Cell as usize { cell_min_w() } else { 0 }), MIN_SIZE[a].1);
            let dx = px - sx;
            let dy = py - sy;
            let (nx, nw) = if edges & 4 != 0 {
                let right = ox + ow;
                let maxw = (right - fx).max(1);
                let nw = (ow - dx).clamp(minw.min(maxw), maxw);
                (right - nw, nw)
            } else if edges & 1 != 0 {
                let maxw = (fx + fw - ox).max(1);
                (ox, (ow + dx).clamp(minw.min(maxw), maxw))
            } else {
                (ox, ow)
            };
            let (ny, nh) = if edges & 8 != 0 {
                let bottom = oy + oh;
                let maxh = (bottom - fy).max(1);
                let nh = (oh - dy).clamp(minh.min(maxh), maxh);
                (bottom - nh, nh)
            } else if edges & 2 != 0 {
                let maxh = (fy + fh - oy).max(1);
                (oy, (oh + dy).clamp(minh.min(maxh), maxh))
            } else {
                (oy, oh)
            };
            let win = &s.wins[a];
            if (win.x, win.y, win.w, win.h) != (nx, ny, nw, nh) {
                damage(win_box(a));
                s.wins[a].x = nx;
                s.wins[a].y = ny;
                s.wins[a].w = nw;
                s.wins[a].h = nh;
                s.resize_to = (nw, nh);
                damage(win_box(a));
                DIRTY.store(true, Ordering::Relaxed);
            }
        }
        #[cfg(not(target_arch = "x86_64"))]
        {
            // only the outline moves: the window and its app are laid out once, on release (the architect's point 4)
            let (x, y, _, _) = win_rect(a);
            let (fx, fy, fw, fh) = free_space();
            let (minw, minh) = (MIN_SIZE[a].0.max(if a == App::Cell as usize { cell_min_w() } else { 0 }), MIN_SIZE[a].1);
            let w = if edges & 1 != 0 { (w0 + px - sx).clamp(minw.min(fx + fw - x), (fx + fw - x).max(1)) } else { w0 };
            let h = if edges & 2 != 0 { (h0 + py - sy).clamp(minh.min(fy + fh - y), (fy + fh - y).max(1)) } else { h0 };
            if (w, h) != s.resize_to {
                s.resize_to = (w, h);
                DIRTY.store(true, Ordering::Relaxed);
            }
        }
    }
    // the close button under the pointer turns red
    let mut hover = None;
    if let Some(a) = focused() {
        if inside(px, py, title_buttons(a).0) {
            hover = Some(a);
        }
    }
    if hover != s.hover_close {
        s.hover_close = hover;
        DIRTY.store(true, Ordering::Relaxed);
    }
    // the Language chip under the pointer turns gold (only while Settings is the front window)
    let lh = focused() == Some(App::Settings as usize) && inside(px, py, lang_chip_box());
    if lh != s.lang_hover {
        s.lang_hover = lh;
        DIRTY.store(true, Ordering::Relaxed);
    }
    #[cfg(target_arch = "x86_64")]
    if cell_gfx::active() && cell_live() && s.drag.is_none() && s.resize.is_none() {
        let a = App::Cell as usize;
        let r = win_rect(a);
        let th = title_h();
        let body = (r.0 + 1, r.1 + th + 1, (r.2 - 2).max(0), (r.3 - th - 2).max(0));
        // SAFETY: mainline only.
        let down_held = unsafe { CELL_PTR_DOWN.is_some() };
        let over = (0..s.nz).rev().map(|k| s.z[k]).find(|&w| inside(px, py, win_rect(w)));
        if (down_held && body.2 > 0 && body.3 > 0) || (over == Some(a) && focused() == Some(a) && inside(px, py, body)) {
            let cx = (px - body.0).clamp(0, (body.2 - 1).max(0).min(2047)) as u16;
            let cy = (py - body.1).clamp(0, (body.3 - 1).max(0).min(2047)) as u16;
            let btn = if down_held { 1 } else { 0 };
            cq_post(abi::EV_POINTER, abi::pointer_payload(cx, cy, btn, 0));
        }
    }
    update_cursor_kind(px, py);
}

fn edge_cursor_kind(edges: u8) -> u8 {
    let h = (edges & 5) != 0;
    let v = (edges & 10) != 0;
    match (h, v) {
        (true, true) => 3,
        (true, false) => 1,
        (false, true) => 2,
        _ => 0,
    }
}

fn update_cursor_kind(px: i32, py: i32) {
    let s = st();
    let kind = if s.touch || afrifind_locked() {
        0
    } else if let Some((_, edges, ..)) = s.resize {
        edge_cursor_kind(edges)
    } else if s.drag.is_some()
        || s.launcher
        || s.notes_open
        || s.lang_list
        || s.power > 0
        || s.kazi_open
        || picha_snap().0
        || studio_snap().0
        || inside(px, py, dock_box())
        || adviser_rect().is_some_and(|b| inside(px, py, b))
    {
        0
    } else {
        let mut found = 0u8;
        for k in (0..s.nz).rev() {
            let a = s.z[k];
            if inside(px, py, win_rect(a)) {
                found = resize_edges(a, px, py).map_or(0, edge_cursor_kind);
                break;
            }
        }
        found
    };
    if crate::canvas::cursor_kind() != kind {
        crate::canvas::set_cursor_kind(kind);
        crate::canvas::mark();
    }
}

fn up() {
    if afrifind_locked() {
        return;
    }
    #[cfg(target_arch = "x86_64")]
    // SAFETY: mainline only.
    unsafe {
        KAZI_DRAG = None;
        STUDIO_DRAG = None;
    }
    #[cfg(target_arch = "x86_64")]
    // SAFETY: mainline only.
    if let Some((lx, ly)) = unsafe { CELL_PTR_DOWN.take() } {
        if cell_gfx::active() && cell_live() {
            let s_up = st();
            let r = win_rect(App::Cell as usize);
            let th = title_h();
            let bw = (r.2 - 3).max(0).min(2047);
            let bh = (r.3 - th - 3).max(0).min(2047);
            let cx = (s_up.px - r.0 - 1).clamp(0, bw) as u16;
            let cy = (s_up.py - r.1 - th - 1).clamp(0, bh) as u16;
            let _ = (lx, ly);
            cq_post(abi::EV_POINTER, abi::pointer_payload(cx, cy, 1, 2));
        }
    }
    let s = st();
    if let Some((a, w0, h0)) = s.resize.take().map(|r| (r.0, r.4, r.5)) {
        #[cfg(target_arch = "x86_64")]
        {
            // SAFETY: mainline only.
            let orig = unsafe { RESIZE_ORIG };
            let cur = (s.wins[a].x, s.wins[a].y, s.wins[a].w, s.wins[a].h);
            let _ = (w0, h0);
            if cur != orig {
                DIRTY.store(true, Ordering::Relaxed);
                crate::kprintln!("[desk] resized {} to {}x{}", APPS[a].id(), cur.2, cur.3);
            }
        }
        #[cfg(not(target_arch = "x86_64"))]
        {
            let (w, h) = s.resize_to;
            if (w, h) != (w0, h0) {
                damage(win_box(a));
                s.wins[a].w = w;
                s.wins[a].h = h;
                damage(win_box(a));
                DIRTY.store(true, Ordering::Relaxed);
                crate::kprintln!("[desk] resized {} to {}x{}", APPS[a].id(), w, h);
            }
        }
        update_cursor_kind(s.px, s.py);
        return;
    }
    let hint = core::mem::replace(&mut s.snap_hint, Fit::Normal);
    let dbl = core::mem::take(&mut s.dbl);
    if let Some((a, _, _)) = s.drag.take() {
        if !core::mem::take(&mut s.drag_moved) {
            if dbl {
                toggle_max(a); // a double click on the title
            }
            return;
        }
        if hint != Fit::Normal {
            // dropped on an edge: the half, and the normal place it was dragged from is kept for the restore
            s.wins[a].x = s.drag_from.0;
            s.wins[a].y = s.drag_from.1;
            set_fit(a, hint);
            return;
        }
        let w = s.wins[a];
        crate::kprintln!("[desk] moved {} to {},{}", APPS[a].id(), w.x, w.y);
    }
}

/// Which edges a press at (px, py) inside a normal window would resize:
/// 1 right, 2 bottom, 4 left, 8 top (and corners as bitwise combinations). Pointer mode only.
fn resize_edges(a: usize, px: i32, py: i32) -> Option<u8> {
    let s = st();
    if s.touch || s.wins[a].fit != Fit::Normal {
        return None;
    }
    let (x, y, w, h) = win_rect(a);
    #[cfg(target_arch = "x86_64")]
    {
        if px >= x + w - 12 && py >= y + h - 12 {
            return Some(3);
        }
        if px <= x + 10 && py >= y + h - 10 {
            return Some(6);
        }
        let mut mask = 0u8;
        if px >= x + w - 6 && py > y + title_h() {
            mask |= 1;
        }
        if py >= y + h - 6 {
            mask |= 2;
        }
        if px <= x + 5 {
            mask |= 4;
        }
        if py <= y + 3 && px < x + w - 76 {
            mask |= 8;
        }
        return if mask != 0 { Some(mask) } else { None };
    }
    #[cfg(not(target_arch = "x86_64"))]
    {
        if px >= x + w - 12 && py >= y + h - 12 {
            return Some(3);
        }
        let right = px >= x + w - 6 && py > y + title_h();
        let bottom = py >= y + h - 6;
        match (right, bottom) {
            (true, _) => Some(1),
            (_, true) => Some(2),
            _ => None,
        }
    }
}

fn key(k: u32) {
    if afrifind_locked() {
        return;
    }
    let s = st();
    DIRTY.store(true, Ordering::Relaxed);
    if k != KEY_DELETE {
        s.files_del = None; // a Delete's question lasts until any other key
    }
    if !s.launcher && !s.lang_list && s.power == 0 && adviser_key(k) {
        return;
    }
    match k {
        KEY_UP | KEY_DOWN if s.lang_list => {
            let n = lang::LANGS.len();
            s.lang_sel = if k == KEY_DOWN { (s.lang_sel + 1).min(n - 1) } else { s.lang_sel.saturating_sub(1) };
            lang_list_show_sel();
            crate::kprintln!("[desk] lang: list on {}", lang::LANGS[s.lang_sel].code());
        }
        KEY_ENTER if s.lang_list => lang_pick(s.lang_sel),
        KEY_ESC if s.lang_list => lang_list_close(),
        KEY_UP | KEY_DOWN if files_keys() => files_step(k == KEY_DOWN),
        KEY_ENTER if files_keys() => {
            if let Some(i) = s.files_sel {
                files_open(i);
            }
        }
        KEY_DELETE if files_keys() => {
            #[cfg(target_arch = "x86_64")]
            if FILES_SEARCH_ACTIVE.load(Ordering::Relaxed) {
                return;
            }
            files_delete();
        }
        KEY_SUPER => {
            if s.launcher {
                s.launcher = false;
            } else {
                open_circle();
            }
            s.notes_open = false;
            crate::kprintln!("[desk] launcher {}", if s.launcher { "open" } else { "closed" });
        }
        KEY_UP | KEY_DOWN | KEY_LEFT | KEY_RIGHT if s.launcher => {
            // walk round the ring: Right and Down clockwise, Left and Up back
            let n = ntile();
            let step = if k == KEY_RIGHT || k == KEY_DOWN { 1 } else { n - 1 };
            s.sel = (s.sel + step) % n;
            crate::kprintln!("[desk] circle: {}", tile_id(s.sel));
        }
        KEY_ENTER if s.launcher => {
            circle_pick(s.sel.min(ntile() - 1));
        }
        _ if (KEY_SUPER_1..KEY_SUPER_1 + NTILES as u32).contains(&k) => {
            s.launcher = false;
            s.notes_open = false;
            activate((k - KEY_SUPER_1) as usize); // as a click on the Spine's tile
        }
        KEY_ESC => {
            #[cfg(target_arch = "x86_64")]
            if picha_snap().0 {
                crate::picha::close();
                return;
            }
            if s.kazi_open {
                #[cfg(target_arch = "x86_64")]
                if KAZI_TYPING.swap(false, Ordering::Relaxed) {
                    touch_kazi(s);
                    return;
                }
                s.kazi_open = false;
                touch_kazi(s);
                return;
            }
            #[cfg(target_arch = "x86_64")]
            if files_focus() && FILES_SEARCH_ACTIVE.swap(false, Ordering::Relaxed) {
                damage_files();
                return;
            }
            #[cfg(target_arch = "x86_64")]
            if studio_snap().0 {
                if crate::studio::is_editing() {
                    crate::studio::set_editing(false);
                } else {
                    crate::studio::close();
                }
                return;
            }
            if s.power > 0 {
                s.power = 0;
                FULL.store(true, Ordering::Relaxed);
                crate::kprintln!("[desk] power: closed");
            } else if s.launcher || s.notes_open {
                s.launcher = false;
                s.notes_open = false;
                crate::kprintln!("[desk] launcher closed");
            } else if s.wifi_open && focused() == Some(App::Settings as usize) {
                wifi_wipe();
                s.wifi_show_pass = false;
                if s.wifi_sel.is_some() {
                    s.wifi_sel = None;
                    s.wifi_msg = "Cancelled";
                } else {
                    s.wifi_open = false;
                }
                touch_wifi(s);
                damage(win_box(App::Settings as usize));
            } else if s.cloud_open && focused() == Some(App::Settings as usize) {
                if s.cloud_setup_open {
                    s.cloud_setup_open = false;
                } else {
                    s.cloud_open = false;
                }
                touch_cloud(s);
                damage(win_box(App::Settings as usize));
            } else if cell_owned() {
                #[cfg(target_arch = "x86_64")]
                crate::uart::inject(0x1B);
            } else if s.adviser_open {
                adviser_damage();
                s.adviser_open = false;
                s.adviser_slow_latched = false;
                s.adviser_suppressed = true;
            }
        }
        KEY_ALT_TAB => {
            // a minimised window comes back first (section 33), then the cycle round the open ones
            if let Some(a) = (0..NWIN).find(|&a| s.wins[a].open && s.wins[a].min) {
                open(a);
                log(b"focus ", a);
            } else if s.nz > 1 {
                let a = s.z[0]; // the window at the bottom comes to the front: a full cycle
                raise(a);
                log(b"focus ", a);
            } else if let Some(a) = (0..NWIN).find(|&a| s.wins[a].open && s.wins[a].min) {
                open(a); // the only window is minimised: bring it back
                log(b"focus ", a);
            }
        }
        KEY_ALT_F4 => {
            if let Some(a) = focused() {
                if close_or_ask(a) {
                    log(b"close ", a);
                }
            }
        }
        // Super with an arrow is always the desk's, never an app's (the architect's point 5)
        KEY_SUPER_DOWN => {
            if let Some(a) = focused() {
                if s.wins[a].fit != Fit::Normal && !s.touch {
                    set_fit(a, Fit::Normal); // a filled window goes back first; the next Super+Down minimises
                } else {
                    minimise(a);
                    log(b"minimise ", a);
                }
            }
        }
        KEY_SUPER_UP => {
            if let Some(a) = focused() {
                if s.wins[a].fit != Fit::Max {
                    set_fit(a, Fit::Max);
                }
            }
        }
        KEY_SUPER_LEFT | KEY_SUPER_RIGHT => {
            if let Some(a) = focused() {
                let f = if k == KEY_SUPER_LEFT { Fit::Left } else { Fit::Right };
                // the same key again goes back to the normal place
                set_fit(a, if s.wins[a].fit == f { Fit::Normal } else { f });
            }
        }
        _ => {}
    }
}

/// A click inside an app's body at (bx, by) relative to the body's top-left.
fn body_click(a: usize, bx: i32, by: i32) {
    let s = st();
    damage(win_box(a)); // a selected file, a switch
    match APPS[a] {
        App::Files => {
            let (open_b, del_b) = files_buttons(a);
            if !del_b.is_some_and(|r| inside(bx, by, r)) {
                s.files_del = None; // a Delete's question lasts until any other click
            }
            #[cfg(target_arch = "x86_64")]
            {
                let sr = files_search_rect(a);
                if inside(bx, by, sr) {
                    let has_q = unsafe { (*core::ptr::addr_of!(FILES_SEARCH)).1 > 0 };
                    if has_q && bx >= sr.0 + sr.2 - 18 {
                        unsafe {
                            (*core::ptr::addr_of_mut!(FILES_SEARCH)) = ([0; 24], 0);
                        }
                        FILES_TOP.store(0, Ordering::Relaxed);
                        FILES_SEARCH_GEN.fetch_add(1, Ordering::Relaxed);
                        crate::kprintln!("[desk] files: search= (clear)");
                    }
                    FILES_SEARCH_ACTIVE.store(true, Ordering::Relaxed);
                    damage_files();
                    return;
                }
            }
            if open_b.is_some_and(|r| inside(bx, by, r)) {
                if let Some(i) = s.files_sel {
                    files_open(i);
                }
            } else if del_b.is_some_and(|r| inside(bx, by, r)) {
                files_delete();
            } else if bx < files_split(a) && by >= 0 && by < 20 {
                #[cfg(target_arch = "x86_64")]
                {
                    let cur = FILES_SORT_SIZE.load(Ordering::Relaxed);
                    let next = if bx >= files_split(a) - 68 { !cur } else { false };
                    FILES_SORT_SIZE.store(next, Ordering::Relaxed);
                    FILES_TOP.store(0, Ordering::Relaxed);
                    crate::kprintln!("[desk] files: sort={}", if next { "size" } else { "name" });
                }
            } else if bx < files_split(a) && by >= 22 && by < files_rows_bottom(a) {
                #[cfg(target_arch = "x86_64")]
                FILES_SEARCH_ACTIVE.store(false, Ordering::Relaxed);
                let row = ((by - 22) / file_row_h()) as usize;
                if let Some(i) = file_at(row) {
                    let now = ms_now();
                    let again = !s.touch && s.files_last.0 == i && now.saturating_sub(s.files_last.1) <= 400;
                    s.files_last = if again { (usize::MAX, 0) } else { (i, now) };
                    files_select(i);
                    if again {
                        files_open(i); // a double click
                    }
                }
            } else {
                #[cfg(target_arch = "x86_64")]
                FILES_SEARCH_ACTIVE.store(false, Ordering::Relaxed);
            }
        }
        App::Settings => {
            let (_, _, w_rect, h_rect) = win_rect(a);
            let (bw, bh) = (w_rect - 2, h_rect - title_h() - 2);
            if s.wifi_open && wifi_present() {
                let rows = wifi_rows_for(bh);
                let pw_y = 34 + rows as i32 * 22 + 30;
                if by >= 8 && by < 28 {
                    if bx >= 10 && bx < 58 {
                        s.wifi_page = 0;
                        WIFI_SCAN_REQ.store(true, Ordering::Relaxed);
                        s.wifi_msg = "Scanning Wi-Fi live";
                    } else if bx >= 62 && bx < 118 {
                        #[cfg(target_arch = "x86_64")]
                        {
                            let uk = crate::ps2::toggle_uk_layout();
                            s.wifi_msg = if uk { "Keyboard set to UK (#ABU)" } else { "Keyboard set to US" };
                        }
                    } else if s.wifi_n > rows && bx >= bw - 134 && bx < bw - 66 {
                        let pages = s.wifi_n.div_ceil(rows);
                        s.wifi_page = (s.wifi_page + 1) % pages;
                    } else if bx >= bw - 62 && bx < bw - 12 {
                        wifi_wipe();
                        s.wifi_show_pass = false;
                        s.wifi_diag_edit = false;
                        s.wifi_sel = None;
                        s.wifi_page = 0;
                        s.wifi_open = false;
                    }
                } else if by >= 34 && by < 34 + rows as i32 * 22 {
                    let row = ((by - 34) / 22) as usize;
                    let idx = s.wifi_page * rows + row;
                    if idx < s.wifi_n {
                        wifi_wipe();
                        s.wifi_diag_edit = false;
                        s.wifi_sel = Some(idx);
                        s.wifi_msg = if wifi_is_saved(idx) {
                            "Saved network: click Connect (or type new password)"
                        } else if s.wifi_ssids[idx].3 {
                            "Type password now, then press Enter or Connect"
                        } else {
                            "Open network: click Connect"
                        };
                    }
                } else if by >= pw_y - 4 && by < pw_y + 24 {
                    if s.wifi_diag_edit {
                        if bx >= bw - 148 && bx < bw - 94 {
                            s.wifi_diag_ip.fill(0);
                            s.wifi_diag_ip_n = 0;
                            s.wifi_msg = "Cleared IP; type main PC IP or Esc";
                        } else if bx >= bw - 88 && bx < bw - 12 {
                            WIFI_DIAG_SEND_REQ.store(true, Ordering::Relaxed);
                            s.wifi_msg = "Sending hardware report to PC";
                        } else if bx >= 14 && bx < bw - 154 {
                            s.wifi_msg = "Type main PC IP (e.g. 192.168.1.20), press Enter";
                        }
                    } else {
                        let sel_saved = s.wifi_sel.is_some_and(wifi_is_saved);
                        if sel_saved && bx >= bw - 210 && bx < bw - 154 {
                            if wifi_forget_selected() {
                                wifi_wipe();
                                s.wifi_msg = "Forgot saved Wi-Fi password";
                            }
                        } else if bx >= 14 && bx < if sel_saved { bw - 214 } else { bw - 154 } {
                            if s.wifi_sel.is_some() {
                                s.wifi_msg = "Password box active: type and press Enter";
                            } else {
                                wifi_wipe();
                                s.wifi_show_pass = false;
                                s.wifi_diag_edit = true;
                                s.wifi_msg = "Type main PC IP, then Enter or Send Diag IP";
                            }
                        } else if bx >= bw - 148 && bx < bw - 94 {
                            s.wifi_show_pass = !s.wifi_show_pass;
                        } else if bx >= bw - 88 && bx < bw - 12 && s.wifi_sel.is_some() {
                            WIFI_CONN_REQ.store(true, Ordering::Relaxed);
                            s.wifi_msg = "Connecting to Wi-Fi";
                        }
                    }
                } else if by >= pw_y + 26 && by < pw_y + 48 {
                    if bx >= 14 && bx < 142 {
                        WIFI_SAVE_REQ.store(true, Ordering::Relaxed);
                        s.wifi_msg = "Saving hardware report to USB";
                    } else if bx >= 148 && bx < 274 {
                        if s.wifi_diag_edit && s.wifi_diag_ip_n > 0 {
                            WIFI_DIAG_SEND_REQ.store(true, Ordering::Relaxed);
                            s.wifi_msg = "Sending hardware report to PC";
                        } else if !s.wifi_diag_edit && s.wifi_diag_ip_n > 0 && s.wifi_sel.is_none() {
                            s.wifi_diag_edit = true;
                            WIFI_DIAG_SEND_REQ.store(true, Ordering::Relaxed);
                            s.wifi_msg = "Sending hardware report to PC";
                        } else {
                            wifi_wipe();
                            s.wifi_show_pass = false;
                            s.wifi_sel = None;
                            s.wifi_diag_edit = true;
                            s.wifi_msg = "Type main PC IP above, then click Send Diag IP";
                        }
                    }
                }
                touch_wifi(s);
                damage(win_box(a));
                DIRTY.store(true, Ordering::Relaxed);
                return;
            }
            if s.cloud_open {
                let in_rect = |r: Rect| bx >= r.0 && bx < r.0 + r.2 && by >= r.1 && by < r.1 + r.3;
                if s.cloud_setup_open {
                    if in_rect((bw - 86, 8, 72, 18)) {
                        s.cloud_setup_open = false;
                    } else if in_rect((14, 200, 98, 22)) {
                        cloud_setup_confirm(s);
                        crate::kprintln!("[desk] cloud: setup state={}", s.cloud_setup_state);
                    } else if in_rect((122, 200, 98, 22)) {
                        s.cloud_setup_open = false;
                        s.cloud_setup_state = 0;
                    } else if in_rect((230, 200, 98, 22)) {
                        cloud_setup_rollback(s);
                        crate::kprintln!("[desk] cloud: setup state={}", s.cloud_setup_state);
                    }
                } else if in_rect((bw - 86, 8, 72, 18)) {
                    s.cloud_open = false;
                } else {
                    let tabs = cloud_tab_rects(bw);
                    let mut hit_tab = false;
                    for (ti, &tr) in tabs.iter().enumerate() {
                        if in_rect(tr) {
                            s.cloud_tab = ti as u8;
                            s.cloud_notice = None;
                            hit_tab = true;
                            break;
                        }
                    }
                    if !hit_tab {
                        let full_btn = (14, 152, (bw - 28).max(96), 22);
                        let full_btn2 = (14, 182, (bw - 28).max(96), 22);
                        match s.cloud_tab {
                            0 => {
                                if in_rect((bw - 50, 62, 36, 20)) {
                                    s.cloud_enabled = !s.cloud_enabled;
                                    cloud_sync_peers(s);
                                    crate::kprintln!("[desk] cloud: mode {}", if s.cloud_enabled { "on" } else { "off" });
                                } else if in_rect((14, 214, (bw - 28).max(96), 22)) {
                                    cloud_setup_open(s);
                                    crate::kprintln!("[desk] cloud: setup open state={}", s.cloud_setup_state);
                                }
                            }
                            1 => {
                                if in_rect(full_btn) {
                                    cloud_queue_launch(s, 200);
                                } else if in_rect(full_btn2) {
                                    cloud_queue_launch(s, 201);
                                }
                            }
                            2 => {
                                let wbtn1 = (14, 128, (bw - 28).max(96), 20);
                                let wbtn2 = (14, 154, (bw - 28).max(96), 20);
                                let wbtn3 = (14, 180, (bw - 28).max(96), 20);
                                if in_rect(wbtn1) {
                                    cloud_setup_open(s);
                                    crate::kprintln!("[desk] cloud: setup open state={}", s.cloud_setup_state);
                                } else if in_rect(wbtn2) {
                                    cloud_queue_launch(s, 202);
                                } else if in_rect(wbtn3) {
                                    cloud_queue_launch(s, 204);
                                }
                            }
                            _ => {
                                if in_rect((bw - 50, 103, 36, 20)) {
                                    #[cfg(target_arch = "x86_64")]
                                    {
                                        if crate::virtio::afrispot_enabled() {
                                            crate::virtio::afrispot_disable();
                                        } else {
                                            let _ = crate::virtio::afrispot_enable();
                                        }
                                    }
                                    crate::kprintln!("[desk] cloud: afrispot {}", if cloud_spot_active() { "on" } else { "off" });
                                } else if in_rect((bw - 50, 128, 36, 20)) {
                                    #[cfg(target_arch = "x86_64")]
                                    let _ = crate::afrivpn::ui_toggle();
                                    crate::kprintln!("[desk] cloud: afrivpn {}", if cloud_vpn_active() { "on" } else { "off" });
                                } else if in_rect((bw - 50, 154, 36, 20)) {
                                    s.cloud_ai_worker = !s.cloud_ai_worker;
                                    crate::kprintln!("[desk] cloud: ai worker {}", if s.cloud_ai_worker { "on" } else { "off" });
                                } else if in_rect(full_btn2) {
                                    cloud_queue_launch(s, 203);
                                }
                            }
                        }
                    }
                }
                touch_cloud(s);
                damage(win_box(a));
                DIRTY.store(true, Ordering::Relaxed);
                return;
            }
            if settings_two_col(bw) {
                let col_w = settings_col_w(bw);
                let rx0 = 28 + col_w;
                let rw = col_w;
                for (si, &sr) in scale_pill_rects_2col().iter().enumerate() {
                    if inside(bx, by, sr) {
                        let choices = ["auto", "1", "1.25", "1.5", "2"];
                        let _ = screen_set_ui(choices[si]);
                        return;
                    }
                }
                for (li, &lr) in look_pill_rects_2col().iter().enumerate() {
                    if inside(bx, by, lr) {
                        use paint::look::{self, Corners};
                        match li {
                            0 => look::set_corners(Corners::Cut),
                            1 => look::set_corners(Corners::Round),
                            _ => look::set_glass(!look::glass_switch()),
                        }
                        log_look();
                        damage(win_box(a));
                        FULL.store(true, Ordering::Relaxed);
                        DIRTY.store(true, Ordering::Relaxed);
                        return;
                    }
                }
                if wifi_present() && by >= 18 && by < 40 && bx >= rx0 {
                    if bx >= rx0 && bx < rx0 + 62 {
                        s.wifi_page = 0;
                        s.wifi_open = true;
                        WIFI_SCAN_REQ.store(true, Ordering::Relaxed);
                        s.wifi_msg = "Scanning Wi-Fi live";
                        touch_wifi(s);
                        damage(win_box(a));
                        DIRTY.store(true, Ordering::Relaxed);
                        return;
                    } else if bx >= rx0 + 68 && bx < rx0 + 132 {
                        s.wifi_open = true;
                        wifi_refresh();
                        s.wifi_msg = if !wifi_ready() {
                            wifi_last_step()
                        } else if s.wifi_n == 0 {
                            "Click Scan"
                        } else {
                            "Pick a network"
                        };
                        touch_wifi(s);
                        damage(win_box(a));
                        DIRTY.store(true, Ordering::Relaxed);
                        return;
                    }
                }
                if running_app_name().is_some() && by >= 80 && by < 102 && bx >= rx0 + rw - 72 && bx < rx0 + rw {
                    if end_running_app() {
                        notify("Ended running app");
                        touch_wifi(s);
                        damage(win_box(a));
                        DIRTY.store(true, Ordering::Relaxed);
                        return;
                    }
                }
                let (cx, cy, cw, ch) = cloud_trigger_rect(bw, running_app_name().is_some());
                if bx >= cx && bx < cx + cw && by >= cy - 2 && by < cy + ch + 2 {
                    s.cloud_open = true;
                    cloud_sync_peers(s);
                    touch_cloud(s);
                    damage(win_box(a));
                    DIRTY.store(true, Ordering::Relaxed);
                    return;
                }
                if bx >= rx0 && by >= 170 && by < 206 {
                    s.settings_speed_sel = true;
                    adviser_pick(2, true);
                    return;
                }
                for (k, &r) in settings_rows_2col().iter().enumerate() {
                    let rh = if k == 1 { 18 } else { 20 };
                    if bx < 21 + col_w && by >= r && by < r + rh {
                        match k {
                            0 => set_touch(bx >= settings_seg_x(a) + 64),
                            1 => s.wallpaper = !s.wallpaper,
                            2 => {
                                s.clock24 = !s.clock24;
                                save_clock(s.clock24);
                            }
                            3 => set_motion(!s.motion),
                            4 => {
                                if bx >= settings_seg_x(a) && bx < settings_seg_x(a) + 128 {
                                    lang_list_open();
                                }
                            }
                            _ => {}
                        }
                        if k == 1 || k == 2 || k == 3 {
                            let on = match k {
                                1 => s.wallpaper,
                                2 => s.clock24,
                                _ => s.motion,
                            };
                            crate::kprintln!(
                                "[desk] settings: {} {}",
                                ["", "wallpaper", "24-hour clock", "motion"][k],
                                if on { "on" } else { "off" }
                            );
                        }
                    }
                }
                return;
            }
            for (si, &sr) in scale_pill_rects(bw).iter().enumerate() {
                if inside(bx, by, sr) {
                    let choices = ["auto", "1", "1.25", "1.5", "2"];
                    let _ = screen_set_ui(choices[si]);
                    return;
                }
            }
            for (li, &lr) in look_pill_rects(bw).iter().enumerate() {
                if inside(bx, by, lr) {
                    use paint::look::{self, Corners};
                    match li {
                        0 => look::set_corners(Corners::Cut),
                        1 => look::set_corners(Corners::Round),
                        _ => look::set_glass(!look::glass_switch()),
                    }
                    log_look();
                    damage(win_box(a));
                    FULL.store(true, Ordering::Relaxed);
                    DIRTY.store(true, Ordering::Relaxed);
                    return;
                }
            }
            if by >= 210 && by < 232 && bx >= bw - 84 && bx < bw - 12 && running_app_name().is_some() {
                if end_running_app() {
                    notify("Ended running app");
                    touch_wifi(s);
                    damage(win_box(a));
                    DIRTY.store(true, Ordering::Relaxed);
                    return;
                }
            }
            let (cx, cy, cw, ch) = cloud_trigger_rect(bw, running_app_name().is_some());
            if bx >= cx && bx < cx + cw && by >= cy - 2 && by < cy + ch + 2 {
                s.cloud_open = true;
                cloud_sync_peers(s);
                touch_cloud(s);
                damage(win_box(a));
                DIRTY.store(true, Ordering::Relaxed);
                return;
            }
            if by >= 174 && by < 196 && wifi_present() {
                if bx >= bw - 144 && bx < bw - 82 {
                    s.wifi_open = true;
                    s.wifi_page = 0;
                    WIFI_SCAN_REQ.store(true, Ordering::Relaxed);
                    s.wifi_msg = "Scanning Wi-Fi live";
                    touch_wifi(s);
                    damage(win_box(a));
                    DIRTY.store(true, Ordering::Relaxed);
                    return;
                } else if bx >= bw - 76 && bx < bw - 12 {
                    s.wifi_open = true;
                    wifi_refresh();
                    s.wifi_msg = if !wifi_ready() {
                        wifi_last_step()
                    } else if s.wifi_n == 0 {
                        "Click Scan"
                    } else {
                        "Pick a network"
                    };
                    touch_wifi(s);
                    damage(win_box(a));
                    DIRTY.store(true, Ordering::Relaxed);
                    return;
                }
            }
            for (k, &r) in settings_rows().iter().enumerate() {
                let rh = if k == 1 { 18 } else { 20 };
                if by >= r && by < r + rh {
                    match k {
                        0 => set_touch(bx >= settings_seg_x(a) + 64),
                        1 => s.wallpaper = !s.wallpaper,
                        2 => {
                            s.clock24 = !s.clock24;
                            save_clock(s.clock24);
                        }
                        3 => set_motion(!s.motion),
                        4 => {
                            if bx >= settings_seg_x(a) && bx < settings_seg_x(a) + 128 {
                                lang_list_open();
                            }
                        }
                        5 => {
                            s.settings_speed_sel = true;
                            adviser_pick(2, true);
                        }
                        _ => {}
                    }
                    if k == 1 || k == 2 || k == 3 {
                        let on = match k {
                            1 => s.wallpaper,
                            2 => s.clock24,
                            _ => s.motion,
                        };
                        crate::kprintln!(
                            "[desk] settings: {} {}",
                            ["", "wallpaper", "24-hour clock", "motion"][k],
                            if on { "on" } else { "off" }
                        );
                    }
                }
            }
        }
        App::Terminal => {
            let (_, _, rw, rh) = win_rect(a);
            let bw = rw - 2;
            let bh = rh - title_h() - 2;
            let rows = ((bh - 12) / 13).max(1) as usize;
            let total = term_non_desk_count();
            if total > rows && bx >= bw - 10 && by >= 4 && by < bh - 4 {
                let max_v = total.saturating_sub(rows);
                let track = (bh - 8).max(1);
                let rel_y = (by - 4).clamp(0, track);
                let new_v = ((track - rel_y) as usize * max_v) / track as usize;
                TVIEW.store(new_v.min(max_v), Ordering::Relaxed);
                DIRTY.store(true, Ordering::Relaxed);
            }
        }
        App::Cell => {
            #[cfg(target_arch = "x86_64")]
            if cell_gfx::active() && cell_live() {
                let r = win_rect(a);
                let bw = (r.2 - 3).max(0).min(2047);
                let bh = (r.3 - title_h() - 3).max(0).min(2047);
                let cx = (bx - 1).clamp(0, bw) as u16;
                let cy = (by - 1).clamp(0, bh) as u16;
                // SAFETY: mainline only.
                unsafe { CELL_PTR_DOWN = Some((cx, cy)) };
                cq_post(abi::EV_POINTER, abi::pointer_payload(cx, cy, 1, 1));
                return;
            }
            if cell_live() && cell_owner().is_some_and(|(n, _)| n.starts_with(b"Dira")) {
                let (_, wy, _, _) = win_rect(a);
                let (_, top0, _, _) = cell_box(0, 0);
                if by >= 0 && by <= (top0 - wy - title_h()) + CELL_H + 4 {
                    cq_post(abi::EV_KEY, 0x0C);
                }
            }
        }
        _ => {}
    }
}

/// The language list (the designer's spec, 14 Nov): 22 px a row, at most LANG_ROWS rows shown, 200 px wide.
const LANG_ROW: i32 = 22;
const LANG_ROWS: usize = 10;
const LANG_W: i32 = 200;

/// The Language chip in Settings, on the screen (as settings_app draws it: the body starts 1 px in).
pub(super) fn lang_chip_box() -> Rect {
    let a = App::Settings as usize;
    let (x, y, w, _) = win_rect(a);
    let ly = if settings_two_col(w - 2) { settings_rows_2col()[4] } else { settings_rows()[4] };
    (x + 1 + settings_seg_x(a), y + title_h() + 1 + ly, 128, 20)
}

/// The list panel: under the chip (above it when it would pass the screen's foot), its right edge on the chip's
/// right edge, or its left edge on the chip's left edge in a right-to-left language.
pub(super) fn lang_list_box() -> Rect {
    let (cx, cy, cw, ch) = lang_chip_box();
    let n = lang::LANGS.len().min(LANG_ROWS) as i32;
    let h = 8 + LANG_ROW * n + 8;
    let x = if lang::current().dir() == lang::Dir::Rtl { cx } else { cx + cw - LANG_W };
    let x = x.clamp(0, (W() - LANG_W).max(0));
    let below = cy + ch + 2;
    let y = if below + h > H() { (cy - 2 - h).max(0) } else { below };
    (x, y, LANG_W, h)
}

/// The rows the list shows: (first, how many).
pub(super) fn lang_list_rows() -> (usize, usize) {
    let s = st();
    (s.lang_top, lang::LANGS.len().saturating_sub(s.lang_top).min(LANG_ROWS))
}

fn lang_list_show_sel() {
    let s = st();
    if s.lang_sel < s.lang_top {
        s.lang_top = s.lang_sel;
    } else if s.lang_sel >= s.lang_top + LANG_ROWS {
        s.lang_top = s.lang_sel + 1 - LANG_ROWS;
    }
}

fn lang_list_open() {
    let s = st();
    s.lang_list = true;
    s.lang_sel = lang::LANGS.iter().position(|&l| l == lang::current()).unwrap_or(0);
    s.lang_top = 0;
    lang_list_show_sel();
    FULL.store(true, Ordering::Relaxed);
    DIRTY.store(true, Ordering::Relaxed);
    crate::kprintln!("[desk] lang: list open");
}

fn lang_list_close() {
    let s = st();
    if s.lang_list {
        s.lang_list = false;
        FULL.store(true, Ordering::Relaxed);
        DIRTY.store(true, Ordering::Relaxed);
        crate::kprintln!("[desk] lang: list closed");
    }
}

/// The wheel over the open list: a row a notch (positive: back up the list).
fn lang_list_wheel(rows: i32) {
    let s = st();
    let max = lang::LANGS.len().saturating_sub(LANG_ROWS) as i32;
    s.lang_top = (s.lang_top as i32 - rows.signum()).clamp(0, max) as usize;
    DIRTY.store(true, Ordering::Relaxed);
}

fn lang_pick(i: usize) {
    let s = st();
    s.lang_list = false;
    let l = lang::LANGS[i.min(lang::LANGS.len() - 1)];
    if l != lang::current() {
        set_lang(l);
    } else {
        FULL.store(true, Ordering::Relaxed);
        DIRTY.store(true, Ordering::Relaxed);
        crate::kprintln!("[desk] lang: {} (already)", l.code());
    }
    crate::kprintln!("[desk] lang: list closed");
}

/// The desk speaks another language (the Settings chip, `desk lang <code>`): every word may change, so the next
/// frame is whole; the choice is kept in afrisovera.conf (on the disk when there is one).
fn set_lang(l: lang::Lang) {
    lang::set(l);
    // the clock follows the language until the person chooses one (stage 5b)
    if crate::config::clock24().is_none() {
        st().clock24 = locale::h24(l);
    }
    FULL.store(true, Ordering::Relaxed);
    DIRTY.store(true, Ordering::Relaxed);
    let (_, draft, _, english) = lang::counts(l);
    crate::kprintln!("[desk] lang: {} ({}), {} drafts, {} in English", l.code(), l.own_name(), draft, english);
    if l.is_test() {
        // the test language is never kept (the architect's rule 1, 15 Nov)
        crate::kprintln!("[desk] lang: qps is a test language, for this session only; not saved");
        return;
    }
    if let Err(why) = crate::config::set_lang(l.code()) {
        crate::kprintln!("[desk] lang: not saved: {}", why);
    }
}

/// At the first `gui`: the language saved in afrisovera.conf. English (the default) prints nothing, so a desk with
/// no saved language prints what it always did.
fn apply_saved_lang() {
    if let Some(v) = crate::config::lang_refused() {
        crate::kprintln!("[desk] lang: {} in afrisovera.conf refused: a test language is never kept; English", v);
    }
    let code = crate::config::lang();
    match lang::Lang::from_code(code) {
        Some(lang::Lang::En) => {}
        Some(l) => {
            lang::set(l);
            crate::kprintln!("[desk] lang: {} (from afrisovera.conf)", l.code());
        }
        None => crate::kprintln!("[desk] lang: '{}' in afrisovera.conf is not a language the desk has; English", code),
    }
    if let Some(v) = crate::config::clock24_damaged() {
        crate::kprintln!("[desk] clock: clock24={} in afrisovera.conf is not 0 or 1; the clock follows the language", v);
    }
    st().clock24 = crate::config::clock24().unwrap_or(locale::h24(lang::current()));
}

/// The person chose a clock (the Settings switch, `desk clock 24|12`): keep it in afrisovera.conf.
fn save_clock(on: bool) {
    if let Err(why) = crate::config::set_clock24(on) {
        crate::kprintln!("[desk] clock: not saved: {}", why);
    }
}

/// `desk clock`: the clock and where its setting comes from.
fn report_clock() {
    let l = lang::current();
    crate::kprintln!(
        "[desk] clock: {}, {}",
        if st().clock24 { "24-hour" } else { "12-hour" },
        match crate::config::clock24() {
            Some(_) => "the person's choice",
            None => {
                if locale::h24(l) {
                    "the language's default (24-hour)"
                } else {
                    "the language's default (12-hour)"
                }
            }
        }
    );
}

/// Motion on or off (Settings, `desk motion on|off`); off shows every final frame at once.
fn set_motion(on: bool) {
    if !on {
        finish_motion();
    }
    st().motion = on;
}

fn set_touch(on: bool) {
    let s = st();
    if s.touch != on {
        finish_motion();
        s.touch = on;
        s.drag = None;
        if on {
            crate::canvas::set_cursor_kind(0);
        } else {
            update_cursor_kind(s.px, s.py);
        }
        crate::kprintln!("[desk] input profile: {}", if on { "touch" } else { "pointer" });
        // an upright screen gets its narrow floor with touch, and loses it with the pointer
        #[cfg(target_arch = "x86_64")]
        crate::screen::touch_changed(on);
    }
    DIRTY.store(true, Ordering::Relaxed);
}

pub(super) fn files_sort_size() -> bool {
    #[cfg(target_arch = "x86_64")]
    {
        FILES_SORT_SIZE.load(Ordering::Relaxed)
    }
    #[cfg(not(target_arch = "x86_64"))]
    {
        false
    }
}

pub(super) fn files_top() -> usize {
    #[cfg(target_arch = "x86_64")]
    {
        FILES_TOP.load(Ordering::Relaxed)
    }
    #[cfg(not(target_arch = "x86_64"))]
    {
        0
    }
}

pub(super) fn files_ordered(out: &mut [usize; crate::vfs::MAX_FILES]) -> usize {
    #[cfg(target_arch = "x86_64")]
    let q = files_search_snap().0;
    let mut n = 0usize;
    for i in 0..crate::vfs::MAX_FILES {
        if !file_listed(i) {
            continue;
        }
        #[cfg(target_arch = "x86_64")]
        if !q.is_empty() && !bytes_contains_ci(crate::vfs::name_bytes(i), q) {
            continue;
        }
        out[n] = i;
        n += 1;
    }
    #[cfg(target_arch = "x86_64")]
    if FILES_SORT_SIZE.load(Ordering::Relaxed) && n > 1 {
        for i in 0..n {
            let mut best = i;
            let mut best_sz = crate::vfs::size_of(out[i]);
            for j in (i + 1)..n {
                let sz = crate::vfs::size_of(out[j]);
                if sz > best_sz {
                    best = j;
                    best_sz = sz;
                }
            }
            if best != i {
                out.swap(i, best);
            }
        }
    }
    n
}

#[cfg(target_arch = "x86_64")]
fn files_wheel(delta: i32) {
    let a = App::Files as usize;
    let mut order = [0usize; crate::vfs::MAX_FILES];
    let n = files_ordered(&mut order);
    let vis = ((files_rows_bottom(a) - 22) / file_row_h()).max(1) as usize;
    let max_top = n.saturating_sub(vis);
    let cur = FILES_TOP.load(Ordering::Relaxed) as i64;
    let next = (cur + delta as i64).clamp(0, max_top as i64) as usize;
    if next != FILES_TOP.swap(next, Ordering::Relaxed) {
        damage_files();
        DIRTY.store(true, Ordering::Relaxed);
    }
}

/// The i-th visible VFS file in current sort order, starting at `files_top()`.
fn file_at(row: usize) -> Option<usize> {
    let mut order = [0usize; crate::vfs::MAX_FILES];
    let n = files_ordered(&mut order);
    order[..n].get(files_top() + row).copied()
}

/// `n` ends in `suf` and has something before it.
fn ends_in(n: &[u8], suf: &[u8]) -> bool {
    n.len() > suf.len() && n.ends_with(suf)
}

/// A sidecar's own file: the name without its sidecar suffix, if it ends in one (SIDECARS).
fn sidecar_of(n: &[u8]) -> Option<&[u8]> {
    SIDECARS.iter().find(|&&x| ends_in(n, x)).map(|x| &n[..n.len() - x.len()])
}

fn file_named(n: &[u8]) -> Option<usize> {
    (0..crate::vfs::MAX_FILES).find(|&i| crate::vfs::is_used(i) && crate::vfs::name_bytes(i) == n)
}

/// Files lists slot i: it is used and is not a sidecar whose own file is there (the architect's rule, 22 Nov).
pub(super) fn file_listed(i: usize) -> bool {
    crate::vfs::is_used(i) && sidecar_of(crate::vfs::name_bytes(i)).map_or(true, |own| file_named(own).is_none())
}

/// A listed sidecar: its own file is gone, so it shows dimmed as "left over" (it can be deleted, never opened).
pub(super) fn file_left_over(i: usize) -> bool {
    sidecar_of(crate::vfs::name_bytes(i)).is_some()
}

/// Every used slot, hidden sidecars too: Files' "22 of 24 files used" (the architect's rule, 22 Nov).
pub(super) fn files_used() -> usize {
    (0..crate::vfs::MAX_FILES).filter(|&i| crate::vfs::is_used(i)).count()
}

/// Arrows, Enter and Delete go to Files: it has the focus, the Circle and the language list are closed, and the
/// shell is idle at an empty prompt (a command being typed keeps its keys).
fn files_keys() -> bool {
    files_focus() && shell_idle()
}

fn files_focus() -> bool {
    let s = st();
    !s.launcher && !s.lang_list && s.power == 0 && focused() == Some(App::Files as usize)
}

/// The body's last row: Files' status line and its slot count (y relative to the body).
pub(super) fn files_foot_y(a: usize) -> i32 {
    let (_, _, _, h) = win_rect(a);
    h - title_h() - 2 - 18
}

/// Files' Open and Delete buttons in the preview pane, relative to the body: Open only for a file that is not left
/// over; both only while a listed file is selected.
pub(super) fn files_buttons(a: usize) -> (Option<Rect>, Option<Rect>) {
    let s = st();
    let i = match s.files_sel {
        Some(i) if file_listed(i) => i,
        _ => return (None, None),
    };
    let (_, _, w, _) = win_rect(a);
    let pw = w - 2 - files_split(a) - 1;
    let by = if !s.touch && pw < 195 { 34 } else { 18 };
    let right = w - 2 - 10;
    let bh = if s.touch { 28 } else { 16 };
    let dw = paint::text_w(lang::t(lang::Msg::FilesDelete), 1) + 16;
    let del = (right - dw, by, dw, bh);
    if file_left_over(i) {
        return (None, Some(del));
    }
    let ow = paint::text_w(lang::t(lang::Msg::FilesOpen), 1) + 16;
    (Some((del.0 - 6 - ow, by, ow, bh)), Some(del))
}

fn files_select(i: usize) {
    let s = st();
    if s.files_sel != Some(i) {
        s.files_note = None;
        s.files_del = None;
    }
    s.files_sel = Some(i);
    crate::kprintln!("[desk] files: selected {}", console_name(crate::vfs::name_bytes(i)));
}

/// Up and Down move the selection through the listed files.
fn files_step(down: bool) {
    let s = st();
    let mut order = [0usize; crate::vfs::MAX_FILES];
    let n = files_ordered(&mut order);
    if n == 0 {
        return;
    }
    let at = s.files_sel.and_then(|c| order[..n].iter().position(|&i| i == c));
    let row = match at {
        None => 0,
        Some(r) if down => (r + 1).min(n - 1),
        Some(r) => r.saturating_sub(1),
    };
    #[cfg(target_arch = "x86_64")]
    {
        let a = App::Files as usize;
        let vis = ((files_rows_bottom(a) - 22) / file_row_h()).max(1) as usize;
        let mut top = FILES_TOP.load(Ordering::Relaxed).min(n.saturating_sub(1));
        if row < top {
            top = row;
        } else if row >= top + vis {
            top = row + 1 - vis;
        }
        FILES_TOP.store(top, Ordering::Relaxed);
    }
    files_select(order[row]);
    damage_files();
}

fn damage_files() {
    let a = App::Files as usize;
    if st().wins[a].open {
        damage(win_box(a));
    }
}

/// A file's name may go to the console (which feeds `report`) only under the test rig: fw_cfg
/// opt/afrisovera/names-serial on the PC, a build that is not a release on the phone (the architect, 22 Nov). Elsewhere
/// the console says "a file"; Files' own status line always shows the name.
fn names_on_console() -> bool {
    #[cfg(target_arch = "x86_64")]
    {
        crate::qemu::fw_cfg_file(b"opt/afrisovera/names-serial")
    }
    #[cfg(not(target_arch = "x86_64"))]
    {
        crate::uart::private_serial() // the private console's one switch (a debug build that is not a release)
    }
}

/// A name for the console: itself under the test rig, else "a file".
fn console_name(n: &[u8]) -> &str {
    if names_on_console() {
        core::str::from_utf8(n).unwrap_or("?")
    } else {
        "a file"
    }
}

/// A name as Files shows it in a sentence: itself when it is printable UTF-8, else each byte that is not printable
/// ASCII as \xNN (a name with a carriage return reads e\x0D.md). Returns the length written to `out`.
fn name_shown(n: &[u8], out: &mut [u8; 96]) -> usize {
    if name_printable(n) {
        let k = n.len().min(out.len());
        out[..k].copy_from_slice(&n[..k]);
        return k;
    }
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    let mut k = 0;
    for &b in n {
        if k + 4 > out.len() {
            break;
        }
        if (0x20..0x7F).contains(&b) {
            out[k] = b;
            k += 1;
        } else {
            out[k..k + 4].copy_from_slice(&[b'\\', b'x', HEX[(b >> 4) as usize], HEX[(b & 15) as usize]]);
            k += 4;
        }
    }
    k
}

/// Files' status line says `m`, its gap filled with `arg`; the console gets the same words, with "a file" for a name
/// outside the test rig.
fn files_say(m: lang::Msg, arg: &[u8]) {
    let s = st();
    let n = arg.len().min(s.files_arg.len());
    s.files_arg[..n].copy_from_slice(&arg[..n]);
    s.files_arg_n = n;
    s.files_note = Some(m);
    let named = matches!(
        m,
        lang::Msg::FilesDamaged | lang::Msg::FilesDeleteAsk | lang::Msg::FilesDeleted | lang::Msg::FilesSystem
    );
    let shown: &[u8] = if named && !names_on_console() { b"a file" } else { &arg[..n] };
    let mut l = Line::new();
    l.f(m, &[lang::Arg::S(shown)]);
    crate::kprintln!("[desk] files: {}", core::str::from_utf8(l.get()).unwrap_or("?"));
    damage_files();
}

/// A name Files may hand to an app: valid UTF-8 with no control byte (below 0x20, or 0x7F). The apps type the name
/// as keys, so 0x0D would act as Enter and 0x11 as Ctrl+Q (the architect, 22 Nov).
fn name_printable(n: &[u8]) -> bool {
    !n.is_empty() && n.iter().all(|&b| b >= 0x20 && b != 0x7F) && core::str::from_utf8(n).is_ok()
}

/// Files' Open (Enter, a double click, the Open button): the file's ending picks the app from OPEN_WITH, the record
/// takes its name and the shell's prompt takes the app's line, as a tile does. Nothing opens with a guess: every
/// refusal says why on Files' status line (OPEN_WITH_PLAN.md section 4), and nothing starts.
fn files_open(i: usize) {
    let s = st();
    s.files_del = None;
    if !file_listed(i) || file_left_over(i) {
        return; // a sidecar has no Open
    }
    let n = crate::vfs::name_bytes(i);
    if !name_printable(n) {
        return files_say(lang::Msg::FilesNameBad, b"");
    }
    let ending = match n.iter().rposition(|&b| b == b'.') {
        Some(d) if d > 0 && d + 1 < n.len() => &n[d..],
        _ => return files_say(lang::Msg::FilesNoEnding, b""),
    };
    let name = core::str::from_utf8(n).unwrap_or("");
    if ending == b".wasm" {
        if !crate::nia::bundled_ok(name) {
            return files_say(lang::Msg::FilesNotAvailable, n);
        }
        if crate::vfs::is_damaged(name) {
            return files_say(lang::Msg::FilesDamaged, n);
        }
        if circle_busy() {
            return files_say(lang::Msg::FilesBusy, b"");
        }
        if 4 + n.len() > 32 {
            return files_say(lang::Msg::FilesNameBad, b"");
        }
        open_clear();
        // SAFETY: mainline only; read when `WASM_LAUNCH` is taken.
        let cmd = unsafe { &mut *core::ptr::addr_of_mut!(WASM_CMD) };
        cmd.0 = [0; 32];
        cmd.0[..4].copy_from_slice(b"nia ");
        cmd.0[4..4 + n.len()].copy_from_slice(n);
        cmd.1 = 4 + n.len();
        LAUNCH.store(WASM_LAUNCH, Ordering::Relaxed);
        s.files_note = None;
        damage_files();
        if names_on_console() {
            crate::kprintln!("[desk] files: open {}", name);
        } else {
            crate::kprintln!("[desk] files: opened a bundled app");
        }
        return;
    }
    let app = match OPEN_WITH.iter().find(|r| r.0 == ending) {
        Some(r) => r.1,
        None => return files_say(lang::Msg::FilesNoApp, ending),
    };
    // SAFETY of the unwrap: name_printable checked the UTF-8.
    if crate::vfs::is_damaged(name) {
        return files_say(lang::Msg::FilesDamaged, n);
    }
    let k = match CIRCLE_APPS.iter().position(|c| c.0 == app) {
        Some(k) if crate::nia::bundled_ok(app) => k,
        Some(k) => return files_say(lang::Msg::FilesNotAvailable, CIRCLE_APPS[k].1),
        None => return files_say(lang::Msg::FilesNotAvailable, app.as_bytes()),
    };
    if circle_busy() {
        return files_say(lang::Msg::FilesBusy, b"");
    }
    // SAFETY: mainline only.
    let r = unsafe { &mut *core::ptr::addr_of_mut!(OPEN_REC) };
    let len = n.len().min(r.0.len());
    r.0 = [0; 24];
    r.0[..len].copy_from_slice(&n[..len]);
    r.1 = len;
    r.2 = k + 1;
    LAUNCH.store(k + 1, Ordering::Relaxed);
    s.files_note = None;
    damage_files();
    if names_on_console() {
        crate::kprintln!("[desk] files: open {} with {}", core::str::from_utf8(n).unwrap_or("?"), app);
    } else {
        crate::kprintln!("[desk] files: opened a file with {}", app);
    }
}

/// Files' Delete (the Delete key or button): a first press asks on the status line, a second on the same slot still
/// holding the same name deletes it and its sidecars in the same action (the architect's rule, 22 Nov). The system's
/// files are refused. Any name can be deleted, one with control bytes too (shown escaped); only opening checks names.
fn files_delete() {
    let s = st();
    let i = match s.files_sel {
        Some(i) if file_listed(i) => i,
        _ => return,
    };
    let n = crate::vfs::name_bytes(i);
    let mut keep = [0u8; 24];
    let len = n.len().min(keep.len());
    keep[..len].copy_from_slice(&n[..len]);
    let mut shown = [0u8; 96];
    let sl = name_shown(&keep[..len], &mut shown);
    if core::str::from_utf8(&keep[..len]).is_ok_and(crate::nia::is_system_file) {
        return files_say(lang::Msg::FilesSystem, &shown[..sl]);
    }
    if s.files_del != Some((i, keep, len)) {
        s.files_del = Some((i, keep, len));
        return files_say(lang::Msg::FilesDeleteAsk, &shown[..sl]);
    }
    s.files_del = None;
    crate::vfs::remove_at(i);
    #[cfg(target_arch = "x86_64")]
    crate::picha::preview_clear();
    let mut with = 0;
    for x in SIDECARS {
        let mut b = [0u8; 32];
        let m = len + x.len();
        if m <= b.len() {
            b[..len].copy_from_slice(&keep[..len]);
            b[len..m].copy_from_slice(x);
            if let Some(j) = file_named(&b[..m]) {
                if crate::vfs::remove_at(j) {
                    with += 1;
                    if names_on_console() {
                        crate::kprintln!("[desk] files: deleted {} with it", core::str::from_utf8(&b[..m]).unwrap_or("?"));
                    }
                }
            }
        }
    }
    if names_on_console() {
        crate::kprintln!("[desk] files: deleted {}", core::str::from_utf8(&keep[..len]).unwrap_or("?"));
    } else {
        crate::kprintln!("[desk] files: deleted a file and {} with it", with);
    }
    s.files_sel = None;
    files_say(lang::Msg::FilesDeleted, &shown[..sl]);
}

/// A Files row: 16 px for a pointer, 40 px for a finger (design review D2).
fn file_row_h() -> i32 {
    if st().touch {
        40
    } else {
        16
    }
}

fn files_split(a: usize) -> i32 {
    let (_, _, w, _) = win_rect(a);
    (w * 46 / 100).max(150)
}

/// Settings: the y of each interactive row in the body (profile, wallpaper, clock, motion, language, speed mode).
/// The language row is drawn first (top of Display) and speed mode sits at the foot of System so older rows keep
/// their exact y coordinates.
pub(super) fn settings_rows() -> [i32; 6] {
    [68, 117, 136, 156, 46, 255]
}
fn settings_seg_x(a: usize) -> i32 {
    let (_, _, w, _) = win_rect(a);
    let bw = w - 2;
    if settings_two_col(bw) {
        14 + settings_col_w(bw) - 128
    } else {
        w - 150
    }
}

fn pct(used: usize, total: usize) -> u8 {
    if total == 0 { 0 } else { ((used.min(total) * 100) / total) as u8 }
}

pub(super) fn live_ram_pct() -> u8 {
    #[cfg(target_arch = "x86_64")]
    let vmo = crate::proc::vmo_reserved_pages();
    #[cfg(not(target_arch = "x86_64"))]
    let vmo = crate::process::vmo_reserved_pages();
    pct(crate::frame::used_frames().saturating_add(vmo), crate::frame::total_frames())
        .max(pct(crate::heap::used(), crate::heap::arena()))
}

/// Deterministic `(ram_pct, peak_mode, zero_lag_health_pct)` snapshot for HiDPI System Monitor gauges.
pub(super) fn scheduler_health() -> (u8, bool, u8) {
    let s = st();
    let ram = live_ram_pct().max(s.adviser_sim_ram);
    let peak = s.perf_mode == PERF_PEAK;
    let zl = if s.adviser_slow_latched || SLOW_FRAME_STREAK.load(Ordering::Relaxed) >= 3 {
        let ms = if s.adviser_sim_ms > 16 { s.adviser_sim_ms as u32 } else { 24 };
        ((16 * 100) / ms).clamp(25, 85) as u8
    } else if s.adviser_parked {
        88
    } else {
        100
    };
    (ram, peak, zl)
}

#[inline(always)]
fn adviser_ram(s: &State) -> u8 {
    #[cfg(target_arch = "x86_64")]
    if s.adviser_sim_ram > 0 {
        return s.adviser_sim_ram;
    }
    s.adviser_ram_pct
}

#[cfg(target_arch = "x86_64")]
fn adviser_metrics(s: &State) -> (u8, u64) {
    if s.adviser_open {
        return (s.adviser_shown_ram, s.adviser_shown_ms as u64);
    }
    let ms = if s.adviser_sim_ms > 0 { s.adviser_sim_ms as u64 } else { (LAST_FRAME_US.load(Ordering::Relaxed) / 1000) as u64 };
    (adviser_ram(s), ms)
}

fn adviser_rect_geom() -> Rect {
    let sw = spine_w();
    let mut bw = W() - sw - 20;
    if bw < 240 { bw = 240; } else if bw > 420 { bw = 420; }
    let bh = 66;
    let bx = if lying() { sw + (W() - sw - bw) / 2 } else { (W() - bw - 12).max(sw + 8) };
    (bx, (H() - foot_h() - bh - 10).max(TOP + 4), bw, bh)
}

pub(super) fn adviser_rect() -> Option<Rect> {
    if !st().adviser_open {
        return None;
    }
    Some(adviser_rect_geom())
}

pub(super) fn adviser_btn(r: Rect, i: i32) -> Rect {
    let bw = (r.2 - 38) / 2;
    (r.0 + 14 + i * (bw + 10), r.1 + 38, bw, 20)
}

pub(super) fn adviser_box() -> Option<Rect> {
    match adviser_rect() {
        Some(r) => Some(paint::panel_box(r)),
        None => None,
    }
}

#[inline(never)]
fn adv_msg(s: &str) {
    crate::kprintln!("[desk] adviser: {}", s);
}

#[inline(never)]
fn adviser_damage() {
    if let Some(r) = adviser_box() {
        damage(r);
    }
}

fn adviser_hot(s: &State) -> bool {
    if adviser_ram(s) >= 75 {
        ADVISER_ARMED.store(true, Ordering::Relaxed);
        return true;
    }
    #[cfg(target_arch = "x86_64")]
    if s.adviser_sim_ms > 16 {
        ADVISER_ARMED.store(true, Ordering::Relaxed);
        return true;
    }
    SLOW_FRAME_STREAK.load(Ordering::Relaxed) >= 3
}

fn adviser_set_park(s: &mut State, park: bool) {
    let mut parked = 0u8;
    let mut cell = false;
    if park {
        let foc = focused();
        for a in 0..NWIN {
            if (foc != Some(a) || s.wins[a].min) && (s.wins[a].open || (a == App::Cell as usize && cell_owned())) {
                parked += 1;
                if a == App::Cell as usize {
                    cell = true;
                }
            }
        }
    }
    CELL_PARKED.store(cell, Ordering::Relaxed);
    s.adviser_parked = park;
    s.adviser_parked_apps = parked;
}

fn adviser_evaluate() -> bool {
    let s = st();
    let was_open = s.adviser_open;
    let was_ram = s.adviser_shown_ram;
    let was_ms = s.adviser_shown_ms;
    if adviser_hot(s) {
        if s.perf_mode != PERF_TOGETHER && !s.adviser_suppressed && !s.adviser_open {
            s.adviser_open = true;
            s.adviser_btn = 0;
            s.adviser_shown_ram = adviser_ram(s);
            let sim_ms = if cfg!(target_arch = "x86_64") { s.adviser_sim_ms } else { 0 };
            s.adviser_shown_ms = if sim_ms > 0 {
                sim_ms
            } else {
                (LAST_FRAME_US.load(Ordering::Relaxed) / 1000).min(u16::MAX as u32) as u16
            };
            if sim_ms > 16 || SLOW_FRAME_STREAK.load(Ordering::Relaxed) >= 3 {
                s.adviser_slow_latched = true;
            }
            adviser_damage();
            DIRTY.store(true, Ordering::Relaxed);
            adv_msg("prompt shown");
        }
    } else if s.adviser_open && !s.adviser_slow_latched {
        adviser_damage();
        s.adviser_open = false;
        DIRTY.store(true, Ordering::Relaxed);
    }
    s.adviser_open != was_open || (s.adviser_open && (s.adviser_shown_ram != was_ram || s.adviser_shown_ms != was_ms))
}

fn cell_is_parked() -> bool {
    CELL_PARKED.load(Ordering::Relaxed) && focused() != Some(App::Cell as usize)
}

fn adviser_key(k: u32) -> bool {
    let s = st();
    if !s.wifi_open && !s.cloud_open && focused() == Some(App::Settings as usize) {
        match k {
            KEY_DOWN => s.settings_speed_sel = true,
            KEY_UP if s.settings_speed_sel => s.settings_speed_sel = false,
            KEY_ENTER => {
                if s.settings_speed_sel { adviser_pick(2, true); } else { lang_list_open(); }
                return true;
            }
            _ => return false,
        }
        damage(win_box(App::Settings as usize));
        return true;
    }
    if s.adviser_open && !s.notes_open && !files_keys() && !cell_owned() {
        if k == KEY_LEFT || k == KEY_RIGHT {
            s.adviser_btn = (k == KEY_RIGHT) as u8;
            adviser_damage();
            return true;
        }
        if k == KEY_ENTER {
            adviser_pick(s.adviser_btn, false);
            return true;
        }
    }
    false
}

fn adviser_pick(mode: u8, from_settings: bool) {
    let s = st();
    let m = if mode > PERF_TOGETHER { if s.perf_mode == PERF_PEAK { PERF_TOGETHER } else { PERF_PEAK } } else { mode };
    adviser_damage();
    s.perf_mode = m;
    s.adviser_open = false;
    s.adviser_slow_latched = false;
    if s.wins[App::Settings as usize].open {
        damage(win_box(App::Settings as usize));
    }
    let peak = m == PERF_PEAK;
    adviser_set_park(s, peak);
    s.adviser_suppressed = !peak || adviser_hot(s);
    notify_msg(if peak { lang::Msg::SpeedPeak } else { lang::Msg::SpeedTogether });
    if peak {
        #[cfg(target_arch = "x86_64")]
        crate::kprintln!(
            "[desk] adviser: peak speed (parked {} idle, 0 killed{})",
            s.adviser_parked_apps as u64,
            if from_settings { ", via settings" } else { "" }
        );
        #[cfg(not(target_arch = "x86_64"))]
        {
            let _ = from_settings;
            adv_msg("peak speed");
        }
    } else {
        adv_msg("run all together (override active)");
    }
    DIRTY.store(true, Ordering::Relaxed);
}

#[cfg(target_arch = "x86_64")]
fn adviser_status_str(s: &State) -> &'static str {
    if s.adviser_open {
        "prompt"
    } else if s.adviser_parked {
        "parked"
    } else if s.perf_mode == PERF_TOGETHER && s.adviser_suppressed {
        "override"
    } else {
        "calm"
    }
}

#[cfg(target_arch = "x86_64")]
fn adviser_mode_str(s: &State) -> &'static str {
    if s.perf_mode == PERF_PEAK { "peak" } else { "together" }
}

#[cfg(target_arch = "x86_64")]
#[inline(never)]
fn pr_rect(tag: &str, r: Rect) {
    crate::kprint!("{}{} {} {} {}", tag, r.0, r.1, r.2, r.3);
}

#[cfg(target_arch = "x86_64")]
fn arg_u(it: &mut core::str::SplitWhitespace<'_>, hi: u32) -> u32 {
    match it.next() { Some(s) => s.parse::<u32>().unwrap_or(0).min(hi), None => 0 }
}

#[cfg(target_arch = "x86_64")]
#[inline(never)]
fn adviser_cmd(arg: &str, it: &mut core::str::SplitWhitespace<'_>) {
    let s = st();
    s.adviser_ram_pct = live_ram_pct();
    if arg.is_empty() || arg == "status" {
        let (ram, ms) = adviser_metrics(s);
        crate::kprintln!(
            "[desk] adviser: status {}; mode {}; ram {}%; last {} ms; parked {}; suppressed {}",
            adviser_status_str(s),
            adviser_mode_str(s),
            ram as u64,
            ms,
            s.adviser_parked_apps as u64,
            if s.adviser_suppressed { "on" } else { "off" }
        );
        return;
    }
    if arg == "probe" {
        let (sx, sy, sw, _) = win_rect(App::Settings as usize);
        if let Some(r) = adviser_rect() {
            pr_rect("[desk] adviser probe: banner ", r);
            pr_rect("; peak ", adviser_btn(r, 0));
            pr_rect("; together ", adviser_btn(r, 1));
        } else {
            crate::kprint!("[desk] adviser probe: banner none");
        }
        pr_rect("; settings_chip ", (sx + sw - 181, sy + title_h() + 256, 166, 16));
        pr_rect("; lang_chip ", lang_chip_box());
        crate::kprintln!("");
        return;
    }
    let before = snap();
    match arg {
        "sim" => {
            let ram_v = arg_u(it, 100) as u8;
            let ms_v = arg_u(it, 9999) as u16;
            s.adviser_sim_ram = ram_v;
            s.adviser_sim_ms = ms_v;
            if ms_v > 0 {
                LAST_FRAME_US.store((ms_v as u32) * 1000, Ordering::Relaxed);
                if ms_v > 16 {
                    ADVISER_ARMED.store(true, Ordering::Relaxed);
                }
                SLOW_FRAME_STREAK.store(if ms_v > 16 { 3 } else { 0 }, Ordering::Relaxed);
            } else {
                SLOW_FRAME_STREAK.store(0, Ordering::Relaxed);
            }
            if ram_v < 75 && ms_v <= 16 {
                s.adviser_slow_latched = false;
            }
            adviser_evaluate();
            if s.adviser_open {
                s.adviser_shown_ram = ram_v;
                s.adviser_shown_ms = if ms_v > 0 {
                    ms_v
                } else {
                    (LAST_FRAME_US.load(Ordering::Relaxed) / 1000).min(u16::MAX as u32) as u16
                };
            }
            let (eram, ems) = adviser_metrics(s);
            crate::kprintln!(
                "[desk] adviser: sim ram {}% frame {} ms; status {}; mode {}",
                eram as u64, ems, adviser_status_str(s), adviser_mode_str(s)
            );
        }
        "pick" => match it.next() {
            Some("peak") => adviser_pick(PERF_PEAK, false),
            Some("together") => adviser_pick(PERF_TOGETHER, false),
            _ => return,
        },
        "reset" => {
            adviser_damage();
            s.adviser_sim_ram = 0;
            s.adviser_sim_ms = 0;
            s.adviser_open = false;
            s.adviser_slow_latched = false;
            s.adviser_suppressed = false;
            s.adviser_btn = 0;
            s.adviser_shown_ram = 0;
            s.adviser_shown_ms = 0;
            s.settings_speed_sel = false;
            s.perf_mode = PERF_PEAK;
            adviser_set_park(s, false);
            ADVISER_ARMED.store(false, Ordering::Relaxed);
            SLOW_FRAME_STREAK.store(0, Ordering::Relaxed);
            DIRTY.store(true, Ordering::Relaxed);
            adv_msg("reset (status calm, mode peak)");
        }
        _ => return,
    }
    if s.shown {
        settle(before);
        crate::canvas::flush();
    }
}

// ---------------------------------------------------------------------------------------
// The frame.
// ---------------------------------------------------------------------------------------
/// The time the desktop draws and checks, pinned while `desk verify` runs: its settle and its full redraw then
/// read one instant, so a minute or a second that turns between them is not a damage error. (uptime ticks, RTC)
static mut PINNED: Option<(u64, u64)> = None;
/// The uptime ticks the desktop uses (pinned during `desk verify`).
pub(super) fn now_ticks() -> u64 {
    // SAFETY: mainline only.
    match unsafe { PINNED } {
        Some((t, _)) => t,
        None => crate::sched::ticks(),
    }
}
fn clock_secs() -> u64 {
    // SAFETY: mainline only.
    if let Some((_, c)) = unsafe { PINNED } {
        return c;
    }
    rtc_secs()
}
fn rtc_secs() -> u64 {
    #[cfg(target_arch = "aarch64")]
    {
        crate::board::read_rtc_secs()
    }
    #[cfg(not(target_arch = "aarch64"))]
    {
        crate::cmos::epoch()
    }
}

// ---------------------------------------------------------------------------------------
// Entry points.
// ---------------------------------------------------------------------------------------

/// `gui`: put the desktop on screen.
pub fn show() {
    fb::set_console(false);
    let s = st();
    s.shown = true;
    SHOWN.store(true, Ordering::Relaxed);
    // drop events queued while hidden
    EV_HEAD.store(EV_TAIL.load(Ordering::Acquire), Ordering::Release);
    if !s.welcomed {
        s.welcomed = true;
        apply_saved_lang();
        notify_msg(lang::Msg::NoteWelcome);
    }
    paint::draw();
}

/// `clear`: the text console comes back.
pub fn hide() {
    finish_motion();
    wifi_wipe();
    #[cfg(target_arch = "x86_64")]
    {
        KAZI_TYPING.store(false, Ordering::Relaxed);
        FILES_SEARCH_ACTIVE.store(false, Ordering::Relaxed);
    }
    st().wifi_show_pass = false;
    st().wifi_open = false;
    touch_wifi(st());
    st().cloud_open = false;
    st().cloud_setup_open = false;
    touch_cloud(st());
    st().shown = false;
    st().drag = None;
    SHOWN.store(false, Ordering::Relaxed);
}

/// Called by the shell before it sleeps: drain input events, redraw when something changed.
pub fn idle() {
    if !SHOWN.load(Ordering::Relaxed) {
        return;
    }
    let before = snap();
    let mut moved: Option<(i32, i32)> = None;
    TERM_MUTE.store(true, Ordering::Relaxed);
    loop {
        let h = EV_HEAD.load(Ordering::Relaxed);
        if h == EV_TAIL.load(Ordering::Acquire) {
            break;
        }
        let v = EVQ[h].load(Ordering::Relaxed);
        EV_HEAD.store((h + 1) % RING, Ordering::Release);
        // SAFETY: mainline only. Any input releases `desk motion hold` (the clock runs on).
        unsafe { HOLD = 0 };
        let (kind, x, y) = (v >> 28, ((v >> 14) & 0x3FFF) as i32, (v & 0x3FFF) as i32);
        if kind == EV_MOVE {
            moved = Some((x, y)); // consecutive moves collapse into the last
            continue;
        }
        if let Some((mx, my)) = moved.take() {
            pointer_move(mx, my);
        }
        match kind {
            EV_DOWN => down(x, y),
            EV_UP => {
                pointer_move(x, y);
                up();
            }
            EV_KEY => key(x as u32),
            _ => {}
        }
    }
    if let Some((mx, my)) = moved {
        pointer_move(mx, my);
    }
    later_step();
    TERM_MUTE.store(false, Ordering::Relaxed);
    cell_watch();
    // Wi-Fi GUI passphrase/IP input runs BEFORE settle(before) so typed chars draw on the same frame
    if wifi_typing() {
        while let Some(c) = crate::uart::getc() {
            let s = st();
            if s.wifi_diag_edit {
                match c {
                    b'\r' | b'\n' => {
                        WIFI_DIAG_SEND_REQ.store(true, Ordering::Relaxed);
                        s.wifi_msg = "Sending hardware report to PC";
                        touch_wifi(s);
                        damage(win_box(App::Settings as usize));
                        DIRTY.store(true, Ordering::Relaxed);
                        break;
                    }
                    0x1B => {
                        s.wifi_diag_edit = false;
                        s.wifi_msg = "Cancelled";
                        touch_wifi(s);
                        damage(win_box(App::Settings as usize));
                        DIRTY.store(true, Ordering::Relaxed);
                        break;
                    }
                    0x08 | 0x7F => {
                        if s.wifi_diag_ip_n > 0 {
                            s.wifi_diag_ip_n -= 1;
                            s.wifi_diag_ip[s.wifi_diag_ip_n] = 0;
                            touch_wifi(s);
                            damage(win_box(App::Settings as usize));
                            DIRTY.store(true, Ordering::Relaxed);
                        }
                    }
                    b'0'..=b'9' | b'.' | b':' => {
                        if s.wifi_diag_ip_n < 21 {
                            s.wifi_diag_ip[s.wifi_diag_ip_n] = c;
                            s.wifi_diag_ip_n += 1;
                            touch_wifi(s);
                            damage(win_box(App::Settings as usize));
                            DIRTY.store(true, Ordering::Relaxed);
                        }
                    }
                    _ => {}
                }
                continue;
            }
            match c {
                b'\r' | b'\n' => {
                    WIFI_CONN_REQ.store(true, Ordering::Relaxed);
                    s.wifi_msg = "Connecting to Wi-Fi";
                    touch_wifi(s);
                    damage(win_box(App::Settings as usize));
                    DIRTY.store(true, Ordering::Relaxed);
                    break;
                }
                0x1B => {
                    wifi_wipe();
                    s.wifi_show_pass = false;
                    s.wifi_sel = None;
                    s.wifi_msg = "Cancelled";
                    touch_wifi(s);
                    damage(win_box(App::Settings as usize));
                    DIRTY.store(true, Ordering::Relaxed);
                    break;
                }
                0x08 | 0x7F => {
                    if s.wifi_pass_n > 0 {
                        s.wifi_pass_n -= 1;
                        s.wifi_pass[s.wifi_pass_n] = 0;
                        touch_wifi(s);
                        damage(win_box(App::Settings as usize));
                        DIRTY.store(true, Ordering::Relaxed);
                    }
                }
                0x20..=0x7E => {
                    if s.wifi_pass_n < s.wifi_pass.len() {
                        s.wifi_pass[s.wifi_pass_n] = c;
                        s.wifi_pass_n += 1;
                        touch_wifi(s);
                        damage(win_box(App::Settings as usize));
                        DIRTY.store(true, Ordering::Relaxed);
                    }
                }
                _ => {}
            }
        }
    }
    #[cfg(target_arch = "x86_64")]
    if studio_typing() {
        while let Some(c) = crate::uart::getc() {
            crate::studio::push_key(c);
            damage(paint::panel_box(studio_box()));
            DIRTY.store(true, Ordering::Relaxed);
        }
    }
    #[cfg(target_arch = "x86_64")]
    if kazi_typing() {
        while let Some(c) = pop_hid_byte() {
            let s = st();
            match c {
                b'\r' | b'\n' => {
                    kazi_submit_draft(s);
                    DIRTY.store(true, Ordering::Relaxed);
                    break;
                }
                0x1B => {
                    KAZI_TYPING.store(false, Ordering::Relaxed);
                    touch_kazi(s);
                    DIRTY.store(true, Ordering::Relaxed);
                    break;
                }
                _ => {
                    // SAFETY: mainline single-core UI access only.
                    let changed = unsafe {
                        let d = &mut *core::ptr::addr_of_mut!(KAZI_DRAFT);
                        push_edit_line_byte(&mut d.0, &mut d.1, TASK_LEN, c)
                    };
                    if changed {
                        touch_kazi(s);
                        DIRTY.store(true, Ordering::Relaxed);
                    }
                }
            }
        }
    }
    #[cfg(target_arch = "x86_64")]
    if files_search_typing() {
        while let Some(c) = pop_hid_byte() {
            match c {
                b'\r' | b'\n' => {
                    FILES_SEARCH_ACTIVE.store(false, Ordering::Relaxed);
                    damage_files();
                    DIRTY.store(true, Ordering::Relaxed);
                    break;
                }
                0x1B => {
                    // SAFETY: mainline single-core UI access only.
                    unsafe { (*core::ptr::addr_of_mut!(FILES_SEARCH)) = ([0; 24], 0) };
                    FILES_TOP.store(0, Ordering::Relaxed);
                    FILES_SEARCH_GEN.fetch_add(1, Ordering::Relaxed);
                    FILES_SEARCH_ACTIVE.store(false, Ordering::Relaxed);
                    damage_files();
                    DIRTY.store(true, Ordering::Relaxed);
                    break;
                }
                _ => {
                    // SAFETY: mainline single-core UI access only.
                    let changed = unsafe {
                        let q = &mut *core::ptr::addr_of_mut!(FILES_SEARCH);
                        push_edit_line_byte(&mut q.0, &mut q.1, 24, c)
                    };
                    if changed {
                        FILES_TOP.store(0, Ordering::Relaxed);
                        FILES_SEARCH_GEN.fetch_add(1, Ordering::Relaxed);
                        damage_files();
                        DIRTY.store(true, Ordering::Relaxed);
                    }
                }
            }
        }
    }
    #[cfg(target_arch = "x86_64")]
    if !kazi_typing() && !files_search_typing() {
        while pop_hid_byte().is_some() {}
    }
    settle(before);
    // Flush status updates such as "Scanning networks" or "Connecting to Wi-Fi" before running blocking I/O.
    crate::canvas::flush();
    #[cfg(target_arch = "x86_64")]
    {
        if !st().kazi_open {
            KAZI_TYPING.store(false, Ordering::Relaxed);
        }
        if !files_focus() {
            FILES_SEARCH_ACTIVE.store(false, Ordering::Relaxed);
        }
    }
    #[cfg(target_arch = "x86_64")]
    crate::afrirec::tick_capture();
    WALK.store(st().launcher, Ordering::Relaxed);
    FILES_FOCUS.store(files_focus(), Ordering::Relaxed);
    WIFI_TYPING.store(wifi_typing(), Ordering::Relaxed);
    #[cfg(target_arch = "x86_64")]
    STUDIO_TYPING.store(studio_typing(), Ordering::Relaxed);
    TERM_FOCUSED.store(!st().launcher && focused() == Some(App::Terminal as usize), Ordering::Relaxed);
    let term_w = st().wins[App::Terminal as usize];
    TERM_OPEN.store(!st().launcher && term_w.open && !term_w.min, Ordering::Relaxed);
    CELL_FOCUSED.store(!st().launcher && focused() == Some(App::Cell as usize), Ordering::Relaxed);
    #[cfg(target_arch = "x86_64")]
    {
        let now_t = crate::sched::ticks();
        let prev_scan = LAST_WIFI_SCAN_POLL.load(Ordering::Relaxed);
        if now_t.wrapping_sub(prev_scan) >= 8 {
            LAST_WIFI_SCAN_POLL.store(now_t, Ordering::Relaxed);
            if let Some(running) = crate::wifinet::gui_scan_poll() {
                wifi_refresh();
                let s = st();
                s.wifi_msg = if running {
                    if s.wifi_n > 0 { "Scanning live, click any network" } else { "Scanning Wi-Fi live" }
                } else if !wifi_ready() {
                    wifi_last_step()
                } else if s.wifi_n == 0 {
                    "No networks found"
                } else {
                    "Pick a network"
                };
                touch_wifi(s);
                if s.wins[App::Settings as usize].open {
                    damage(win_box(App::Settings as usize));
                }
                redraw_now();
            }
        }
        let prev = LAST_WIFI_POLL.load(Ordering::Relaxed);
        if now_t.wrapping_sub(prev) >= 25 {
            LAST_WIFI_POLL.store(now_t, Ordering::Relaxed);
            if let Some((msg, _)) = crate::wifinet::poll_gui_notice() {
                notify(msg);
                let s = st();
                s.wifi_msg = msg;
                touch_wifi(s);
                if s.wins[App::Settings as usize].open {
                    damage(win_box(App::Settings as usize));
                }
                redraw_now();
            }
        }
    }
    if WIFI_SCAN_REQ.swap(false, Ordering::Relaxed) {
        #[cfg(target_arch = "x86_64")]
        let started = crate::wifinet::gui_scan_start();
        #[cfg(not(target_arch = "x86_64"))]
        let started = false;
        wifi_refresh();
        let s = st();
        s.wifi_msg = if !wifi_ready() {
            wifi_last_step()
        } else if started {
            "Scanning Wi-Fi live"
        } else if s.wifi_n == 0 {
            "Scan busy, wait a moment"
        } else {
            "Pick a network"
        };
        touch_wifi(s);
        damage(win_box(App::Settings as usize));
        redraw_now();
        crate::canvas::flush();
    }
    if WIFI_CONN_REQ.swap(false, Ordering::Relaxed) {
        let s = st();
        let res = if let Some(idx) = s.wifi_sel.filter(|&i| i < s.wifi_n) {
            let mut ssid_buf = [0u8; 32];
            let slen = s.wifi_ssids[idx].1.min(32);
            ssid_buf[..slen].copy_from_slice(&s.wifi_ssids[idx].0[..slen]);
            let n = s.wifi_pass_n;
            #[cfg(target_arch = "x86_64")]
            let res = crate::wifinet::gui_connect(&ssid_buf[..slen], &mut s.wifi_pass[..n]);
            #[cfg(not(target_arch = "x86_64"))]
            let res = "Not supported";
            let _ = (ssid_buf, n);
            wifi_wipe();
            s.wifi_show_pass = false;
            s.wifi_msg = res;
            res
        } else {
            wifi_wipe();
            s.wifi_show_pass = false;
            s.wifi_msg = "Pick a network first";
            s.wifi_msg
        };
        touch_wifi(s);
        damage(win_box(App::Settings as usize));
        redraw_now();
        crate::canvas::flush();
        #[cfg(target_arch = "x86_64")]
        if res == "Connected! Launching Dira Browser" && crate::virtio::dhcp_ip() != [0; 4] {
            notify("Wi-Fi connected: internet ready");
            launch_dira_live();
        }
        let _ = res;
    }
    if WIFI_SAVE_REQ.swap(false, Ordering::Relaxed) {
        #[cfg(target_arch = "x86_64")]
        let res = crate::report::gui_save_usb();
        #[cfg(not(target_arch = "x86_64"))]
        let res = "Not supported";
        let s = st();
        s.wifi_msg = res;
        touch_wifi(s);
        damage(win_box(App::Settings as usize));
        redraw_now();
        crate::canvas::flush();
        if res.starts_with("Saved ") {
            notify(res);
        }
    }
    if WIFI_DIAG_SEND_REQ.swap(false, Ordering::Relaxed) {
        let s = st();
        let n = s.wifi_diag_ip_n.min(24);
        let mut ip_buf = [0u8; 24];
        ip_buf[..n].copy_from_slice(&s.wifi_diag_ip[..n]);
        let ip_str = core::str::from_utf8(&ip_buf[..n]).unwrap_or("");
        #[cfg(target_arch = "x86_64")]
        let res = crate::report::gui_send_lan(ip_str);
        #[cfg(not(target_arch = "x86_64"))]
        let res = {
            let _ = ip_str;
            "Not supported"
        };
        let s = st();
        s.wifi_msg = res;
        touch_wifi(s);
        damage(win_box(App::Settings as usize));
        redraw_now();
        crate::canvas::flush();
        if res.starts_with("Sent ") {
            notify(res);
        }
    }
    // the copy to the screen happens here, in mainline, never in the timer interrupt
    crate::canvas::flush();
    plan_step();
}

/// The canvas changed size (`screen ui N`): keep every window's lintel on the screen and
/// redraw (afriui.md section 13).
pub fn relayout() {
    finish_motion();
    let s = st();
    for a in 0..NWIN {
        let w = &mut s.wins[a];
        if w.open {
            w.w = w.w.min(W() - SPINE_P - 8);
            w.h = w.h.min(H() - TOP - 8);
            w.x = w.x.clamp(SPINE_P - (w.w - 48), W() - 48);
            w.y = w.y.clamp(TOP, H() - TITLE_P);
        }
    }
    s.drag = None;
    redraw_now();
}

/// After a batch of input: find the damaged boxes (the snapshot taken before it, the changes
/// that mark themselves) and draw them, or the whole desktop.
fn settle(before: Snap) {
    let s = st();
    let mut want = DIRTY.swap(false, Ordering::Relaxed);
    // an app tile is bright only while the shell is free (section 32): redraw the Circle when that changes. Here, not
    // in idle, so `desk verify` (a command: the shell is busy) settles the dim tile before it compares
    let busy = circle_busy();
    if WAS_BUSY.swap(busy, Ordering::Relaxed) != busy && s.launcher {
        if ntile() > NTILES {
            damage(paint::panel_box(launcher_box()));
        }
        damage(grow(circle_info_box(), 4));
        want = true;
    }
    if TERM_DIRTY.load(Ordering::Relaxed) {
        term_apply();
    }
    if TERM_DIRTY.swap(false, Ordering::Relaxed) && s.wins[App::Terminal as usize].open && !s.wins[App::Terminal as usize].min {
        damage(win_box(App::Terminal as usize)); // new shell text
        want = true;
    }
    let moving = motion_tick();
    want |= moving;
    let t = now_ticks();
    if s.toast_until != 0 && t >= s.toast_until {
        s.toast_until = 0;
        want = true; // the toast's box, from the snapshots
    }
    if t / 100 != LAST_CHECK.swap(t / 100, Ordering::Relaxed) {
        // once a second: what changes with time alone
        let minute = clock_secs() / 60;
        if minute != s.last_minute {
            // the clock at the Spine's foot or the bar's end. Only here is last_minute set, with the damage that
            // redraws it: paint used to set it whenever it drew the bar, even under a clip that left the clock
            // out, and then the new minute never reached the screen
            damage(clock_box());
            s.last_minute = minute;
            want = true;
        }
        // the uptime line in About and Settings and under the Circle
        for a in [App::Settings as usize, App::About as usize] {
            if s.wins[a].open && !s.wins[a].min && !s.touch {
                damage(paint::uptime_box(a));
                want = true;
            } else if s.wins[a].open && !s.wins[a].min {
                damage(win_box(a));
                want = true;
            }
        }
        if s.launcher {
            damage(uptime_row());
            want = true;
        }
        // the network: the Spine's glyph, Settings and the Circle show it
        let net = (crate::virtio::net_present(), crate::virtio::dhcp_ip(), wifi_present(), wifi_ready());
        // SAFETY: mainline only.
        if unsafe { core::mem::replace(&mut *core::ptr::addr_of_mut!(LAST_NET), Some(net)) } != Some(net) {
            damage(dock_box());
            for a in [App::Settings as usize] {
                if s.wins[a].open && !s.wins[a].min {
                    damage(win_box(a));
                }
            }
            if s.launcher {
                damage(grow(circle_info_box(), 4));
            }
            want = true;
        }
        s.adviser_ram_pct = live_ram_pct();
        if adviser_evaluate() {
            want = true;
        }
    }
    let after = snap();
    if want && before != after && !diff(&before, &after) {
        FULL.store(true, Ordering::Relaxed);
    }
    let t0 = crate::timer::cycles();
    frame(want);
    if moving {
        let us = crate::timer::cycles().wrapping_sub(t0) * 1_000_000 / crate::timer::hz().max(1);
        // SAFETY: mainline only.
        unsafe { MOTION_US = (MOTION_US.0.max(us), MOTION_US.1 + 1) };
    }
}

fn redraw_now() {
    // SAFETY: mainline only.
    unsafe { NDMG_USED = 0 };
    FULL.store(false, Ordering::Relaxed);
    DIRTY.store(false, Ordering::Relaxed);
    WALK.store(st().launcher, Ordering::Relaxed);
    FILES_FOCUS.store(files_focus(), Ordering::Relaxed);
    if st().shown {
        paint::draw();
    }
}

/// `desk ...`: every desktop action as a shell command (section 6).
pub fn command(rest: &str) {
    let mut it = rest.split_whitespace();
    let verb = it.next().unwrap_or("list");
    let arg = it.next().unwrap_or("");
    let num_arg = |s: Option<&str>| s.and_then(|v| v.parse::<i32>().ok());
    // every desk command releases a hold, and all but tap and drag (input, as a click would be)
    // show a running motion's final frame first, so a script sees only final frames
    // SAFETY: mainline only.
    unsafe { HOLD = 0 };
    if verb != "tap" && verb != "drag" && verb != "motion" {
        finish_motion();
    }
    let s = st();
    match verb {
        "open" | "close" | "min" | "focus" => match App::from(arg) {
            Some(a) => {
                let a = a as usize;
                match verb {
                    "open" | "focus" => {
                        let was = s.wins[a].open;
                        open(a);
                        log(if was { b"focus " } else { b"open " }, a);
                    }
                    "close" => {
                        if s.wins[a].open {
                            if close_or_ask(a) {
                                log(b"close ", a);
                            }
                        } else {
                            crate::kprintln!("[desk] {} is not open", APPS[a].id());
                        }
                    }
                    _ => {
                        if s.wins[a].open && !s.wins[a].min {
                            minimise(a);
                            log(b"minimise ", a);
                        } else {
                            crate::kprintln!("[desk] {} is not on screen", APPS[a].id());
                        }
                    }
                }
            }
            None => crate::kprintln!("desk: no app '{}'. Apps: files terminal settings about", arg),
        },
        "notes" => {
            if arg == "clear" {
                clear_notes(s);
                damage(paint::panel_box(notes_box()));
                damage(dock_box());
                crate::kprintln!("[desk] notes cleared");
            } else if arg == "status" {
                let cr = notes_clear_rect();
                crate::kprintln!(
                    "[desk] notes: kept={} unread={} cap={} clear_xy={},{}",
                    s.nnotes.min(NNOTE),
                    s.unread,
                    NNOTE,
                    cr.0 + cr.2 / 2,
                    cr.1 + cr.3 / 2
                );
                return;
            } else {
                // the bell's list, as a click on the bell (scripts and screenshots: its place
                // depends on the screen's height)
                s.notes_open = !s.notes_open;
                s.launcher = false;
                if s.notes_open {
                    s.unread = 0;
                    crate::kprintln!("[desk] notifications open");
                } else {
                    crate::kprintln!("[desk] notifications closed");
                }
            }
        }
        "hover" => match (num_arg(Some(arg)), num_arg(it.next())) {
            (Some(x), Some(y)) => {
                let before = snap();
                let (hx, hy) = (x.clamp(0, W() - 1), y.clamp(0, H() - 1));
                pointer_move(hx, hy);
                settle(before);
                crate::canvas::mark();
                crate::canvas::flush();
                return;
            }
            _ => crate::kprintln!("desk: hover <x> <y>"),
        },
        "cursor" => {
            let name = match crate::canvas::cursor_kind() {
                1 => "resize-h",
                2 => "resize-v",
                3 => "resize-diag",
                _ => "arrow",
            };
            crate::kprintln!("[desk] cursor={} copy_pixels={}", name, crate::canvas::copy_pixels());
            return;
        }
        "cell" => {
            // afriui.md section 24: the verbs that change only cells draw their own partial frame and return
            let tail = rest.trim_start().strip_prefix("cell").unwrap_or("").trim_start();
            let tail = tail.strip_prefix(arg).unwrap_or(tail);
            if !cell_command(arg, tail) {
                return;
            }
        }
        "verify" => {
            // `desk verify circle`: the Circle opened first, in the same command (a suite typing on a keyboard
            // cannot type while the Circle is open: the walk takes its Enter)
            if arg == "circle" && !s.launcher {
                let before = snap(); // as the key does: what the Circle's opening changes is damaged (the bar's tile)
                open_circle();
                settle(before);
                crate::kprintln!("[desk] launcher open");
            }
            // the rows as the partial frames left them, against a full redraw (section 15). The time is pinned
            // from the settle to the full redraw, so both draw the same clock, uptime and toast; and the
            // once-a-second check runs at once, so what turned since the last one is damaged first
            let ch = crate::canvas::height();
            // SAFETY: mainline only; unpinned below.
            unsafe { PINNED = Some((crate::sched::ticks(), rtc_secs())) };
            LAST_CHECK.store(u64::MAX, Ordering::Relaxed);
            settle(snap());
            // SAFETY: mainline only.
            let rows = unsafe { &mut *core::ptr::addr_of_mut!(ROWS) };
            row_hashes(rows);
            paint::draw();
            // SAFETY: as above.
            unsafe { PINNED = None };
            // SAFETY: mainline only.
            let now = unsafe { &mut *core::ptr::addr_of_mut!(ROWS_NOW) };
            row_hashes(now);
            let differ = (0..ch).filter(|&y| now[y] != rows[y]).count();
            // the first rows that differ, so a miss can be found
            let mut first = [usize::MAX; 4];
            for (k, y) in (0..ch).filter(|&y| now[y] != rows[y]).take(4).enumerate() {
                first[k] = y;
            }
            // SAFETY: scalar read.
            let parts = unsafe { paint::PART_US.2 };
            crate::kprintln!("[desk] verify: {} of {} rows differ after a full redraw ({} partial frame(s) drawn before it)", differ, ch, parts);
            if differ > 0 {
                let mut l = Line::new();
                for &y in first.iter().filter(|&&y| y != usize::MAX) {
                    l.s(b" ").u(y as u64);
                }
                crate::kprintln!("[desk] verify: the first rows that differ:{}", core::str::from_utf8(l.get()).unwrap_or(""));
            }
            return;
        }
        "term" => {
            // afriui.md section 28: the Terminal's scrollback from the shell (serial, the suite)
            match arg {
                "up" => term_page(true),
                "down" => term_page(false),
                "bottom" => {
                    TVIEW.store(0, Ordering::Relaxed);
                    TERM_DIRTY.store(true, Ordering::Relaxed);
                }
                "wheel" => term_wheel(num_arg(it.next()).unwrap_or(-1)),
                "status" | "" => {}
                _ => {
                    crate::kprintln!("desk: term up|down|bottom|wheel <notches>|status");
                    return;
                }
            }
            term_apply();
            let v = TVIEW.load(Ordering::Relaxed);
            // the line in the window's top row, found as the window finds its lines (desk log lines left out)
            let rows = term_rows();
            let (mut k, mut seen, mut top_k) = (v, 0, None);
            while seen < rows && k < TL {
                if !term_line(k).starts_with(b"[desk]") {
                    top_k = Some(k);
                    seen += 1;
                }
                k += 1;
            }
            let mut first = [0u8; 40];
            let top = top_k.map(term_line).unwrap_or(&[]);
            let n = top.len().min(40);
            first[..n].copy_from_slice(&top[..n]);
            crate::kprintln!(
                "[desk] term: {} lines kept, {} rows shown, view {} line(s) back; top row: {}",
                // SAFETY: a scalar read in mainline.
                unsafe { TLINES },
                rows,
                v,
                core::str::from_utf8(&first[..n]).unwrap_or("?")
            );
            DIRTY.store(true, Ordering::Relaxed);
        }
        "trialmark" => {
            // the test rig only (fw_cfg opt/afrisovera/trial-short, never on a real PC): show or clear the trial mark
            // without a trial, and probe it. A person can never hide the mark: on a real PC this does nothing.
            #[cfg(target_arch = "x86_64")]
            if crate::qemu::fw_cfg_file(b"opt/afrisovera/trial-short") {
                if arg == "probe" {
                    match paint::trial_box() {
                        Some((x, y, w, h)) => {
                            let (px, py) = (paint::u(x + w / 2), paint::u(y + 3));
                            let cw = crate::canvas::width();
                            let pbuf = crate::canvas::pixels();
                            // SAFETY: (px, py) is inside the canvas: the mark's box is on the screen.
                            let c = if crate::canvas::ready() {
                                (unsafe { *pbuf.add(py as usize * cw + px as usize) }) & 0xFF_FF_FF
                            } else {
                                0
                            };
                            let (_, fy, _, fh) = free_space();
                            crate::kprintln!(
                                "[desk] trial mark: at {} {} {}x{}, colour {:06X} at {} {}; free space ends at {}",
                                x, y, w, h, c, px, py, fy + fh
                            );
                        }
                        None => crate::kprintln!("[desk] trial mark: none"),
                    }
                    return;
                }
                if arg == "tap" {
                    // a person's tap on the mark's middle, through the same path a click takes (the hit test)
                    match paint::trial_box() {
                        Some((x, y, w, h)) => {
                            down(x + w / 2, y + h / 2);
                            up();
                        }
                        None => crate::kprintln!("[desk] trial mark: none to tap"),
                    }
                    return;
                }
                if arg == "strip" {
                    let before = paint::trial_box();
                    TRIAL_STRIP_TEST.store(true, Ordering::Relaxed);
                    if let Some(b) = before {
                        damage(b);
                    }
                    FULL.store(true, Ordering::Relaxed); // the free space changed: the next frame is whole, as in set_trial
                    DIRTY.store(true, Ordering::Relaxed);
                    crate::kprintln!("[desk] trial mark: the strip forced (test rig)");
                    return;
                }
                let v = arg.parse::<u32>().unwrap_or(0);
                set_trial(v);
                if v == 0 {
                    crate::kprintln!("[desk] trial mark: cleared");
                } else {
                    crate::kprintln!("[desk] trial mark: version {}", v);
                }
                return;
            }
            crate::kprintln!("desk: trialmark is for the test rig only");
            return;
        }
        "sysinfo" => {
            // what About and Settings say about this machine, as they draw it, with the numbers behind it
            let arch = lang::t(if cfg!(target_arch = "aarch64") { lang::Msg::AboutArm } else { lang::Msg::AboutPc });
            let mut set = Line::new();
            set.f(lang::Msg::SetCores, &[lang::Arg::G(crate::cores_found() as u64), lang::Arg::Mem(crate::ram_mib())]);
            let mut dev = Line::new();
            dev.f(lang::Msg::AboutDeviceIs, &[lang::Arg::S(arch), lang::Arg::G(crate::cores_found() as u64)]);
            let mut mem = Line::new();
            mem.f(lang::Msg::AboutMemoryIs, &[lang::Arg::Mem(crate::ram_mib()), lang::Arg::G(0)]);
            crate::kprintln!("[desk] sysinfo: {} core(s), {} MiB", crate::cores_found(), crate::ram_mib());
            crate::kprintln!("[desk] sysinfo: Settings: {}", core::str::from_utf8(set.get()).unwrap_or("?"));
            crate::kprintln!("[desk] sysinfo: About: {}", core::str::from_utf8(dev.get()).unwrap_or("?"));
            crate::kprintln!("[desk] sysinfo: About: {}", core::str::from_utf8(mem.get()).unwrap_or("?"));
            return;
        }
        "power" => {
            // the power panel from the shell (serial, the suite): open, off or restart (the confirm), cancel, yes
            match arg {
                "" | "menu" => s.power = 1,
                "off" => s.power = 2,
                "restart" => s.power = 3,
                "cancel" => s.power = 0,
                "yes" if s.power == 2 => power_go(false),
                "yes" if s.power == 3 => power_go(true),
                "yes" => {
                    crate::kprintln!("[desk] power: nothing to confirm (desk power off|restart first)");
                    return;
                }
                _ => {
                    crate::kprintln!("desk: power [menu|off|restart|cancel|yes]");
                    return;
                }
            }
            s.notes_open = false;
            crate::kprintln!("[desk] power: {}", ["closed", "menu", "shut down now?", "restart now?"][s.power as usize]);
        }
        "shot" => {
            let arg_tail = rest.trim_start().strip_prefix("shot").unwrap_or("").trim();
            shot_cmd(arg_tail);
        }
        "tasks" => {
            let arg_tail = rest.trim_start().strip_prefix("tasks").unwrap_or("").trim();
            tasks_cmd(arg_tail);
        }
        "shape" => match arg {
            // SHAPING_PLAN.md C1: Arabic joined and right to left
            "sample" => {
                // Arabic with lam-alef, a Latin name and Arabic-Indic digits in one notice (43 of its 44 bytes)
                let msg = "\u{627}\u{644}\u{633}\u{644}\u{627}\u{645} \u{639}\u{644}\u{64A}\u{643}\u{645} AfriSovera \u{662}\u{660}\u{662}\u{666}";
                notify(msg);
                crate::kprintln!("[desk] shape sample: a notice with {} characters in {} bytes", msg.chars().count(), msg.len());
                // and Hindi (C3): "namaste" with a conjunct, a reph and a pre-base matra (38 of 44 bytes)
                let hi = "\u{0928}\u{092E}\u{0938}\u{094D}\u{0924}\u{0947} \u{0915}\u{093F} \u{0930}\u{094D}\u{0915} OS";
                notify(hi);
                crate::kprintln!("[desk] shape sample hindi: a notice with {} characters in {} bytes", hi.chars().count(), hi.len());
            }
            "probe" => {
                if !s.shown {
                    crate::kprintln!("[desk] shape probe: the desk is not showing");
                } else {
                    paint::shape_probe();
                }
                return;
            }
            "hex" | "prose" => {
                // shape any UTF-8 given in hex (up to 256 bytes) and print its visual order: `hex` as an identity
                // string (the embeddings and overrides dropped), `prose` with every control working (C2b)
                let mut b = [0u8; 256];
                let n = unhex(rest.split_whitespace().nth(2).unwrap_or(""), &mut b);
                let kind = if arg == "prose" { paint::shape::Text::Prose } else { paint::shape::Text::Identity };
                paint::shape_report(&b[..n], kind);
                return;
            }
            _ => {
                crate::kprintln!("[desk] shape: desk shape sample|probe|hex <utf-8 in hex>|prose <utf-8 in hex>");
                return;
            }
        },
        "look" => {
            // afriui.md section 30: the corners, the shadows, the see-through panels, the run cache, and the probe
            use paint::look::{self, Corners};
            let on = it.next().unwrap_or("");
            match arg {
                "hard" => look::set_corners(Corners::Hard),
                "cut" => look::set_corners(Corners::Cut),
                "round" => look::set_corners(Corners::Round),
                "shadow" if on == "soft" || on == "hard" => look::set_soft(on == "soft"),
                "glass" if on == "on" || on == "off" => look::set_glass(on == "on"),
                "runs" if on == "on" || on == "off" => paint::RUN_ON.store(on == "on", Ordering::Relaxed),
                "flat" => {
                    look::set_corners(Corners::Hard);
                    look::set_soft(false);
                    look::set_glass(false);
                }
                "premium" => {
                    look::set_corners(Corners::Cut);
                    look::set_soft(true);
                    look::set_glass(true);
                }
                "probe" => {
                    if s.shown {
                        paint::look_probe();
                    } else {
                        crate::kprintln!("[desk] look probe: the desk is not showing");
                    }
                    return;
                }
                "" => {}
                _ => {
                    crate::kprintln!("desk: look hard|cut|round, look shadow soft|hard, look glass on|off, look runs on|off, look flat|premium|probe");
                    return;
                }
            }
            log_look();
            if arg.is_empty() {
                return;
            }
        }
        "font" => match arg {
            // afriui.md section 26: the outline face (the default) or the bitmap face, and the probe
            "outline" | "vector" | "bitmap" => {
                paint::VECTOR.store(arg != "bitmap", Ordering::Relaxed);
                crate::kprintln!("[desk] font: {}", if arg == "bitmap" { "bitmap (the Sovereign face)" } else { "outline (AfriSovera Sans)" });
            }
            "sample" => {
                // a notice in the languages the face is for, from inside the kernel: the shell's line editor takes
                // ASCII only today, so these letters cannot be typed on the serial line yet
                let msg = "Akwaaba! \u{25B} \u{254} \u{14B} \u{1EB9} \u{1ECD} \u{1E63} \u{181} \u{257} \u{199} \u{1B4}";
                notify(msg);
                crate::kprintln!("[desk] font sample: a notice with {} characters in {} bytes", msg.chars().count(), msg.len());
                // and the capitals (the languages engineer's question, 13 Nov)
                let caps = "Capitals: \u{190} \u{186} \u{181} \u{18A} \u{198} \u{1B3} \u{14A}";
                notify(caps);
                crate::kprintln!("[desk] font sample: a notice with {} characters in {} bytes", caps.chars().count(), caps.len());
            }
            "probe" => {
                if !s.shown {
                    crate::kprintln!("[desk] font probe: the desk is not showing");
                } else {
                    paint::font_probe();
                }
                return;
            }
            _ => {
                let on = paint::VECTOR.load(Ordering::Relaxed);
                crate::kprintln!("[desk] font: {} (desk font outline|bitmap|probe|sample)", if on { "outline" } else { "bitmap" });
                return;
            }
        },
        "perf" => {
            // how long the desktop takes on this machine (the 2012 laptop target, afriui.md 8)
            // SAFETY: scalar reads.
            let (dl, dw) = unsafe { paint::DRAW_US };
            // SAFETY: scalar reads.
            let (pl, pw, pn) = unsafe { paint::PART_US };
            let (cl, cw, n, rows) = crate::canvas::copy_perf();
            // SAFETY: scalar reads.
            let (mw, mn) = unsafe { MOTION_US };
            crate::kprintln!("[desk] perf: the slowest motion frame {} us over {} motion frame(s)", mw, mn);
            crate::kprintln!(
                "[desk] perf: {}x{} at UI scale {}x; draw {} us (worst {} us) over {} frame(s); partial {} us (worst {} us) over {} frame(s); copy to the screen {} us (worst {} us) over {} copies, the last {} row(s)",
                W(), H(), crate::canvas::scale(), dl, dw, s.frames - pn, pl, pw, pn, cl, cw, n, rows
            );
            return;
        }
        #[cfg(target_arch = "x86_64")]
        "adviser" => {
            adviser_cmd(arg, &mut it);
            return;
        }
        "cloud" => {
            let sub = it.next().unwrap_or("");
            let before = snap();
            match arg {
                "open" => {
                    let set = App::Settings as usize;
                    open(set);
                    finish_motion();
                    s.wifi_open = false;
                    s.cloud_open = true;
                    cloud_sync_peers(s);
                    touch_cloud(s);
                    damage(win_box(set));
                    settle(before);
                    crate::kprintln!("[desk] cloud: panel open");
                }
                "close" => {
                    s.cloud_open = false;
                    touch_cloud(s);
                    damage(win_box(App::Settings as usize));
                    settle(before);
                    crate::kprintln!("[desk] cloud: panel closed");
                }
                "on" | "off" => {
                    s.cloud_enabled = arg == "on";
                    cloud_sync_peers(s);
                    touch_cloud(s);
                    damage(win_box(App::Settings as usize));
                    settle(before);
                    crate::kprintln!("[desk] cloud: mode {}", arg);
                }
                "ai" if matches!(sub, "on" | "off") => {
                    s.cloud_ai_worker = sub == "on";
                    touch_cloud(s);
                    damage(win_box(App::Settings as usize));
                    settle(before);
                    crate::kprintln!("[desk] cloud: ai worker {}", sub);
                }
                "setup" => {
                    let set = App::Settings as usize;
                    open(set);
                    finish_motion();
                    s.wifi_open = false;
                    cloud_setup_open(s);
                    damage(win_box(set));
                    settle(before);
                    crate::kprintln!("[desk] cloud: setup state={}", s.cloud_setup_state);
                }
                "confirm" => {
                    cloud_setup_confirm(s);
                    damage(win_box(App::Settings as usize));
                    settle(before);
                    crate::kprintln!("[desk] cloud: confirm state={}", s.cloud_setup_state);
                }
                "cancel" => {
                    s.cloud_setup_open = false;
                    s.cloud_setup_state = 0;
                    touch_cloud(s);
                    damage(win_box(App::Settings as usize));
                    settle(before);
                    crate::kprintln!("[desk] cloud: setup canceled");
                }
                "rollback" => {
                    cloud_setup_rollback(s);
                    damage(win_box(App::Settings as usize));
                    settle(before);
                    crate::kprintln!("[desk] cloud: rollback state={}", s.cloud_setup_state);
                }
                "probe" => {
                    let set = App::Settings as usize;
                    let (wx, wy, ww, _) = win_rect(set);
                    let bw = ww - 2;
                    let bx = wx + 1;
                    let by = wy + title_h() + 1;
                    let tr = cloud_trigger_rect(bw, running_app_name().is_some());
                    let (_, _, lw, lh) = lang_chip_box();
                    crate::kprintln!(
                        "[desk] cloud probe: panel {}; trigger {} {} {} {}; back {} {} {} {}; enable {} {} {} {}; ai {} {} {} {}; lang {} {} {} {}",
                        if s.cloud_open { "open" } else { "closed" },
                        bx + tr.0, by + tr.1, tr.2, tr.3,
                        bx + bw - 86, by + 8, 72, 18,
                        bx + bw - 50, by + 63, 36, 16,
                        bx + bw - 50, by + 154, 36, 16,
                        lang_chip_box().0, lang_chip_box().1, lw, lh
                    );
                }
                "" | "status" => {
                    cloud_sync_peers(s);
                    crate::kprintln!(
                        "[desk] cloud: panel {}; mode {}; ai {}; peers {}; host {}; wall {}; link {}",
                        if s.cloud_open { "open" } else { "closed" },
                        if s.cloud_enabled { "on" } else { "off" },
                        if s.cloud_ai_worker { "on" } else { "off" },
                        s.cloud_peers,
                        if cloud_host_active() { "on" } else { "off" },
                        if cloud_wall_active() { "on" } else { "off" },
                        if cloud_link_active() { "on" } else { "off" }
                    );
                    crate::kprintln!(
                        "[desk] cloud cluster: sync {}; ai_active {}; ai_jobs {}; paired_peers {}",
                        if cloud_sync_active() { "on" } else { "off" },
                        if cloud_ai_worker_active() { "on" } else { "off" },
                        cloud_ai_jobs(),
                        cloud_paired_peers()
                    );
                }
                _ => crate::kprintln!("desk: cloud [open|close|on|off|ai on|ai off|probe|status]"),
            }
            return;
        }
        // the Spine's layout as a suite reads it: upright or lying, narrow, how many app tiles show, the right group
        "bar" => crate::kprintln!(
            "[desk] bar: {}, {} app tile(s), the right group from x {}",
            if !lying() {
                "upright"
            } else if bar_narrow() {
                "lying, narrow"
            } else {
                "lying"
            },
            dock_shown(),
            bar_right_x()
        ),
        // the Circle's once-a-second uptime line, redrawn now as the tick does: how many layers its box drew (only the
        // Circle: nothing under the opaque strip may show for an instant), then `desk verify` checks the pixels
        "tick" => {
            if !s.launcher {
                crate::kprintln!("desk: tick needs the Circle open (desk launcher)");
            } else {
                paint::draw_damage(&[uptime_row()]);
                // SAFETY: mainline only.
                let n = unsafe { paint::LAST_LAYERS };
                crate::kprintln!("[desk] tick: the Circle's uptime line drew {} layer(s){}", n, if n == 1 { ", the Circle only" } else { "" });
            }
        }
        "select" => {
            // select a file in Files by name (scripts and screenshots, whatever the layout)
            match (0..crate::vfs::MAX_FILES).find(|&i| crate::vfs::is_used(i) && crate::vfs::name_of(i) == arg) {
                Some(i) if file_listed(i) => files_select(i),
                Some(_) => crate::kprintln!("desk: '{}' is not listed (a sidecar of a file that is there)", arg),
                None => crate::kprintln!("desk: no file '{}'", arg),
            }
        }
        // Files as a person sees it: the listed names (left over marked), and the slot count with hidden files
        "files" => {
            #[cfg(target_arch = "x86_64")]
            if arg == "search" {
                let raw = it.next().unwrap_or("");
                let q = if raw == "clear" { "" } else { raw };
                let b = q.as_bytes();
                let n = b.len().min(24);
                // SAFETY: mainline single-core UI access only.
                unsafe {
                    let sbuf = &mut *core::ptr::addr_of_mut!(FILES_SEARCH);
                    sbuf.0 = [0; 24];
                    sbuf.0[..n].copy_from_slice(&b[..n]);
                    sbuf.1 = n;
                }
                FILES_TOP.store(0, Ordering::Relaxed);
                FILES_SEARCH_ACTIVE.store(false, Ordering::Relaxed);
                FILES_SEARCH_GEN.fetch_add(1, Ordering::Relaxed);
                let mut order = [0usize; crate::vfs::MAX_FILES];
                let matches = files_ordered(&mut order);
                damage_files();
                crate::kprintln!("[desk] files: search={} ({} match)", if n == 0 { "clear" } else { q }, matches);
                return;
            }
            let mut l = Line::new();
            for i in (0..crate::vfs::MAX_FILES).filter(|&i| file_listed(i)) {
                l.s(b" ").s(crate::vfs::name_of(i).as_bytes());
                if file_left_over(i) {
                    l.s(b"(left-over)");
                }
            }
            crate::kprintln!(
                "[desk] files:{}; {} listed, {} of {} files used",
                core::str::from_utf8(l.get()).unwrap_or("?"),
                (0..crate::vfs::MAX_FILES).filter(|&i| file_listed(i)).count(),
                files_used(),
                crate::vfs::MAX_FILES
            );
        }
        "open-file" => match s.files_sel {
            Some(i) => files_open(i),
            None => crate::kprintln!("desk: no file selected"),
        },
        // section 33's suite: press a window's part where a person would, through the same press, move and release
        // as the pointer (so the hit tests are tested at every scale): max, min, close, title, title2 (a double
        // click), grip, right or bottom, with an optional drag of dx dy
        "press" => match (App::from(arg), it.next()) {
            (Some(a), Some(part)) if s.wins[a as usize].open => {
                let a = a as usize;
                let (x, y, w, h) = win_rect(a);
                let (cl, mn) = title_buttons(a);
                let mid = |r: Rect| (r.0 + r.2 / 2, r.1 + r.3 / 2);
                let at = match part {
                    "max" => max_button(a).map(mid),
                    "min" => Some(mid(mn)),
                    "close" => Some(mid(cl)),
                    "title" | "title2" => Some((x + 40, y + 12)),
                    "grip" => Some((x + w - 3, y + h - 3)),
                    "right" => Some((x + w - 2, y + h / 2)),
                    "bottom" => Some((x + w / 2, y + h - 2)),
                    "left" => Some((x + 2, y + h / 2)),
                    "top" => Some((x + w / 2, y + 1)),
                    _ => None,
                };
                match at {
                    Some((px, py)) => {
                        down(px, py);
                        if part == "title2" {
                            up();
                            down(px, py);
                        }
                        if let (Some(dx), Some(dy)) = (num_arg(it.next()), num_arg(it.next())) {
                            pointer_move(px + dx / 2, py + dy / 2);
                            pointer_move(px + dx, py + dy);
                        }
                        up();
                    }
                    None => crate::kprintln!("desk: press <app> max|min|close|title|title2|grip|right|bottom [dx dy]"),
                }
            }
            _ => crate::kprintln!("desk: press <open app> max|min|close|title|title2|grip|right|bottom [dx dy]"),
        },
        // section 33: fill the space, a half, or the normal place, as the buttons and Super keys do
        "max" | "restore" => match App::from(arg) {
            Some(a) if s.wins[a as usize].open => {
                set_fit(a as usize, if verb == "max" { Fit::Max } else { Fit::Normal });
            }
            _ => crate::kprintln!("desk: max|restore <open app>"),
        },
        "snap" => match (arg, it.next().and_then(App::from)) {
            ("left" | "right", Some(a)) if s.wins[a as usize].open => {
                set_fit(a as usize, if arg == "left" { Fit::Left } else { Fit::Right });
            }
            _ => crate::kprintln!("desk: snap left|right <open app>"),
        },
        "move" => match (App::from(arg), num_arg(it.next()), num_arg(it.next())) {
            (Some(a), Some(dx), Some(dy)) if s.wins[a as usize].open => {
                let a = a as usize;
                move_by(a, dx, dy);
                let w = s.wins[a];
                crate::kprintln!("[desk] moved {} to {},{}", APPS[a].id(), w.x, w.y);
            }
            _ => crate::kprintln!("desk: move <open app> <dx> <dy>"),
        },
        "motion" => match arg {
            "on" | "off" => {
                set_motion(arg == "on");
                crate::kprintln!("[desk] motion {}", arg);
            }
            "hold" => {
                // test only: start a motion and stop its frame clock at a step (1 or 2)
                let step = num_arg(it.next()).unwrap_or(0);
                let what = it.next().unwrap_or("");
                if !(1..=2).contains(&step) || !(what == "circle" || App::from(what).is_some()) || !s.motion {
                    crate::kprintln!("desk: motion hold <1|2> <app|circle> (test only; motion must be on)");
                    return;
                }
                finish_motion();
                if what == "circle" {
                    s.notes_open = false;
                    open_circle();
                    crate::kprintln!("[desk] launcher open");
                } else if let Some(a) = App::from(what) {
                    let a = a as usize;
                    if s.wins[a].open && !s.wins[a].min {
                        minimise(a); // so it appears again, and unfolds
                    }
                    let was = s.wins[a].open;
                    open(a);
                    log(if was { b"focus " } else { b"open " }, a);
                }
                // SAFETY: mainline only.
                unsafe { HOLD = step as u8 };
                crate::kprintln!("[desk] motion: {} held at {}/3", if what == "circle" { "grow circle" } else { "unfold window" }, step);
            }
            _ => {
                run_out_motion();
                // SAFETY: mainline only; copies.
                let (n, logs) = unsafe { (MOTIONS, MLOG) };
                crate::kprintln!("[desk] motion {}; {} motion(s) run", if s.motion { "on" } else { "off" }, n);
                // each recorded motion: its frames' ticks (0 = skipped), and whether it was cut short
                for (k, m) in logs.iter().enumerate() {
                    let Some(m) = m else { continue };
                    let mut l = Line::new();
                    match m.what {
                        Motion::Unfold(a) => l.s(b"unfold ").s(APPS[a].id().as_bytes()),
                        Motion::Grow => l.s(b"grow circle"),
                    };
                    l.s(b" ticks");
                    for &t in m.ticks.iter() {
                        l.s(b" ").u(t);
                    }
                    if m.early {
                        l.s(b" early");
                    }
                    crate::kprintln!("[desk] motion {}: {}", if k == 0 { "last" } else { "before" }, core::str::from_utf8(l.get()).unwrap_or("?"));
                }
            }
        },
        "next" => key(KEY_ALT_TAB),
        "launcher" => key(KEY_SUPER),
        "key" => match arg {
            "super" => key(KEY_SUPER),
            "alt-tab" => key(KEY_ALT_TAB),
            "alt-f4" => key(KEY_ALT_F4),
            "esc" => key(KEY_ESC),
            "super-left" => key(KEY_SUPER_LEFT),
            "super-right" => key(KEY_SUPER_RIGHT),
            "super-up" => key(KEY_SUPER_UP),
            "super-down" => key(KEY_SUPER_DOWN),
            "up" => key(KEY_UP),
            "down" => key(KEY_DOWN),
            "left" => key(KEY_LEFT),
            "right" => key(KEY_RIGHT),
            "enter" => key(KEY_ENTER),
            "delete" => key(KEY_DELETE),
            "super-1" | "super-2" | "super-3" | "super-4" => key(KEY_SUPER_1 + (arg.as_bytes()[6] - b'1') as u32),
            _ => crate::kprintln!("desk: keys are super alt-tab alt-f4 esc super-left super-right super-up super-down up down left right enter delete super-1..4"),
        },
        "circle" => {
            // the Circle's tiles, in the walk's order (section 32)
            let mut l = Line::new();
            for i in 0..ntile() {
                if i > 0 {
                    l.s(b" ");
                }
                l.s(tile_id(i).as_bytes());
            }
            crate::kprintln!(
                "[desk] circle: {} tiles: {}; app tiles {}",
                ntile(),
                core::str::from_utf8(l.get()).unwrap_or("?"),
                if circle_busy() { "dim (the shell is busy)" } else { "ready" }
            );
        }
        "later" => match (num_arg(Some(arg)), it.next(), it.next()) {
            // a suite's step for when the shell is waiting again (a tile tapped while the shell is at its prompt,
            // or while a command waits for a key): `desk later <ms> tile <id>`, one at a time
            (Some(ms), Some("tile"), Some(id)) if (0..ntile()).any(|i| tile_id(i) == id) => {
                let i = (0..ntile()).position(|i| tile_id(i) == id).unwrap_or(0);
                // SAFETY: mainline only.
                unsafe { LATER = (ms_now() + ms.max(0) as u64, i + 1) };
                crate::kprintln!("[desk] later: tile {} in {} ms", id, ms);
            }
            // a key pressed once the shell waits (Files' Enter and Delete: while a command runs, an Open is refused)
            (Some(ms), Some("key"), Some(k)) if matches!(k, "enter" | "delete" | "up" | "down") => {
                let code = match k {
                    "enter" => KEY_ENTER,
                    "delete" => KEY_DELETE,
                    "up" => KEY_UP,
                    _ => KEY_DOWN,
                };
                // SAFETY: mainline only.
                unsafe { LATER = (ms_now() + ms.max(0) as u64, LATER_KEY + code as usize) };
                crate::kprintln!("[desk] later: key {} in {} ms", k, ms);
            }
            _ => crate::kprintln!("desk: later <ms> tile <id> (ids from desk circle), or later <ms> key enter|delete|up|down"),
        },
        "tap" => match (num_arg(Some(arg)), num_arg(it.next())) {
            (Some(x), Some(y)) => {
                down(x.clamp(0, W() - 1), y.clamp(0, H() - 1));
                up();
            }
            _ => crate::kprintln!("desk: tap <x> <y>"),
        },
        "drag" => match (num_arg(Some(arg)), num_arg(it.next()), num_arg(it.next()), num_arg(it.next())) {
            (Some(x), Some(y), Some(dx), Some(dy)) => {
                down(x, y);
                pointer_move((x + dx).clamp(0, W() - 1), (y + dy).clamp(0, H() - 1));
                up();
            }
            _ => crate::kprintln!("desk: drag <x> <y> <dx> <dy>"),
        },
        "mode" => match arg {
            "touch" => set_touch(true),
            "pointer" => set_touch(false),
            _ => crate::kprintln!("[desk] input profile: {}", if s.touch { "touch" } else { "pointer" }),
        },
        "lang" => match arg {
            // the desk's language (LANGUAGES_PLAN.md): `desk lang`, `desk lang check`, `desk lang <code>`
            "" => {
                let l = lang::current();
                let (n, draft, checked, english) = lang::counts(l);
                crate::kprintln!(
                    "[desk] lang: {} ({}), {} strings, {} drafts, {} checked, {} in English",
                    l.code(), l.own_name(), n, draft, checked, english
                );
            }
            "selftest" => {
                // the filler can never be steered by its arguments (the architect's condition 2, 13 Nov)
                let (mut ok, mut all) = (0u32, 0u32);
                let mut case = |what: &str, got: &[u8], want: &[u8]| {
                    all += 1;
                    if got == want {
                        ok += 1;
                    } else {
                        crate::kprintln!("[desk] lang selftest: FAIL {}: got {:?}", what, core::str::from_utf8(got).unwrap_or("?"));
                    }
                };
                let fill = |t: &[u8], args: &[lang::Arg]| {
                    let mut l = Line::new();
                    lang::fill_text(t, args, &mut |b: &[u8]| {
                        l.s(b);
                    });
                    l
                };
                case("a file name holding {0} prints as itself", fill(b"{0} bytes", &[lang::Arg::S(b"a{0}b{1}.txt")]).get(), b"a{0}b{1}.txt bytes");
                case("a gap past the arguments draws nothing", fill(b"{0}-{1}-{9}", &[lang::Arg::N(5)]).get(), b"5--");
                case("a lone or unmatched brace is literal", fill(b"a{b{9 }{x}{", &[lang::Arg::N(1)]).get(), b"a{b{9 }{x}{");
                case("two digits are not a gap", fill(b"{12}", &[lang::Arg::N(7)]).get(), b"{12}");
                case("the largest number", fill(b"{0}", &[lang::Arg::N(u64::MAX)]).get(), b"18446744073709551615");
                // stage 5: the counted gap, grouping and memory, the English way
                case("a counted gap fills like a gap", fill(b"{0#} cores", &[lang::Arg::N(3)]).get(), b"3 cores");
                case("a half-made counted gap is literal", fill(b"{0#", &[lang::Arg::N(3)]).get(), b"{0#");
                case("a count is grouped by three", fill(b"{0}", &[lang::Arg::G(1234567)]).get(), b"1,234,567");
                case("a short count is not grouped", fill(b"{0}", &[lang::Arg::G(999)]).get(), b"999");
                case("the largest count", fill(b"{0}", &[lang::Arg::G(u64::MAX)]).get(), b"18,446,744,073,709,551,615");
                case("memory under 1 GiB is MiB", fill(b"{0}", &[lang::Arg::Mem(512)]).get(), b"512 MiB");
                case("memory in GiB with one decimal", fill(b"{0}", &[lang::Arg::Mem(3891)]).get(), b"3.8 GiB");
                case("a whole GiB has no decimal", fill(b"{0}", &[lang::Arg::Mem(16384)]).get(), b"16 GiB");
                case("the largest memory", fill(b"{0}", &[lang::Arg::Mem(u64::MAX)]).get(), b"1,801,439,850,948,198.3 GiB");
                let long = [b'x'; 300];
                let over = fill(b"<{0}>", &[lang::Arg::S(&long)]);
                all += 1;
                if over.get().len() == LINE_MAX && over.get()[0] == b'<' {
                    ok += 1;
                } else {
                    crate::kprintln!("[desk] lang selftest: FAIL an argument past the line's end stops at {} bytes", LINE_MAX);
                }
                // a safety word in a language that is not checked draws the English
                for &l in lang::LANGS.iter() {
                    for &m in lang::SAFETY.iter() {
                        all += 1;
                        let (_, d, _, _) = lang::counts(l);
                        if l == lang::Lang::En || lang::text_in(l, m) == lang::text_in(lang::Lang::En, m) || d == 0 {
                            ok += 1;
                        } else {
                            crate::kprintln!("[desk] lang selftest: FAIL a safety word in {} is drawn from a draft", l.code());
                        }
                    }
                }
                // stage 7: the coverage rule `desk lang check` applies, on planted strings (the architect: a planted
                // broken cluster must fail it): a lone vowel sign is a broken cluster, a private-use character has no
                // glyph, and plain words are whole
                for (what, text, want) in [
                    ("a lone Devanagari vowel sign is a broken cluster", "\u{093F}", (0usize, 1usize)),
                    ("a private-use character has no glyph", "\u{E000}", (1, 0)),
                    ("a desk word draws whole", "Settings", (0, 0)),
                    ("a Hindi word draws whole", "\u{0939}\u{093F}\u{0928}\u{094D}\u{0926}\u{0940}", (0, 0)),
                ] {
                    all += 1;
                    let got = paint::shape::coverage(text.as_bytes());
                    if got == want {
                        ok += 1;
                    } else {
                        crate::kprintln!("[desk] lang selftest: FAIL {}: coverage {:?}", what, got);
                    }
                }
                // stage 6: the drop-down's rows and a pick by code come only from LANGS, which never holds the test
                // language (the architect's rule 2); `desk lang qps` is its only way in
                all += 1;
                if !lang::LANGS.contains(&lang::Lang::Qps) && lang::Lang::from_code("qps").is_none()
                    && lang::Lang::Qps.next() == lang::Lang::En
                {
                    ok += 1;
                } else {
                    crate::kprintln!("[desk] lang selftest: FAIL the language list could offer the test language qps");
                }
                crate::kprintln!("[desk] lang selftest: {}/{} checks held", ok, all);
            }
            "check" => {
                let mut bad = 0usize;
                lang::check(&mut |code, id, why| {
                    bad += 1;
                    crate::kprintln!("[desk] lang check: {} {}: {}", code, id, why);
                });
                crate::kprintln!("[desk] lang check: {} language(s), {} ids, {} problem(s)", lang::LANGS.len(), lang::COUNT, bad);
            }
            "list" => lang_list_open(),
            "close" => lang_list_close(),
            "pick" => match it.next().and_then(lang::Lang::from_code) {
                Some(l) => {
                    if !st().lang_list {
                        lang_list_open();
                    }
                    lang_pick(lang::LANGS.iter().position(|&o| o == l).unwrap_or(0));
                }
                None => crate::kprintln!("desk: lang pick <code>; codes: {}", lang::codes()),
            },
            "fit" if it.clone().next() == Some("qps") => {
                // the test language, a third longer than English: where the desk is tight (not a failure)
                let mut tight = 0usize;
                paint::fit_report(lang::Lang::Qps, &mut |id, w, room| {
                    tight += 1;
                    crate::kprintln!("[desk] lang fit qps: {}: {} px in {} px", id, w, room);
                });
                crate::kprintln!("[desk] lang fit qps: {} place(s) too tight for a third more text (a note, not a failure)", tight);
            }
            "qps" => set_lang(lang::Lang::Qps),
            "fit" => {
                let mut bad = 0usize;
                for &l in lang::LANGS.iter() {
                    paint::fit_report(l, &mut |id, w, room| {
                        bad += 1;
                        crate::kprintln!("[desk] lang fit: {} {}: {} px in {} px", l.code(), id, w, room);
                    });
                }
                crate::kprintln!("[desk] lang fit: {} language(s), {} too wide", lang::LANGS.len(), bad);
            }
            code => match lang::Lang::from_code(code) {
                Some(l) => set_lang(l),
                None => crate::kprintln!("desk: lang [check|fit|<code>]; codes: {}", lang::codes()),
            },
        },
        "clock" => match arg {
            // stage 5b: `desk clock` reports, `desk clock 24|12` chooses (and saves) like the Settings switch
            "" => report_clock(),
            "24" | "12" => {
                st().clock24 = arg == "24";
                save_clock(arg == "24");
                FULL.store(true, Ordering::Relaxed);
                DIRTY.store(true, Ordering::Relaxed);
                report_clock();
            }
            _ => crate::kprintln!("desk: clock [24|12]"),
        },
        "locale" => match arg {
            // stage 5: each language's numbers, plural forms and clock words, graded against CLDR by desk-locale
            "probe" => {
                for &l in lang::LANGS.iter() {
                    let mut line = Line::new();
                    line.s(b"plural");
                    for n in [0u64, 1, 2, 3, 5, 11, 21, 101, 1000000] {
                        line.s(b" ").u(n).s(b"=").s(locale::plural(l, n).name().as_bytes());
                    }
                    // three parts: one Line holds 128 bytes, a whole probe line is longer
                    let mut two = Line::new();
                    two.s(b"; group");
                    for n in [1000u64, 1234567] {
                        two.s(b" ").u(n).s(b"=");
                        locale::group(l, n, &mut |b: &[u8]| {
                            two.s(b);
                        });
                    }
                    two.s(b"; memory");
                    for m in [512u64, 3891, 16384] {
                        two.s(b" ").u(m).s(b"=");
                        locale::memory(l, m, &mut |b: &[u8]| {
                            two.s(b);
                        });
                    }
                    let mut three = Line::new();
                    three.s(b"; am=").s(locale::am(l)).s(b" pm=").s(locale::pm(l));
                    three.s(if locale::h24(l) { b"; clock 24" } else { b"; clock 12" });
                    crate::kprintln!(
                        "[desk] locale {}: {}{}{}",
                        l.code(),
                        core::str::from_utf8(line.get()).unwrap_or("?"),
                        core::str::from_utf8(two.get()).unwrap_or("?"),
                        core::str::from_utf8(three.get()).unwrap_or("?")
                    );
                }
                let (ok, all, first) = locale::check_samples();
                if let Some((l, n, want, got)) = first {
                    crate::kprintln!("[desk] locale samples: FAIL {} {}: CLDR says {}, the desk says {}", l.code(), n, want.name(), got.name());
                }
                crate::kprintln!(
                    "[desk] locale samples: {}/{} held; table order {}; plural stand-ins {}",
                    ok, all, if locale::order_ok() { "ok" } else { "WRONG" }, lang::stand_ins()
                );
            }
            _ => crate::kprintln!("desk: locale probe"),
        },
        "notify" => {
            let msg = rest.trim_start()["notify".len()..].trim();
            if msg.is_empty() {
                crate::kprintln!("desk: notify <text>");
            } else {
                notify(msg);
                crate::kprintln!("[desk] notified: {}", msg);
            }
        }
        "list" => {
            crate::kprintln!(
                "[desk] {} profile, {}; {} frame(s) drawn; {} dock click(s); {} notice(s); {} event(s) dropped",
                if s.touch { "touch" } else { "pointer" },
                if s.shown { "on screen" } else { "hidden" },
                s.frames,
                s.dock_clicks,
                s.nnotes,
                EV_DROPS.load(Ordering::Relaxed)
            );
            let mut any = false;
            for a in 0..NWIN {
                let w = s.wins[a];
                if !w.open {
                    continue;
                }
                any = true;
                let (x, y, ww, hh) = win_rect(a);
                crate::kprintln!(
                    "[desk] window {} at {},{} size {}x{}{}{}",
                    APPS[a].id(),
                    x,
                    y,
                    ww,
                    hh,
                    match w.fit {
                        Fit::Normal => "",
                        Fit::Max => " maximised",
                        Fit::Left => " snapped left",
                        Fit::Right => " snapped right",
                    },
                    if w.min { " minimised" } else if focused() == Some(a) { " focused" } else { "" }
                );
            }
            if !any {
                crate::kprintln!("[desk] no windows open");
            }
            let mut order = Line::new();
            for k in (0..s.nz).rev() {
                if order.n > 0 {
                    order.s(b" ");
                }
                order.s(APPS[s.z[k]].id().as_bytes());
            }
            crate::kprintln!(
                "[desk] front to back: {}{}",
                if order.n == 0 { "(none)" } else { core::str::from_utf8(order.get()).unwrap_or("?") },
                if s.launcher { "; launcher open" } else { "" }
            );
        }
        _ => {
            crate::kprintln!("desk: open|close|min|focus <app>, next, launcher, key <name>, tap <x> <y>,");
            crate::kprintln!("      drag <x> <y> <dx> <dy>, mode pointer|touch, notify <text>, notes, perf, verify, select <file>,");
            crate::kprintln!("      move <app> <dx> <dy>, motion [on|off], font outline|bitmap|probe, list");
            crate::kprintln!("      motion hold <1|2> <app|circle> (test only: stops a motion at a frame until the next command or input)");
            return;
        }
    }
    if verb != "list" {
        redraw_now();
    }
}

/// Returns true when the ring-3 Cell owner is parked by Speed Adviser and no close request is pending.
#[cfg(target_arch = "x86_64")]
pub fn cell_parked_now() -> bool {
    cell_owned() && cell_is_parked() && !cell_close_pending()
}

/// Returns true when Speed Adviser is in Run All Together mode while an unfocused Cell window exists.
#[cfg(target_arch = "x86_64")]
pub fn cell_bg_together() -> bool {
    let s = st();
    s.perf_mode == PERF_TOGETHER && cell_owned() && focused() != Some(App::Cell as usize)
}

/// PC ring-3 `cell_event` wait with `PageVault` park/wake hooks: invokes `on_park()` once on entering
/// the `cell_is_parked() && !cell_close_pending()` wait and guarantees `on_wake()` runs via a `Drop`
/// guard before returning on unpark, close, or forced stop.
#[cfg(target_arch = "x86_64")]
pub fn app_cell_event_pc(timeout_ms: i32, on_park: fn(), on_wake: fn() -> bool) -> i32 {
    struct WakeGuard {
        parked: bool,
        on_wake: fn() -> bool,
    }
    impl Drop for WakeGuard {
        fn drop(&mut self) {
            if self.parked {
                self.parked = false;
                let _ = (self.on_wake)();
            }
        }
    }

    let closed = abi::event(abi::EV_CLOSED, 0);
    if CELL_FORCED.load(Ordering::Relaxed) || (cell_owned() && !cell_live()) {
        return closed;
    }
    if !cell_owned() {
        return abi::ERR_NO_WINDOW;
    }
    let limit = if timeout_ms < 0 { None } else { Some(timeout_ms as u64) };
    let mut t0 = ms_now();
    let mut guard = WakeGuard { parked: false, on_wake };
    loop {
        idle();
        if CELL_FORCED.load(Ordering::Relaxed) || !cell_live() {
            return closed;
        }
        cell_drain_serial();
        cell_key_tick();
        if CELL_FORCED.load(Ordering::Relaxed) || !cell_live() {
            return closed;
        }
        if cell_is_parked() {
            if let Some(ev) = cq_take_close() {
                return ev;
            }
            if !cell_close_pending() {
                if !guard.parked {
                    guard.parked = true;
                    on_park();
                }
                t0 = ms_now();
                crate::cpu::wfi();
                continue;
            }
            if guard.parked {
                guard.parked = false;
                if !(guard.on_wake)() {
                    return closed;
                }
            }
            if let Some(l) = limit {
                if ms_now().saturating_sub(t0) >= l {
                    return 0;
                }
            }
            crate::cpu::wfi();
            continue;
        }
        if guard.parked {
            guard.parked = false;
            if !(guard.on_wake)() {
                return closed;
            }
        }
        if let Some(v) = cq_pop() {
            return v;
        }
        if let Some(l) = limit {
            if ms_now().saturating_sub(t0) >= l {
                return 0;
            }
        }
        crate::cpu::wfi();
    }
}
