//! Clean-room `msvcrt.dll` stdio formatter and `FILE` helpers for `daraja-win` (`Stage W1a`, AFR-0001 7.8).
//!
//! Written from ISO C / Microsoft Learn CRT `printf`, `fprintf`, `sprintf`, `snprintf`, `fopen`, `fseek`, `strerror`
//! documentation. No Wine, ReactOS, mingw-w64, or Windows SDK source code was read.

use crate::calls::{self, Host};
use crate::{STUB_DATA_ERRNO, STUB_DATA_IOB, STUB_DATA_STRERROR};

pub const ENOENT: i32 = 2;
pub const ENOMEM: i32 = 12;
pub const EACCES: i32 = 13;
pub const EEXIST: i32 = 17;
pub const EINVAL: i32 = 22;
pub const EMFILE: i32 = 24;
pub const ENOSPC: i32 = 28;
pub const ERANGE: i32 = 34;

pub const SEEK_SET: i32 = 0;
pub const SEEK_CUR: i32 = 1;
pub const SEEK_END: i32 = 2;

pub const FILE_STRUCT_SIZE: u64 = 48;
pub const MAX_CRT_FILES: usize = 32;

#[derive(Clone, Copy, Default)]
pub struct CrtFile {
    pub open: bool,
    pub win_handle: u64,
    pub can_read: bool,
    pub can_write: bool,
    pub append: bool,
    pub eof: bool,
    pub err: bool,
}

pub fn set_errno(host: &mut dyn Host, err: i32) {
    let _ = host.write_mem(STUB_DATA_ERRNO, &err.to_le_bytes());
}

pub fn win_err_to_errno(werr: u32) -> i32 {
    match werr {
        2 | 3 => ENOENT,
        4 => EMFILE,
        5 => EACCES,
        8 => ENOMEM,
        80 | 183 => EEXIST,
        112 => ENOSPC,
        _ => EINVAL,
    }
}

pub fn file_slot_from_ptr(ptr: u64) -> Option<usize> {
    if ptr < STUB_DATA_IOB {
        return None;
    }
    let off = ptr - STUB_DATA_IOB;
    if off % FILE_STRUCT_SIZE != 0 {
        return None;
    }
    let idx = (off / FILE_STRUCT_SIZE) as usize;
    if idx < MAX_CRT_FILES { Some(idx) } else { None }
}

pub fn file_ptr_for_slot(idx: usize) -> u64 {
    STUB_DATA_IOB + (idx as u64) * FILE_STRUCT_SIZE
}

pub fn write_strerror(host: &mut dyn Host, err: i32) -> u64 {
    let msg: &[u8] = match err {
        0 => b"No error\0",
        ENOENT => b"No such file or directory\0",
        ENOMEM => b"Not enough space\0",
        EACCES => b"Permission denied\0",
        EEXIST => b"File exists\0",
        EINVAL => b"Invalid argument\0",
        EMFILE => b"Too many open files\0",
        ENOSPC => b"No space left on device\0",
        ERANGE => b"Result too large\0",
        _ => b"Unknown error\0",
    };
    let _ = host.write_mem(STUB_DATA_STRERROR, msg);
    STUB_DATA_STRERROR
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

pub enum VaSource {
    Mem(u64),
    Regs { regs: [u64; 3], stack_tail: u64 },
}

impl VaSource {
    fn next_arg(&self, h: &mut dyn Host, idx: &mut u64) -> u64 {
        let i = *idx;
        *idx += 1;
        match *self {
            VaSource::Mem(va_ptr) => {
                let mut b = [0u8; 8];
                if va_ptr != 0 && h.read_mem(va_ptr + i * 8, &mut b).is_ok() {
                    u64::from_le_bytes(b)
                } else {
                    0
                }
            }
            VaSource::Regs { regs, stack_tail } => {
                if i < 3 {
                    regs[i as usize]
                } else {
                    let mut b = [0u8; 8];
                    if h.read_mem(stack_tail + (i - 3) * 8, &mut b).is_ok() {
                        u64::from_le_bytes(b)
                    } else {
                        0
                    }
                }
            }
        }
    }
}

struct FmtBuf<'a> {
    out: &'a mut [u8],
    olen: usize,
    total: usize,
}

impl<'a> FmtBuf<'a> {
    #[inline(never)]
    fn push(&mut self, bytes: &[u8]) {
        self.total = self.total.saturating_add(bytes.len());
        let space = self.out.len().saturating_sub(self.olen);
        let take = bytes.len().min(space);
        if take > 0 {
            self.out[self.olen..self.olen + take].copy_from_slice(&bytes[..take]);
            self.olen += take;
        }
    }

    #[inline(never)]
    fn push_rep(&mut self, b: u8, n: usize) {
        self.total = self.total.saturating_add(n);
        let space = self.out.len().saturating_sub(self.olen);
        let take = n.min(space);
        for i in 0..take {
            self.out[self.olen + i] = b;
        }
        self.olen += take;
    }

    fn emit_padded(&mut self, s: &[u8], width: usize, left: bool, pad_ch: u8) {
        let pad = width.saturating_sub(s.len());
        if !left {
            self.push_rep(pad_ch, pad);
        }
        self.push(s);
        if left {
            self.push_rep(b' ', pad);
        }
    }

    fn emit_num(&mut self, sign: Option<u8>, digits: &[u8], width: usize, left: bool, zero_pad: bool) {
        let sign_len = usize::from(sign.is_some());
        let pad = width.saturating_sub(sign_len + digits.len());
        if !left && !zero_pad {
            self.push_rep(b' ', pad);
        }
        if let Some(s) = sign {
            self.push(&[s]);
        }
        if !left && zero_pad {
            self.push_rep(b'0', pad);
        }
        self.push(digits);
        if left {
            self.push_rep(b' ', pad);
        }
    }
}

/// Bounded clean-room `vprintf` formatter writing into `out`, returning `(total_len, written_len)`.
#[inline(never)]
pub fn format_va(
    host: &mut dyn Host,
    fmt_ptr: u64,
    va: VaSource,
    out: &mut [u8],
) -> Result<(usize, usize), ()> {
    let mut fmt_buf = [0u8; 512];
    let fmt_len = read_cstr(host, fmt_ptr, &mut fmt_buf)?;
    let fmt = &fmt_buf[..fmt_len];

    let mut arg_idx = 0u64;
    let mut fb = FmtBuf { out, olen: 0, total: 0 };

    let mut i = 0usize;
    while i < fmt.len() && fb.total < 8192 {
        if fmt[i] != b'%' {
            let start = i;
            while i < fmt.len() && fmt[i] != b'%' {
                i += 1;
            }
            fb.push(&fmt[start..i]);
            continue;
        }
        i += 1;
        if i >= fmt.len() {
            break;
        }
        if fmt[i] == b'%' {
            fb.push(b"%");
            i += 1;
            continue;
        }

        // Flags
        let mut left_align = false;
        let mut zero_pad = false;
        let mut plus_sign = false;
        let mut space_sign = false;
        while i < fmt.len() {
            match fmt[i] {
                b'-' => left_align = true,
                b'0' => zero_pad = true,
                b'+' => plus_sign = true,
                b' ' => space_sign = true,
                b'#' => {}
                _ => break,
            }
            i += 1;
        }

        // Width
        let mut width = 0usize;
        if i < fmt.len() && fmt[i] == b'*' {
            let w = va.next_arg(host, &mut arg_idx) as i32;
            if w < 0 {
                left_align = true;
                width = w.unsigned_abs() as usize;
            } else {
                width = w as usize;
            }
            i += 1;
        } else {
            while i < fmt.len() && fmt[i].is_ascii_digit() {
                width = width.saturating_mul(10).saturating_add((fmt[i] - b'0') as usize);
                i += 1;
            }
        }
        width = width.min(128);

        // Precision
        let mut prec: Option<usize> = None;
        if i < fmt.len() && fmt[i] == b'.' {
            i += 1;
            if i < fmt.len() && fmt[i] == b'*' {
                let p = va.next_arg(host, &mut arg_idx) as i32;
                prec = Some(if p < 0 { 0 } else { (p as usize).min(1024) });
                i += 1;
            } else {
                let mut p = 0usize;
                while i < fmt.len() && fmt[i].is_ascii_digit() {
                    p = p.saturating_mul(10).saturating_add((fmt[i] - b'0') as usize);
                    i += 1;
                }
                prec = Some(p.min(1024));
            }
        }

        // Length modifier
        let mut is_64 = false;
        let mut is_long = false;
        if fmt[i..].starts_with(b"ll") {
            is_64 = true;
            i += 2;
        } else if fmt[i..].starts_with(b"I64") {
            is_64 = true;
            i += 3;
        } else if i < fmt.len() && matches!(fmt[i], b'z' | b't' | b'j') {
            is_64 = true;
            i += 1;
        } else if i < fmt.len() && fmt[i] == b'l' {
            is_long = true;
            i += 1;
        } else if i < fmt.len() && fmt[i] == b'h' {
            i += 1;
            if i < fmt.len() && fmt[i] == b'h' {
                i += 1;
            }
        }

        if i >= fmt.len() {
            break;
        }
        let spec = fmt[i];
        i += 1;

        match spec {
            b'c' => {
                let c = (va.next_arg(host, &mut arg_idx) & 0xFF) as u8;
                fb.emit_padded(&[c], width, left_align, b' ');
            }
            b's' => {
                let ptr = va.next_arg(host, &mut arg_idx);
                if ptr == 0 {
                    let s = b"(null)";
                    let take = prec.map_or(s.len(), |p| p.min(s.len()));
                    fb.emit_padded(&s[..take], width, left_align, b' ');
                } else if is_long {
                    let mut tmp = [0u8; 512];
                    let mut out_len = 0usize;
                    let limit = prec.unwrap_or(512);
                    let mut off = 0u64;
                    while out_len < tmp.len() && out_len < limit {
                        let mut raw = [0u8; 2];
                        if host.read_mem(ptr + off, &mut raw).is_err() {
                            break;
                        }
                        let u = u16::from_le_bytes(raw);
                        if u == 0 {
                            break;
                        }
                        tmp[out_len] = if u < 0x80 { u as u8 } else { b'?' };
                        out_len += 1;
                        off += 2;
                    }
                    fb.emit_padded(&tmp[..out_len], width, left_align, b' ');
                } else {
                    let mut tmp = [0u8; 1024];
                    let n = read_cstr(host, ptr, &mut tmp).unwrap_or(0);
                    let take = prec.map_or(n, |p| p.min(n));
                    fb.emit_padded(&tmp[..take], width, left_align, b' ');
                }
            }
            b'd' | b'i' | b'u' | b'x' | b'X' | b'o' | b'p' => {
                let raw = va.next_arg(host, &mut arg_idx);
                let mut num = [0u8; 32];
                if spec == b'p' {
                    let n = fmt_u64(raw, 16, true, &mut num);
                    let mut pbuf = [b'0'; 16];
                    let pad = 16usize.saturating_sub(n);
                    pbuf[pad..pad + n].copy_from_slice(&num[..n]);
                    fb.emit_padded(&pbuf, width, left_align, b' ');
                } else if matches!(spec, b'd' | b'i') {
                    let val: i64 = if is_64 { raw as i64 } else { (raw as i32) as i64 };
                    let (sign, mag) = if val < 0 {
                        (Some(b'-'), val.unsigned_abs())
                    } else if plus_sign {
                        (Some(b'+'), val as u64)
                    } else if space_sign {
                        (Some(b' '), val as u64)
                    } else {
                        (None, val as u64)
                    };
                    let n = fmt_u64(mag, 10, false, &mut num);
                    fb.emit_num(sign, &num[..n], width, left_align, zero_pad);
                } else {
                    let val: u64 = if is_64 { raw } else { (raw as u32) as u64 };
                    let radix = match spec {
                        b'u' => 10,
                        b'o' => 8,
                        _ => 16,
                    };
                    let n = fmt_u64(val, radix, spec == b'X', &mut num);
                    fb.emit_num(None, &num[..n], width, left_align, zero_pad);
                }
            }
            other => {
                fb.push(&[b'%', other]);
            }
        }
    }
    let _ = calls::ERROR_SUCCESS;
    Ok((fb.total, fb.olen))
}

fn fmt_u64(mut v: u64, radix: u64, upper: bool, out: &mut [u8; 32]) -> usize {
    let mut tmp = [0u8; 32];
    let mut n = 0usize;
    loop {
        let d = (v % radix) as u8;
        tmp[n] = if d < 10 {
            b'0' + d
        } else if upper {
            b'A' + d - 10
        } else {
            b'a' + d - 10
        };
        n += 1;
        v /= radix;
        if v == 0 {
            break;
        }
    }
    for j in 0..n {
        out[j] = tmp[n - 1 - j];
    }
    n
}
