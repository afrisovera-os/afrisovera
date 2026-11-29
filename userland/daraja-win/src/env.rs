//! Clean-room environment block and ANSI `argv`/`envp` builder & lookup for `daraja-win` (`Stage W1a`, AFR-0001 7.8).
//!
//! Written from Microsoft Learn Win32 `GetEnvironmentStringsW`, `GetEnvironmentVariableW`, `GetEnvironmentVariableA`,
//! and `msvcrt` `__getmainargs` / `getenv` documentation. No Wine, ReactOS, or Windows SDK code was read.

use crate::ENV_A_VA;

pub const MAX_ARGS: usize = 63;
pub const MAX_ENV: usize = 63;

/// Built environment metadata kept inside `daraja-win` bridge memory.
#[derive(Clone, Copy)]
pub struct EnvLayout {
    pub argc: u32,
    pub argv_va: u64,
    pub envp_va: u64,
    pub page0_len: usize,
}

/// Build `page0` (UTF-16LE `KEY=VAL\0...\0\0` at `ENV_VA`) and `page1` (ANSI `env` + `argv` strings and pointer
/// tables at `ENV_A_VA`) from bundle `daraja/env` (if present) and `daraja/argv`.
pub fn build(
    env_raw: Option<&[u8]>,
    argv_raw: &[u8],
    page0: &mut [u8; 4096],
    page1: &mut [u8; 4096],
) -> EnvLayout {
    page0.fill(0);
    page1.fill(0);

    // Reserve top of page1 for pointer tables: envp[(MAX_ENV+1)*8] at 0xC00, argv[(MAX_ARGS+1)*8] at 0xE00.
    const ENVP_OFF: usize = 0xC00;
    const ARGV_OFF: usize = 0xE00;
    const STR_MAX: usize = ENVP_OFF;

    let mut w0 = 0usize;
    let mut s1 = 0usize;
    let mut env_count = 0usize;

    if let Some(raw) = env_raw {
        for line in raw.split(|&b| b == b'\n' || b == 0) {
            let line = line.strip_suffix(b"\r").unwrap_or(line);
            if line.is_empty() {
                continue;
            }
            let Some(eq) = line.iter().position(|&b| b == b'=') else {
                continue;
            };
            if eq == 0 || env_count >= MAX_ENV {
                continue;
            }
            let Ok(text) = core::str::from_utf8(line) else {
                continue;
            };
            // Measure UTF-16LE byte need including NUL, keeping 2 bytes for final double-NUL terminator.
            let mut u16_bytes = 2usize;
            for ch in text.chars() {
                u16_bytes += ch.len_utf16() * 2;
            }
            if w0 + u16_bytes > 4094 || s1 + line.len() + 1 > STR_MAX {
                break;
            }
            // Write UTF-16LE entry to page0.
            for ch in text.chars() {
                let mut u16buf = [0u16; 2];
                for u in ch.encode_utf16(&mut u16buf) {
                    page0[w0..w0 + 2].copy_from_slice(&u.to_le_bytes());
                    w0 += 2;
                }
            }
            page0[w0..w0 + 2].copy_from_slice(&0u16.to_le_bytes());
            w0 += 2;

            // Write ANSI/UTF-8 entry + pointer to page1.
            let ptr_va = ENV_A_VA + s1 as u64;
            page1[s1..s1 + line.len()].copy_from_slice(line);
            page1[s1 + line.len()] = 0;
            s1 += line.len() + 1;
            let slot = ENVP_OFF + env_count * 8;
            page1[slot..slot + 8].copy_from_slice(&ptr_va.to_le_bytes());
            env_count += 1;
        }
    }
    // Ensure double-NUL at end of UTF-16LE environment block.
    let page0_len = (w0 + 2).min(4096);

    // Populate ANSI argv strings + pointer array in page1.
    let mut argc = 0usize;
    for arg in argv_raw.split(|&b| b == 0).filter(|a| !a.is_empty()) {
        if argc >= MAX_ARGS || s1 + arg.len() + 1 > STR_MAX {
            break;
        }
        let ptr_va = ENV_A_VA + s1 as u64;
        page1[s1..s1 + arg.len()].copy_from_slice(arg);
        page1[s1 + arg.len()] = 0;
        s1 += arg.len() + 1;
        let slot = ARGV_OFF + argc * 8;
        page1[slot..slot + 8].copy_from_slice(&ptr_va.to_le_bytes());
        argc += 1;
    }

    EnvLayout {
        argc: argc as u32,
        argv_va: ENV_A_VA + ARGV_OFF as u64,
        envp_va: ENV_A_VA + ENVP_OFF as u64,
        page0_len,
    }
}

/// Look up `name_u16` (without trailing NUL) case-insensitively in `page0` (UTF-16LE double-NUL block).
/// Returns the byte slice of the UTF-16LE value (even length, excluding NUL) on match.
pub fn lookup_w<'a>(page0: &'a [u8; 4096], name_u16: &[u16]) -> Option<&'a [u8]> {
    if name_u16.is_empty() || name_u16.contains(&(b'=' as u16)) {
        return None;
    }
    let mut at = 0usize;
    while at + 1 < page0.len() {
        let u = u16::from_le_bytes([page0[at], page0[at + 1]]);
        if u == 0 {
            break;
        }
        let entry_start = at;
        let mut eq_off = None;
        let mut end_off = at;
        while end_off + 1 < page0.len() {
            let ch = u16::from_le_bytes([page0[end_off], page0[end_off + 1]]);
            if ch == 0 {
                break;
            }
            if ch == b'=' as u16 && eq_off.is_none() {
                eq_off = Some(end_off);
            }
            end_off += 2;
        }
        if let Some(eq) = eq_off {
            let key_bytes = eq - entry_start;
            if key_bytes == name_u16.len() * 2 {
                let mut matched = true;
                for (i, &want) in name_u16.iter().enumerate() {
                    let got = u16::from_le_bytes([page0[entry_start + i * 2], page0[entry_start + i * 2 + 1]]);
                    if ascii_fold_u16(got) != ascii_fold_u16(want) {
                        matched = false;
                        break;
                    }
                }
                if matched {
                    return Some(&page0[eq + 2..end_off]);
                }
            }
        }
        at = end_off + 2;
    }
    None
}

/// Look up ASCII/UTF-8 `name` in `page1` ANSI `env` strings (`0..0xC00`), returning the guest VA of `VAL\0` in `ENV_A_VA`.
pub fn lookup_a_va(page1: &[u8; 4096], name: &[u8]) -> Option<u64> {
    if name.is_empty() || name.contains(&b'=') {
        return None;
    }
    let mut at = 0usize;
    while at < 0xC00 {
        if page1[at] == 0 {
            break;
        }
        let mut end = at;
        while end < 0xC00 && page1[end] != 0 {
            end += 1;
        }
        let entry = &page1[at..end];
        if let Some(eq) = entry.iter().position(|&b| b == b'=') {
            let key = &entry[..eq];
            if key.len() == name.len()
                && key.iter().zip(name.iter()).all(|(&a, &b)| a.to_ascii_lowercase() == b.to_ascii_lowercase())
            {
                return Some(ENV_A_VA + (at + eq + 1) as u64);
            }
        }
        at = end + 1;
    }
    None
}

fn ascii_fold_u16(u: u16) -> u16 {
    if (b'A' as u16..=b'Z' as u16).contains(&u) {
        u + 32
    } else {
        u
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builds_and_queries_utf16_and_ansi_env() {
        let mut p0 = [0u8; 4096];
        let mut p1 = [0u8; 4096];
        let layout = build(
            Some(b"AFRI_ENV=daraja_w1a\nPATH=data;tmp\r\nBADLINE\n"),
            b"app.exe\0arg1\0",
            &mut p0,
            &mut p1,
        );
        assert_eq!(layout.argc, 2);
        let q: [u16; 8] = [b'a' as u16, b'f' as u16, b'r' as u16, b'i' as u16, b'_' as u16, b'e' as u16, b'n' as u16, b'v' as u16];
        let val = lookup_w(&p0, &q).expect("AFRI_ENV missing");
        assert_eq!(val.len(), 20); // "daraja_w1a" = 10 UTF-16 units
        assert!(lookup_a_va(&p1, b"afri_env").is_some());
        assert!(lookup_a_va(&p1, b"MISSING").is_none());
    }

    #[test]
    fn max_args_and_env_63_keep_null_sentinel_in_bounds() {
        let mut raw_env = [0u8; 65 * 6];
        let mut eoff = 0usize;
        for i in 0..65usize {
            let line = [b'K', b'0' + (i / 10) as u8, b'0' + (i % 10) as u8, b'=', b'1', b'\n'];
            raw_env[eoff..eoff + 6].copy_from_slice(&line);
            eoff += 6;
        }
        let mut raw_argv = [0u8; 65 * 4];
        let mut aoff = 0usize;
        for i in 0..65usize {
            let arg = [b'a', b'0' + (i / 10) as u8, b'0' + (i % 10) as u8, 0];
            raw_argv[aoff..aoff + 4].copy_from_slice(&arg);
            aoff += 4;
        }
        let mut p0 = [0u8; 4096];
        let mut p1 = [0u8; 4096];
        let layout = build(Some(&raw_env), &raw_argv, &mut p0, &mut p1);
        assert_eq!(layout.argc as usize, MAX_ARGS);
        // Slot 63 in envp (0xC00 + 63*8 = 0xDF8) and argv (0xE00 + 63*8 = 0xFF8) must be zero (NULL).
        assert_eq!(&p1[0xC00 + 63 * 8..0xC00 + 64 * 8], &[0u8; 8]);
        assert_eq!(&p1[0xE00 + 63 * 8..0xE00 + 64 * 8], &[0u8; 8]);
    }
}
