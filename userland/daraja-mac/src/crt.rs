//! Clean-room `libSystem` stdio formatter (`printf`, `fprintf`, `snprintf`, `fopen`, `fread`, `fseek`, `ftell`)
//! for `daraja-mac`. Written strictly from ISO C and POSIX specifications.

use crate::calls::{self, Host};
use crate::STUB_DATA_FILE;

pub const SEEK_SET: i32 = 0;
pub const SEEK_CUR: i32 = 1;
pub const SEEK_END: i32 = 2;

pub const FILE_STRUCT_SIZE: u64 = 48;
pub const MAX_CRT_FILES: usize = 32;

#[derive(Clone, Copy, Default)]
pub struct CrtFile {
    pub open: bool,
    pub fd: i32,
    pub can_read: bool,
    pub can_write: bool,
    pub append: bool,
    pub eof: bool,
    pub err: bool,
}

pub fn file_slot_from_ptr(ptr: u64) -> Option<usize> {
    if ptr < STUB_DATA_FILE {
        return None;
    }
    let off = ptr - STUB_DATA_FILE;
    if off % FILE_STRUCT_SIZE != 0 {
        return None;
    }
    let idx = (off / FILE_STRUCT_SIZE) as usize;
    if idx < MAX_CRT_FILES { Some(idx) } else { None }
}

pub fn file_ptr_for_slot(idx: usize) -> u64 {
    STUB_DATA_FILE + (idx as u64) * FILE_STRUCT_SIZE
}

pub fn read_cstr(host: &mut dyn Host, ptr: u64, out: &mut [u8]) -> Result<usize, ()> {
    if ptr == 0 {
        return Err(());
    }
    let mut n = 0usize;
    while n < out.len() {
        let mut b = [0u8; 1];
        host.read_mem(ptr + n as u64, &mut b)?;
        if b[0] == 0 {
            return Ok(n);
        }
        out[n] = b[0];
        n += 1;
    }
    Ok(n)
}

fn push_byte(out: &mut [u8], w: &mut usize, c: u8) {
    if *w < out.len() {
        out[*w] = c;
    }
    *w += 1;
}

/// Format an ISO C format string using System V AMD64 arg list `vals` (`&[u64]` starting with remaining reg/stack args).
#[inline(never)]
pub fn format_c(host: &mut dyn Host, fmt: &[u8], vals: &[u64], out: &mut [u8]) -> usize {
    let mut w = 0usize;
    let mut i = 0usize;
    let mut arg_i = 0usize;

    while i < fmt.len() {
        if fmt[i] != b'%' {
            push_byte(out, &mut w, fmt[i]);
            i += 1;
            continue;
        }
        i += 1;
        if i >= fmt.len() {
            break;
        }
        if fmt[i] == b'%' {
            push_byte(out, &mut w, b'%');
            i += 1;
            continue;
        }
        let mut zero_pad = false;
        let mut left = false;
        while i < fmt.len() {
            match fmt[i] {
                b'0' => zero_pad = true,
                b'-' => left = true,
                b'+' | b' ' | b'#' => {}
                _ => break,
            }
            i += 1;
        }
        let mut width = 0usize;
        while i < fmt.len() && fmt[i].is_ascii_digit() {
            width = width.saturating_mul(10).saturating_add((fmt[i] - b'0') as usize);
            i += 1;
        }
        if i < fmt.len() && fmt[i] == b'.' {
            i += 1;
            while i < fmt.len() && fmt[i].is_ascii_digit() {
                i += 1;
            }
        }
        let mut is_long = false;
        while i < fmt.len() && matches!(fmt[i], b'l' | b'z' | b't' | b'h') {
            if matches!(fmt[i], b'l' | b'z') {
                is_long = true;
            }
            i += 1;
        }
        if i >= fmt.len() {
            break;
        }
        let spec = fmt[i];
        i += 1;
        let v = vals.get(arg_i).copied().unwrap_or(0);
        arg_i += 1;

        match spec {
            b'd' | b'i' => {
                let s = if is_long { v as i64 } else { (v as i32) as i64 };
                let neg = s < 0;
                let u = if neg { s.wrapping_neg() as u64 } else { s as u64 };
                let mut tmp = [0u8; 32];
                let dlen = fmt_u64(u, 10, false, &mut tmp);
                emit_padded(&tmp[..dlen], neg, width, zero_pad, left, out, &mut w);
            }
            b'u' | b'x' | b'X' | b'p' => {
                let u = if spec == b'p' || is_long { v } else { v as u32 as u64 };
                let base = if spec == b'u' { 10 } else { 16 };
                let mut tmp = [0u8; 32];
                let dlen = fmt_u64(u, base, spec == b'X', &mut tmp);
                if spec == b'p' {
                    if w < out.len() { out[w] = b'0'; }
                    w += 1;
                    if w < out.len() { out[w] = b'x'; }
                    w += 1;
                }
                emit_padded(&tmp[..dlen], false, width, zero_pad, left, out, &mut w);
            }
            b'c' => {
                if w < out.len() { out[w] = v as u8; }
                w += 1;
            }
            b's' => {
                let mut sbuf = [0u8; 512];
                let s = if v == 0 {
                    b"(null)".as_slice()
                } else {
                    let n = read_cstr(host, v, &mut sbuf).unwrap_or(0);
                    &sbuf[..n]
                };
                emit_padded(s, false, width, false, left, out, &mut w);
            }
            _ => {
                if w < out.len() { out[w] = b'%'; }
                w += 1;
                if w < out.len() { out[w] = spec; }
                w += 1;
            }
        }
    }
    if !out.is_empty() {
        let z = w.min(out.len() - 1);
        out[z] = 0;
    }
    let _ = calls::ENOENT;
    w
}

fn fmt_u64(mut v: u64, base: u64, upper: bool, out: &mut [u8; 32]) -> usize {
    if v == 0 {
        out[0] = b'0';
        return 1;
    }
    let mut rev = [0u8; 32];
    let mut n = 0usize;
    while v > 0 {
        let d = (v % base) as u8;
        rev[n] = if d < 10 { b'0' + d } else if upper { b'A' + d - 10 } else { b'a' + d - 10 };
        n += 1;
        v /= base;
    }
    for i in 0..n {
        out[i] = rev[n - 1 - i];
    }
    n
}

fn emit_padded(s: &[u8], neg: bool, width: usize, zero_pad: bool, left: bool, out: &mut [u8], w: &mut usize) {
    let total = s.len() + if neg { 1 } else { 0 };
    let pad = width.saturating_sub(total);
    let mut push = |c: u8| {
        if *w < out.len() {
            out[*w] = c;
        }
        *w += 1;
    };
    if !left && !zero_pad {
        for _ in 0..pad { push(b' '); }
    }
    if neg { push(b'-'); }
    if !left && zero_pad {
        for _ in 0..pad { push(b'0'); }
    }
    for &b in s { push(b); }
    if left {
        for _ in 0..pad { push(b' '); }
    }
}
