//! Dira Stage G1/G2+ CSS parser and computed style model (Wave 16B+).
//!
//! Pure code: no kernel calls, no `unsafe`, no recursion, no external crates, checked arithmetic.
//! Included by path in `userland/dira`, `dira-host`, and `fuzz-host`.
#![forbid(unsafe_code)]
#![allow(dead_code)]

pub const MAX_RULES: usize = 128;
pub const MAX_SEL_LEN: usize = 48;
pub const MAX_VARS: usize = 32;

/// Display mode for a layout box.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Display {
    Block,
    Inline,
    Flex,
    Grid,
    None,
}

/// Flex main-axis direction.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum FlexDir {
    Row,
    Column,
}

/// Horizontal text alignment inside a block.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum TextAlign {
    Left,
    Center,
    Right,
}

/// Flexbox justify-content modes.
pub const JUSTIFY_START: u8 = 0;
pub const JUSTIFY_CENTER: u8 = 1;
pub const JUSTIFY_END: u8 = 2;
pub const JUSTIFY_BETWEEN: u8 = 3;

/// Flexbox align-items modes.
pub const ALIGN_STRETCH: u8 = 0;
pub const ALIGN_CENTER: u8 = 1;
pub const ALIGN_END: u8 = 2;
pub const ALIGN_START: u8 = 3;

/// Computed box style (all sizes in logical pixels, colors in `0xAARRGGBB`).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Style {
    pub display: Display,
    pub flex_dir: FlexDir,
    pub text_align: TextAlign,
    pub fg: u32,
    pub bg: u32,           // alpha == 0 means transparent
    pub bg_grad: u32,      // alpha != 0 means linear-gradient end color
    pub border_col: u32,   // alpha == 0 means no border
    pub border_w: u8,
    pub cap_px: u8,        // vector.rs cap height (4..=45)
    pub bold: bool,
    pub underline: bool,
    pub pad_top: u16,
    pub pad_right: u16,
    pub pad_bottom: u16,
    pub pad_left: u16,
    pub mar_top: u16,
    pub mar_bottom: u16,
    pub mar_left: u16,
    pub mar_right: u16,
    pub mar_left_auto: bool,
    pub mar_right_auto: bool,
    pub gap: u16,
    pub radius: u8,
    pub width_px: u16,
    pub max_width_px: u16,
    pub min_width_px: u16,
    pub min_height_px: u16,
    pub width_pct: u8,
    pub width_calc_px: i16,
    pub grid_cols: u8,
    pub grid_min_px: u16,
    pub flex_wrap: bool,
    pub justify: u8,
    pub align_items: u8,
    pub flex_grow: u8,
    pub shadow: bool,
}

impl Style {
    pub const fn default_body() -> Self {
        Self {
            display: Display::Block,
            flex_dir: FlexDir::Column,
            text_align: TextAlign::Left,
            fg: 0xFF_1E_1B_18,
            bg: 0x00_00_00_00,
            bg_grad: 0x00_00_00_00,
            border_col: 0x00_00_00_00,
            border_w: 0,
            cap_px: 12,
            bold: false,
            underline: false,
            pad_top: 0,
            pad_right: 0,
            pad_bottom: 0,
            pad_left: 0,
            mar_top: 0,
            mar_bottom: 0,
            mar_left: 0,
            mar_right: 0,
            mar_left_auto: false,
            mar_right_auto: false,
            gap: 6,
            radius: 0,
            width_px: 0,
            max_width_px: 0,
            min_width_px: 0,
            min_height_px: 0,
            width_pct: 0,
            width_calc_px: 0,
            grid_cols: 0,
            grid_min_px: 0,
            flex_wrap: false,
            justify: JUSTIFY_START,
            align_items: ALIGN_STRETCH,
            flex_grow: 0,
            shadow: false,
        }
    }

    /// Inherit text-oriented properties from a parent box.
    pub const fn inherit_from(parent: &Style) -> Self {
        let mut s = Self::default_body();
        s.fg = parent.fg;
        s.cap_px = parent.cap_px;
        s.bold = parent.bold;
        s.text_align = parent.text_align;
        s
    }

    /// Apply HTML tag default presentation on top of inherited style.
    pub fn apply_tag_defaults(&mut self, tag: &[u8]) {
        if eq_ic(tag, b"h1") {
            self.display = Display::Block;
            self.cap_px = 22;
            self.bold = true;
            self.mar_top = 10;
            self.mar_bottom = 6;
        } else if eq_ic(tag, b"h2") {
            self.display = Display::Block;
            self.cap_px = 18;
            self.bold = true;
            self.mar_top = 9;
            self.mar_bottom = 5;
        } else if eq_ic(tag, b"h3") {
            self.display = Display::Block;
            self.cap_px = 15;
            self.bold = true;
            self.mar_top = 7;
            self.mar_bottom = 4;
        } else if eq_ic(tag, b"h4") || eq_ic(tag, b"h5") || eq_ic(tag, b"h6") {
            self.display = Display::Block;
            self.cap_px = 13;
            self.bold = true;
            self.mar_top = 5;
            self.mar_bottom = 3;
        } else if eq_ic(tag, b"p") {
            self.display = Display::Block;
            self.mar_top = 3;
            self.mar_bottom = 7;
        } else if eq_ic(tag, b"header") {
            self.display = Display::Block;
            self.pad_top = 8;
            self.pad_bottom = 8;
            self.pad_left = 10;
            self.pad_right = 10;
            self.mar_bottom = 8;
        } else if eq_ic(tag, b"nav") {
            self.display = Display::Flex;
            self.flex_dir = FlexDir::Row;
            self.flex_wrap = true;
            self.gap = 10;
            self.pad_top = 4;
            self.pad_bottom = 4;
            self.mar_bottom = 6;
        } else if eq_ic(tag, b"footer") {
            self.display = Display::Block;
            self.mar_top = 10;
            self.pad_top = 8;
            self.pad_bottom = 6;
            self.fg = 0xFF_6E_65_5A;
            self.cap_px = 11;
        } else if eq_ic(tag, b"div")
            || eq_ic(tag, b"section")
            || eq_ic(tag, b"article")
            || eq_ic(tag, b"main")
            || eq_ic(tag, b"aside")
            || eq_ic(tag, b"thead")
            || eq_ic(tag, b"tbody")
        {
            self.display = Display::Block;
            if eq_ic(tag, b"article") || eq_ic(tag, b"section") {
                self.mar_bottom = 6;
            }
        } else if eq_ic(tag, b"ul") || eq_ic(tag, b"ol") {
            self.display = Display::Block;
            self.pad_left = 16;
            self.mar_top = 4;
            self.mar_bottom = 6;
        } else if eq_ic(tag, b"li") {
            self.display = Display::Block;
            self.mar_bottom = 3;
        } else if eq_ic(tag, b"pre") || eq_ic(tag, b"code") {
            self.display = if eq_ic(tag, b"pre") { Display::Block } else { Display::Inline };
            self.bg = 0xFF_F0_EC_E4;
            self.fg = 0xFF_26_1F_1A;
            self.border_col = 0xFF_D0_C4_B4;
            self.border_w = 1;
            self.pad_top = 4;
            self.pad_bottom = 4;
            self.pad_left = 6;
            self.pad_right = 6;
            self.mar_top = 4;
            self.mar_bottom = 6;
        } else if eq_ic(tag, b"blockquote") {
            self.display = Display::Block;
            self.bg = 0xFF_F6_F2_EA;
            self.border_col = 0xFF_C8_96_3A;
            self.border_w = 2;
            self.pad_top = 6;
            self.pad_bottom = 6;
            self.pad_left = 10;
            self.pad_right = 8;
            self.mar_top = 6;
            self.mar_bottom = 8;
        } else if eq_ic(tag, b"a") {
            self.display = Display::Inline;
            self.fg = 0xFF_1A_5F_B4;
            self.underline = true;
        } else if eq_ic(tag, b"button") {
            self.display = Display::Inline;
            self.bg = 0xFF_E6_DF_D3;
            self.fg = 0xFF_1E_18_14;
            self.border_col = 0xFF_9B_8D_7E;
            self.border_w = 1;
            self.pad_top = 4;
            self.pad_bottom = 4;
            self.pad_left = 8;
            self.pad_right = 8;
            self.radius = 6;
            self.bold = true;
        } else if eq_ic(tag, b"form") {
            self.display = Display::Block;
            self.mar_top = 6;
            self.mar_bottom = 8;
        } else if eq_ic(tag, b"input") || eq_ic(tag, b"select") || eq_ic(tag, b"textarea") {
            self.display = Display::Inline;
            self.bg = 0xFF_FF_FF_FF;
            self.fg = 0xFF_1E_1B_18;
            self.border_col = 0xFF_B8_AD_9E;
            self.border_w = 1;
            self.pad_top = 4;
            self.pad_bottom = 4;
            self.pad_left = 8;
            self.pad_right = 8;
            self.radius = 4;
        } else if eq_ic(tag, b"strong") || eq_ic(tag, b"b") {
            self.display = Display::Inline;
            self.bold = true;
        } else if eq_ic(tag, b"span") || eq_ic(tag, b"em") || eq_ic(tag, b"i") || eq_ic(tag, b"small") {
            self.display = Display::Inline;
            if eq_ic(tag, b"small") {
                self.cap_px = 10;
            }
        } else if eq_ic(tag, b"table") {
            self.display = Display::Block;
            self.bg = 0xFF_FA_F6_F0;
            self.border_col = 0xFF_D8_CE_BE;
            self.border_w = 1;
            self.mar_top = 6;
            self.mar_bottom = 8;
        } else if eq_ic(tag, b"tr") {
            self.display = Display::Flex;
            self.flex_dir = FlexDir::Row;
            self.gap = 0;
        } else if eq_ic(tag, b"td") || eq_ic(tag, b"th") {
            self.display = Display::Block;
            self.pad_top = 4;
            self.pad_bottom = 4;
            self.pad_left = 7;
            self.pad_right = 7;
            self.border_col = 0xFF_D8_CE_BE;
            self.border_w = 1;
            if eq_ic(tag, b"th") {
                self.bold = true;
                self.bg = 0xFF_EF_E8_DC;
            }
        } else if eq_ic(tag, b"script")
            || eq_ic(tag, b"style")
            || eq_ic(tag, b"head")
            || eq_ic(tag, b"template")
            || eq_ic(tag, b"noscript")
            || eq_ic(tag, b"svg")
        {
            self.display = Display::None;
        }
    }
}

/// Element ancestor identity passed up the iterative DOM stack for descendant selector matching.
#[derive(Clone, Copy)]
pub struct Ancestor {
    pub tag: [u8; 16],
    pub tag_len: u8,
    pub id: [u8; 24],
    pub id_len: u8,
    pub cls: [u8; 48],
    pub cls_len: u8,
}

impl Ancestor {
    pub const fn empty() -> Self {
        Self { tag: [0; 16], tag_len: 0, id: [0; 24], id_len: 0, cls: [0; 48], cls_len: 0 }
    }

    pub fn from_slices(tag: &[u8], id: &[u8], cls: &[u8]) -> Self {
        let mut a = Self::empty();
        let tl = tag.len().min(a.tag.len());
        a.tag[..tl].copy_from_slice(&tag[..tl]);
        a.tag_len = tl as u8;
        let il = id.len().min(a.id.len());
        a.id[..il].copy_from_slice(&id[..il]);
        a.id_len = il as u8;
        let cl = cls.len().min(a.cls.len());
        a.cls[..cl].copy_from_slice(&cls[..cl]);
        a.cls_len = cl as u8;
        a
    }
}

/// One parsed `<style>` rule (tag, `.class`, `#id`, compound `tag.class`, descendant `.a .b`, and optional `:hover`).
#[derive(Clone, Copy)]
pub struct Rule {
    pub sel: [u8; MAX_SEL_LEN],
    pub sel_len: u8,
    pub decls: [u8; 224],
    pub decls_len: u8,
    pub hover_only: bool,
}

impl Rule {
    pub const fn empty() -> Self {
        Self {
            sel: [0; MAX_SEL_LEN],
            sel_len: 0,
            decls: [0; 224],
            decls_len: 0,
            hover_only: false,
        }
    }

    pub fn selector(&self) -> &[u8] {
        &self.sel[..self.sel_len as usize]
    }

    pub fn declarations(&self) -> &[u8] {
        &self.decls[..self.decls_len as usize]
    }

    pub fn matches(&self, tag: &[u8], id: &[u8], class_list: &[u8]) -> bool {
        if self.hover_only {
            return false;
        }
        let sel = trim_ascii(self.selector());
        if sel.is_empty() || sel.contains(&b':') || sel.iter().any(|b| b.is_ascii_whitespace() || *b == b'>') {
            return false;
        }
        match_compound(sel, tag, id, class_list)
    }

    pub fn matches_chain(&self, tag: &[u8], id: &[u8], class_list: &[u8], ancestors: &[Ancestor]) -> bool {
        self.matches_chain_state(tag, id, class_list, ancestors, false)
    }

    pub fn matches_chain_state(
        &self,
        tag: &[u8],
        id: &[u8],
        class_list: &[u8],
        ancestors: &[Ancestor],
        allow_hover: bool,
    ) -> bool {
        if self.hover_only != allow_hover {
            return false;
        }
        let sel = trim_ascii(self.selector());
        if sel.is_empty() || sel.contains(&b':') {
            return false;
        }
        let mut parts: [&[u8]; 6] = [b""; 6];
        let mut n = 0usize;
        for tok in sel.split(|&b| b.is_ascii_whitespace() || b == b'>') {
            let tok = trim_ascii(tok);
            if tok.is_empty() {
                continue;
            }
            if n >= parts.len() {
                return false;
            }
            parts[n] = tok;
            n += 1;
        }
        if n == 0 {
            return false;
        }
        if !match_compound(parts[n - 1], tag, id, class_list) {
            return false;
        }
        if n == 1 {
            return true;
        }
        let mut anc_idx = ancestors.len();
        for p in parts[..n - 1].iter().rev() {
            let mut found = false;
            while anc_idx > 0 {
                anc_idx -= 1;
                let a = &ancestors[anc_idx];
                if match_compound(p, &a.tag[..a.tag_len as usize], &a.id[..a.id_len as usize], &a.cls[..a.cls_len as usize]) {
                    found = true;
                    break;
                }
            }
            if !found {
                return false;
            }
        }
        true
    }
}

fn match_compound(sel: &[u8], tag: &[u8], id: &[u8], class_list: &[u8]) -> bool {
    if sel == b"*" {
        return true;
    }
    let mut i = 0usize;
    let n = sel.len();
    let mut matched_any = false;
    while i < n {
        let sig = sel[i];
        let start = if sig == b'#' || sig == b'.' { i + 1 } else { i };
        i = start;
        while i < n && sel[i] != b'#' && sel[i] != b'.' {
            i += 1;
        }
        let seg = &sel[start..i];
        if seg.is_empty() {
            return false;
        }
        if sig == b'#' {
            if id.is_empty() || !eq_ic(seg, id) {
                return false;
            }
        } else if sig == b'.' {
            let ok = class_list
                .split(|&b| b.is_ascii_whitespace())
                .any(|cls| !cls.is_empty() && eq_ic(seg, cls));
            if !ok {
                return false;
            }
        } else if !eq_ic(seg, tag) {
            return false;
        }
        matched_any = true;
    }
    matched_any
}

/// A CSS custom property (`--name: value`).
#[derive(Clone, Copy)]
pub struct CssVar {
    pub name: [u8; 32],
    pub name_len: u8,
    pub val: [u8; 64],
    pub val_len: u8,
}

impl CssVar {
    pub const fn empty() -> Self {
        Self { name: [0; 32], name_len: 0, val: [0; 64], val_len: 0 }
    }
}

/// Bounded stylesheet parsed from `<style>` blocks and external `<link rel="stylesheet">` CSS.
pub struct Sheet {
    pub rules: [Rule; MAX_RULES],
    pub nrules: usize,
    pub vars: [CssVar; MAX_VARS],
    pub nvars: usize,
}

impl Sheet {
    pub const fn new() -> Self {
        Self {
            rules: [Rule::empty(); MAX_RULES],
            nrules: 0,
            vars: [CssVar::empty(); MAX_VARS],
            nvars: 0,
        }
    }

    pub fn clear(&mut self) {
        self.nrules = 0;
        self.nvars = 0;
    }

    fn set_var(&mut self, name: &[u8], val: &[u8]) {
        if name.len() < 3 || name.len() > 32 || val.is_empty() || val.len() > 64 || !name.starts_with(b"--") {
            return;
        }
        for v in &mut self.vars[..self.nvars] {
            if eq_ic(&v.name[..v.name_len as usize], name) {
                v.val[..val.len()].copy_from_slice(val);
                v.val_len = val.len() as u8;
                return;
            }
        }
        if self.nvars < MAX_VARS {
            let mut cv = CssVar::empty();
            cv.name[..name.len()].copy_from_slice(name);
            cv.name_len = name.len() as u8;
            cv.val[..val.len()].copy_from_slice(val);
            cv.val_len = val.len() as u8;
            self.vars[self.nvars] = cv;
            self.nvars += 1;
        }
    }

    pub fn lookup_var(&self, name: &[u8]) -> Option<&[u8]> {
        let name = trim_ascii(name);
        for v in &self.vars[..self.nvars] {
            if eq_ic(&v.name[..v.name_len as usize], name) {
                return Some(&v.val[..v.val_len as usize]);
            }
        }
        None
    }

    /// Parse CSS at legacy baseline (`@` blocks skipped so single-sheet callers stay deterministic).
    pub fn parse_css(&mut self, css: &[u8]) {
        self.parse_css_inner(css, None);
    }

    /// Parse CSS rules including `:root` custom properties, `:hover`, and `@media` blocks evaluated at `vw`.
    pub fn parse_css_for_viewport(&mut self, css: &[u8], vw: u16) {
        self.parse_css_inner(css, Some(vw));
    }

    fn parse_css_inner(&mut self, css: &[u8], media_vw: Option<u16>) {
        let mut i = 0usize;
        let n = css.len();
        let mut media_stack = [true; 8];
        let mut msp = 0usize;
        while i < n && self.nrules < MAX_RULES {
            i = skip_ws_and_comments(css, i);
            if i >= n {
                break;
            }
            if css[i] == b'}' {
                if msp > 0 {
                    msp -= 1;
                }
                i += 1;
                continue;
            }
            if css[i] == b'@' {
                let at_start = i;
                while i < n && css[i] != b'{' && css[i] != b';' {
                    i += 1;
                }
                if i < n && css[i] == b'{' {
                    let hdr = trim_ascii(&css[at_start..i]);
                    i += 1;
                    let is_media = media_vw.is_some() && hdr.len() >= 6 && eq_ic(&hdr[..6], b"@media");
                    let cond_ok = if is_media { media_matches(&hdr[6..], media_vw.unwrap_or(960)) } else { false };
                    if is_media && cond_ok && msp + 1 < media_stack.len() {
                        msp += 1;
                        media_stack[msp] = media_stack[msp - 1];
                        continue;
                    }
                    let mut depth = 1u32;
                    while i < n && depth > 0 {
                        if css[i] == b'{' {
                            depth = depth.saturating_add(1);
                        } else if css[i] == b'}' {
                            depth -= 1;
                        }
                        i += 1;
                    }
                    continue;
                }
                if i < n {
                    i += 1;
                }
                continue;
            }
            let sel_start = i;
            while i < n && css[i] != b'{' && css[i] != b'}' {
                i += 1;
            }
            if i >= n || css[i] != b'{' {
                i = i.saturating_add(1);
                continue;
            }
            let sel_raw = &css[sel_start..i];
            i += 1;
            let body_start = i;
            let mut brace_d = 1u32;
            while i < n {
                if css[i] == b'{' {
                    brace_d = brace_d.saturating_add(1);
                } else if css[i] == b'}' {
                    brace_d -= 1;
                    if brace_d == 0 {
                        break;
                    }
                }
                i += 1;
            }
            let body_raw = trim_ascii(&css[body_start..i.min(n)]);
            if i < n {
                i += 1;
            }
            for item in body_raw.split(|&b| b == b';') {
                let item = trim_ascii(item);
                if item.starts_with(b"--") {
                    if let Some(colon) = item.iter().position(|&b| b == b':') {
                        self.set_var(trim_ascii(&item[..colon]), trim_ascii(&item[colon + 1..]));
                    }
                }
            }
            for part in sel_raw.split(|&b| b == b',') {
                if self.nrules >= MAX_RULES {
                    break;
                }
                let mut s = trim_ascii(part);
                let mut hover = false;
                if s.len() > 6 && eq_ic(&s[s.len() - 6..], b":hover") {
                    s = trim_ascii(&s[..s.len() - 6]);
                    hover = true;
                }
                if s.is_empty() || s.len() > MAX_SEL_LEN || body_raw.is_empty() {
                    continue;
                }
                let mut r = Rule::empty();
                r.sel[..s.len()].copy_from_slice(s);
                r.sel_len = s.len() as u8;
                let dlen = body_raw.len().min(r.decls.len());
                r.decls[..dlen].copy_from_slice(&body_raw[..dlen]);
                r.decls_len = dlen as u8;
                r.hover_only = hover;
                self.rules[self.nrules] = r;
                self.nrules += 1;
            }
        }
    }

    pub fn apply_matching(&self, tag: &[u8], id: &[u8], class_list: &[u8], out: &mut Style) {
        for r in &self.rules[..self.nrules] {
            if r.matches(tag, id, class_list) {
                apply_declarations_resolved(r.declarations(), self, out);
            }
        }
    }

    pub fn apply_matching_with_ancestors(
        &self,
        tag: &[u8],
        id: &[u8],
        class_list: &[u8],
        ancestors: &[Ancestor],
        out: &mut Style,
    ) {
        for r in &self.rules[..self.nrules] {
            if r.matches_chain(tag, id, class_list, ancestors) {
                apply_declarations_resolved(r.declarations(), self, out);
            }
        }
    }

    /// Apply `:hover` rules matching `(tag, id, class_list, ancestors)` on top of `out`.
    pub fn apply_matching_hover(
        &self,
        tag: &[u8],
        id: &[u8],
        class_list: &[u8],
        ancestors: &[Ancestor],
        out: &mut Style,
    ) -> bool {
        let mut any = false;
        for r in &self.rules[..self.nrules] {
            if r.matches_chain_state(tag, id, class_list, ancestors, true) {
                apply_declarations_resolved(r.declarations(), self, out);
                any = true;
            }
        }
        any
    }
}

fn media_matches(cond: &[u8], vw: u16) -> bool {
    let cond = trim_ascii(cond);
    if cond.is_empty() {
        return true;
    }
    for branch in cond.split(|&b| b == b',') {
        let mut branch_ok = true;
        let mut i = 0usize;
        while i < branch.len() {
            if branch[i] == b'(' {
                if let Some(rel_end) = branch[i + 1..].iter().position(|&b| b == b')') {
                    let expr = trim_ascii(&branch[i + 1..i + 1 + rel_end]);
                    i = i + 2 + rel_end;
                    if let Some(colon) = expr.iter().position(|&b| b == b':') {
                        let k = trim_ascii(&expr[..colon]);
                        let v = trim_ascii(&expr[colon + 1..]);
                        if eq_ic(k, b"min-width") {
                            if let Some(px) = parse_px(v) {
                                if vw < px { branch_ok = false; }
                            }
                        } else if eq_ic(k, b"max-width") {
                            if let Some(px) = parse_px(v) {
                                if vw > px { branch_ok = false; }
                            }
                        } else if eq_ic(k, b"prefers-color-scheme") && eq_ic(v, b"light") {
                            branch_ok = false;
                        }
                    }
                    continue;
                }
            }
            if branch[i..].len() >= 5 && eq_ic(&branch[i..i + 5], b"print") {
                branch_ok = false;
                i += 5;
                continue;
            }
            i += 1;
        }
        if branch_ok {
            return true;
        }
    }
    false
}

/// Apply semicolon-separated CSS declarations (`color: #333; padding: 8px;`) onto `style`.
pub fn apply_declarations(decls: &[u8], style: &mut Style) {
    for item in decls.split(|&b| b == b';') {
        let item = trim_ascii(item);
        if item.is_empty() {
            continue;
        }
        let Some(colon) = item.iter().position(|&b| b == b':') else {
            continue;
        };
        let prop = trim_ascii(&item[..colon]);
        let mut val = trim_ascii(&item[colon + 1..]);
        if let Some(bang) = val.iter().position(|&b| b == b'!') {
            val = trim_ascii(&val[..bang]);
        }
        if prop.is_empty() || val.is_empty() {
            continue;
        }
        apply_one(prop, val, style);
    }
}

fn apply_declarations_resolved(decls: &[u8], sheet: &Sheet, style: &mut Style) {
    let mut tmp = [0u8; 160];
    for item in decls.split(|&b| b == b';') {
        let item = trim_ascii(item);
        if item.is_empty() || item.starts_with(b"--") {
            continue;
        }
        let Some(colon) = item.iter().position(|&b| b == b':') else {
            continue;
        };
        let prop = trim_ascii(&item[..colon]);
        let mut val = trim_ascii(&item[colon + 1..]);
        if let Some(bang) = val.iter().position(|&b| b == b'!') {
            val = trim_ascii(&val[..bang]);
        }
        if prop.is_empty() || val.is_empty() {
            continue;
        }
        if let Some(rlen) = resolve_vars_into(val, sheet, &mut tmp) {
            apply_one(prop, trim_ascii(&tmp[..rlen]), style);
        } else {
            apply_one(prop, val, style);
        }
    }
}

fn resolve_vars_into(raw: &[u8], sheet: &Sheet, out: &mut [u8; 160]) -> Option<usize> {
    if !raw.windows(4).any(|w| eq_ic(w, b"var(")) {
        return None;
    }
    let mut n = raw.len().min(out.len());
    out[..n].copy_from_slice(&raw[..n]);
    for _pass in 0..4 {
        let mut buf = [0u8; 160];
        let mut bp = 0usize;
        let mut i = 0usize;
        let mut replaced = false;
        while i < n && bp < buf.len() {
            if i + 4 <= n && eq_ic(&out[i..i + 4], b"var(") {
                let mut depth = 1usize;
                let mut j = i + 4;
                while j < n && depth > 0 {
                    if out[j] == b'(' { depth += 1; } else if out[j] == b')' { depth -= 1; }
                    if depth > 0 { j += 1; }
                }
                if depth == 0 {
                    let inside = &out[i + 4..j];
                    let (vname, fallback) = if let Some(comma) = inside.iter().position(|&b| b == b',') {
                        (trim_ascii(&inside[..comma]), Some(trim_ascii(&inside[comma + 1..])))
                    } else {
                        (trim_ascii(inside), None)
                    };
                    let val = sheet.lookup_var(vname).or(fallback).unwrap_or(b"");
                    let take = val.len().min(buf.len() - bp);
                    buf[bp..bp + take].copy_from_slice(&val[..take]);
                    bp += take;
                    i = j + 1;
                    replaced = true;
                    continue;
                }
            }
            buf[bp] = out[i];
            bp += 1;
            i += 1;
        }
        out[..bp].copy_from_slice(&buf[..bp]);
        n = bp;
        if !replaced {
            break;
        }
    }
    Some(n)
}

fn apply_one(prop: &[u8], val: &[u8], s: &mut Style) {
    if eq_ic(prop, b"display") {
        if eq_ic(val, b"none") {
            s.display = Display::None;
        } else if eq_ic(val, b"grid") || eq_ic(val, b"inline-grid") {
            s.display = Display::Grid;
        } else if eq_ic(val, b"flex") || eq_ic(val, b"inline-flex") {
            s.display = Display::Flex;
        } else if eq_ic(val, b"inline") || eq_ic(val, b"inline-block") {
            s.display = Display::Inline;
        } else if eq_ic(val, b"block") {
            s.display = Display::Block;
        }
    } else if eq_ic(prop, b"grid-template-columns") {
        let (cols, min_px) = parse_grid_template_columns(val);
        s.grid_cols = cols;
        s.grid_min_px = min_px;
    } else if eq_ic(prop, b"flex-direction") {
        if eq_ic(val, b"row") || eq_ic(val, b"row-reverse") {
            s.flex_dir = FlexDir::Row;
        } else if eq_ic(val, b"column") || eq_ic(val, b"column-reverse") {
            s.flex_dir = FlexDir::Column;
        }
    } else if eq_ic(prop, b"flex-wrap") {
        s.flex_wrap = !eq_ic(val, b"nowrap");
    } else if eq_ic(prop, b"justify-content") {
        if eq_ic(val, b"center") {
            s.justify = JUSTIFY_CENTER;
        } else if eq_ic(val, b"flex-end") || eq_ic(val, b"end") || eq_ic(val, b"right") {
            s.justify = JUSTIFY_END;
        } else if eq_ic(val, b"space-between") || eq_ic(val, b"space-around") || eq_ic(val, b"space-evenly") {
            s.justify = JUSTIFY_BETWEEN;
        } else {
            s.justify = JUSTIFY_START;
        }
    } else if eq_ic(prop, b"align-items") {
        if eq_ic(val, b"center") {
            s.align_items = ALIGN_CENTER;
        } else if eq_ic(val, b"flex-end") || eq_ic(val, b"end") {
            s.align_items = ALIGN_END;
        } else if eq_ic(val, b"flex-start") || eq_ic(val, b"start") {
            s.align_items = ALIGN_START;
        } else {
            s.align_items = ALIGN_STRETCH;
        }
    } else if eq_ic(prop, b"flex") || eq_ic(prop, b"flex-grow") {
        if let Some(first) = val.split(|&b| b.is_ascii_whitespace()).find(|t| !t.is_empty()) {
            if let Some(g) = parse_uint(first) {
                s.flex_grow = g.min(8) as u8;
            }
        }
    } else if eq_ic(prop, b"box-shadow") {
        s.shadow = !eq_ic(val, b"none") && !eq_ic(val, b"0");
    } else if eq_ic(prop, b"text-align") {
        if eq_ic(val, b"center") {
            s.text_align = TextAlign::Center;
        } else if eq_ic(val, b"right") {
            s.text_align = TextAlign::Right;
        } else if eq_ic(val, b"left") {
            s.text_align = TextAlign::Left;
        }
    } else if eq_ic(prop, b"color") {
        if let Some(c) = parse_color(val) {
            s.fg = c;
        }
    } else if eq_ic(prop, b"background-color") || eq_ic(prop, b"background") || eq_ic(prop, b"background-image") {
        if let Some((c0, c1)) = parse_linear_gradient(val) {
            s.bg = c0;
            s.bg_grad = c1;
        } else if let Some(c) = parse_color_in_val(val) {
            s.bg = c;
            s.bg_grad = 0;
        }
    } else if eq_ic(prop, b"border-color") {
        if let Some(c) = parse_color(val) {
            s.border_col = c;
            if s.border_w == 0 {
                s.border_w = 1;
            }
        }
    } else if eq_ic(prop, b"border") || eq_ic(prop, b"border-top") || eq_ic(prop, b"border-bottom") || eq_ic(prop, b"border-left") {
        if eq_ic(val, b"none") || eq_ic(val, b"0") {
            s.border_w = 0;
            s.border_col = 0;
            return;
        }
        for tok in val.split(|&b| b.is_ascii_whitespace()) {
            let tok = trim_ascii(tok);
            if tok.is_empty() {
                continue;
            }
            if let Some(c) = parse_color(tok) {
                s.border_col = c;
            } else if let Some(px) = parse_px(tok) {
                s.border_w = px.min(8) as u8;
            }
        }
        if (s.border_col >> 24) != 0 && s.border_w == 0 {
            s.border_w = 1;
        }
    } else if eq_ic(prop, b"border-radius") {
        if let Some(px) = parse_px(val) {
            s.radius = px.min(24) as u8;
        }
    } else if eq_ic(prop, b"font-size") {
        if let Some(px) = parse_font_size(val) {
            s.cap_px = px.clamp(6, 42) as u8;
        }
    } else if eq_ic(prop, b"font-weight") {
        s.bold = eq_ic(val, b"bold") || eq_ic(val, b"bolder") || parse_uint(val).map_or(false, |v| v >= 600);
    } else if eq_ic(prop, b"text-decoration") {
        s.underline = eq_ic(val, b"underline");
    } else if eq_ic(prop, b"width") {
        if let Some((pct, px_adj)) = parse_calc_len(val) {
            s.width_pct = pct.unwrap_or(0);
            if pct.is_some() {
                s.width_px = 0;
                s.width_calc_px = px_adj;
            } else {
                s.width_px = (px_adj.max(0) as u16).min(2047);
                s.width_calc_px = 0;
            }
        } else if let Some(pct) = parse_percent(val) {
            s.width_pct = pct.min(100);
            s.width_px = 0;
            s.width_calc_px = 0;
        } else if let Some(px) = parse_px(val) {
            s.width_px = px.min(2047);
            s.width_pct = 0;
            s.width_calc_px = 0;
        }
    } else if eq_ic(prop, b"max-width") {
        if let Some(px) = parse_px(val) {
            s.max_width_px = px.min(2047);
        } else if let Some(pct) = parse_percent(val) {
            if s.width_pct == 0 && s.width_px == 0 {
                s.width_pct = pct.min(100);
            }
        }
    } else if eq_ic(prop, b"min-width") {
        if let Some(px) = parse_px(val) {
            s.min_width_px = px.min(2047);
        }
    } else if eq_ic(prop, b"min-height") {
        if let Some(px) = parse_px(val) {
            s.min_height_px = px.min(2047);
        }
    } else if eq_ic(prop, b"padding") {
        let (t, r, b, l) = parse_box4(val);
        s.pad_top = t; s.pad_right = r; s.pad_bottom = b; s.pad_left = l;
    } else if eq_ic(prop, b"padding-top") {
        if let Some(px) = parse_px(val) { s.pad_top = px.min(128); }
    } else if eq_ic(prop, b"padding-right") {
        if let Some(px) = parse_px(val) { s.pad_right = px.min(128); }
    } else if eq_ic(prop, b"padding-bottom") {
        if let Some(px) = parse_px(val) { s.pad_bottom = px.min(128); }
    } else if eq_ic(prop, b"padding-left") {
        if let Some(px) = parse_px(val) { s.pad_left = px.min(128); }
    } else if eq_ic(prop, b"margin") {
        let (t, r, b, l, r_auto, l_auto) = parse_margin4(val);
        s.mar_top = t; s.mar_right = r; s.mar_bottom = b; s.mar_left = l;
        s.mar_right_auto = r_auto; s.mar_left_auto = l_auto;
    } else if eq_ic(prop, b"margin-top") {
        if let Some(px) = parse_px(val) { s.mar_top = px.min(128); }
    } else if eq_ic(prop, b"margin-bottom") {
        if let Some(px) = parse_px(val) { s.mar_bottom = px.min(128); }
    } else if eq_ic(prop, b"margin-left") {
        if eq_ic(val, b"auto") {
            s.mar_left = 0;
            s.mar_left_auto = true;
        } else if let Some(px) = parse_px(val) {
            s.mar_left = px.min(128);
            s.mar_left_auto = false;
        }
    } else if eq_ic(prop, b"margin-right") {
        if eq_ic(val, b"auto") {
            s.mar_right = 0;
            s.mar_right_auto = true;
        } else if let Some(px) = parse_px(val) {
            s.mar_right = px.min(128);
            s.mar_right_auto = false;
        }
    } else if eq_ic(prop, b"gap") || eq_ic(prop, b"grid-gap") || eq_ic(prop, b"column-gap") || eq_ic(prop, b"row-gap") {
        if let Some(px) = parse_px(val) {
            s.gap = px.min(64);
        }
    }
}

fn parse_grid_template_columns(val: &[u8]) -> (u8, u16) {
    let v = trim_ascii(val);
    if v.len() > 8 && eq_ic(&v[..7], b"repeat(") && v.ends_with(b")") {
        let inner = trim_ascii(&v[7..v.len() - 1]);
        if let Some(comma) = inner.iter().position(|&b| b == b',') {
            let left = trim_ascii(&inner[..comma]);
            let right = trim_ascii(&inner[comma + 1..]);
            if eq_ic(left, b"auto-fit") || eq_ic(left, b"auto-fill") {
                if right.len() > 8 && eq_ic(&right[..7], b"minmax(") {
                    let mm = &right[7..];
                    let end = mm.iter().position(|&b| b == b',' || b == b')').unwrap_or(mm.len());
                    if let Some(min_px) = parse_px(trim_ascii(&mm[..end])) {
                        return (0, min_px.clamp(48, 600));
                    }
                }
            } else if let Some(cnt) = parse_uint(left) {
                return (cnt.clamp(1, 12) as u8, 0);
            }
        }
    }
    let mut cols = 0usize;
    for tok in v.split(|&b| b.is_ascii_whitespace()) {
        if !tok.is_empty() {
            cols += 1;
        }
    }
    if cols > 0 {
        (cols.clamp(1, 12) as u8, 0)
    } else {
        (1, 0)
    }
}

/// Evaluate `calc(A [+|-|*|/] B)` into `(optional_pct, px_delta)`.
pub fn parse_calc_len(raw: &[u8]) -> Option<(Option<u8>, i16)> {
    let s = trim_ascii(raw);
    if s.len() < 7 || !eq_ic(&s[..5], b"calc(") || !s.ends_with(b")") {
        return None;
    }
    let expr = trim_ascii(&s[5..s.len() - 1]);
    let mut pct: i32 = 0;
    let mut has_pct = false;
    let mut px: i32 = 0;
    let mut i = 0usize;
    let mut sign: i32 = 1;
    while i < expr.len() {
        while i < expr.len() && expr[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= expr.len() {
            break;
        }
        if expr[i] == b'+' {
            sign = 1;
            i += 1;
            continue;
        }
        if expr[i] == b'-' {
            sign = -1;
            i += 1;
            continue;
        }
        if expr[i] == b'*' || expr[i] == b'/' {
            let op = expr[i];
            i += 1;
            while i < expr.len() && expr[i].is_ascii_whitespace() {
                i += 1;
            }
            let s0 = i;
            while i < expr.len() && !expr[i].is_ascii_whitespace() && !matches!(expr[i], b'+' | b'-' | b'*' | b'/') {
                i += 1;
            }
            if let Some(d) = parse_uint(&expr[s0..i]).map(|v| v as i32) {
                if op == b'*' {
                    pct = pct.saturating_mul(d);
                    px = px.saturating_mul(d);
                } else if d > 0 {
                    pct /= d;
                    px /= d;
                }
            }
            sign = 1;
            continue;
        }
        let s0 = i;
        while i < expr.len() && !expr[i].is_ascii_whitespace() && !matches!(expr[i], b'+' | b'-' | b'*' | b'/') {
            i += 1;
        }
        let tok = &expr[s0..i];
        if let Some(p) = parse_percent(tok) {
            pct = pct.saturating_add(sign * p as i32);
            has_pct = true;
        } else if let Some(v) = parse_px(tok) {
            px = px.saturating_add(sign * v as i32);
        } else {
            return None;
        }
        sign = 1;
    }
    Some((if has_pct { Some(pct.clamp(0, 100) as u8) } else { None }, px.clamp(-2048, 2048) as i16))
}

/// Evaluate a CSS length (`calc(...)`, `%`, or `px`) against a basis width in logical pixels.
pub fn eval_calc_px(raw: &[u8], basis_px: u16) -> Option<u16> {
    if let Some((pct, px)) = parse_calc_len(raw) {
        let base = pct.map_or(0i32, |p| (basis_px as i32 * p as i32) / 100);
        return Some((base + px as i32).clamp(0, 2047) as u16);
    }
    if let Some(pct) = parse_percent(raw) {
        return Some(((basis_px as u32 * pct as u32) / 100).min(2047) as u16);
    }
    parse_px(raw)
}

fn parse_linear_gradient(val: &[u8]) -> Option<(u32, u32)> {
    let pos = val.windows(16).position(|w| eq_ic(w, b"linear-gradient("))?;
    let rest = &val[pos + 16..];
    let mut c0: Option<u32> = None;
    let mut c1: Option<u32> = None;
    for part in rest.split(|&b| b == b',' || b == b')') {
        let part = trim_ascii(part);
        if part.is_empty() {
            continue;
        }
        // Take first whitespace token in case of percentage stop like "#112233 0%"
        let first = part.split(|&b| b.is_ascii_whitespace()).next().unwrap_or(part);
        if let Some(c) = parse_color(first).or_else(|| parse_color(part)) {
            if c0.is_none() {
                c0 = Some(c);
            } else {
                c1 = Some(c);
                break;
            }
        }
    }
    match (c0, c1) {
        (Some(a), Some(b)) => Some((a, b)),
        _ => None,
    }
}

fn parse_color_in_val(val: &[u8]) -> Option<u32> {
    if let Some(c) = parse_color(val) {
        return Some(c);
    }
    for tok in val.split(|&b| b.is_ascii_whitespace() || b == b',' || b == b'(' || b == b')') {
        let tok = trim_ascii(tok);
        if let Some(c) = parse_color(tok) {
            return Some(c);
        }
    }
    None
}

fn parse_percent(raw: &[u8]) -> Option<u8> {
    let s = trim_ascii(raw);
    let inner = s.strip_suffix(b"%")?;
    let mut i = 0usize;
    let mut v = 0u32;
    while i < inner.len() && inner[i].is_ascii_digit() {
        v = v.saturating_mul(10).saturating_add((inner[i] - b'0') as u32);
        i += 1;
    }
    if i == 0 {
        return None;
    }
    Some(v.min(100) as u8)
}

fn parse_font_size(raw: &[u8]) -> Option<u16> {
    let s = trim_ascii(raw);
    if eq_ic(s, b"small") || eq_ic(s, b"smaller") {
        return Some(10);
    }
    if eq_ic(s, b"medium") {
        return Some(12);
    }
    if eq_ic(s, b"large") {
        return Some(16);
    }
    if eq_ic(s, b"x-large") {
        return Some(20);
    }
    if eq_ic(s, b"xx-large") {
        return Some(24);
    }
    if let Some(pct) = parse_percent(s) {
        return Some(((pct as u16) * 14 / 100).max(8));
    }
    parse_px(s)
}

fn parse_margin4(val: &[u8]) -> (u16, u16, u16, u16, bool, bool) {
    let mut vals = [0u16; 4];
    let mut autos = [false; 4];
    let mut count = 0usize;
    for tok in val.split(|&b| b.is_ascii_whitespace()) {
        if tok.is_empty() || count >= 4 {
            continue;
        }
        if eq_ic(tok, b"auto") {
            vals[count] = 0;
            autos[count] = true;
            count += 1;
        } else if let Some(px) = parse_px(tok) {
            vals[count] = px.min(128);
            count += 1;
        }
    }
    match count {
        0 => (0, 0, 0, 0, false, false),
        1 => (vals[0], vals[0], vals[0], vals[0], autos[0], autos[0]),
        2 => (vals[0], vals[1], vals[0], vals[1], autos[1], autos[1]),
        3 => (vals[0], vals[1], vals[2], vals[1], autos[1], autos[1]),
        _ => (vals[0], vals[1], vals[2], vals[3], autos[1], autos[3]),
    }
}

fn parse_box4(val: &[u8]) -> (u16, u16, u16, u16) {
    let mut vals = [0u16; 4];
    let mut count = 0usize;
    for tok in val.split(|&b| b.is_ascii_whitespace()) {
        if tok.is_empty() {
            continue;
        }
        if let Some(px) = parse_px(tok) {
            if count < 4 {
                vals[count] = px.min(128);
                count += 1;
            }
        }
    }
    match count {
        0 => (0, 0, 0, 0),
        1 => (vals[0], vals[0], vals[0], vals[0]),
        2 => (vals[0], vals[1], vals[0], vals[1]),
        3 => (vals[0], vals[1], vals[2], vals[1]),
        _ => (vals[0], vals[1], vals[2], vals[3]),
    }
}

/// Parse a CSS length in pixels (`16px`, `1.5rem`, `12`, `0`).
pub fn parse_px(raw: &[u8]) -> Option<u16> {
    let s = trim_ascii(raw);
    if s.is_empty() {
        return None;
    }
    let mut i = 0usize;
    let mut whole = 0u32;
    let mut digits = 0usize;
    while i < s.len() && s[i].is_ascii_digit() {
        whole = whole.saturating_mul(10).saturating_add((s[i] - b'0') as u32);
        i += 1;
        digits += 1;
    }
    let mut frac = 0u32;
    if i < s.len() && s[i] == b'.' {
        i += 1;
        if i < s.len() && s[i].is_ascii_digit() {
            frac = (s[i] - b'0') as u32;
            digits += 1;
            while i < s.len() && s[i].is_ascii_digit() {
                i += 1;
            }
        }
    }
    if digits == 0 {
        return None;
    }
    let unit = &s[i..];
    let px = if unit.is_empty() || eq_ic(unit, b"px") {
        whole
    } else if eq_ic(unit, b"em") || eq_ic(unit, b"rem") {
        whole.saturating_mul(16).saturating_add((frac.saturating_mul(16)) / 10)
    } else if eq_ic(unit, b"pt") {
        (whole.saturating_mul(4)) / 3
    } else {
        return None;
    };
    Some(px.min(2047) as u16)
}

/// Parse `#rgb`, `#rrggbb`, `#rrggbbaa`, `rgb(r,g,b)`, `rgba(r,g,b,a)`, or CSS named colors into `0xAARRGGBB`.
pub fn parse_color(raw: &[u8]) -> Option<u32> {
    let s = trim_ascii(raw);
    if s.is_empty() {
        return None;
    }
    if s[0] == b'#' {
        let hex = &s[1..];
        if hex.len() == 3 {
            let r = hex_nibble(hex[0])? as u32;
            let g = hex_nibble(hex[1])? as u32;
            let b = hex_nibble(hex[2])? as u32;
            return Some(0xFF00_0000 | ((r * 17) << 16) | ((g * 17) << 8) | (b * 17));
        }
        if hex.len() == 6 || hex.len() == 8 {
            let r = ((hex_nibble(hex[0])? as u32) << 4) | (hex_nibble(hex[1])? as u32);
            let g = ((hex_nibble(hex[2])? as u32) << 4) | (hex_nibble(hex[3])? as u32);
            let b = ((hex_nibble(hex[4])? as u32) << 4) | (hex_nibble(hex[5])? as u32);
            let a = if hex.len() == 8 {
                ((hex_nibble(hex[6])? as u32) << 4) | (hex_nibble(hex[7])? as u32)
            } else {
                0xFF
            };
            return Some((a << 24) | (r << 16) | (g << 8) | b);
        }
        return None;
    }
    if s.len() > 5 && eq_ic(&s[..4], b"rgb(") && s[s.len() - 1] == b')' {
        let inner = &s[4..s.len() - 1];
        let mut parts = [0u32; 3];
        let mut k = 0usize;
        for tok in inner.split(|&b| b == b',' || b.is_ascii_whitespace()) {
            let tok = trim_ascii(tok);
            if tok.is_empty() {
                continue;
            }
            if k >= 3 {
                return None;
            }
            parts[k] = parse_uint(tok)?.min(255);
            k += 1;
        }
        if k == 3 {
            return Some(0xFF00_0000 | (parts[0] << 16) | (parts[1] << 8) | parts[2]);
        }
        return None;
    }
    if s.len() > 6 && eq_ic(&s[..5], b"rgba(") && s[s.len() - 1] == b')' {
        let inner = &s[5..s.len() - 1];
        let mut rgb = [0u32; 3];
        let mut a_val = 255u32;
        let mut k = 0usize;
        for tok in inner.split(|&b| b == b',' || b.is_ascii_whitespace()) {
            let tok = trim_ascii(tok);
            if tok.is_empty() {
                continue;
            }
            if k < 3 {
                rgb[k] = parse_uint(tok)?.min(255);
            } else if k == 3 {
                a_val = parse_alpha(tok)?;
            } else {
                return None;
            }
            k += 1;
        }
        if k == 4 {
            return Some((a_val << 24) | (rgb[0] << 16) | (rgb[1] << 8) | rgb[2]);
        }
        return None;
    }
    if eq_ic(s, b"transparent") { Some(0x00_00_00_00) }
    else if eq_ic(s, b"white") { Some(0xFF_FF_FF_FF) }
    else if eq_ic(s, b"black") { Some(0xFF_00_00_00) }
    else if eq_ic(s, b"red") { Some(0xFF_C1_12_1F) }
    else if eq_ic(s, b"green") { Some(0xFF_2E_9E_6A) }
    else if eq_ic(s, b"blue") { Some(0xFF_1A_5F_B4) }
    else if eq_ic(s, b"navy") { Some(0xFF_14_2A_5C) }
    else if eq_ic(s, b"gold") { Some(0xFF_F2_C1_4E) }
    else if eq_ic(s, b"amber") { Some(0xFF_C8_96_3A) }
    else if eq_ic(s, b"orange") { Some(0xFF_D0_8A_2E) }
    else if eq_ic(s, b"yellow") { Some(0xFF_F5_E0_50) }
    else if eq_ic(s, b"gray") || eq_ic(s, b"grey") { Some(0xFF_7A_7A_7A) }
    else if eq_ic(s, b"dimgray") || eq_ic(s, b"dimgrey") || eq_ic(s, b"slate") { Some(0xFF_4A_4E_54) }
    else if eq_ic(s, b"silver") || eq_ic(s, b"lightgray") || eq_ic(s, b"lightgrey") { Some(0xFF_D8_D8_D8) }
    else if eq_ic(s, b"cream") { Some(0xFF_FA_F8_F5) }
    else if eq_ic(s, b"obsidian") { Some(0xFF_16_12_10) }
    else if eq_ic(s, b"purple") { Some(0xFF_6A_38_8F) }
    else if eq_ic(s, b"teal") { Some(0xFF_1F_7A_7A) }
    else if eq_ic(s, b"maroon") { Some(0xFF_7A_1C_1C) }
    else if eq_ic(s, b"indigo") { Some(0xFF_4F_46_E5) }
    else if eq_ic(s, b"emerald") { Some(0xFF_10_B9_81) }
    else if eq_ic(s, b"rose") { Some(0xFF_F4_3F_5E) }
    else if eq_ic(s, b"sky") || eq_ic(s, b"cyan") { Some(0xFF_0E_A5_E9) }
    else if eq_ic(s, b"violet") { Some(0xFF_8B_5C_F6) }
    else if eq_ic(s, b"zinc") { Some(0xFF_52_52_5B) }
    else { None }
}

fn parse_alpha(s: &[u8]) -> Option<u32> {
    if let Some(dot) = s.iter().position(|&b| b == b'.') {
        let whole = if dot == 0 { 0 } else { parse_uint(&s[..dot])? };
        if whole >= 1 {
            return Some(255);
        }
        let frac_s = &s[dot + 1..];
        let mut num = 0u32;
        let mut scale = 1u32;
        for &b in frac_s.iter().take(3) {
            if !b.is_ascii_digit() {
                return None;
            }
            num = num * 10 + (b - b'0') as u32;
            scale *= 10;
        }
        Some(((num * 255) / scale.max(1)).min(255))
    } else {
        let v = parse_uint(s)?;
        Some(if v <= 1 { v * 255 } else { v.min(255) })
    }
}

fn hex_nibble(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

fn parse_uint(s: &[u8]) -> Option<u32> {
    if s.is_empty() {
        return None;
    }
    let mut v = 0u32;
    for &b in s {
        if !b.is_ascii_digit() {
            return None;
        }
        v = v.saturating_mul(10).saturating_add((b - b'0') as u32);
    }
    Some(v)
}

fn skip_ws_and_comments(s: &[u8], mut i: usize) -> usize {
    let n = s.len();
    while i < n {
        if s[i].is_ascii_whitespace() {
            i += 1;
        } else if i + 1 < n && s[i] == b'/' && s[i + 1] == b'*' {
            i += 2;
            while i + 1 < n && !(s[i] == b'*' && s[i + 1] == b'/') {
                i += 1;
            }
            i = (i + 2).min(n);
        } else {
            break;
        }
    }
    i
}

pub fn trim_ascii(mut s: &[u8]) -> &[u8] {
    while let Some(&first) = s.first() {
        if first.is_ascii_whitespace() {
            s = &s[1..];
        } else {
            break;
        }
    }
    while let Some(&last) = s.last() {
        if last.is_ascii_whitespace() {
            s = &s[..s.len() - 1];
        } else {
            break;
        }
    }
    s
}

pub fn eq_ic(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && a.iter().zip(b.iter()).all(|(&x, &y)| x.eq_ignore_ascii_case(&y))
}
