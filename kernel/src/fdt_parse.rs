//! Pure `#![no_std]` `#![forbid(unsafe_code)]` Flattened Device Tree (`FDT`, Devicetree v0.4)
//! parser for ARM64 boards including Apple Silicon `M1_PRO` (`W17-B`).
//!
//! Zero `unsafe`, zero heap allocation, zero recursion (`MAX_DEPTH = 16`).
//! Handles 32-bit and 64-bit `#address-cells` / `#size-cells`, parent-bus `ranges` address
//! translation, `/memory`, `/chosen/framebuffer` or `simple-framebuffer` (`x8r8g8b8`, `a8r8g8b8`,
//! `x2r10g10b10`), UARTs (`arm,pl011`, `snps,dw-apb-uart`, `ns16550`, `apple,s5l-uart`), and
//! interrupt controllers (`arm,gic`, `apple,aic`, `apple,aic2`).

#![forbid(unsafe_code)]
#![allow(dead_code)]

pub const FDT_MAGIC: u32 = 0xD00D_FEED;
const FDT_BEGIN_NODE: u32 = 1;
const FDT_END_NODE: u32 = 2;
const FDT_PROP: u32 = 3;
const FDT_NOP: u32 = 4;
const FDT_END: u32 = 9;

pub const MAX_DEPTH: usize = 16;
pub const MAX_TOKENS: usize = 100_000;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum UartPart {
    None,
    Pl011,
    Ns16550,
    AppleS5l,
}

impl UartPart {
    pub const fn as_str(self) -> &'static str {
        match self {
            UartPart::None => "",
            UartPart::Pl011 => "PL011",
            UartPart::Ns16550 => "8250dw",
            UartPart::AppleS5l => "S5L",
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum IntcPart {
    None,
    GicV2,
    AppleAic,
    AppleAic2,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum FbFormat {
    Unknown,
    X8R8G8B8,
    A8R8G8B8,
    X2R10G10B10,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct FdtFramebuffer {
    pub base: u64,
    pub size: u64,
    pub width: u32,
    pub height: u32,
    pub stride: u32,
    pub format: FbFormat,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct ParsedFdt {
    pub valid: bool,
    pub ram_base: u64,
    pub ram_size: u64,
    pub uart_base: u64,
    pub uart_part: UartPart,
    pub uart_shift: u8,
    pub intc_base: u64,
    pub intc_cpu_base: u64,
    pub intc_part: IntcPart,
    pub rtc_base: u64,
    pub fb: Option<FdtFramebuffer>,
    pub model: [u8; 48],
    pub model_len: usize,
    pub compat: [u8; 96],
    pub compat_len: usize,
}

impl ParsedFdt {
    pub const fn empty() -> Self {
        Self {
            valid: false,
            ram_base: 0,
            ram_size: 0,
            uart_base: 0,
            uart_part: UartPart::None,
            uart_shift: 0,
            intc_base: 0,
            intc_cpu_base: 0,
            intc_part: IntcPart::None,
            rtc_base: 0,
            fb: None,
            model: [0; 48],
            model_len: 0,
            compat: [0; 96],
            compat_len: 0,
        }
    }
}

const MAX_RANGES: usize = 8;

#[derive(Clone, Copy)]
struct NodeCtx {
    addr_cells: u8,
    size_cells: u8,
    disabled: bool,
    is_memory: bool,
    is_fb: bool,
    uart_part: UartPart,
    uart_shift: u8,
    intc_part: IntcPart,
    is_rtc: bool,
    has_reg1: bool,
    reg1_base: u64,
    reg1_size: u64,
    has_reg2: bool,
    reg2_base: u64,
    fb_w: u32,
    fb_h: u32,
    fb_stride: u32,
    fb_fmt: FbFormat,
    /// Up to `MAX_RANGES` `(child_base, parent_base, size)` `ranges` windows at this bus node.
    ranges: [(u64, u64, u64); MAX_RANGES],
    range_count: usize,
}

impl NodeCtx {
    const fn empty() -> Self {
        Self {
            addr_cells: 2,
            size_cells: 2,
            disabled: false,
            is_memory: false,
            is_fb: false,
            uart_part: UartPart::None,
            uart_shift: 0,
            intc_part: IntcPart::None,
            is_rtc: false,
            has_reg1: false,
            reg1_base: 0,
            reg1_size: 0,
            has_reg2: false,
            reg2_base: 0,
            fb_w: 0,
            fb_h: 0,
            fb_stride: 0,
            fb_fmt: FbFormat::Unknown,
            ranges: [(0, 0, 0); MAX_RANGES],
            range_count: 0,
        }
    }
}

fn be32(b: &[u8], o: usize) -> Option<u32> {
    let s = b.get(o..o + 4)?;
    Some(u32::from_be_bytes([s[0], s[1], s[2], s[3]]))
}

fn align4(n: usize) -> Option<usize> {
    n.checked_add(3).map(|v| v & !3)
}

fn read_cells(b: &[u8], off: usize, cells: u8) -> Option<(u64, usize)> {
    if cells == 0 || cells > 2 {
        return None;
    }
    let bytes = (cells as usize) * 4;
    if off.checked_add(bytes)? > b.len() {
        return None;
    }
    let mut val = 0u64;
    for k in 0..cells as usize {
        val = (val << 32) | be32(b, off + k * 4)? as u64;
    }
    Some((val, off + bytes))
}

fn mem_contains(hay: &[u8], needle: &[u8]) -> bool {
    !needle.is_empty() && hay.windows(needle.len()).any(|w| w == needle)
}

fn str_from_table(strings: &[u8], nameoff: usize) -> Option<&[u8]> {
    if nameoff >= strings.len() {
        return None;
    }
    let rest = &strings[nameoff..];
    let end = rest.iter().position(|&c| c == 0)?;
    Some(&rest[..end])
}

/// Parse an FDT blob inside `blob` safely with `#![forbid(unsafe_code)]`.
pub fn parse_blob(blob: &[u8]) -> ParsedFdt {
    let mut out = ParsedFdt::empty();
    if blob.len() < 40 {
        return out;
    }
    if be32(blob, 0) != Some(FDT_MAGIC) {
        return out;
    }
    let Some(totalsize) = be32(blob, 4).map(|v| v as usize) else { return out };
    let Some(off_struct) = be32(blob, 8).map(|v| v as usize) else { return out };
    let Some(off_strings) = be32(blob, 12).map(|v| v as usize) else { return out };
    let Some(sz_strings) = be32(blob, 32).map(|v| v as usize) else { return out };
    let Some(sz_struct) = be32(blob, 36).map(|v| v as usize) else { return out };

    let eff_len = blob.len().min(totalsize);
    if totalsize < 40 || off_struct < 40 || off_strings < 40 {
        return out;
    }
    let Some(struct_end) = off_struct.checked_add(sz_struct) else { return out };
    let Some(strings_end) = off_strings.checked_add(sz_strings) else { return out };
    if struct_end > eff_len || strings_end > eff_len {
        return out;
    }
    let st = &blob[off_struct..struct_end];
    let strings = &blob[off_strings..strings_end];

    let mut stack = [NodeCtx::empty(); MAX_DEPTH];
    let mut depth = 0usize;
    let mut p = 0usize;
    let mut tokens = 0usize;

    while p + 4 <= st.len() && tokens < MAX_TOKENS {
        tokens += 1;
        let Some(tok) = be32(st, p) else { break };
        p += 4;
        match tok {
            FDT_BEGIN_NODE => {
                if depth >= MAX_DEPTH {
                    return out;
                }
                let rem = &st[p..];
                let Some(z) = rem.iter().position(|&c| c == 0) else { return out };
                let name = &rem[..z];
                let Some(step) = align4(z + 1) else { return out };
                let Some(np) = p.checked_add(step) else { return out };
                if np > st.len() {
                    return out;
                }
                p = np;

                let mut ctx = NodeCtx::empty();
                if depth > 0 {
                    // Inherit parent cell defaults and disabled state conservatively.
                    ctx.addr_cells = stack[depth - 1].addr_cells;
                    ctx.size_cells = stack[depth - 1].size_cells;
                    ctx.disabled = stack[depth - 1].disabled;
                    ctx.is_memory = depth == 1 && name.starts_with(b"memory");
                    ctx.is_fb = name.starts_with(b"framebuffer");
                }
                stack[depth] = ctx;
                depth += 1;
            }
            FDT_END_NODE => {
                if depth == 0 {
                    return out;
                }
                depth -= 1;
                let ctx = stack[depth];
                if ctx.disabled {
                    continue;
                }

                // Translate `reg1_base` and `reg2_base` through any ancestor `ranges` maps.
                let mut phys_base = ctx.reg1_base;
                let mut phys_base2 = ctx.reg2_base;
                if ctx.has_reg1 && depth >= 2 {
                    let mut d = depth - 1;
                    loop {
                        let par = stack[d];
                        for &(rc, rp, rsz) in &par.ranges[..par.range_count] {
                            if rsz > 0 && phys_base >= rc && phys_base.saturating_sub(rc) < rsz {
                                phys_base = rp.saturating_add(phys_base - rc);
                                break;
                            }
                        }
                        if ctx.has_reg2 {
                            for &(rc, rp, rsz) in &par.ranges[..par.range_count] {
                                if rsz > 0 && phys_base2 >= rc && phys_base2.saturating_sub(rc) < rsz {
                                    phys_base2 = rp.saturating_add(phys_base2 - rc);
                                    break;
                                }
                            }
                        }
                        if d == 0 {
                            break;
                        }
                        d -= 1;
                    }
                }

                if ctx.is_memory && ctx.has_reg1 && ctx.reg1_size > 0 && out.ram_size == 0 {
                    out.ram_base = phys_base;
                    out.ram_size = ctx.reg1_size;
                }
                if ctx.uart_part != UartPart::None && ctx.has_reg1 && out.uart_base == 0 {
                    out.uart_base = phys_base;
                    out.uart_part = ctx.uart_part;
                    out.uart_shift = ctx.uart_shift;
                }
                if ctx.intc_part != IntcPart::None && ctx.has_reg1 && out.intc_base == 0 {
                    out.intc_base = phys_base;
                    out.intc_part = ctx.intc_part;
                    if ctx.has_reg2 {
                        out.intc_cpu_base = phys_base2;
                    }
                }
                if ctx.is_rtc && ctx.has_reg1 && out.rtc_base == 0 {
                    out.rtc_base = phys_base;
                }
                if ctx.is_fb && ctx.has_reg1 && ctx.fb_w > 0 && ctx.fb_h > 0 && ctx.fb_stride > 0 && out.fb.is_none() {
                    out.fb = Some(FdtFramebuffer {
                        base: phys_base,
                        size: ctx.reg1_size,
                        width: ctx.fb_w,
                        height: ctx.fb_h,
                        stride: ctx.fb_stride,
                        format: ctx.fb_fmt,
                    });
                }
            }
            FDT_PROP => {
                if depth == 0 || p + 8 > st.len() {
                    return out;
                }
                let Some(len) = be32(st, p).map(|v| v as usize) else { return out };
                let Some(nameoff) = be32(st, p + 4).map(|v| v as usize) else { return out };
                p += 8;
                let Some(step) = align4(len) else { return out };
                let Some(np) = p.checked_add(step) else { return out };
                if np > st.len() {
                    return out;
                }
                let val = &st[p..p + len];
                p = np;

                let Some(pname) = str_from_table(strings, nameoff) else { return out };
                let cur_idx = depth - 1;
                let parent_ac = if cur_idx > 0 { stack[cur_idx - 1].addr_cells } else { 2 };
                let parent_sc = if cur_idx > 0 { stack[cur_idx - 1].size_cells } else { 2 };

                if pname == b"#address-cells" && len == 4 {
                    if let Some(v) = be32(val, 0) {
                        if (1..=2).contains(&v) {
                            stack[cur_idx].addr_cells = v as u8;
                        }
                    }
                } else if pname == b"#size-cells" && len == 4 {
                    if let Some(v) = be32(val, 0) {
                        if (0..=2).contains(&v) {
                            stack[cur_idx].size_cells = v as u8;
                        }
                    }
                } else if cur_idx == 0 && pname == b"model" {
                    let trimmed = if val.last() == Some(&0) { &val[..val.len() - 1] } else { val };
                    let raw = trimmed.len().min(out.model.len());
                    out.model[..raw].copy_from_slice(&trimmed[..raw]);
                    out.model_len = raw;
                } else if cur_idx == 0 && pname == b"compatible" {
                    let trimmed = if val.last() == Some(&0) { &val[..val.len() - 1] } else { val };
                    let raw = trimmed.len().min(out.compat.len());
                    for (dst, &src) in out.compat[..raw].iter_mut().zip(&trimmed[..raw]) {
                        *dst = if src == 0 { b',' } else { src };
                    }
                    out.compat_len = raw;
                } else if pname == b"status" && (val.starts_with(b"disabled") || val.starts_with(b"fail")) {
                    stack[cur_idx].disabled = true;
                } else if pname == b"device_type" && mem_contains(val, b"memory") && cur_idx == 1 {
                    stack[cur_idx].is_memory = true;
                } else if pname == b"compatible" {
                    if mem_contains(val, b"simple-framebuffer") {
                        stack[cur_idx].is_fb = true;
                    }
                    if mem_contains(val, b"apple,s5l-uart") {
                        stack[cur_idx].uart_part = UartPart::AppleS5l;
                    } else if mem_contains(val, b"arm,pl011") || mem_contains(val, b"pl011") {
                        stack[cur_idx].uart_part = UartPart::Pl011;
                    } else if mem_contains(val, b"dw-apb-uart")
                        || mem_contains(val, b"ns16550")
                        || mem_contains(val, b"8250")
                    {
                        stack[cur_idx].uart_part = UartPart::Ns16550;
                    }
                    if mem_contains(val, b"apple,aic2") {
                        stack[cur_idx].intc_part = IntcPart::AppleAic2;
                    } else if mem_contains(val, b"apple,aic") {
                        stack[cur_idx].intc_part = IntcPart::AppleAic;
                    } else if mem_contains(val, b"gic")
                        && !mem_contains(val, b"gic-v3")
                        && !mem_contains(val, b"gicv3")
                        && !mem_contains(val, b"v2m")
                        && !mem_contains(val, b"its")
                    {
                        stack[cur_idx].intc_part = IntcPart::GicV2;
                    }
                    if mem_contains(val, b"pl031") {
                        stack[cur_idx].is_rtc = true;
                    }
                } else if pname == b"reg-shift" && len == 4 {
                    if let Some(v) = be32(val, 0) {
                        stack[cur_idx].uart_shift = v.min(8) as u8;
                    }
                } else if pname == b"width" && len == 4 {
                    stack[cur_idx].fb_w = be32(val, 0).unwrap_or(0);
                } else if pname == b"height" && len == 4 {
                    stack[cur_idx].fb_h = be32(val, 0).unwrap_or(0);
                } else if pname == b"stride" && len == 4 {
                    stack[cur_idx].fb_stride = be32(val, 0).unwrap_or(0);
                } else if pname == b"format" {
                    if mem_contains(val, b"x8r8g8b8") {
                        stack[cur_idx].fb_fmt = FbFormat::X8R8G8B8;
                    } else if mem_contains(val, b"a8r8g8b8") {
                        stack[cur_idx].fb_fmt = FbFormat::A8R8G8B8;
                    } else if mem_contains(val, b"x2r10g10b10") {
                        stack[cur_idx].fb_fmt = FbFormat::X2R10G10B10;
                    }
                } else if pname == b"ranges" && !val.is_empty() && cur_idx > 0 {
                    let cac = stack[cur_idx].addr_cells;
                    let csc = stack[cur_idx].size_cells;
                    let mut roff = 0usize;
                    while roff < val.len() && stack[cur_idx].range_count < MAX_RANGES {
                        let Some((cb, o1)) = read_cells(val, roff, cac) else { break };
                        let Some((pb, o2)) = read_cells(val, o1, parent_ac) else { break };
                        let Some((sz, o3)) = read_cells(val, o2, csc) else { break };
                        let ridx = stack[cur_idx].range_count;
                        stack[cur_idx].ranges[ridx] = (cb, pb, sz);
                        stack[cur_idx].range_count = ridx + 1;
                        if o3 <= roff {
                            break;
                        }
                        roff = o3;
                    }
                } else if pname == b"reg" {
                    if let Some((b1, o1)) = read_cells(val, 0, parent_ac) {
                        let (s1, o2) = if parent_sc > 0 {
                            match read_cells(val, o1, parent_sc) {
                                Some(v) => v,
                                None => continue,
                            }
                        } else {
                            (0, o1)
                        };
                        stack[cur_idx].has_reg1 = true;
                        stack[cur_idx].reg1_base = b1;
                        stack[cur_idx].reg1_size = s1;
                        if let Some((b2, _)) = read_cells(val, o2, parent_ac) {
                            stack[cur_idx].has_reg2 = true;
                            stack[cur_idx].reg2_base = b2;
                        }
                    }
                }
            }
            FDT_NOP => {}
            FDT_END => {
                out.valid = true;
                break;
            }
            _ => break,
        }
    }
    out
}
