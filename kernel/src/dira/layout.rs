//! Dira Stage G1/G2+ bounded box/flex/table layout and AFR-0001 Section 7.10 display-list encoder (Wave 16B+).
//!
//! Pure code: no kernel calls, no `unsafe`, no recursion, no external crates, checked arithmetic.
//! Converts HTML + CSS into a bounded box list and serializes visible viewport commands into
//! the exact `SYS_CELL_DRAW` (98) binary format (4-byte aligned, <= 64 KiB, <= 4,096 commands).
#![forbid(unsafe_code)]
#![allow(dead_code)]

use super::style::{
    self, Ancestor, Display, FlexDir, Sheet, Style, TextAlign, ALIGN_CENTER, JUSTIFY_BETWEEN,
    JUSTIFY_CENTER, JUSTIFY_END, JUSTIFY_START,
};

/// AFR-0001 Section 7.10 display-list limits and opcodes.
pub const MAX_STREAM_BYTES: usize = 65_536;
pub const MAX_COMMANDS: usize = 4_096;
pub const MAX_TEXT_BYTES: usize = 1_024;

pub const OP_CLIP: u8 = 1;
pub const OP_FILL: u8 = 2;
pub const OP_BORDER: u8 = 3;
pub const OP_TEXT: u8 = 4;
pub const OP_IMAGE: u8 = 5;

/// Graphical browser chrome dimensions (logical pixels: 38 px nav bar + 22 px tab strip).
pub const NAV_BAR_H: u16 = 38;
pub const TAB_BAR_H: u16 = 22;
pub const CHROME_H: u16 = NAV_BAR_H + TAB_BAR_H;
pub const SCROLLBAR_W: u16 = 10;

pub const MAX_BOXES: usize = 896;
pub const TEXT_POOL_CAP: usize = 32 * 1024;
pub const MAX_HITS: usize = 256;
pub const MAX_IMG_SLOTS: usize = 32;
pub const MAX_FORMS: usize = 8;
pub const MAX_INPUTS: usize = 16;
const MAX_STACK: usize = 32;

/// Built-in Dira 3.5 Start Page showcasing centered container, Flexbox, linear-gradient bar, box-shadow, SOF2 JPEG, JS/JSON DOM, WebP, CSS Grid, SVG, and interactive form.
pub const START_PAGE_HTML: &[u8] = br##"<style>:root { --gold: #F2C14E; --card: #1D1714; --surface: #120F0D; --text: #F2EADC; --line: #4A3B2F; } body { background-color: var(--surface); color: var(--text); } .shell { width: 100%; max-width: 960px; margin: 0 auto; } .hero { background-color: var(--card); border: 1px solid #C8963A; padding: 3px 8px; margin-bottom: 3px; border-radius: 8px; width: calc(100% - 2px); box-shadow: 0 2px 6px rgba(0,0,0,0.4); } .hero-row { display: flex; flex-direction: row; align-items: center; gap: 8px; } .hero-txt { width: calc(88% - 8px); } .hero h1 { color: var(--gold); font-size: large; margin-top: 0; margin-bottom: 0; } .sub { color: #B8A99A; font-size: small; margin-top: 0; margin-bottom: 0; } .searchbar { background-color: #181411; border: 1px solid var(--line); padding: 3px 6px; margin-top: 0; margin-bottom: 3px; display: flex; flex-direction: row; justify-content: space-between; gap: 6px; width: calc(100% - 2px); } .searchbar input { width: 78%; background-color: #0E0B09; color: var(--text); border: 1px solid #5E4721; padding: 2px 6px; } .searchbar button { width: calc(22% - 6px); background-color: #2A211A; color: var(--gold); border: 1px solid #C8963A; padding: 2px 8px; } .sd { color: #E8DEC8; font-size: small; margin-top: 0; margin-bottom: 2px; } .grid { display: grid; grid-template-columns: repeat(3, 1fr); gap: 4px; } .dial { background-color: var(--card); border: 1px solid var(--line); padding: 2px 5px; border-radius: 6px; box-shadow: 0 1px 4px rgba(0,0,0,0.35); } .dial:hover { background-color: #2A211A; border-color: var(--gold); } .dial h3 { color: var(--gold); font-size: small; margin-top: 0; margin-bottom: 0; } .dial p { color: #9E8F80; font-size: small; margin-top: 0; margin-bottom: 0; } .tips { background: linear-gradient(90deg, #1E1712, #14100D); border: 1px solid #352A21; padding: 2px 6px; margin-top: 3px; color: #C4B6A4; font-size: small; width: calc(100% - 2px); } .tips p { margin-top: 0; margin-bottom: 0; } @media (max-width: 380px) { .grid { grid-template-columns: repeat(2, 1fr); } }</style><div class="shell"><div class="hero"><div class="hero-row"><svg width="26" height="26" viewBox="0 0 28 28"><circle cx="14" cy="14" r="12" fill="#120F0D" stroke="#F2C14E" stroke-width="1.5"/><polygon points="14,5 19,14 14,23 9,14" fill="#F2C14E"/><circle cx="14" cy="14" r="2.5" fill="#120F0D"/></svg><div class="hero-txt"><h1>Dira 3.5</h1><p class="sub">SOF2 JPEG, JS DOM, WebP, Flex/Grid, SVG and Tabs</p></div></div></div><form class="searchbar" action="https://lite.duckduckgo.com/lite/" method="get"><input type="text" name="q" placeholder="Search the web..."><button type="submit">Search</button></form><h3 class="sd">Speed Dial</h3><div class="grid"><a class="dial" href="https://lite.duckduckgo.com/lite/"><h3>DuckDuckGo</h3><p>duckduckgo.com</p></a><a class="dial" href="https://en.wikipedia.org/wiki/Main_Page"><h3>Wikipedia</h3><p>wikipedia.org</p></a><a class="dial" href="https://www.bbc.com/"><h3>BBC News</h3><p>bbc.com</p></a><a class="dial" href="https://github.com/"><h3>GitHub</h3><p>github.com</p></a><a class="dial" href="https://news.ycombinator.com/"><h3>Hacker News</h3><p>ycombinator.com</p></a><a class="dial" href="http://afrimail.local/"><h3>AfriCloud Webmail</h3><p>afrimail.local</p></a><a class="dial" href="http://afrihost.local/"><h3>AfriHost Local</h3><p>afrihost.local</p></a></div><div class="tips"><p>Click card or g: Go | Ctrl+T Tab | &lt; &gt; Back/Fwd | H Home | R Reload</p></div></div>"##;

/// What a pointer click in the Dira graphical window hit.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum HitTarget {
    None,
    BackBtn,
    ForwardBtn,
    ReloadBtn,
    HomeBtn,
    UrlBar,
    TabSelect(u8),
    TabClose(u8),
    TabNew,
    FormInput(u8),
    FormSubmit(u8),
    ScrollTrack(u16), // target ratio 0..=1000
    Link(u16),        // index into Doc::hits / href pool
}

#[derive(Clone, Copy)]
pub struct LayoutBox {
    pub x: u16,
    pub y: u32,
    pub w: u16,
    pub h: u16,
    pub style: Style,
    pub hover_fg: u32,
    pub hover_bg: u32,
    pub hover_border: u32,
    pub text_off: u32,
    pub text_len: u16,
    pub link_idx: u16,   // 0xFFFF = none
    pub input_idx: u16,  // 0xFFFF = none
    pub submit_form: u16,// 0xFFFF = none
    pub img_id: u16,     // 0 = none, 1..=32 = image slot
    pub img_w: u16,
    pub img_h: u16,
    pub is_hr: bool,
}

impl LayoutBox {
    const fn empty() -> Self {
        Self {
            x: 0,
            y: 0,
            w: 0,
            h: 0,
            style: Style::default_body(),
            hover_fg: 0,
            hover_bg: 0,
            hover_border: 0,
            text_off: 0,
            text_len: 0,
            link_idx: 0xFFFF,
            input_idx: 0xFFFF,
            submit_form: 0xFFFF,
            img_id: 0,
            img_w: 0,
            img_h: 0,
            is_hr: false,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum InputKind {
    Text,
    Password,
    Hidden,
    Submit,
}

#[derive(Clone, Copy)]
pub struct FormDef {
    pub action_off: u32,
    pub action_len: u16,
    pub is_post: bool,
}

impl FormDef {
    const fn empty() -> Self {
        Self { action_off: 0, action_len: 0, is_post: false }
    }
}

#[derive(Clone, Copy)]
pub struct InputDef {
    pub form_idx: u8,
    pub kind: InputKind,
    pub name_off: u32,
    pub name_len: u16,
    pub val_off: u32,
    pub val_len: u16,
    pub ph_off: u32,
    pub ph_len: u16,
    pub box_idx: u16,
    pub x: u16,
    pub y: u32,
    pub w: u16,
    pub h: u16,
}

impl InputDef {
    const fn empty() -> Self {
        Self {
            form_idx: 0,
            kind: InputKind::Text,
            name_off: 0,
            name_len: 0,
            val_off: 0,
            val_len: 0,
            ph_off: 0,
            ph_len: 0,
            box_idx: 0xFFFF,
            x: 0,
            y: 0,
            w: 0,
            h: 0,
        }
    }
}

#[derive(Clone, Copy)]
pub struct HitLink {
    pub x: u16,
    pub y: u32,
    pub w: u16,
    pub h: u16,
    pub href_off: u32,
    pub href_len: u16,
}

impl HitLink {
    const fn empty() -> Self {
        Self { x: 0, y: 0, w: 0, h: 0, href_off: 0, href_len: 0 }
    }
}

#[derive(Clone, Copy)]
pub struct ImageRef {
    pub id: u16,
    pub src_off: u32,
    pub src_len: u16,
    pub w: u16,
    pub h: u16,
    pub loaded: bool,
    pub bg: u32,
}

impl ImageRef {
    const fn empty() -> Self {
        Self { id: 0, src_off: 0, src_len: 0, w: 0, h: 0, loaded: false, bg: 0x00_FF_FF_FF }
    }
}

#[derive(Clone, Copy)]
struct StackFrame {
    style: Style,
    anc: Ancestor,
    inner_x: u16,
    inner_w: u16,
    paint_bg: u32,
    box_idx: Option<usize>,
    start_y: u32,
    flex_row: bool,
    flex_x: u16,
    flex_line_y: u32,
    flex_line_h: u16,
    flex_gap: u16,
    flex_cell_w: u16,
    row_items: [(usize, usize, u16, u16); 12], // (box_start, hit_start, x_end, h)
    n_row_items: usize,
    child_box_start: usize,
    child_hit_start: usize,
    is_tr: bool,
    tr_box_start: usize,
    grid_cols: u8,
    grid_col: u8,
    grid_row_start: usize,
    is_form: bool,
    link_idx: Option<u16>,
    submit_form: Option<u8>,
    tag_is_a: bool,
    tag_is_li: bool,
}

impl StackFrame {
    const fn empty() -> Self {
        Self {
            style: Style::default_body(),
            anc: Ancestor::empty(),
            inner_x: 8,
            inner_w: 600,
            paint_bg: 0xFF_FF_FF_FF,
            box_idx: None,
            start_y: 0,
            flex_row: false,
            flex_x: 8,
            flex_line_y: 0,
            flex_line_h: 0,
            flex_gap: 6,
            flex_cell_w: 0,
            row_items: [(0, 0, 0, 0); 12],
            n_row_items: 0,
            child_box_start: 0,
            child_hit_start: 0,
            is_tr: false,
            tr_box_start: 0,
            grid_cols: 0,
            grid_col: 0,
            grid_row_start: 0,
            is_form: false,
            link_idx: None,
            submit_form: None,
            tag_is_a: false,
            tag_is_li: false,
        }
    }
}

/// Bounded laid-out document ready for viewport rendering and pointer hit testing.
pub struct Document {
    pub boxes: [LayoutBox; MAX_BOXES],
    pub nboxes: usize,
    pub pool: [u8; TEXT_POOL_CAP],
    pub pool_len: usize,
    pub hits: [HitLink; MAX_HITS],
    pub nhits: usize,
    pub images: [ImageRef; MAX_IMG_SLOTS],
    pub nimages: usize,
    pub forms: [FormDef; MAX_FORMS],
    pub nforms: usize,
    pub inputs: [InputDef; MAX_INPUTS],
    pub ninputs: usize,
    pub sheet: Sheet,
    pub doc_h: u32,
    pub viewport_w: u16,
    pub bg_color: u32,
}

impl Document {
    pub const fn new() -> Self {
        Self {
            boxes: [LayoutBox::empty(); MAX_BOXES],
            nboxes: 0,
            pool: [0; TEXT_POOL_CAP],
            pool_len: 0,
            hits: [HitLink::empty(); MAX_HITS],
            nhits: 0,
            images: [ImageRef::empty(); MAX_IMG_SLOTS],
            nimages: 0,
            forms: [FormDef::empty(); MAX_FORMS],
            nforms: 0,
            inputs: [InputDef::empty(); MAX_INPUTS],
            ninputs: 0,
            sheet: Sheet::new(),
            doc_h: 0,
            viewport_w: 640,
            bg_color: 0xFF_FA_F8_F5,
        }
    }

    pub fn clear(&mut self) {
        self.nboxes = 0;
        self.pool_len = 0;
        self.nhits = 0;
        self.nimages = 0;
        self.nforms = 0;
        self.ninputs = 0;
        self.sheet.clear();
        self.doc_h = 0;
        self.bg_color = 0xFF_FA_F8_F5;
    }

    pub fn form_action(&self, form_idx: u8) -> &[u8] {
        let i = form_idx as usize;
        if i >= self.nforms {
            return b"";
        }
        let f = self.forms[i];
        let s = f.action_off as usize;
        self.pool.get(s..s.saturating_add(f.action_len as usize)).unwrap_or(b"")
    }

    pub fn input_name(&self, idx: usize) -> &[u8] {
        if idx >= self.ninputs { return b""; }
        let inp = self.inputs[idx];
        let s = inp.name_off as usize;
        self.pool.get(s..s.saturating_add(inp.name_len as usize)).unwrap_or(b"")
    }

    pub fn input_val(&self, idx: usize) -> &[u8] {
        if idx >= self.ninputs { return b""; }
        let inp = self.inputs[idx];
        let s = inp.val_off as usize;
        self.pool.get(s..s.saturating_add(inp.val_len as usize)).unwrap_or(b"")
    }

    pub fn input_placeholder(&self, idx: usize) -> &[u8] {
        if idx >= self.ninputs { return b""; }
        let inp = self.inputs[idx];
        let s = inp.ph_off as usize;
        self.pool.get(s..s.saturating_add(inp.ph_len as usize)).unwrap_or(b"")
    }

    pub fn href_of(&self, idx: u16) -> Option<&[u8]> {
        let i = idx as usize;
        if i >= self.nhits {
            return None;
        }
        let h = self.hits[i];
        let s = h.href_off as usize;
        let e = s.checked_add(h.href_len as usize)?;
        self.pool.get(s..e)
    }

    pub fn image_src(&self, idx: usize) -> Option<&[u8]> {
        if idx >= self.nimages {
            return None;
        }
        let im = self.images[idx];
        let s = im.src_off as usize;
        let e = s.checked_add(im.src_len as usize)?;
        self.pool.get(s..e)
    }

    /// Mark an image slot as decoded and update its box dimensions + reflow boxes below it.
    pub fn set_image_ready(&mut self, id: u16, w: u16, h: u16) {
        for im in &mut self.images[..self.nimages] {
            if im.id == id {
                im.w = w;
                im.h = h;
                im.loaded = true;
            }
        }
        let max_w = self.viewport_w.saturating_sub(SCROLLBAR_W + 24).max(32);
        let disp_w = w.min(max_w);
        let disp_h = h.min(480);
        let mut idx = 0usize;
        while idx < self.nboxes {
            if self.boxes[idx].img_id == id {
                let old_y = self.boxes[idx].y;
                let old_h = self.boxes[idx].h as i32;
                let new_h = disp_h as i32;
                let delta = new_h - old_h;
                self.boxes[idx].img_w = disp_w;
                self.boxes[idx].img_h = disp_h;
                self.boxes[idx].w = disp_w;
                self.boxes[idx].h = disp_h;
                if delta != 0 {
                    for j in 0..self.nboxes {
                        if j != idx {
                            let by = self.boxes[j].y;
                            let bbot = by.saturating_add(self.boxes[j].h as u32);
                            if by > old_y {
                                self.boxes[j].y = ((by as i64) + delta as i64).max(0) as u32;
                            } else if by <= old_y && bbot >= old_y.saturating_add(old_h as u32) {
                                self.boxes[j].h = ((self.boxes[j].h as i32) + delta).max(1) as u16;
                            }
                        }
                    }
                    for ht in &mut self.hits[..self.nhits] {
                        if ht.y > old_y {
                            ht.y = ((ht.y as i64) + delta as i64).max(0) as u32;
                        }
                    }
                    self.doc_h = ((self.doc_h as i64) + delta as i64).max(0) as u32;
                }
            }
            idx += 1;
        }
    }

    fn push_pool(&mut self, bytes: &[u8]) -> Option<(u32, u16)> {
        if bytes.is_empty() {
            return None;
        }
        let take = bytes.len().min(u16::MAX as usize);
        let end = self.pool_len.checked_add(take)?;
        if end > TEXT_POOL_CAP {
            return None;
        }
        let off = self.pool_len as u32;
        self.pool[self.pool_len..end].copy_from_slice(&bytes[..take]);
        self.pool_len = end;
        Some((off, take as u16))
    }

    fn push_pool_pair(&mut self, prefix: &[u8], body: &[u8]) -> Option<(u32, u16)> {
        if body.is_empty() {
            return None;
        }
        let total = prefix.len().checked_add(body.len())?.min(u16::MAX as usize);
        let end = self.pool_len.checked_add(total)?;
        if end > TEXT_POOL_CAP || total <= prefix.len() {
            return None;
        }
        let off = self.pool_len as u32;
        let btake = total - prefix.len();
        self.pool[self.pool_len..self.pool_len + prefix.len()].copy_from_slice(prefix);
        self.pool[self.pool_len + prefix.len()..end].copy_from_slice(&body[..btake]);
        self.pool_len = end;
        Some((off, total as u16))
    }

    /// Collect up to 4 `<link rel="stylesheet" href="...">` URLs from `html`.
    pub fn collect_stylesheets<'a>(html: &'a [u8], out: &mut [&'a [u8]; 4]) -> usize {
        let mut count = 0usize;
        let mut i = 0usize;
        let n = html.len();
        while i < n && count < 4 {
            if html[i] != b'<' {
                i += 1;
                continue;
            }
            if i + 3 < n && &html[i..i + 4] == b"<!--" {
                i += 4;
                while i + 2 < n && &html[i..i + 3] != b"-->" {
                    i += 1;
                }
                i = (i + 3).min(n);
                continue;
            }
            let Some(gt) = find_byte(html, i + 1, b'>') else {
                break;
            };
            let inside = style::trim_ascii(&html[i + 1..gt]);
            i = gt + 1;
            let tname = tag_name(inside);
            if style::eq_ic(tname, b"link") {
                let rel_ok = attr_val(inside, b"rel").map_or(false, |r| {
                    r.split(|&b| b.is_ascii_whitespace()).any(|t| style::eq_ic(t, b"stylesheet"))
                });
                if rel_ok {
                    if let Some(href) = attr_val(inside, b"href") {
                        let href = style::trim_ascii(href);
                        if !href.is_empty() {
                            out[count] = href;
                            count += 1;
                        }
                    }
                }
            } else if style::eq_ic(tname, b"script") || style::eq_ic(tname, b"style") {
                if inside.last() != Some(&b'/') {
                    i = find_close_tag(html, i, tname).map_or(n, |(_, end)| end);
                }
            }
        }
        count
    }

    /// Parse `<style>` blocks and HTML tags into boxes for logical viewport width `vw`.
    pub fn build_from_html(&mut self, html: &[u8], vw: u16) {
        self.parse_css_and_html(html, &[], &[], vw);
    }

    /// Parse external stylesheets + inline `<style>` + HTML with pre-decoded image dimensions `(id, w, h)`.
    pub fn parse_css_and_html(&mut self, html: &[u8], extra_css: &[&[u8]], ready_imgs: &[(u16, u16, u16)], vw: u16) {
        self.clear();
        let vw = vw.max(120);
        self.viewport_w = vw;
        let content_w = vw.saturating_sub(SCROLLBAR_W + 16).max(80);

        for css in extra_css {
            self.sheet.parse_css_for_viewport(css, vw);
        }

        // Pass 1: extract `<style>...</style>` CSS rules while skipping comments and `<script>`.
        let mut i = 0usize;
        let n = html.len();
        while i < n {
            if html[i] == b'<' {
                if let Some(next) = skip_comment(html, i) {
                    i = next;
                    continue;
                }
                if let Some(gt) = find_byte(html, i + 1, b'>') {
                    let inside = style::trim_ascii(&html[i + 1..gt]);
                    let tname = tag_name(inside);
                    if style::eq_ic(tname, b"style") && inside.last() != Some(&b'/') {
                        let css_start = gt + 1;
                        if let Some((end_tag, after_tag)) = find_close_tag(html, css_start, b"style") {
                            self.sheet.parse_css_for_viewport(&html[css_start..end_tag], vw);
                            i = after_tag;
                        } else {
                            self.sheet.parse_css_for_viewport(&html[css_start..n], vw);
                            i = n;
                        }
                        continue;
                    }
                    if style::eq_ic(tname, b"script") && inside.last() != Some(&b'/') {
                        i = find_close_tag(html, gt + 1, b"script").map_or(n, |(_, end)| end);
                        continue;
                    }
                    i = gt + 1;
                    continue;
                }
            }
            i += 1;
        }

        let mut body_style = Style::default_body();
        self.sheet.apply_matching(b"body", b"", b"", &mut body_style);
        if (body_style.bg >> 24) != 0 {
            self.bg_color = body_style.bg;
        }

        // Pass 2: iterative tag walk -> container cards, flex-wrap rows, equalized table rows, images & text.
        let mut stack = [StackFrame::empty(); MAX_STACK];
        stack[0].style = body_style;
        stack[0].anc = Ancestor::from_slices(b"body", b"", b"");
        stack[0].inner_x = 8;
        stack[0].inner_w = content_w;
        stack[0].paint_bg = self.bg_color;
        stack[0].start_y = 10;

        let mut depth: usize = 0;
        let mut cur_y: u32 = 10;
        let mut skip_depth: usize = 0;
        let mut active_href: Option<(u32, u16)> = None;
        let mut active_form: Option<u8> = None;
        let mut ancs = [Ancestor::empty(); MAX_STACK];

        i = 0;
        while i < n && self.nboxes < MAX_BOXES {
            if html[i] == b'<' {
                if i + 3 < n && &html[i..i + 4] == b"<!--" {
                    i += 4;
                    while i + 2 < n && &html[i..i + 3] != b"-->" {
                        i += 1;
                    }
                    i = (i + 3).min(n);
                    continue;
                }
                let tag_open = i;
                let Some(gt) = find_byte(html, i + 1, b'>') else {
                    break;
                };
                let inside = style::trim_ascii(&html[i + 1..gt]);
                i = gt + 1;
                if inside.is_empty() || inside[0] == b'!' || inside[0] == b'?' {
                    continue;
                }
                if inside[0] == b'/' {
                    let close_name = tag_name(&inside[1..]);
                    if skip_depth > 0 {
                        if is_hidden_container(close_name) {
                            skip_depth = skip_depth.saturating_sub(1);
                        }
                        continue;
                    }
                    if depth > 0 {
                        let closing = stack[depth];
                        if closing.tag_is_a {
                            active_href = None;
                        }
                        if closing.is_form {
                            active_form = None;
                        }
                        if closing.flex_row && closing.flex_line_h > 0 {
                            finalize_flex_row(
                                &mut self.boxes[..self.nboxes],
                                &mut self.hits[..self.nhits],
                                closing.inner_x,
                                closing.inner_w,
                                closing.flex_line_h,
                                closing.style.justify,
                                closing.style.align_items,
                                &closing.row_items[..closing.n_row_items],
                            );
                            if closing.grid_cols > 0 && closing.grid_row_start < self.nboxes {
                                let rh = closing.flex_line_h;
                                for b in &mut self.boxes[closing.grid_row_start..self.nboxes] {
                                    if b.y == closing.flex_line_y && b.h < rh && ((b.style.bg >> 24) != 0 || (b.style.bg_grad >> 24) != 0 || b.style.border_w > 0) {
                                        b.h = rh;
                                    }
                                }
                            }
                            cur_y = closing.flex_line_y.saturating_add(closing.flex_line_h as u32);
                        }
                        if closing.is_tr && closing.tr_box_start < self.nboxes {
                            let row_h = cur_y.saturating_sub(closing.start_y).min(u16::MAX as u32) as u16;
                            for b in &mut self.boxes[closing.tr_box_start..self.nboxes] {
                                if b.y == closing.start_y && (b.style.border_w > 0 || (b.style.bg >> 24) != 0) && b.h < row_h {
                                    b.h = row_h;
                                }
                            }
                        }
                        cur_y = cur_y.saturating_add(closing.style.pad_bottom as u32 + closing.style.border_w as u32);
                        let min_end = closing.start_y.saturating_add(closing.style.min_height_px as u32);
                        if cur_y < min_end {
                            cur_y = min_end;
                        }
                        if let Some(bi) = closing.box_idx {
                            let total_h = cur_y.saturating_sub(closing.start_y).max(1).min(u16::MAX as u32) as u16;
                            self.boxes[bi].h = total_h;
                            if closing.tag_is_a {
                                if let Some(hidx) = closing.link_idx {
                                    let hi = hidx as usize;
                                    if hi < self.nhits {
                                        self.hits[hi].h = total_h.max(self.hits[hi].h);
                                    }
                                }
                            }
                        }
                        let box_end_y = cur_y.saturating_add(closing.style.mar_bottom as u32);
                        depth -= 1;
                        let parent = &mut stack[depth];
                        if parent.flex_row {
                            let (item_x, item_w, item_h) = if let Some(bi) = closing.box_idx {
                                (self.boxes[bi].x, self.boxes[bi].w, self.boxes[bi].h)
                            } else {
                                let x0 = if closing.child_box_start < self.nboxes { self.boxes[closing.child_box_start].x } else { parent.flex_x };
                                (x0, closing.inner_w, cur_y.saturating_sub(closing.start_y).min(u16::MAX as u32) as u16)
                            };
                            if parent.n_row_items < parent.row_items.len() {
                                parent.row_items[parent.n_row_items] = (
                                    closing.child_box_start,
                                    closing.child_hit_start,
                                    item_x.saturating_add(item_w),
                                    item_h,
                                );
                                parent.n_row_items += 1;
                            }
                            parent.flex_line_h = parent.flex_line_h.max(item_h);
                            parent.flex_x = parent.flex_x.saturating_add(item_w).saturating_add(parent.flex_gap);
                            if parent.grid_cols > 0 {
                                parent.grid_col = parent.grid_col.saturating_add(1);
                                if parent.grid_col >= parent.grid_cols {
                                    let rh = parent.flex_line_h;
                                    for b in &mut self.boxes[parent.grid_row_start..self.nboxes] {
                                        if b.y == parent.flex_line_y && b.h < rh && ((b.style.bg >> 24) != 0 || b.style.border_w > 0) {
                                            b.h = rh;
                                        }
                                    }
                                }
                            }
                            cur_y = parent.flex_line_y;
                        } else {
                            cur_y = box_end_y;
                        }
                    }
                    continue;
                }

                let tname = tag_name(inside);
                if (style::eq_ic(tname, b"script") || style::eq_ic(tname, b"style"))
                    && inside.last() != Some(&b'/')
                {
                    i = find_close_tag(html, i, tname).map_or(n, |(_, end)| end);
                    continue;
                }
                if skip_depth > 0 {
                    if style::eq_ic(tname, b"svg") && inside.last() != Some(&b'/') {
                        if let Some((_, after_tag)) = find_close_tag(html, i, b"svg") {
                            i = after_tag;
                        }
                        continue;
                    }
                    if is_hidden_container(tname) && inside.last() != Some(&b'/') {
                        skip_depth += 1;
                    }
                    continue;
                }
                if is_hidden_container(tname) {
                    if inside.last() != Some(&b'/') {
                        skip_depth += 1;
                    }
                    continue;
                }
                if style::eq_ic(tname, b"svg") {
                    let parent = &mut stack[depth];
                    let avail_w = parent.inner_w.max(24);
                    let svg_bg = (if (parent.paint_bg >> 24) != 0 { parent.paint_bg } else { self.bg_color }) & 0x00FF_FFFF;
                    let raw_svg = if inside.last() == Some(&b'/') {
                        &html[tag_open..i]
                    } else if let Some((_, after_tag)) = find_close_tag(html, i, b"svg") {
                        let slice = &html[tag_open..after_tag];
                        i = after_tag;
                        slice
                    } else {
                        &html[tag_open..i]
                    };
                    let (vb_w, vb_h) = parse_svg_viewbox_dims(inside);
                    let mut final_w = attr_val(inside, b"width").and_then(style::parse_px).or(vb_w).unwrap_or(32).clamp(16, avail_w);
                    let mut final_h = attr_val(inside, b"height").and_then(style::parse_px).or(vb_h).unwrap_or(32).clamp(16, 360);
                    let mut img_id = 0u16;
                    let mut loaded = false;
                    if self.nimages < MAX_IMG_SLOTS && self.nboxes < MAX_BOXES {
                        if let Some((off, len)) = self.push_pool(raw_svg) {
                            img_id = (self.nimages + 1) as u16;
                            for &(rid, rw, rh) in ready_imgs {
                                if rid == img_id && rw > 0 && rh > 0 {
                                    final_w = rw.min(avail_w);
                                    final_h = rh.min(480);
                                    loaded = true;
                                    break;
                                }
                            }
                            self.images[self.nimages] = ImageRef {
                                id: img_id,
                                src_off: off,
                                src_len: len,
                                w: final_w,
                                h: final_h,
                                loaded,
                                bg: svg_bg,
                            };
                            self.nimages += 1;
                        }
                    }
                    if self.nboxes < MAX_BOXES {
                        let place_x = if parent.flex_row { parent.flex_x } else { parent.inner_x };
                        let place_y = if parent.flex_row { parent.flex_line_y } else { cur_y.saturating_add(4) };
                        let mut b = LayoutBox::empty();
                        b.x = place_x;
                        b.y = place_y;
                        b.w = final_w;
                        b.h = final_h;
                        b.img_id = img_id;
                        b.img_w = final_w;
                        b.img_h = final_h;
                        b.style.bg = 0xFF00_0000 | svg_bg;
                        self.boxes[self.nboxes] = b;
                        self.nboxes += 1;
                        if parent.flex_row {
                            parent.flex_line_h = parent.flex_line_h.max(final_h);
                            parent.flex_x = parent.flex_x.saturating_add(final_w).saturating_add(parent.flex_gap);
                        } else {
                            cur_y = place_y.saturating_add(final_h as u32 + 6);
                        }
                    }
                    continue;
                }
                if style::eq_ic(tname, b"br") {
                    cur_y = cur_y.saturating_add(16);
                    continue;
                }
                if style::eq_ic(tname, b"hr") {
                    if self.nboxes < MAX_BOXES {
                        let parent = &stack[depth];
                        let mut b = LayoutBox::empty();
                        b.x = parent.inner_x;
                        b.y = cur_y.saturating_add(4);
                        b.w = parent.inner_w;
                        b.h = 1;
                        b.is_hr = true;
                        b.style.fg = 0xFF_C8_BE_B0;
                        self.boxes[self.nboxes] = b;
                        self.nboxes += 1;
                        cur_y = cur_y.saturating_add(12);
                    }
                    continue;
                }
                if style::eq_ic(tname, b"img") {
                    let src = attr_val(inside, b"src");
                    let alt = attr_val(inside, b"alt");
                    let parent = &mut stack[depth];
                    let avail_w = parent.inner_w.max(24);
                    let w_attr = attr_val(inside, b"width").and_then(style::parse_px).unwrap_or(160).clamp(16, avail_w);
                    let h_attr = attr_val(inside, b"height").and_then(style::parse_px).unwrap_or(96).clamp(16, 360);
                    let mut img_id = 0u16;
                    let mut final_w = w_attr;
                    let mut final_h = h_attr;
                    let mut loaded = false;
                    if let Some(s) = src {
                        if self.nimages < MAX_IMG_SLOTS {
                            if let Some((off, len)) = self.push_pool(s) {
                                img_id = (self.nimages + 1) as u16;
                                for &(rid, rw, rh) in ready_imgs {
                                    if rid == img_id && rw > 0 && rh > 0 {
                                        final_w = rw.min(avail_w);
                                        final_h = rh.min(480);
                                        loaded = true;
                                        break;
                                    }
                                }
                                self.images[self.nimages] = ImageRef {
                                    id: img_id,
                                    src_off: off,
                                    src_len: len,
                                    w: final_w,
                                    h: final_h,
                                    loaded,
                                    bg: self.bg_color & 0x00FF_FFFF,
                                };
                                self.nimages += 1;
                            }
                        }
                    }
                    let place_x = if parent.flex_row { parent.flex_x } else { parent.inner_x };
                    let place_y = if parent.flex_row { parent.flex_line_y } else { cur_y.saturating_add(4) };
                    let mut b = LayoutBox::empty();
                    b.x = place_x;
                    b.y = place_y;
                    b.w = final_w;
                    b.h = final_h;
                    b.img_id = img_id;
                    b.img_w = final_w;
                    b.img_h = final_h;
                    b.style.bg = 0xFF_E8_E2_D8;
                    b.style.border_col = 0xFF_B8_AD_9E;
                    b.style.border_w = 1;
                    b.style.fg = 0xFF_5A_52_48;
                    if let Some(a) = alt {
                        if let Some((off, len)) = self.push_pool(a) {
                            b.text_off = off;
                            b.text_len = len;
                        }
                    }
                    self.boxes[self.nboxes] = b;
                    self.nboxes += 1;
                    if parent.flex_row {
                        parent.flex_line_h = parent.flex_line_h.max(final_h);
                        parent.flex_x = parent.flex_x.saturating_add(final_w).saturating_add(parent.flex_gap);
                    } else {
                        cur_y = place_y.saturating_add(final_h as u32 + 8);
                    }
                    continue;
                }

                for (k, f) in stack[..=depth].iter().enumerate() {
                    ancs[k] = f.anc;
                }
                let mut st = Style::inherit_from(&stack[depth].style);
                st.apply_tag_defaults(tname);
                let id_a = attr_val(inside, b"id").unwrap_or(b"");
                let cls_a = attr_val(inside, b"class").unwrap_or(b"");
                self.sheet.apply_matching_with_ancestors(tname, id_a, cls_a, &ancs[..=depth], &mut st);
                let mut h_st = st;
                let has_hover = self.sheet.apply_matching_hover(tname, id_a, cls_a, &ancs[..=depth], &mut h_st);
                if let Some(inline_css) = attr_val(inside, b"style") {
                    style::apply_declarations(inline_css, &mut st);
                }
                if style::eq_ic(tname, b"body") && (st.bg >> 24) != 0 {
                    self.bg_color = st.bg;
                }

                let mut opened_link_idx: Option<u16> = None;
                let tag_is_a = style::eq_ic(tname, b"a");
                let oc_attr = attr_val(inside, b"onclick");
                let tag_is_form = style::eq_ic(tname, b"form");
                if tag_is_form && self.nforms < MAX_FORMS {
                    let act = attr_val(inside, b"action").unwrap_or(b"");
                    let (aoff, alen) = self.push_pool(act).unwrap_or((0, 0));
                    let is_post = attr_val(inside, b"method").map_or(false, |m| style::eq_ic(m, b"post"));
                    let fidx = self.nforms as u8;
                    self.forms[self.nforms] = FormDef { action_off: aoff, action_len: alen, is_post };
                    self.nforms += 1;
                    active_form = Some(fidx);
                }
                let tag_is_button = style::eq_ic(tname, b"button");
                let button_is_submit = tag_is_button
                    && !attr_val(inside, b"type").map_or(false, |t| style::eq_ic(t, b"button") || style::eq_ic(t, b"reset"));
                let mut js_click = false;
                if tag_is_a {
                    if let Some(href) = attr_val(inside, b"href") {
                        if href.len() > 11 && href[..11].eq_ignore_ascii_case(b"javascript:") {
                            active_href = self.push_pool_pair(b"@js://", &href[11..]);
                            js_click = active_href.is_some();
                        } else if (href == b"#" || href.is_empty()) && oc_attr.is_some() {
                            active_href = oc_attr.and_then(|oc| self.push_pool_pair(b"@js://", oc));
                            js_click = active_href.is_some();
                        } else {
                            active_href = self.push_pool(href);
                        }
                    } else if let Some(oc) = oc_attr {
                        active_href = self.push_pool_pair(b"@js://", oc);
                        js_click = active_href.is_some();
                    }
                } else if let Some(oc) = oc_attr {
                    if !button_is_submit {
                        active_href = self.push_pool_pair(b"@js://", oc);
                        js_click = active_href.is_some();
                    }
                }

                let self_closing = inside.last() == Some(&b'/')
                    || style::eq_ic(tname, b"input")
                    || style::eq_ic(tname, b"meta")
                    || style::eq_ic(tname, b"link");

                if st.display == Display::None {
                    if !self_closing {
                        skip_depth += 1;
                    }
                    continue;
                }

                let open_box_idx = self.nboxes;
                let open_hit_idx = self.nhits;
                let parent = &mut stack[depth];
                let mut box_x = parent.inner_x;
                let mut box_w = parent.inner_w;

                if parent.flex_row {
                    let gap = parent.flex_gap;
                    let right_lim = parent.inner_x.saturating_add(parent.inner_w);
                    let rem_w = right_lim.saturating_sub(parent.flex_x);
                    let desired = if parent.grid_cols > 0 {
                        parent.flex_cell_w
                    } else if st.width_pct > 0 {
                        let base = (parent.inner_w as i32 * st.width_pct as i32) / 100 + st.width_calc_px as i32;
                        base.saturating_sub(if st.width_calc_px == 0 && st.width_pct < 90 { gap as i32 / 2 } else { 0 })
                            .clamp(48, parent.inner_w as i32) as u16
                    } else if st.width_px > 0 {
                        st.width_px.min(parent.inner_w)
                    } else if parent.flex_cell_w > 0 {
                        parent.flex_cell_w
                    } else if !parent.style.flex_wrap && parent.flex_x > parent.inner_x {
                        rem_w.max(24)
                    } else {
                        ((parent.inner_w.saturating_sub(gap)) / 2).max(80)
                    };
                    box_w = desired.min(parent.inner_w);
                    if st.max_width_px > 0 {
                        box_w = box_w.min(st.max_width_px);
                    }
                    if st.min_width_px > 0 {
                        box_w = box_w.max(st.min_width_px).min(parent.inner_w);
                    }
                    let wrap_grid = parent.grid_cols > 0 && parent.grid_col >= parent.grid_cols;
                    let wrap_flex = parent.style.flex_wrap && parent.flex_x > parent.inner_x && parent.flex_x.saturating_add(box_w) > right_lim;
                    if wrap_grid || (parent.grid_cols == 0 && wrap_flex) {
                        finalize_flex_row(
                            &mut self.boxes[..open_box_idx],
                            &mut self.hits[..open_hit_idx],
                            parent.inner_x,
                            parent.inner_w,
                            parent.flex_line_h,
                            parent.style.justify,
                            parent.style.align_items,
                            &parent.row_items[..parent.n_row_items],
                        );
                        parent.n_row_items = 0;
                        parent.flex_line_y = parent.flex_line_y.saturating_add(parent.flex_line_h as u32 + gap as u32);
                        parent.flex_x = parent.inner_x;
                        parent.flex_line_h = 0;
                        parent.grid_col = 0;
                        parent.grid_row_start = self.nboxes;
                    } else if parent.grid_cols == 0 && !parent.style.flex_wrap && parent.flex_x > parent.inner_x && rem_w >= 24 {
                        box_w = box_w.min(rem_w);
                    }
                    box_x = parent.flex_x;
                    cur_y = parent.flex_line_y;
                } else {
                    if st.width_pct > 0 {
                        let base = (parent.inner_w as i32 * st.width_pct as i32) / 100 + st.width_calc_px as i32;
                        box_w = base.clamp(40, parent.inner_w as i32) as u16;
                    } else if st.width_px > 0 {
                        box_w = st.width_px.min(parent.inner_w);
                    }
                    if st.max_width_px > 0 {
                        box_w = box_w.min(st.max_width_px).min(parent.inner_w);
                    }
                    if st.min_width_px > 0 {
                        box_w = box_w.max(st.min_width_px).min(parent.inner_w);
                    }
                    if st.mar_left_auto && st.mar_right_auto {
                        let slack = parent.inner_w.saturating_sub(box_w);
                        box_x = parent.inner_x.saturating_add(slack / 2);
                    } else if st.mar_left_auto {
                        let slack = parent.inner_w.saturating_sub(box_w);
                        box_x = parent.inner_x.saturating_add(slack);
                    } else {
                        if st.mar_left > 0 {
                            let m = st.mar_left.min(box_w.saturating_sub(24));
                            box_x = box_x.saturating_add(m);
                            box_w = box_w.saturating_sub(m);
                        }
                        if st.mar_right > 0 {
                            box_w = box_w.saturating_sub(st.mar_right).max(24);
                        }
                    }
                    if st.mar_top > 0 {
                        cur_y = cur_y.saturating_add(st.mar_top as u32);
                    }
                }

                if style::eq_ic(tname, b"input") {
                    let typ = attr_val(inside, b"type").unwrap_or(b"text");
                    let ikind = if style::eq_ic(typ, b"hidden") {
                        InputKind::Hidden
                    } else if style::eq_ic(typ, b"submit") {
                        InputKind::Submit
                    } else if style::eq_ic(typ, b"password") {
                        InputKind::Password
                    } else {
                        InputKind::Text
                    };
                    let fidx = active_form.unwrap_or(0);
                    let iname = attr_val(inside, b"name").unwrap_or(b"");
                    let ival = attr_val(inside, b"value").unwrap_or(b"");
                    let iph = attr_val(inside, b"placeholder").unwrap_or(b"");
                    let (noff, nlen) = self.push_pool(iname).unwrap_or((0, 0));
                    let (voff, vlen) = self.push_pool(ival).unwrap_or((0, 0));
                    let (poff, plen) = self.push_pool(iph).unwrap_or((0, 0));

                    if ikind == InputKind::Hidden {
                        if self.ninputs < MAX_INPUTS {
                            self.inputs[self.ninputs] = InputDef {
                                form_idx: fidx,
                                kind: ikind,
                                name_off: noff, name_len: nlen,
                                val_off: voff, val_len: vlen,
                                ph_off: poff, ph_len: plen,
                                box_idx: 0xFFFF,
                                x: 0, y: 0, w: 0, h: 0,
                            };
                            self.ninputs += 1;
                        }
                        continue;
                    }

                    let lbl: &[u8] = if !ival.is_empty() { ival } else if !iph.is_empty() { iph } else if ikind == InputKind::Submit { b"Submit".as_slice() } else { b"".as_slice() };
                    if self.nboxes < MAX_BOXES {
                        let bi = self.nboxes;
                        let mut b = LayoutBox::empty();
                        b.x = box_x;
                        b.y = cur_y;
                        b.w = if st.width_pct > 0 || st.width_px > 0 { box_w } else if ikind == InputKind::Submit { box_w.min(140) } else { box_w.min(280) };
                        b.h = (st.cap_px as u16).saturating_add(st.pad_top + st.pad_bottom + 6);
                        b.style = st;
                b.style.bg_grad = 0;
                b.style.shadow = false;
                        if ikind == InputKind::Submit {
                            b.submit_form = fidx as u16;
                        } else if self.ninputs < MAX_INPUTS {
                            b.input_idx = self.ninputs as u16;
                        }
                        if !lbl.is_empty() {
                            if let Some((off, len)) = self.push_pool(lbl) {
                                b.text_off = off;
                                b.text_len = len;
                            }
                        }
                        self.boxes[bi] = b;
                        self.nboxes += 1;
                        if self.ninputs < MAX_INPUTS {
                            self.inputs[self.ninputs] = InputDef {
                                form_idx: fidx,
                                kind: ikind,
                                name_off: noff, name_len: nlen,
                                val_off: voff, val_len: vlen,
                                ph_off: poff, ph_len: plen,
                                box_idx: bi as u16,
                                x: b.x, y: b.y, w: b.w, h: b.h,
                            };
                            self.ninputs += 1;
                        }
                        if parent.flex_row {
                            parent.flex_line_h = parent.flex_line_h.max(b.h);
                            parent.flex_x = parent.flex_x.saturating_add(b.w).saturating_add(parent.flex_gap);
                        } else {
                            cur_y = cur_y.saturating_add(b.h as u32 + 6);
                        }
                    }
                    continue;
                }

                if self_closing || depth + 1 >= MAX_STACK {
                    continue;
                }

                let is_container_box = (st.bg >> 24) != 0
                    || (st.bg_grad >> 24) != 0
                    || st.shadow
                    || st.border_w > 0
                    || st.pad_top > 0
                    || st.pad_left > 0
                    || st.pad_right > 0
                    || st.pad_bottom > 0
                    || (parent.flex_row && !style::eq_ic(tname, b"span"))
                    || tag_is_button
                    || js_click;

                let mut box_idx = None;
                let start_y = cur_y;
                if is_container_box && self.nboxes < MAX_BOXES {
                    let bi = self.nboxes;
                    let mut cb = LayoutBox::empty();
                    cb.x = box_x;
                    cb.y = cur_y;
                    cb.w = box_w;
                    cb.h = (st.pad_top + st.pad_bottom + 14).max(1);
                    cb.style = st;
                    if has_hover {
                        cb.hover_fg = h_st.fg;
                        cb.hover_bg = h_st.bg;
                        cb.hover_border = h_st.border_col;
                    }
                    if button_is_submit && active_form.is_some() {
                        let fidx = active_form.unwrap();
                        cb.submit_form = fidx as u16;
                        if self.ninputs < MAX_INPUTS {
                            self.inputs[self.ninputs] = InputDef {
                                form_idx: fidx,
                                kind: InputKind::Submit,
                                name_off: 0, name_len: 0,
                                val_off: 0, val_len: 0,
                                ph_off: 0, ph_len: 0,
                                box_idx: bi as u16,
                                x: cb.x, y: cb.y, w: cb.w, h: cb.h,
                            };
                            self.ninputs += 1;
                        }
                    }
                    if let Some((hoff, hlen)) = active_href {
                        if let Some(existing) = parent.link_idx {
                            cb.link_idx = existing;
                        } else if self.nhits < MAX_HITS {
                            let hidx = self.nhits as u16;
                            self.hits[self.nhits] = HitLink {
                                x: box_x,
                                y: cur_y,
                                w: box_w,
                                h: cb.h,
                                href_off: hoff,
                                href_len: hlen,
                            };
                            self.nhits += 1;
                            opened_link_idx = Some(hidx);
                            cb.link_idx = hidx;
                        }
                    }
                    self.boxes[bi] = cb;
                    self.nboxes += 1;
                    box_idx = Some(bi);
                }

                let pad_inset_x = st.pad_left.saturating_add(st.border_w as u16);
                let pad_trim_w = pad_inset_x.saturating_add(st.pad_right).saturating_add(st.border_w as u16);
                let inner_x = box_x.saturating_add(pad_inset_x);
                let inner_w = box_w.saturating_sub(pad_trim_w).max(24);
                cur_y = cur_y.saturating_add(st.pad_top as u32 + st.border_w as u32);

                let is_grid = st.display == Display::Grid;
                let grid_cols: u8 = if is_grid {
                    if st.grid_cols > 0 {
                        st.grid_cols.clamp(1, 8)
                    } else if st.grid_min_px > 0 {
                        let g = st.gap;
                        ((inner_w.saturating_add(g)) / (st.grid_min_px.saturating_add(g).max(48))).clamp(1, 8) as u8
                    } else {
                        2
                    }
                } else {
                    0
                };
                let is_flex_row = is_grid || (st.display == Display::Flex && st.flex_dir == FlexDir::Row);
                let flex_cell_w = if is_grid {
                    let g = st.gap;
                    let gaps = g.saturating_mul((grid_cols as u16).saturating_sub(1));
                    (inner_w.saturating_sub(gaps) / (grid_cols as u16).max(1)).max(40)
                } else if is_flex_row && st.justify == JUSTIFY_START && !st.flex_wrap {
                    let cols = count_row_children(&html[i..], tname);
                    if cols > 0 {
                        let gap = st.gap;
                        let gaps = gap.saturating_mul((cols as u16).saturating_sub(1));
                        (inner_w.saturating_sub(gaps) / (cols as u16)).max(48)
                    } else {
                        0
                    }
                } else {
                    0
                };

                let inherited_link = if tag_is_a || js_click {
                    opened_link_idx
                } else {
                    opened_link_idx.or(stack[depth].link_idx)
                };
                let inherited_bg = if (st.bg >> 24) != 0 { st.bg } else { stack[depth].paint_bg };
                depth += 1;
                stack[depth] = StackFrame {
                    style: st,
                    anc: Ancestor::from_slices(tname, id_a, cls_a),
                    inner_x,
                    inner_w,
                    paint_bg: inherited_bg,
                    box_idx,
                    start_y,
                    flex_row: is_flex_row,
                    flex_x: inner_x,
                    flex_line_y: cur_y,
                    flex_line_h: 0,
                    flex_gap: st.gap.max(if style::eq_ic(tname, b"tr") { 0 } else { 6 }),
                    flex_cell_w,
                    row_items: [(0, 0, 0, 0); 12],
                    n_row_items: 0,
                    child_box_start: open_box_idx,
                    child_hit_start: open_hit_idx,
                    is_tr: style::eq_ic(tname, b"tr"),
                    tr_box_start: self.nboxes,
                    grid_cols,
                    grid_col: 0,
                    grid_row_start: self.nboxes,
                    is_form: tag_is_form,
                    link_idx: inherited_link,
                    submit_form: if button_is_submit { active_form } else { None },
                    tag_is_a: tag_is_a || js_click,
                    tag_is_li: style::eq_ic(tname, b"li"),
                };
                continue;
            }

            let start = i;
            while i < n && html[i] != b'<' {
                i += 1;
            }
            if skip_depth > 0 {
                continue;
            }
            let frame = &mut stack[depth];
            let st = frame.style;
            if st.display == Display::None {
                continue;
            }
            let mut clean = [0u8; 512];
            let mut clen = 0usize;
            if frame.tag_is_li {
                clean[0] = b'-';
                clean[1] = b' ';
                clen = 2;
                frame.tag_is_li = false;
            }
            let ntxt = normalize_text(&html[start..i], &mut clean[clen..]);
            if ntxt == 0 {
                continue;
            }
            clen += ntxt;
            let text_slice = &clean[..clen];

            let char_w = ((st.cap_px as u16 * 5) / 8).max(6);
            let line_h = (st.cap_px as u16).saturating_add(6);

            let (avail_x, avail_w) = if frame.flex_row {
                let gap = frame.flex_gap;
                let right_lim = frame.inner_x.saturating_add(frame.inner_w);
                let est = (clen as u16).saturating_mul(char_w).saturating_add(st.pad_left.saturating_add(st.pad_right).saturating_add(12));
                let mut w = if frame.flex_cell_w > 0 { frame.flex_cell_w } else { est.min(frame.inner_w / 2).max(48) };
                if frame.style.flex_wrap && frame.flex_x > frame.inner_x && frame.flex_x.saturating_add(w) > right_lim {
                    frame.flex_line_y = frame.flex_line_y.saturating_add(frame.flex_line_h as u32 + gap as u32);
                    frame.flex_x = frame.inner_x;
                    frame.flex_line_h = 0;
                } else if frame.grid_cols == 0 && !frame.style.flex_wrap && frame.flex_x > frame.inner_x {
                    w = w.min(right_lim.saturating_sub(frame.flex_x).max(24));
                }
                (frame.flex_x, w)
            } else {
                (frame.inner_x, frame.inner_w)
            };

            let chars_per_line = ((avail_w.saturating_sub(6)) / char_w).max(4) as usize;
            let mut pos = 0usize;
            while pos < text_slice.len() && self.nboxes < MAX_BOXES {
                let rem = text_slice.len() - pos;
                let mut take = rem.min(chars_per_line);
                if take < rem {
                    let mut back = take;
                    while back > 0 && text_slice[pos + back] != b' ' {
                        back -= 1;
                    }
                    if back > 2 {
                        take = back;
                    }
                }
                let line = style::trim_ascii(&text_slice[pos..pos + take]);
                pos += take;
                while pos < text_slice.len() && text_slice[pos] == b' ' {
                    pos += 1;
                }
                if line.is_empty() {
                    continue;
                }
                let mut b = LayoutBox::empty();
                b.x = avail_x;
                b.y = if frame.flex_row { frame.flex_line_y } else { cur_y };
                b.w = avail_w;
                b.h = line_h;
                b.style = st;
                b.style.bg_grad = 0;
                b.style.shadow = false;
                if frame.box_idx.is_some() {
                    b.style.bg = 0;
                    b.style.border_w = 0;
                    b.style.border_col = 0;
                    b.style.pad_left = 0;
                    b.style.pad_top = 0;
                }
                if let Some((off, len)) = self.push_pool(line) {
                    b.text_off = off;
                    b.text_len = len;
                }
                if let Some((hoff, hlen)) = active_href {
                    if frame.link_idx.is_some() {
                        b.link_idx = frame.link_idx.unwrap();
                    } else if self.nhits < MAX_HITS {
                        let hidx = self.nhits as u16;
                        self.hits[self.nhits] = HitLink {
                            x: b.x,
                            y: b.y,
                            w: ((line.len() as u16).saturating_mul(char_w).saturating_add(8)).min(b.w),
                            h: b.h,
                            href_off: hoff,
                            href_len: hlen,
                        };
                        b.link_idx = hidx;
                        self.nhits += 1;
                    }
                }
                self.boxes[self.nboxes] = b;
                self.nboxes += 1;

                if frame.flex_row {
                    frame.flex_line_h = frame.flex_line_h.max(b.h);
                    frame.flex_x = frame.flex_x.saturating_add(avail_w).saturating_add(frame.flex_gap);
                } else {
                    cur_y = cur_y.saturating_add(b.h as u32);
                }
            }
        }

        while depth > 0 {
            let f = stack[depth];
            if f.flex_row && f.flex_line_h > 0 {
                cur_y = f.flex_line_y.saturating_add(f.flex_line_h as u32);
            }
            cur_y = cur_y.saturating_add(f.style.pad_bottom as u32 + f.style.border_w as u32);
            if let Some(bi) = f.box_idx {
                self.boxes[bi].h = cur_y.saturating_sub(f.start_y).max(1).min(u16::MAX as u32) as u16;
            }
            depth -= 1;
        }
        self.doc_h = cur_y.saturating_add(18);
        for inp in &mut self.inputs[..self.ninputs] {
            if (inp.box_idx as usize) < self.nboxes {
                let b = self.boxes[inp.box_idx as usize];
                inp.x = b.x;
                inp.y = b.y;
                inp.w = b.w;
                inp.h = b.h;
            }
        }
    }

    /// Hit-test a logical coordinate against single-tab chrome (`1` tab) and document elements.
    pub fn hit_test(&self, px: u16, py: u16, vw: u16, vh: u16, scroll_y: u32) -> HitTarget {
        self.hit_test_full(px, py, vw, vh, scroll_y, 1)
    }

    /// Hit-test a logical coordinate across the Dira 2.5 nav bar, tab strip, scrollbar, forms, and links.
    pub fn hit_test_full(&self, px: u16, py: u16, vw: u16, vh: u16, scroll_y: u32, tab_count: usize) -> HitTarget {
        if py < NAV_BAR_H {
            if (6..32).contains(&px) {
                return HitTarget::BackBtn;
            }
            if (36..62).contains(&px) {
                return HitTarget::ForwardBtn;
            }
            if (66..92).contains(&px) {
                return HitTarget::ReloadBtn;
            }
            if (96..122).contains(&px) {
                return HitTarget::HomeBtn;
            }
            if px >= 126 && px < vw.saturating_sub(6) {
                return HitTarget::UrlBar;
            }
            return HitTarget::None;
        }
        if py < CHROME_H {
            let ntabs = tab_count.clamp(1, 4);
            let tab_w = ((vw.saturating_sub(36)) / ntabs as u16).clamp(80, 170);
            for i in 0..ntabs {
                let tx = 6u16.saturating_add((i as u16).saturating_mul(tab_w + 4));
                if px >= tx && px < tx + tab_w {
                    if ntabs > 1 && px >= tx + tab_w.saturating_sub(18) {
                        return HitTarget::TabClose(i as u8);
                    }
                    return HitTarget::TabSelect(i as u8);
                }
            }
            if ntabs < 4 {
                let plus_x = 6u16.saturating_add((ntabs as u16).saturating_mul(tab_w + 4));
                if px >= plus_x && px < plus_x + 22 {
                    return HitTarget::TabNew;
                }
            }
            return HitTarget::None;
        }
        if px >= vw.saturating_sub(SCROLLBAR_W) && vh > CHROME_H {
            let track_h = (vh - CHROME_H) as u32;
            let rel = (py - CHROME_H) as u32;
            let ratio = ((rel.saturating_mul(1000)) / track_h.max(1)).min(1000) as u16;
            return HitTarget::ScrollTrack(ratio);
        }
        let doc_y = scroll_y.saturating_add((py - CHROME_H) as u32);
        for (idx, inp) in self.inputs[..self.ninputs].iter().enumerate().rev() {
            if inp.kind == InputKind::Hidden {
                continue;
            }
            if px >= inp.x && px < inp.x.saturating_add(inp.w) && doc_y >= inp.y && doc_y < inp.y.saturating_add(inp.h as u32) {
                return match inp.kind {
                    InputKind::Submit => HitTarget::FormSubmit(inp.form_idx),
                    InputKind::Text | InputKind::Password => HitTarget::FormInput(idx as u8),
                    InputKind::Hidden => HitTarget::None,
                };
            }
        }
        for idx in (0..self.nhits).rev() {
            let h = self.hits[idx];
            if px >= h.x && px < h.x.saturating_add(h.w) && doc_y >= h.y && doc_y < h.y.saturating_add(h.h as u32) {
                return HitTarget::Link(idx as u16);
            }
        }
        HitTarget::None
    }

    /// Single-tab wrapper for `encode_frame_full` preserving the existing host/fuzzer API.
    pub fn encode_frame(
        &self,
        url_bar: &[u8],
        is_https: bool,
        url_editing: bool,
        vw: u16,
        vh: u16,
        scroll_y: u32,
        out: &mut [u8],
    ) -> usize {
        self.encode_frame_full(url_bar, is_https, url_editing, vw, vh, scroll_y, &[b"Dira 2.5"], 0, None, &[], None, out)
    }

    /// Encode the complete Dira 2.5 frame (`NAV_BAR_H` + `TAB_BAR_H` + interactive forms + `:hover`) into `SYS_CELL_DRAW`.
    pub fn encode_frame_full(
        &self,
        url_bar: &[u8],
        is_https: bool,
        url_editing: bool,
        vw: u16,
        vh: u16,
        scroll_y: u32,
        tab_titles: &[&[u8]],
        active_tab: usize,
        focused_input: Option<u8>,
        input_vals: &[&[u8]],
        hover_pt: Option<(u16, u16)>,
        out: &mut [u8],
    ) -> usize {
        let mut enc = Encoder::new(out);

        // 1. Page background fill
        enc.clip(0, 0, vw, vh);
        enc.fill(0, 0, vw, vh, self.bg_color);

        // 2. Top nav bar (0..NAV_BAR_H) and compact tab bar (NAV_BAR_H..CHROME_H)
        enc.fill(0, 0, vw, CHROME_H, 0xFF_16_12_10);
        enc.fill(0, NAV_BAR_H.saturating_sub(1), vw, 1, 0xFF_2A_22_1C);
        enc.fill(0, CHROME_H.saturating_sub(1), vw, 1, 0xFF_3A_2F_26);

        let nav_btns: &[(u16, &[u8], u32)] = &[
            (6, b"<", 0xFF_F2_EA_DC),
            (36, b">", 0xFF_D4_C8_B8),
            (66, b"R", 0xFF_F2_C1_4E),
            (96, b"H", 0xFF_7A_E2_A8),
        ];
        for &(bx, lbl, fg) in nav_btns {
            enc.fill(bx, 6, 26, 26, 0xFF_25_1E_19);
            enc.border(bx, 6, 26, 26, 1, 0xFF_5E_47_21);
            enc.text(bx + 8, 13, 0, 11, fg, lbl);
        }

        // Omnibox pill
        let bar_x = 128u16;
        let bar_w = vw.saturating_sub(bar_x + 8).max(48);
        let pill_bg = if url_editing { 0xFF_0E_0B_09 } else { 0xFF_20_1A_16 };
        let pill_bd = if url_editing { 0xFF_F2_C1_4E } else { 0xFF_4A_3B_2F };
        enc.fill(bar_x, 5, bar_w, 28, pill_bg);
        enc.border(bar_x, 5, bar_w, 28, 1, pill_bd);

        // Malachite HTTPS badge or slate HTTP badge inside Omnibox
        let (badge_bg, badge_bd, badge_fg, badge_txt): (u32, u32, u32, &[u8]) = if is_https {
            (0xFF_16_48_32, 0xFF_2E_9E_6A, 0xFF_7A_E2_A8, b"HTTPS")
        } else if url_bar.starts_with(b"dira:") || url_bar.starts_with(b"file:") {
            (0xFF_2A_22_1C, 0xFF_7C_60_35, 0xFF_F2_C1_4E, b"DIRA")
        } else {
            (0xFF_2A_25_20, 0xFF_5A_4E_44, 0xFF_C4_B6_A4, b"HTTP")
        };
        enc.fill(bar_x + 5, 9, 44, 20, badge_bg);
        enc.border(bar_x + 5, 9, 44, 20, 1, badge_bd);
        enc.text(bar_x + 10, 14, 0, 10, badge_fg, badge_txt);

        let url_x = bar_x + 56;
        let max_chars = ((bar_w.saturating_sub(62)) / 7).max(4) as usize;
        let shown_url = if url_bar.len() > max_chars {
            &url_bar[url_bar.len() - max_chars..]
        } else {
            url_bar
        };
        if !shown_url.is_empty() {
            enc.text(url_x, 14, 0, 11, 0xFF_F2_EA_DC, shown_url);
        } else if url_editing {
            enc.text(url_x, 14, 0, 11, 0xFF_F2_C1_4E, b"_");
        }

        // Tab strip row (y = NAV_BAR_H..CHROME_H)
        let ntabs = tab_titles.len().clamp(1, 4);
        let tab_w = ((vw.saturating_sub(36)) / ntabs as u16).clamp(80, 170);
        for i in 0..ntabs {
            let tx = 6u16.saturating_add((i as u16).saturating_mul(tab_w + 4));
            let is_act = i == active_tab;
            let tbg = if is_act { 0xFF_2A_21_1A } else { 0xFF_1B_16_13 };
            let tbd = if is_act { 0xFF_C8_96_3A } else { 0xFF_3A_2F_26 };
            let tfg = if is_act { 0xFF_F2_C1_4E } else { 0xFF_B8_A9_9A };
            enc.fill(tx, NAV_BAR_H + 2, tab_w, TAB_BAR_H - 4, tbg);
            enc.border(tx, NAV_BAR_H + 2, tab_w, TAB_BAR_H - 4, 1, tbd);
            let title = tab_titles.get(i).copied().unwrap_or(b"Tab");
            let max_tc = ((tab_w.saturating_sub(24)) / 6).max(3) as usize;
            let shown_t = if title.is_empty() {
                b"Tab".as_slice()
            } else if title.len() > max_tc {
                &title[..max_tc]
            } else {
                title
            };
            enc.text(tx + 6, NAV_BAR_H + 6, 0, 9, tfg, shown_t);
            if ntabs > 1 {
                enc.text(tx + tab_w.saturating_sub(12), NAV_BAR_H + 6, 0, 9, 0xFF_9E_8F_80, b"x");
            }
        }
        if ntabs < 4 {
            let px = 6u16.saturating_add((ntabs as u16).saturating_mul(tab_w + 4));
            enc.fill(px, NAV_BAR_H + 2, 22, TAB_BAR_H - 4, 0xFF_25_1E_19);
            enc.border(px, NAV_BAR_H + 2, 22, TAB_BAR_H - 4, 1, 0xFF_4A_3B_2F);
            enc.text(px + 7, NAV_BAR_H + 6, 0, 10, 0xFF_F2_C1_4E, b"+");
        }

        // 3. Clipped page viewport
        let body_h = vh.saturating_sub(CHROME_H);
        if body_h == 0 {
            return enc.len;
        }
        let body_w = vw.saturating_sub(SCROLLBAR_W);
        enc.clip(0, CHROME_H, body_w, body_h);

        let vis_top = scroll_y;
        let vis_bot = scroll_y.saturating_add(body_h as u32);
        let hover_doc = hover_pt.and_then(|(hx, hy)| {
            if hy >= CHROME_H && hx < body_w {
                Some((hx, scroll_y.saturating_add((hy - CHROME_H) as u32)))
            } else {
                None
            }
        });

        for bx in &self.boxes[..self.nboxes] {
            let box_bot = bx.y.saturating_add(bx.h as u32);
            if box_bot <= vis_top || bx.y >= vis_bot {
                continue;
            }
            let top_raw = (bx.y as i64 - vis_top as i64) + CHROME_H as i64;
            let bot_raw = top_raw + bx.h as i64;
            let vy0 = top_raw.max(CHROME_H as i64).min(vh as i64);
            let vy1 = bot_raw.min(vh as i64).max(vy0);
            if vy1 <= vy0 {
                continue;
            }
            let vtop = vy0 as u16;
            let vh_vis = (vy1 - vy0) as u16;

            if bx.is_hr {
                enc.fill(bx.x, vtop, bx.w, 1, bx.style.fg);
                continue;
            }
            let is_hov = hover_doc.is_some_and(|(hx, hy)| {
                hx >= bx.x && hx < bx.x.saturating_add(bx.w) && hy >= bx.y && hy < bx.y.saturating_add(bx.h as u32)
            });
            let draw_bg = if is_hov && (bx.hover_bg >> 24) != 0 { bx.hover_bg } else { bx.style.bg };
            let is_inp_focused = bx.input_idx != 0xFFFF && focused_input == Some(bx.input_idx as u8);
            let draw_bd = if is_inp_focused {
                0xFF_F2_C1_4E
            } else if is_hov && (bx.hover_border >> 24) != 0 {
                bx.hover_border
            } else {
                bx.style.border_col
            };
            let draw_fg = if is_hov && (bx.hover_fg >> 24) != 0 { bx.hover_fg } else { bx.style.fg };

            if bx.style.shadow {
                let sx = bx.x.saturating_add(2).min(body_w.saturating_sub(1));
                let sw = bx.w.min(body_w.saturating_sub(sx));
                let sy = vtop.saturating_add(vh_vis).min(vh.saturating_sub(1));
                let sh = 2u16.min(vh.saturating_sub(sy));
                if sw > 0 && sh > 0 {
                    enc.fill(sx, sy, sw, sh, 0x48_00_00_00);
                }
            }
            if !is_hov && (bx.style.bg_grad >> 24) != 0 && (draw_bg >> 24) != 0 && vh_vis >= 2 {
                let bands = vh_vis.min(8);
                let mut cur_b = 0u16;
                for k in 0..bands {
                    let y0 = (k * vh_vis) / bands;
                    let y1 = ((k + 1) * vh_vis) / bands;
                    let bh = y1.saturating_sub(y0);
                    if bh == 0 {
                        continue;
                    }
                    let col = lerp_argb(draw_bg, bx.style.bg_grad, k as u32, (bands - 1).max(1) as u32);
                    enc.fill(bx.x, vtop.saturating_add(y0), bx.w, bh, col);
                    cur_b = y1;
                }
                if cur_b < vh_vis {
                    enc.fill(bx.x, vtop.saturating_add(cur_b), bx.w, vh_vis - cur_b, bx.style.bg_grad);
                }
            } else if (draw_bg >> 24) != 0 {
                enc.fill(bx.x, vtop, bx.w, vh_vis, draw_bg);
            }
            if bx.style.border_w > 0 && (draw_bd >> 24) != 0 {
                let th = bx.style.border_w as u16;
                if top_raw >= CHROME_H as i64 && bot_raw <= vh as i64 {
                    enc.border(bx.x, vtop, bx.w, vh_vis, bx.style.border_w, draw_bd);
                } else {
                    if top_raw >= CHROME_H as i64 {
                        enc.fill(bx.x, vtop, bx.w, th.min(vh_vis), draw_bd);
                    }
                    if bot_raw <= vh as i64 {
                        let bh = th.min(vh_vis);
                        enc.fill(bx.x, (vy1 as u16).saturating_sub(bh), bx.w, bh, draw_bd);
                    }
                    enc.fill(bx.x, vtop, th.min(bx.w), vh_vis, draw_bd);
                    if bx.w > th {
                        enc.fill(bx.x.saturating_add(bx.w).saturating_sub(th), vtop, th, vh_vis, draw_bd);
                    }
                }
            }
            if bx.img_id > 0 {
                let loaded = self.images[..self.nimages].iter().any(|im| im.id == bx.img_id && im.loaded);
                if loaded {
                    let cut_top = (CHROME_H as i64 - top_raw).max(0) as u16;
                    if cut_top < bx.img_h {
                        let draw_w = bx.w.min(bx.img_w);
                        let draw_h = (bx.img_h - cut_top).min(vh_vis);
                        if draw_w > 0 && draw_h > 0 {
                            enc.image(bx.img_id, bx.x, vtop, 0, cut_top, draw_w, draw_h);
                        }
                    }
                    continue;
                }
            }
            let live_txt: Option<&[u8]> = if bx.input_idx != 0xFFFF {
                let ii = bx.input_idx as usize;
                let v = input_vals.get(ii).copied().unwrap_or(b"");
                if !v.is_empty() { Some(v) } else if is_inp_focused { Some(b"_") } else { None }
            } else {
                None
            };
            let txt: &[u8] = if let Some(lt) = live_txt {
                if bx.input_idx != 0xFFFF
                    && (bx.input_idx as usize) < self.ninputs
                    && self.inputs[bx.input_idx as usize].kind == InputKind::Password
                    && lt != b"_"
                {
                    b"********"
                } else {
                    lt
                }
            } else if bx.text_len > 0 {
                let s = bx.text_off as usize;
                let e = s.saturating_add(bx.text_len as usize).min(self.pool_len);
                &self.pool[s..e]
            } else {
                b""
            };
            if !txt.is_empty() && top_raw >= CHROME_H as i64 {
                let est = (txt.len() as u16).saturating_mul(((bx.style.cap_px as u16 * 5) / 8).max(6));
                let tx = match bx.style.text_align {
                    TextAlign::Left => bx.x.saturating_add(bx.style.pad_left),
                    TextAlign::Center => bx.x.saturating_add(bx.w.saturating_sub(est) / 2),
                    TextAlign::Right => bx.x.saturating_add(bx.w.saturating_sub(est).saturating_sub(bx.style.pad_right)),
                };
                let ty = vtop.saturating_add(bx.style.pad_top).saturating_add(2);
                enc.text(tx, ty, 0, bx.style.cap_px, draw_fg, txt);
                if bx.style.underline {
                    let uw = est.min(bx.w);
                    enc.fill(tx, ty.saturating_add(bx.style.cap_px as u16 + 1), uw, 1, draw_fg);
                }
            }
        }

        // 4. Proportional Scrollbar track & thumb
        enc.clip(0, CHROME_H, vw, body_h);
        let sbx = vw.saturating_sub(SCROLLBAR_W);
        enc.fill(sbx, CHROME_H, SCROLLBAR_W, body_h, 0xFF_26_1F_1A);
        if self.doc_h > body_h as u32 {
            let thumb_h = ((body_h as u32 * body_h as u32) / self.doc_h.max(1)).clamp(16, body_h as u32) as u16;
            let max_scroll = self.doc_h.saturating_sub(body_h as u32).max(1);
            let travel = body_h.saturating_sub(thumb_h) as u32;
            let thumb_y = CHROME_H.saturating_add(((scroll_y.min(max_scroll) * travel) / max_scroll) as u16);
            enc.fill(sbx + 2, thumb_y, SCROLLBAR_W.saturating_sub(4), thumb_h, 0xFF_C8_96_3A);
        }

        enc.len
    }
}

fn is_hidden_container(tname: &[u8]) -> bool {
    style::eq_ic(tname, b"script")
        || style::eq_ic(tname, b"style")
        || style::eq_ic(tname, b"head")
        || style::eq_ic(tname, b"template")
        || style::eq_ic(tname, b"noscript")
}

fn parse_svg_viewbox_dims(inside: &[u8]) -> (Option<u16>, Option<u16>) {
    let Some(vb) = attr_val(inside, b"viewBox") else {
        return (None, None);
    };
    let mut vals = [0u16; 4];
    let mut n = 0usize;
    for tok in vb.split(|&b| b.is_ascii_whitespace() || b == b',') {
        let tok = style::trim_ascii(tok);
        if tok.is_empty() { continue; }
        if let Some(px) = style::parse_px(tok) {
            if n < 4 { vals[n] = px; n += 1; }
        }
    }
    if n == 4 && vals[2] > 0 && vals[3] > 0 {
        (Some(vals[2]), Some(vals[3]))
    } else {
        (None, None)
    }
}

fn lerp_argb(c0: u32, c1: u32, num: u32, den: u32) -> u32 {
    let den = den.max(1);
    let mix = |shift: u32| -> u32 {
        let a = (c0 >> shift) & 0xFF;
        let b = (c1 >> shift) & 0xFF;
        let v = (a * (den - num) + b * num) / den;
        (v & 0xFF) << shift
    };
    mix(24) | mix(16) | mix(8) | mix(0)
}

#[allow(clippy::too_many_arguments)]
fn finalize_flex_row(
    boxes: &mut [LayoutBox],
    hits: &mut [HitLink],
    inner_x: u16,
    inner_w: u16,
    line_h: u16,
    justify: u8,
    align_items: u8,
    items: &[(usize, usize, u16, u16)],
) {
    if items.is_empty() || (justify == JUSTIFY_START && align_items != ALIGN_CENTER) {
        return;
    }
    let right_lim = inner_x.saturating_add(inner_w);
    let mut row_end = inner_x;
    for &(_, _, x_end, _) in items {
        row_end = row_end.max(x_end);
    }
    let slack = right_lim.saturating_sub(row_end);
    let n = items.len();
    for (idx, &(b0, h0, _, ih)) in items.iter().enumerate() {
        let b1 = items.get(idx + 1).map_or(boxes.len(), |n| n.0).min(boxes.len());
        let h1 = items.get(idx + 1).map_or(hits.len(), |n| n.1).min(hits.len());
        let dx: u16 = match justify {
            JUSTIFY_CENTER => slack / 2,
            JUSTIFY_END => slack,
            JUSTIFY_BETWEEN if n >= 2 => ((slack as usize * idx) / (n - 1)) as u16,
            _ => 0,
        };
        let dy: u32 = if align_items == ALIGN_CENTER && line_h > ih {
            ((line_h - ih) / 2) as u32
        } else {
            0
        };
        if dx == 0 && dy == 0 {
            continue;
        }
        if b0 < b1 {
            for b in &mut boxes[b0..b1] {
                let max_x = right_lim.saturating_sub(b.w);
                b.x = b.x.saturating_add(dx).min(max_x);
                b.y = b.y.saturating_add(dy);
            }
        }
        if h0 < h1 {
            for h in &mut hits[h0..h1] {
                let max_x = right_lim.saturating_sub(h.w);
                h.x = h.x.saturating_add(dx).min(max_x);
                h.y = h.y.saturating_add(dy);
            }
        }
    }
}

/// Bounded single-pass lookahead to count direct child items inside a `<tr>` or flex row.
fn count_row_children(rest: &[u8], parent_tag: &[u8]) -> usize {
    let lim = rest.len().min(4096);
    let mut i = 0usize;
    let mut depth = 0i32;
    let mut count = 0usize;
    let mut in_tr_cell = 0usize;
    let want_cells = style::eq_ic(parent_tag, b"tr");
    while i < lim {
        if rest[i] != b'<' {
            i += 1;
            continue;
        }
        let Some(gt) = find_byte(rest, i + 1, b'>') else {
            break;
        };
        let inside = style::trim_ascii(&rest[i + 1..gt]);
        i = gt + 1;
        if inside.is_empty() || inside[0] == b'!' || inside[0] == b'?' {
            continue;
        }
        if inside[0] == b'/' {
            let cn = tag_name(&inside[1..]);
            if depth == 0 && style::eq_ic(cn, parent_tag) {
                break;
            }
            depth = (depth - 1).max(0);
            continue;
        }
        let tn = tag_name(inside);
        let self_cl = inside.last() == Some(&b'/') || style::eq_ic(tn, b"img") || style::eq_ic(tn, b"input") || style::eq_ic(tn, b"br");
        if want_cells {
            if depth == 0 && (style::eq_ic(tn, b"td") || style::eq_ic(tn, b"th")) {
                in_tr_cell += 1;
            }
        } else if depth == 0 && !style::eq_ic(tn, b"style") && !style::eq_ic(tn, b"script") {
            count += 1;
        }
        if !self_cl {
            depth += 1;
        }
    }
    let res = if want_cells { in_tr_cell } else { count };
    res.min(8)
}

/// Binary encoder for AFR-0001 Section 7.10 `SYS_CELL_DRAW` command streams.
pub struct Encoder<'a> {
    buf: &'a mut [u8],
    pub len: usize,
    pub cmds: usize,
}

impl<'a> Encoder<'a> {
    pub fn new(buf: &'a mut [u8]) -> Self {
        Self { buf, len: 0, cmds: 0 }
    }

    fn room(&self, need: usize) -> bool {
        self.cmds < MAX_COMMANDS
            && self.len.checked_add(need).map_or(false, |e| e <= self.buf.len() && e <= MAX_STREAM_BYTES)
    }

    fn put_u8(&mut self, v: u8) {
        self.buf[self.len] = v;
        self.len += 1;
    }

    fn put_u16(&mut self, v: u16) {
        let b = v.to_le_bytes();
        self.buf[self.len..self.len + 2].copy_from_slice(&b);
        self.len += 2;
    }

    fn put_u32(&mut self, v: u32) {
        let b = v.to_le_bytes();
        self.buf[self.len..self.len + 4].copy_from_slice(&b);
        self.len += 4;
    }

    pub fn clip(&mut self, x: u16, y: u16, w: u16, h: u16) -> bool {
        if !self.room(12) { return false; }
        self.put_u8(OP_CLIP);
        self.put_u8(0);
        self.put_u16(12);
        self.put_u16(x);
        self.put_u16(y);
        self.put_u16(w);
        self.put_u16(h);
        self.cmds += 1;
        true
    }

    pub fn fill(&mut self, x: u16, y: u16, w: u16, h: u16, rgba: u32) -> bool {
        if !self.room(16) { return false; }
        self.put_u8(OP_FILL);
        self.put_u8(0);
        self.put_u16(16);
        self.put_u16(x);
        self.put_u16(y);
        self.put_u16(w);
        self.put_u16(h);
        self.put_u32(rgba);
        self.cmds += 1;
        true
    }

    pub fn border(&mut self, x: u16, y: u16, w: u16, h: u16, thick: u8, rgba: u32) -> bool {
        if !self.room(20) { return false; }
        self.put_u8(OP_BORDER);
        self.put_u8(0);
        self.put_u16(20);
        self.put_u16(x);
        self.put_u16(y);
        self.put_u16(w);
        self.put_u16(h);
        self.put_u8(thick);
        self.put_u8(0);
        self.put_u8(0);
        self.put_u8(0);
        self.put_u32(rgba);
        self.cmds += 1;
        true
    }

    /// Op 4 TEXT: 16-byte aligned head `(op, 0, n, x, y, nbytes, face, cap, rgba)` + UTF-8 padded to 4.
    pub fn text(&mut self, x: u16, y: u16, face: u8, cap: u8, rgba: u32, utf8: &[u8]) -> bool {
        if utf8.is_empty() || face > 2 {
            return false;
        }
        let nbytes = utf8.len().min(MAX_TEXT_BYTES);
        let mut valid_len = nbytes;
        while valid_len > 0 && core::str::from_utf8(&utf8[..valid_len]).is_err() {
            valid_len -= 1;
        }
        if valid_len == 0 {
            return false;
        }
        let padded = (valid_len + 3) & !3;
        let total = 16 + padded;
        if !self.room(total) { return false; }
        self.put_u8(OP_TEXT);
        self.put_u8(0);
        self.put_u16(total as u16);
        self.put_u16(x);
        self.put_u16(y);
        self.put_u16(valid_len as u16);
        self.put_u8(face);
        self.put_u8(cap.clamp(4, 45));
        self.put_u32(rgba);
        self.buf[self.len..self.len + valid_len].copy_from_slice(&utf8[..valid_len]);
        self.len += valid_len;
        for _ in valid_len..padded {
            self.put_u8(0);
        }
        self.cmds += 1;
        true
    }

    pub fn image(&mut self, id: u16, x: u16, y: u16, sx: u16, sy: u16, sw: u16, sh: u16) -> bool {
        if !self.room(20) { return false; }
        self.put_u8(OP_IMAGE);
        self.put_u8(0);
        self.put_u16(20);
        self.put_u16(id);
        self.put_u16(0);
        self.put_u16(x);
        self.put_u16(y);
        self.put_u16(sx);
        self.put_u16(sy);
        self.put_u16(sw);
        self.put_u16(sh);
        self.cmds += 1;
        true
    }
}

/// Strict validator for AFR-0001 Section 7.10 `SYS_CELL_DRAW` streams (reused in tests and kernel).
pub fn validate_stream(data: &[u8]) -> Result<usize, &'static str> {
    if data.is_empty() || data.len() > MAX_STREAM_BYTES || (data.len() & 3) != 0 {
        return Err("bad stream len");
    }
    let mut off = 0usize;
    let mut count = 0usize;
    while off < data.len() {
        if count >= MAX_COMMANDS || off + 4 > data.len() {
            return Err("bad command frame");
        }
        let op = data[off];
        let pad = data[off + 1];
        let n = u16::from_le_bytes([data[off + 2], data[off + 3]]) as usize;
        if pad != 0 || n < 8 || (n & 3) != 0 || off + n > data.len() {
            return Err("bad header");
        }
        match op {
            OP_CLIP => {
                if n != 12 { return Err("bad clip len"); }
            }
            OP_FILL => {
                if n != 16 { return Err("bad fill len"); }
            }
            OP_BORDER => {
                if n != 20 || data[off + 13] != 0 || data[off + 14] != 0 || data[off + 15] != 0 {
                    return Err("bad border");
                }
            }
            OP_TEXT => {
                if n < 20 { return Err("short text"); }
                let nbytes = u16::from_le_bytes([data[off + 8], data[off + 9]]) as usize;
                let face = data[off + 10];
                if face > 2 || nbytes == 0 || nbytes > MAX_TEXT_BYTES {
                    return Err("bad text header");
                }
                let expected = 16 + ((nbytes + 3) & !3);
                if n != expected {
                    return Err("bad text len");
                }
                let txt = &data[off + 16..off + 16 + nbytes];
                if core::str::from_utf8(txt).is_err() {
                    return Err("bad utf8");
                }
                for &p in &data[off + 16 + nbytes..off + n] {
                    if p != 0 { return Err("nonzero text pad"); }
                }
            }
            OP_IMAGE => {
                if n != 20 || data[off + 6] != 0 || data[off + 7] != 0 {
                    return Err("bad image");
                }
            }
            _ => return Err("unknown op"),
        }
        off += n;
        count += 1;
    }
    Ok(count)
}

fn find_byte(s: &[u8], mut i: usize, target: u8) -> Option<usize> {
    while i < s.len() {
        if s[i] == target {
            return Some(i);
        }
        i += 1;
    }
    None
}

fn skip_comment(html: &[u8], mut i: usize) -> Option<usize> {
    if i + 3 < html.len() && &html[i..i + 4] == b"<!--" {
        i += 4;
        while i + 2 < html.len() && &html[i..i + 3] != b"-->" {
            i += 1;
        }
        return Some((i + 3).min(html.len()));
    }
    None
}

fn find_close_tag(html: &[u8], mut i: usize, name: &[u8]) -> Option<(usize, usize)> {
    while i + 2 + name.len() <= html.len() {
        if html[i] == b'<' && html[i + 1] == b'/' && style::eq_ic(&html[i + 2..i + 2 + name.len()], name) {
            let after = i + 2 + name.len();
            if after == html.len() || html[after] == b'>' || html[after].is_ascii_whitespace() {
                let end = find_byte(html, after, b'>').map_or(html.len(), |gt| gt + 1);
                return Some((i, end));
            }
        }
        i += 1;
    }
    None
}

fn tag_name(raw: &[u8]) -> &[u8] {
    let s = style::trim_ascii(raw);
    let mut end = 0usize;
    while end < s.len() && !s[end].is_ascii_whitespace() && s[end] != b'/' && s[end] != b'>' {
        end += 1;
    }
    &s[..end]
}

fn attr_val<'a>(tag: &'a [u8], want: &[u8]) -> Option<&'a [u8]> {
    let mut i = 0usize;
    while i < tag.len() && !tag[i].is_ascii_whitespace() {
        i += 1;
    }
    while i < tag.len() {
        while i < tag.len() && (tag[i].is_ascii_whitespace() || tag[i] == b'/') {
            i += 1;
        }
        let ns = i;
        while i < tag.len() && !tag[i].is_ascii_whitespace() && tag[i] != b'=' && tag[i] != b'/' {
            i += 1;
        }
        let name = &tag[ns..i];
        while i < tag.len() && tag[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= tag.len() || tag[i] != b'=' {
            continue;
        }
        i += 1;
        while i < tag.len() && tag[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= tag.len() {
            break;
        }
        let (vs, ve) = if tag[i] == b'"' || tag[i] == b'\'' {
            let q = tag[i];
            i += 1;
            let s = i;
            while i < tag.len() && tag[i] != q {
                i += 1;
            }
            let e = i;
            if i < tag.len() {
                i += 1;
            }
            (s, e)
        } else {
            let s = i;
            while i < tag.len() && !tag[i].is_ascii_whitespace() && tag[i] != b'>' {
                i += 1;
            }
            (s, i)
        };
        if style::eq_ic(name, want) {
            return Some(&tag[vs..ve]);
        }
    }
    None
}

fn normalize_text(raw: &[u8], out: &mut [u8]) -> usize {
    let mut o = 0usize;
    let mut i = 0usize;
    let mut prev_ws = true;
    while i < raw.len() && o < out.len() {
        let b = raw[i];
        if b.is_ascii_whitespace() {
            if !prev_ws {
                out[o] = b' ';
                o += 1;
                prev_ws = true;
            }
            i += 1;
        } else if b == b'&' {
            if raw[i..].starts_with(b"&amp;") {
                out[o] = b'&'; o += 1; i += 5; prev_ws = false;
            } else if raw[i..].starts_with(b"&lt;") {
                out[o] = b'<'; o += 1; i += 4; prev_ws = false;
            } else if raw[i..].starts_with(b"&gt;") {
                out[o] = b'>'; o += 1; i += 4; prev_ws = false;
            } else if raw[i..].starts_with(b"&quot;") {
                out[o] = b'"'; o += 1; i += 6; prev_ws = false;
            } else if raw[i..].starts_with(b"&nbsp;") {
                if !prev_ws { out[o] = b' '; o += 1; prev_ws = true; }
                i += 6;
            } else {
                out[o] = b; o += 1; i += 1; prev_ws = false;
            }
        } else {
            out[o] = b;
            o += 1;
            i += 1;
            prev_ws = false;
        }
    }
    while o > 0 && out[o - 1] == b' ' {
        o -= 1;
    }
    o
}
