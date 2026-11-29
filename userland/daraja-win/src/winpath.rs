//! Strict UTF-16LE Win32 path decoder and sandbox normalizer for `daraja-win` (stage W0, AFR-0001 7.8).
//!
//! Written from Microsoft Learn Win32 "Naming Files, Paths, and Namespaces" and UTF-16 encoding rules (clean-room).
//! Never emits U+FFFD replacement characters: unpaired surrogates, drive letters (`C:`), colons/ADS (`:`), UNC or
//! device prefixes (`\\` or `//`), control bytes `0x01..=0x1F`, `< > " | ? *`, embedded NULs, and `..` escapes are
//! all refused explicitly.

use crate::cpio;

pub const ERROR_PATH_NOT_FOUND: u32 = 3;
pub const ERROR_INVALID_NAME: u32 = 123;

fn win32_bad_char(u: u32) -> bool {
    u == 0 || u <= 0x1F || matches!(u, 0x3A | 0x3C | 0x3E | 0x22 | 0x7C | 0x3F | 0x2A)
}

/// Validate and normalize an ANSI/UTF-8 Win32 path directly without UTF-16 roundtrip.
pub fn normalise_utf8<'o>(raw: &[u8], out: &'o mut [u8; 4096]) -> Result<&'o [u8], u32> {
    if raw.is_empty() || raw.len() > 260 {
        return Err(ERROR_INVALID_NAME);
    }
    if raw.len() >= 2 && ((raw[0] == b'\\' && raw[1] == b'\\') || (raw[0] == b'/' && raw[1] == b'/')) {
        return Err(ERROR_INVALID_NAME);
    }
    let mut tmp = [0u8; 260];
    for (i, &b) in raw.iter().enumerate() {
        if win32_bad_char(b as u32) {
            return Err(ERROR_INVALID_NAME);
        }
        tmp[i] = if b == b'\\' { b'/' } else { b };
    }
    cpio::normalise(&tmp[..raw.len()], out).ok_or(ERROR_PATH_NOT_FOUND)
}

/// Decode `units` (UTF-16LE code units up to the NUL terminator, without trailing NUL), validate Win32 path rules,
/// convert `\` to `/`, and normalize through `cpio::normalise`.
pub fn normalise_utf16<'o>(units: &[u16], out: &'o mut [u8; 4096]) -> Result<&'o [u8], u32> {
    if units.is_empty() || units.len() > 260 {
        return Err(ERROR_INVALID_NAME);
    }
    // Reject UNC or Win32 device prefixes (`\\server\share`, `\\?\`, `\\.\`, `//...`).
    if units.len() >= 2 && ((units[0] == 0x5C && units[1] == 0x5C) || (units[0] == 0x2F && units[1] == 0x2F)) {
        return Err(ERROR_INVALID_NAME);
    }

    let mut utf8 = [0u8; 1040];
    let mut ulen = 0usize;
    let mut i = 0usize;
    while i < units.len() {
        let u = units[i];
        if win32_bad_char(u as u32) {
            return Err(ERROR_INVALID_NAME);
        }
        let cp: u32 = if (0xD800..=0xDBFF).contains(&u) {
            let Some(&lo) = units.get(i + 1) else {
                return Err(ERROR_INVALID_NAME);
            };
            if !(0xDC00..=0xDFFF).contains(&lo) {
                return Err(ERROR_INVALID_NAME);
            }
            i += 2;
            0x1_0000 + (((u as u32 - 0xD800) << 10) | (lo as u32 - 0xDC00))
        } else if (0xDC00..=0xDFFF).contains(&u) {
            return Err(ERROR_INVALID_NAME);
        } else {
            i += 1;
            u as u32
        };

        let ch = char::from_u32(cp).ok_or(ERROR_INVALID_NAME)?;
        let ch = if ch == '\\' { '/' } else { ch };
        let mut enc = [0u8; 4];
        let s = ch.encode_utf8(&mut enc).as_bytes();
        if ulen + s.len() > utf8.len() {
            return Err(ERROR_INVALID_NAME);
        }
        utf8[ulen..ulen + s.len()].copy_from_slice(s);
        ulen += s.len();
    }

    cpio::normalise(&utf8[..ulen], out).ok_or(ERROR_PATH_NOT_FOUND)
}

#[cfg(test)]
mod tests {
    extern crate std;
    use super::*;
    use std::vec::Vec;

    fn to_u16(s: &str) -> Vec<u16> {
        s.encode_utf16().collect()
    }

    #[test]
    fn accepts_relative_backslash_and_utf16_surrogate_pairs() {
        let mut out = [0u8; 4096];
        let p = normalise_utf16(&to_u16(r"data\greeting.txt"), &mut out).unwrap();
        assert_eq!(p, b"data/greeting.txt");

        let p2 = normalise_utf16(&to_u16(r"\tmp\w0.txt"), &mut out).unwrap();
        assert_eq!(p2, b"tmp/w0.txt");

        // Valid surrogate pair U+1F600
        let units = [b't' as u16, b'm' as u16, b'p' as u16, b'\\' as u16, 0xD83D, 0xDE00];
        let p3 = normalise_utf16(&units, &mut out).unwrap();
        assert_eq!(core::str::from_utf8(p3).unwrap(), "tmp/\u{1F600}");
    }

    #[test]
    fn rejects_surrogates_drive_letters_unc_controls_wildcards_and_dotdot() {
        let mut out = [0u8; 4096];
        // Unpaired high surrogate at end and before BMP char
        assert_eq!(normalise_utf16(&[b'a' as u16, 0xD800], &mut out), Err(ERROR_INVALID_NAME));
        assert_eq!(normalise_utf16(&[0xD800, b'a' as u16], &mut out), Err(ERROR_INVALID_NAME));
        // Unpaired low surrogate
        assert_eq!(normalise_utf16(&[0xDC00, b'a' as u16], &mut out), Err(ERROR_INVALID_NAME));
        // Drive letter & ADS colon
        assert_eq!(normalise_utf16(&to_u16(r"C:\tmp\x.txt"), &mut out), Err(ERROR_INVALID_NAME));
        assert_eq!(normalise_utf16(&to_u16(r"tmp\a:stream"), &mut out), Err(ERROR_INVALID_NAME));
        // UNC / device prefix
        assert_eq!(normalise_utf16(&to_u16(r"\\server\share\x"), &mut out), Err(ERROR_INVALID_NAME));
        assert_eq!(normalise_utf16(&to_u16(r"\\?\C:\x"), &mut out), Err(ERROR_INVALID_NAME));
        assert_eq!(normalise_utf16(&to_u16(r"//server/share"), &mut out), Err(ERROR_INVALID_NAME));
        // Control bytes & wildcards
        assert_eq!(normalise_utf16(&[b'a' as u16, 0x07], &mut out), Err(ERROR_INVALID_NAME));
        assert_eq!(normalise_utf16(&to_u16(r"tmp\*.txt"), &mut out), Err(ERROR_INVALID_NAME));
        assert_eq!(normalise_utf16(&to_u16(r"tmp\a<b"), &mut out), Err(ERROR_INVALID_NAME));
        // Dotdot escape
        assert_eq!(normalise_utf16(&to_u16(r"tmp\..\data\greeting.txt"), &mut out), Err(ERROR_PATH_NOT_FOUND));
        assert_eq!(normalise_utf16(&to_u16(r"..\secret"), &mut out), Err(ERROR_PATH_NOT_FOUND));
    }
}
