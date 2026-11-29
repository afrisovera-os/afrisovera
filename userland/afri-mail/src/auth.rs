//! Constant-time salted iterated HMAC-SHA256 mailbox authentication (`ADR 0007` confined).

use hmac::{Hmac, Mac};
use sha2::Sha256;
use zeroize::Zeroize;

pub const AUTH_ITERS: u32 = 256;

pub fn compute_verifier(salt: &[u8; 16], pass: &[u8]) -> [u8; 32] {
    let mut acc = {
        let mut m = <Hmac<Sha256> as Mac>::new_from_slice(salt).expect("16B key");
        m.update(pass);
        let bytes: [u8; 32] = m.finalize().into_bytes().into();
        bytes
    };
    for i in 1..AUTH_ITERS {
        let mut m = <Hmac<Sha256> as Mac>::new_from_slice(&acc).expect("32B key");
        m.update(salt);
        m.update(&i.to_le_bytes());
        acc = m.finalize().into_bytes().into();
    }
    acc
}

fn hex_nibble(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

fn decode_hex_exact(src: &[u8], dst: &mut [u8]) -> bool {
    if src.len() != dst.len() * 2 {
        return false;
    }
    for i in 0..dst.len() {
        let Some(hi) = hex_nibble(src[i * 2]) else { return false };
        let Some(lo) = hex_nibble(src[i * 2 + 1]) else { return false };
        dst[i] = (hi << 4) | lo;
    }
    true
}

fn ct_eq_bytes(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for i in 0..a.len() {
        diff |= a[i] ^ b[i];
    }
    core::hint::black_box(diff) == 0
}

fn ct_eq_ascii_icase(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for i in 0..a.len() {
        diff |= a[i].to_ascii_lowercase() ^ b[i].to_ascii_lowercase();
    }
    core::hint::black_box(diff) == 0
}

/// Scan `users.auth` in constant time without early exit to verify whether `user` exists
/// (ASCII case-insensitively, validating `<user>:<32-hex-salt>:<64-hex-hmac>` lines).
pub fn user_exists(users_db: &[u8], user: &[u8]) -> bool {
    let mut found = 0u8;
    for raw_line in users_db.split(|&b| b == b'\n') {
        let line = if raw_line.ends_with(b"\r") {
            &raw_line[..raw_line.len() - 1]
        } else {
            raw_line
        };
        if line.is_empty() || line.starts_with(b"#") {
            continue;
        }
        let Some(c1) = line.iter().position(|&b| b == b':') else { continue };
        let rest = &line[c1 + 1..];
        let Some(c2) = rest.iter().position(|&b| b == b':') else { continue };
        let u_field = &line[..c1];
        let salt_hex = &rest[..c2];
        let dig_hex = &rest[c2 + 1..];
        let mut s_tmp = [0u8; 16];
        let mut d_tmp = [0u8; 32];
        if decode_hex_exact(salt_hex, &mut s_tmp)
            && decode_hex_exact(dig_hex, &mut d_tmp)
            && ct_eq_ascii_icase(u_field, user)
        {
            found |= 1;
        }
        s_tmp.zeroize();
        d_tmp.zeroize();
    }
    core::hint::black_box(found) != 0
}

/// Verify `(user, pass_mut)` against `users.auth` (`<user@domain>:<32-hex-salt>:<64-hex-hmac>\n`)
/// in constant time, running a dummy HMAC iteration against `dummy_salt` when unknown, and
/// zeroizing `pass_mut` immediately afterwards.
pub fn verify_users_auth(
    users_db: &[u8],
    dummy_salt: &[u8; 16],
    user: &[u8],
    pass_mut: &mut [u8],
) -> bool {
    let mut matched = false;
    let mut found_salt = *dummy_salt;
    let mut found_digest = [0u8; 32];

    for raw_line in users_db.split(|&b| b == b'\n') {
        let line = if raw_line.ends_with(b"\r") {
            &raw_line[..raw_line.len() - 1]
        } else {
            raw_line
        };
        if line.is_empty() || line.starts_with(b"#") {
            continue;
        }
        let Some(c1) = line.iter().position(|&b| b == b':') else { continue };
        let rest = &line[c1 + 1..];
        let Some(c2) = rest.iter().position(|&b| b == b':') else { continue };
        let u_field = &line[..c1];
        let salt_hex = &rest[..c2];
        let dig_hex = &rest[c2 + 1..];
        let mut s_tmp = [0u8; 16];
        let mut d_tmp = [0u8; 32];
        if decode_hex_exact(salt_hex, &mut s_tmp) && decode_hex_exact(dig_hex, &mut d_tmp) {
            if u_field.len() == user.len() && ct_eq_ascii_icase(u_field, user) {
                matched = true;
                found_salt = s_tmp;
                found_digest = d_tmp;
            }
        }
    }

    let mut computed = compute_verifier(&found_salt, pass_mut);
    pass_mut.zeroize();
    let eq = ct_eq_bytes(&computed, &found_digest);
    computed.zeroize();
    found_digest.zeroize();
    found_salt.zeroize();
    matched && eq
}
